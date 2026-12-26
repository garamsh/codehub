//! Overload protection (ADR 0055): a token bucket per principal, a cap on the requests in flight,
//! and the bound on how long a request may take; and a token bucket per principal and repository,
//! or per job, for the acceptance of uploads, which each make the server read and put content
//! (issue #502).

use std::collections::HashMap;
use std::num::{NonZeroU32, NonZeroUsize};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use app::domain::checks::job::JobId;
use app::domain::organisation::principal::PrincipalId;
use app::domain::organisation::repository::RepositoryId;
use app::port::driven::organisation::rate_allowance::{BucketShape, RateAllowance, Share};
use axum::extract::{MatchedPath, Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use tower::ServiceExt;
use tower::timeout::Timeout;

use crate::ApiState;
use crate::problem::Problem;

/// The seconds a refused request is told to wait where the process has no better estimate.
const RETRY_AFTER_SECONDS: u64 = 1;

/// The routes the request timeout does not apply to: the runner's claim, which holds for
/// `RunnerSettings::hold`; the landing, whose attempts are bounded by `CODEHUB_LANDING_ATTEMPTS`
/// (ADR 0036) and whose wait for the gate by nothing but the cap on requests in flight (ADR 0039);
/// and the runner's result, whose settling may revert a landed changeset in steps that dropping the
/// request half-way would leave unfinished. They still count toward that cap (ADR 0055).
const OWN_BOUND: &[&str] = &[
    "/v1/runner/jobs/claim",
    "/v1/runner/jobs/{id}/result",
    "/v1/orgs/{org}/repos/{repo}/drafts/{draft}/land",
];

/// The limits of one server process.
pub struct Limits {
    /// Admits the requests of each principal of the user API.
    pub rate: Admission,
    /// Admits the acceptances of uploads.
    pub accepts: AcceptRate,
    /// Counts the requests in flight.
    pub in_flight: InFlight,
    /// How long a request may take, `OWN_BOUND` routes aside.
    pub request_timeout: Duration,
    /// The largest request body the server reads, in bytes, the registration of a large file
    /// aside.
    pub body_bytes: usize,
    /// Counts the registrations of large files whose bodies are being read (ADR 0126).
    pub registrations: InFlight,
    /// The largest body of a registration of a large file, in bytes:
    /// [`registration_body_bytes`] of the largest file the server takes.
    pub registration_bytes: usize,
}

/// The largest body of a registration of a file of at most `max_file_size` bytes: one entry for
/// each of the most chunks such a file has, and room for its draft and path, each written in the
/// longest form JSON gives them.
#[must_use]
pub fn registration_body_bytes(max_file_size: u64) -> usize {
    /// `{"address":"sha256:<64 hex>","size":<at most 7 digits>},` with room to spare.
    const ENTRY: u64 = 128;
    /// The draft, the path and the size, each character of a 4,095-byte path escaped.
    const REST: u64 = 64 * 1024;
    let chunks = (max_file_size / u64::from(chunking::MIN_CHUNK)).saturating_add(1);
    usize::try_from(chunks.saturating_mul(ENTRY).saturating_add(REST)).unwrap_or(usize::MAX)
}

/// A token bucket per key, a principal by default, kept in this process only.
struct RateLimiter<K = PrincipalId> {
    per_second: f64,
    burst: f64,
    state: Mutex<Buckets<K>>,
}

struct Buckets<K> {
    by_key: HashMap<K, Bucket>,
    swept: Instant,
}

#[derive(Clone, Copy)]
struct Bucket {
    tokens: f64,
    refilled: Instant,
}

impl Bucket {
    /// The tokens held at `now`, never more than `burst`.
    fn at(self, now: Instant, per_second: f64, burst: f64) -> f64 {
        let elapsed = now.saturating_duration_since(self.refilled).as_secs_f64();
        elapsed.mul_add(per_second, self.tokens).min(burst)
    }
}

impl<K: Eq + std::hash::Hash + Clone> RateLimiter<K> {
    /// A limiter that refills each key's bucket by `per_second` tokens a second up to `burst`,
    /// which a key that has not called starts with.
    fn new(per_second: NonZeroU32, burst: NonZeroU32) -> Self {
        Self {
            per_second: f64::from(per_second.get()),
            burst: f64::from(burst.get()),
            state: Mutex::new(Buckets {
                by_key: HashMap::new(),
                swept: Instant::now(),
            }),
        }
    }

    /// Takes one token of `key`'s bucket, or answers the whole seconds until there is one.
    fn admit(&self, key: &K) -> Result<(), u64> {
        self.admit_at(key, Instant::now())
    }

    fn admit_at(&self, key: &K, now: Instant) -> Result<(), u64> {
        let mut buckets = lock(&self.state);
        let full_after = Duration::from_secs_f64(self.burst / self.per_second);
        if now.saturating_duration_since(buckets.swept) >= full_after {
            // A bucket idle for a whole refill is full again, which is what an absent one is.
            let (per_second, burst) = (self.per_second, self.burst);
            buckets
                .by_key
                .retain(|_, bucket| bucket.at(now, per_second, burst) < burst);
            buckets.swept = now;
        }
        let bucket = buckets.by_key.entry(key.clone()).or_insert(Bucket {
            tokens: self.burst,
            refilled: now,
        });
        let tokens = bucket.at(now, self.per_second, self.burst);
        if tokens >= 1.0 {
            *bucket = Bucket {
                tokens: tokens - 1.0,
                refilled: now,
            };
            Ok(())
        } else {
            *bucket = Bucket {
                tokens,
                refilled: now,
            };
            let wait = ((1.0 - tokens) / self.per_second).ceil();
            Err((wait as u64).max(RETRY_AFTER_SECONDS))
        }
    }
}

/// Who accepts uploads, whose acceptances one bucket counts.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub(crate) enum Accepter {
    /// A principal of the user API, in one repository.
    Draft(PrincipalId, RepositoryId),
    /// A job's agent, whose job is of one repository.
    Job(JobId),
}

/// A token bucket per principal and repository, and per job, for the acceptances of uploads, kept in
/// this process only: with several server processes a caller is admitted that many times as
/// often.
pub struct AcceptRate {
    limiter: RateLimiter<Accepter>,
}

impl AcceptRate {
    /// Acceptances at `per_second` a second for each, after `burst` at once.
    #[must_use]
    pub fn new(per_second: NonZeroU32, burst: NonZeroU32) -> Self {
        Self {
            limiter: RateLimiter::new(per_second, burst),
        }
    }

    /// Takes one acceptance of `accepter`'s, or answers the whole seconds until there is one.
    pub(crate) fn admit(&self, accepter: &Accepter) -> Result<(), u64> {
        self.limiter.admit(accepter)
    }
}

/// How long an unspent share is kept. Tokens left after it are dropped, so a replica a principal
/// stopped calling does not admit a burst of its own later.
const SHARE_LIFE: Duration = Duration::from_secs(1);

/// How long the process limits by itself after the shared allowance failed, so that requests do
/// not each wait on a database that does not answer.
const FALLBACK_PAUSE: Duration = Duration::from_secs(5);

/// How a principal of the user API is admitted: by this process's own buckets, or by buckets the
/// replicas share (ADR 0063).
pub struct Admission {
    local: RateLimiter,
    shared: Option<Shared>,
}

struct Shared {
    allowance: Arc<dyn RateAllowance>,
    shape: BucketShape,
    /// The tokens taken from the allowance at a time.
    batch: NonZeroU32,
    state: Mutex<Shares>,
}

struct Shares {
    by_principal: HashMap<PrincipalId, Held>,
    swept: Instant,
    failed: Option<Instant>,
}

/// What this process holds of a principal's shared bucket.
#[derive(Clone, Copy)]
enum Held {
    /// Tokens not yet spent, until the instant.
    Tokens(u32, Instant),
    /// The bucket was empty, and holds a token at the instant.
    Empty(Instant),
}

impl Held {
    fn until(self) -> Instant {
        match self {
            Self::Tokens(_, until) | Self::Empty(until) => until,
        }
    }
}

/// What the process can answer from what it holds.
enum Known {
    Admitted,
    Refused(u64),
    /// Nothing held answers; ask the allowance.
    Ask,
    /// The allowance failed lately; use the process's own buckets.
    Alone,
}

impl Admission {
    /// Admits by `shape`, kept in this process only: with several replicas the limit multiplies.
    #[must_use]
    pub fn per_process(shape: BucketShape) -> Self {
        Self {
            local: RateLimiter::new(shape.per_second, shape.burst),
            shared: None,
        }
    }

    /// Admits by `shape` from `allowance`, which every replica takes from. A tenth of a second of
    /// the rate is taken at a time, so most requests are admitted without asking. Where the
    /// allowance fails, the process limits by itself for a few seconds rather than refusing.
    #[must_use]
    pub fn across_replicas(shape: BucketShape, allowance: Arc<dyn RateAllowance>) -> Self {
        let batch = (shape.per_second.get() / 10).min(shape.burst.get());
        Self {
            local: RateLimiter::new(shape.per_second, shape.burst),
            shared: Some(Shared {
                allowance,
                shape,
                batch: NonZeroU32::new(batch).unwrap_or(NonZeroU32::MIN),
                state: Mutex::new(Shares {
                    by_principal: HashMap::new(),
                    swept: Instant::now(),
                    failed: None,
                }),
            }),
        }
    }

    /// Takes one token for `principal`, or answers the whole seconds until there is one.
    pub(crate) async fn admit(&self, principal: &PrincipalId) -> Result<(), u64> {
        let Some(shared) = &self.shared else {
            return self.local.admit(principal);
        };
        match shared.known(principal, Instant::now()) {
            Known::Admitted => Ok(()),
            Known::Refused(seconds) => Err(seconds),
            Known::Alone => self.local.admit(principal),
            Known::Ask => {
                let taken = shared
                    .allowance
                    .take(*principal, shared.shape, shared.batch)
                    .await;
                match taken {
                    Ok(share) => shared.keep(principal, share, Instant::now()),
                    Err(error) => {
                        tracing::warn!(%error, "limiting by this process alone");
                        lock(&shared.state).failed = Some(Instant::now());
                        self.local.admit(principal)
                    }
                }
            }
        }
    }
}

/// The whole seconds of `wait`, rounded up, and at least one.
fn whole_seconds(wait: Duration) -> u64 {
    (wait.as_secs() + u64::from(wait.subsec_nanos() > 0)).max(RETRY_AFTER_SECONDS)
}

impl Shared {
    fn known(&self, principal: &PrincipalId, now: Instant) -> Known {
        let mut shares = lock(&self.state);
        if now.saturating_duration_since(shares.swept) >= SHARE_LIFE {
            shares.by_principal.retain(|_, held| held.until() > now);
            shares.swept = now;
        }
        if shares
            .failed
            .is_some_and(|at| now.saturating_duration_since(at) < FALLBACK_PAUSE)
        {
            return Known::Alone;
        }
        match shares.by_principal.get_mut(principal) {
            Some(Held::Tokens(left, until)) if *left > 0 && *until > now => {
                *left -= 1;
                Known::Admitted
            }
            Some(Held::Empty(until)) if *until > now => {
                Known::Refused(whole_seconds(until.saturating_duration_since(now)))
            }
            Some(Held::Tokens(..) | Held::Empty(_)) | None => Known::Ask,
        }
    }

    /// Spends one token of `share` on the request that asked for it and holds the rest.
    fn keep(&self, principal: &PrincipalId, share: Share, now: Instant) -> Result<(), u64> {
        let mut shares = lock(&self.state);
        match share {
            Share::Granted(granted) => {
                // Requests that asked at the same time each add what they were given.
                let held = match shares.by_principal.get(principal) {
                    Some(Held::Tokens(left, until)) if *until > now => *left,
                    Some(Held::Tokens(..) | Held::Empty(_)) | None => 0,
                };
                shares.by_principal.insert(
                    *principal,
                    Held::Tokens(held.saturating_add(granted.get() - 1), now + SHARE_LIFE),
                );
                Ok(())
            }
            Share::Exhausted(wait) => {
                shares
                    .by_principal
                    .insert(*principal, Held::Empty(now + wait));
                Err(whole_seconds(wait))
            }
        }
    }
}

fn lock<T>(state: &Mutex<T>) -> MutexGuard<'_, T> {
    state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The number of requests a process is serving, and the most it takes at once.
pub struct InFlight {
    max: usize,
    current: AtomicUsize,
}

/// A place among the requests in flight, given back when it is dropped.
pub(crate) struct Slot<'a>(&'a InFlight);

impl InFlight {
    /// A counter that admits `max` requests at once.
    #[must_use]
    pub const fn new(max: NonZeroUsize) -> Self {
        Self {
            max: max.get(),
            current: AtomicUsize::new(0),
        }
    }

    /// A place, or `None` where all are taken.
    pub(crate) fn enter(&self) -> Option<Slot<'_>> {
        if self.current.fetch_add(1, Ordering::AcqRel) >= self.max {
            self.current.fetch_sub(1, Ordering::AcqRel);
            None
        } else {
            Some(Slot(self))
        }
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.0.current.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Answers 503 where the process is serving as many requests as it takes, and bounds the time of
/// every other request but the `OWN_BOUND` routes.
pub(crate) async fn bound(
    State(state): State<Arc<ApiState>>,
    matched: Option<MatchedPath>,
    request: Request,
    next: Next,
) -> Response {
    let limits = &state.limits;
    let Some(_slot) = limits.in_flight.enter() else {
        return Problem::overloaded(RETRY_AFTER_SECONDS).into_response();
    };
    if matched.is_some_and(|path| OWN_BOUND.contains(&path.as_str())) {
        return next.run(request).await;
    }
    Timeout::new(next, limits.request_timeout)
        .oneshot(request)
        .await
        .unwrap_or_else(|_| Problem::timed_out().into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ROUTES, RUNNER_ROUTES};

    fn principal(seed: u8) -> PrincipalId {
        PrincipalId::new_v7(1, [seed; 10])
    }

    fn limiter(per_second: f64, burst: f64) -> RateLimiter {
        RateLimiter {
            per_second,
            burst,
            state: Mutex::new(Buckets {
                by_key: HashMap::new(),
                swept: Instant::now(),
            }),
        }
    }

    #[test]
    fn refuses_past_the_burst_and_refills_with_time() {
        let limiter = limiter(2.0, 3.0);
        let ada = principal(1);
        let start = Instant::now();

        for _ in 0..3 {
            assert_eq!(limiter.admit_at(&ada, start), Ok(()));
        }
        assert_eq!(limiter.admit_at(&ada, start), Err(1));
        // Half a second refills one token; a quarter does not.
        assert_eq!(
            limiter.admit_at(&ada, start + Duration::from_millis(250)),
            Err(1)
        );
        assert_eq!(
            limiter.admit_at(&ada, start + Duration::from_millis(500)),
            Ok(())
        );
    }

    #[test]
    fn keeps_a_bucket_per_principal() {
        let limiter = limiter(1.0, 1.0);
        let start = Instant::now();

        assert_eq!(limiter.admit_at(&principal(1), start), Ok(()));
        assert_eq!(limiter.admit_at(&principal(1), start), Err(1));
        // The control: another principal is not refused.
        assert_eq!(limiter.admit_at(&principal(2), start), Ok(()));
    }

    #[test]
    fn tells_how_long_until_a_token_in_whole_seconds() {
        let limiter = limiter(0.5, 1.0);
        let ada = principal(1);
        let start = Instant::now();

        assert_eq!(limiter.admit_at(&ada, start), Ok(()));
        assert_eq!(limiter.admit_at(&ada, start), Err(2));
        assert_eq!(
            limiter.admit_at(&ada, start + Duration::from_secs(1)),
            Err(1)
        );
        assert_eq!(
            limiter.admit_at(&ada, start + Duration::from_secs(2)),
            Ok(())
        );
    }

    #[test]
    fn forgets_a_bucket_that_has_refilled() {
        let limiter = limiter(1.0, 2.0);
        let start = Instant::now();
        let _ = limiter.admit_at(&principal(1), start);

        let _ = limiter.admit_at(&principal(2), start + Duration::from_secs(10));

        let buckets = lock(&limiter.state);
        assert_eq!(buckets.by_key.len(), 1);
        assert!(buckets.by_key.contains_key(&principal(2)));
    }

    #[test]
    fn counts_requests_in_flight_and_gives_a_place_back() {
        let counter = InFlight::new(NonZeroUsize::new(2).unwrap());

        let first = counter.enter();
        let second = counter.enter();
        assert!(first.is_some() && second.is_some());
        assert!(counter.enter().is_none());
        drop(first);
        assert!(counter.enter().is_some());
    }

    #[test]
    fn exempts_only_routes_the_router_has() {
        let routed: Vec<&str> = ROUTES
            .iter()
            .chain(RUNNER_ROUTES)
            .map(|(path, _)| *path)
            .collect();
        for exempt in OWN_BOUND {
            assert!(routed.contains(exempt), "{exempt} is not a route");
        }
    }

    #[test]
    fn exempts_the_claim_the_landing_and_the_result_from_the_timeout() {
        assert_eq!(
            OWN_BOUND,
            [
                "/v1/runner/jobs/claim",
                "/v1/runner/jobs/{id}/result",
                "/v1/orgs/{org}/repos/{repo}/drafts/{draft}/land",
            ]
        );
    }
}
