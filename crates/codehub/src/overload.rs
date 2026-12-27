//! The settings that bound what a process takes on and how long it waits (ADR 0055): the rate and
//! size of requests, how many are served at once, the timeouts of the calls it makes, and the
//! deadline of its shutdown.

use std::num::{NonZeroU32, NonZeroUsize};
use std::sync::Arc;
use std::time::Duration;

use adapter_http::{AcceptRate, Admission, InFlight, Limits, registration_body_bytes};
use adapter_s3::Timeouts;
use app::port::driven::organisation::rate_allowance::{BucketShape, RateAllowance};
use app::use_case::organisation::relay::LEASE;
use clap::{Args, ValueEnum};

/// The longest the decision point may take to answer, in seconds. One delivery of one entry to
/// garam is at most four requests, so four of these stay inside the relay's lease, which a pass
/// holds for all the entries it delivers (ADR 0055).
const MAX_AUTHZEN_TIMEOUT: u64 = 14;

const _: () = assert!(
    4 * MAX_AUTHZEN_TIMEOUT <= LEASE.as_secs(),
    "four requests at the longest timeout must fit in the relay's lease"
);

/// The default of `--rate-limit-per-second`.
const DEFAULT_RATE: NonZeroU32 = NonZeroU32::MIN.saturating_add(99);

/// The default of `--rate-limit-burst`.
const DEFAULT_BURST: NonZeroU32 = NonZeroU32::MIN.saturating_add(199);

/// The default of `--accept-rate-per-second`.
const DEFAULT_ACCEPT_RATE: NonZeroU32 = NonZeroU32::MIN.saturating_add(19);

/// The default of `--accept-rate-burst`.
const DEFAULT_ACCEPT_BURST: NonZeroU32 = NonZeroU32::MIN.saturating_add(99);

/// The default of `--max-body-size`, one mebibyte.
pub(crate) const DEFAULT_BODY_SIZE: NonZeroUsize =
    NonZeroUsize::MIN.saturating_add(1024 * 1024 - 1);

/// The default of `--file-registration-concurrency`.
const DEFAULT_REGISTRATIONS: NonZeroUsize = NonZeroUsize::MIN.saturating_add(1);

/// The default of `--max-in-flight`, and of the login module's `--login-max-in-flight`.
pub(crate) const DEFAULT_IN_FLIGHT: NonZeroUsize = NonZeroUsize::MIN.saturating_add(511);

/// What the rate limit counts over.
#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
pub enum RateScope {
    /// Each process by itself: with several replicas the limit multiplies.
    Process,
    /// Every replica sharing the database together (ADR 0063).
    Replicas,
}

/// How long the object store's client waits, which every role that reaches it has.
#[derive(Args, Debug)]
pub struct ObjectTimeoutOptions {
    /// How long connecting to the object store may take, in seconds.
    #[arg(long, env = "CODEHUB_S3_CONNECT_TIMEOUT_SECONDS", default_value_t = 3, value_parser = clap::value_parser!(u64).range(1..=3600))]
    pub s3_connect_timeout_seconds: u64,
    /// How long a request to the object store may wait for its response to start and then for each
    /// next byte of it, in seconds; a transfer as a whole has no bound.
    #[arg(long, env = "CODEHUB_S3_TIMEOUT_SECONDS", default_value_t = 10, value_parser = clap::value_parser!(u64).range(1..=3600))]
    pub s3_timeout_seconds: u64,
}

impl ObjectTimeoutOptions {
    /// The timeouts of the object store's client.
    pub(crate) const fn object_timeouts(&self) -> Timeouts {
        Timeouts {
            connect: Duration::from_secs(self.s3_connect_timeout_seconds),
            read: Duration::from_secs(self.s3_timeout_seconds),
        }
    }
}

/// The limits of a role that serves callers.
#[derive(Args, Debug)]
pub struct OverloadOptions {
    /// The requests a second each caller of the user API may make, counted over what
    /// `--rate-limit-scope` names. The runner routes are not limited.
    #[arg(long, env = "CODEHUB_RATE_LIMIT_PER_SECOND", default_value_t = DEFAULT_RATE)]
    pub rate_limit_per_second: NonZeroU32,
    /// The requests a caller may make at once before the rate applies.
    #[arg(long, env = "CODEHUB_RATE_LIMIT_BURST", default_value_t = DEFAULT_BURST)]
    pub rate_limit_burst: NonZeroU32,
    /// What the rate limit counts over: `process`, or `replicas`, which takes the allowance from
    /// the database a tenth of a second of the rate at a time.
    #[arg(
        long,
        env = "CODEHUB_RATE_LIMIT_SCOPE",
        value_enum,
        default_value = "process"
    )]
    pub rate_limit_scope: RateScope,
    /// The acceptances of uploads a second each caller may ask for in one repository, and each
    /// job, counted in this process alone: with several server processes a caller is admitted as
    /// often in each (issue #502).
    #[arg(long, env = "CODEHUB_ACCEPT_RATE_PER_SECOND", default_value_t = DEFAULT_ACCEPT_RATE)]
    pub accept_rate_per_second: NonZeroU32,
    /// The acceptances a caller may ask for at once before their rate applies.
    #[arg(long, env = "CODEHUB_ACCEPT_RATE_BURST", default_value_t = DEFAULT_ACCEPT_BURST)]
    pub accept_rate_burst: NonZeroU32,
    /// The largest request body the server reads, in bytes; a larger one is answered 413. Objects
    /// do not pass through the API, so this bounds JSON and the runner's results, not
    /// `CODEHUB_MAX_OBJECT_SIZE`.
    #[arg(long, env = "CODEHUB_MAX_BODY_SIZE", default_value_t = DEFAULT_BODY_SIZE)]
    pub max_body_size: NonZeroUsize,
    /// How long a request may take, in seconds, before it is answered 503. The runner's claim and
    /// the landing bound themselves and are not subject to it.
    #[arg(long, env = "CODEHUB_REQUEST_TIMEOUT_SECONDS", default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..=3600))]
    pub request_timeout_seconds: u64,
    /// The most requests this process serves at once; one more is answered 503 with `Retry-After`.
    #[arg(long, env = "CODEHUB_MAX_IN_FLIGHT", default_value_t = DEFAULT_IN_FLIGHT)]
    pub max_in_flight: NonZeroUsize,
    /// The registrations of files above 8 MiB a process reads the bodies of at once, each up to
    /// what the largest file's chunks take; one more is answered 503 with `Retry-After` before its
    /// body is read (ADR 0126).
    #[arg(
        long,
        env = "CODEHUB_FILE_REGISTRATION_CONCURRENCY",
        default_value_t = DEFAULT_REGISTRATIONS
    )]
    pub file_registration_concurrency: NonZeroUsize,
    /// How long a request to the identity provider (its key set or its introspection endpoint) may
    /// take, in seconds. A timeout fails the caller's request as a server error.
    #[arg(long, env = "CODEHUB_IDENTITY_TIMEOUT_SECONDS", default_value_t = 10, value_parser = clap::value_parser!(u64).range(1..=3600))]
    pub identity_timeout_seconds: u64,
    /// How long the object store's client waits.
    #[command(flatten)]
    pub objects: ObjectTimeoutOptions,
}

impl OverloadOptions {
    /// The limits the router applies, taking from `allowance` where the scope is the replicas'.
    pub(crate) fn limits(&self, allowance: Arc<dyn RateAllowance>, max_file_size: u64) -> Limits {
        let shape = BucketShape {
            per_second: self.rate_limit_per_second,
            burst: self.rate_limit_burst,
        };
        Limits {
            rate: match self.rate_limit_scope {
                RateScope::Process => Admission::per_process(shape),
                RateScope::Replicas => Admission::across_replicas(shape, allowance),
            },
            accepts: AcceptRate::new(self.accept_rate_per_second, self.accept_rate_burst),
            in_flight: InFlight::new(self.max_in_flight),
            request_timeout: Duration::from_secs(self.request_timeout_seconds),
            body_bytes: self.max_body_size.get(),
            registrations: InFlight::new(self.file_registration_concurrency),
            registration_bytes: registration_body_bytes(max_file_size),
        }
    }

    /// How long a request to the identity provider may take.
    pub(crate) const fn identity_timeout(&self) -> Duration {
        Duration::from_secs(self.identity_timeout_seconds)
    }
}

/// The timeout of the calls to the decision point and garam, and the deadline of the shutdown,
/// which every role that listens has.
#[derive(Args, Debug)]
pub struct TimingOptions {
    /// How long a request to the AuthZEN decision point, its token endpoint or garam may take, in
    /// seconds. A timeout fails the request as a server error (ADR 0033). At most 14, so that the
    /// four requests of one entry's delivery to garam end inside the relay's lease.
    #[arg(long, env = "CODEHUB_AUTHZEN_TIMEOUT_SECONDS", default_value_t = 10, value_parser = clap::value_parser!(u64).range(1..=MAX_AUTHZEN_TIMEOUT))]
    pub authzen_timeout_seconds: u64,
    /// How long, after SIGTERM or SIGINT, the requests in flight may take to finish before they
    /// are dropped, in seconds. Keep it below the pod's termination grace period.
    #[arg(long, env = "CODEHUB_SHUTDOWN_DEADLINE_SECONDS", default_value_t = 25, value_parser = clap::value_parser!(u64).range(1..=3600))]
    pub shutdown_deadline_seconds: u64,
}

impl TimingOptions {
    /// How long a request to the decision point or garam may take.
    pub(crate) const fn authzen_timeout(&self) -> Duration {
        Duration::from_secs(self.authzen_timeout_seconds)
    }

    /// How long the requests in flight have to finish once shutdown begins.
    pub(crate) const fn shutdown_deadline(&self) -> Duration {
        Duration::from_secs(self.shutdown_deadline_seconds)
    }
}
