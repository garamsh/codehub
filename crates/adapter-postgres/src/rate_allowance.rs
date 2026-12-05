use std::num::NonZeroU32;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use app::domain::principal::Principal;
use app::port::driven::rate_allowance::{BucketShape, RateAllowance, RateAllowanceError, Share};
use sqlx::PgPool;

use crate::database::Database;
use crate::retry;
use crate::statements::Statements;

/// How long one take may wait, the wait for a connection included. A request is held up for this,
/// so a database that does not answer is given up on early.
const TAKE_TIMEOUT: Duration = Duration::from_millis(250);

/// How often the rows of buckets that are full again are deleted.
const SWEEP_INTERVAL: Duration = Duration::from_secs(60);

/// One statement, so that two replicas taking at once cannot be given the same token: the update
/// reads the row it locks. `$3` is the tokens gained a second, `$4` the most a bucket holds and
/// `$5` the tokens wanted; the database's clock times the bucket, not a replica's.
const TAKE: &str = "\
    insert into rate_allowance as held (issuer, subject, full_at, granted) \
    values ($1, $2, now() + make_interval(secs => least($5, $4) / $3), least($5, $4)::bigint) \
    on conflict (issuer, subject) do update set \
        granted = greatest(least($5, floor($4 - \
            greatest(extract(epoch from held.full_at - now())::float8, 0) * $3)), 0)::bigint, \
        full_at = greatest(held.full_at, now()) + make_interval(secs => \
            greatest(least($5, floor($4 - \
            greatest(extract(epoch from held.full_at - now())::float8, 0) * $3)), 0) / $3) \
    returning granted, extract(epoch from full_at - now())::float8";

/// The rate allowance kept in the database the replicas share.
pub struct PostgresRateAllowance {
    pool: PgPool,
    statements: Statements,
    swept: Mutex<Instant>,
}

impl PostgresRateAllowance {
    /// An allowance over `database`.
    #[must_use]
    pub fn new(database: &Database) -> Self {
        Self {
            pool: database.pool.clone(),
            statements: database.statements,
            swept: Mutex::new(Instant::now()),
        }
    }

    /// Whether this call is the one to sweep.
    fn sweep_due(&self) -> bool {
        let mut swept = self.swept.lock().unwrap_or_else(PoisonError::into_inner);
        let due = swept.elapsed() >= SWEEP_INTERVAL;
        if due {
            *swept = Instant::now();
        }
        due
    }

    async fn run(
        &self,
        principal: &Principal,
        shape: BucketShape,
        wanted: NonZeroU32,
    ) -> Result<(i64, f64), sqlx::Error> {
        if self.sweep_due() {
            let sweep = "delete from rate_allowance where full_at < now()";
            retry::idempotent(|| self.statements.query(sweep).execute(&self.pool)).await?;
        }
        retry::definite(|| {
            self.statements
                .query_as::<(i64, f64)>(TAKE)
                .bind(principal.issuer())
                .bind(principal.subject())
                .bind(f64::from(shape.per_second.get()))
                .bind(f64::from(shape.burst.get()))
                .bind(f64::from(wanted.get()))
                .fetch_one(&self.pool)
        })
        .await
    }
}

fn backend(error: impl ToString) -> RateAllowanceError {
    RateAllowanceError(error.to_string())
}

#[async_trait::async_trait]
impl RateAllowance for PostgresRateAllowance {
    async fn take(
        &self,
        principal: &Principal,
        shape: BucketShape,
        wanted: NonZeroU32,
    ) -> Result<Share, RateAllowanceError> {
        let (granted, until_full) =
            tokio::time::timeout(TAKE_TIMEOUT, self.run(principal, shape, wanted))
                .await
                .map_err(backend)?
                .map_err(backend)?;
        let granted = u32::try_from(granted).map_err(backend)?;
        Ok(match NonZeroU32::new(granted) {
            Some(granted) => Share::Granted(granted),
            None => {
                // The bucket holds a token once all but `burst - 1` of what it owes is paid.
                let rest = f64::from(shape.burst.get() - 1) / f64::from(shape.per_second.get());
                Share::Exhausted(Duration::from_secs_f64((until_full - rest).max(0.0)))
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use test_support::TestDatabase;

    use super::*;

    fn number(value: u32) -> NonZeroU32 {
        NonZeroU32::new(value).unwrap()
    }

    fn principal(subject: &str) -> Principal {
        Principal::new("https://id.example", subject).unwrap()
    }

    #[tokio::test]
    async fn two_replicas_are_given_no_more_than_one_bucket_between_them() {
        let created = TestDatabase::new().await;
        let database = Database::connect(&created.url(), 4).await.unwrap();
        database.migrate().await.unwrap();
        let first = PostgresRateAllowance::new(&database);
        let second = PostgresRateAllowance::new(&database);
        let shape = BucketShape {
            per_second: number(1),
            burst: number(5),
        };
        let ada = principal("ada");

        let a = first.take(&ada, shape, number(3)).await.unwrap();
        let b = second.take(&ada, shape, number(3)).await.unwrap();
        let c = first.take(&ada, shape, number(3)).await.unwrap();

        assert_eq!(a, Share::Granted(number(3)));
        assert_eq!(b, Share::Granted(number(2)));
        let Share::Exhausted(wait) = c else {
            panic!("an empty bucket granted: {c:?}");
        };
        assert!(
            wait > Duration::ZERO && wait <= Duration::from_secs(1),
            "{wait:?}"
        );
        // Another principal has a bucket of its own.
        assert_eq!(
            second
                .take(&principal("bob"), shape, number(3))
                .await
                .unwrap(),
            Share::Granted(number(3))
        );
    }
}
