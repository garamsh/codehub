use std::num::NonZeroU32;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use app::domain::organisation::principal::PrincipalId;
use app::port::driven::organisation::rate_allowance::{
    BucketShape, RateAllowance, RateAllowanceError, Share,
};
use sqlx::PgPool;

use crate::conversion;
use crate::database::Database;
use crate::retry;
use crate::statements::Statements;

/// How long one take may wait, the wait for a connection included. A request is held up for this,
/// so a database that does not answer is given up on early.
const TAKE_TIMEOUT: Duration = Duration::from_millis(250);

/// How often the rows of buckets that are full again are deleted.
const SWEEP_INTERVAL: Duration = Duration::from_secs(60);

/// One statement, so that two replicas taking at once cannot be given the same token: the update
/// reads the row it locks. `$2` is the tokens gained a second, `$3` the most a bucket holds and
/// `$4` the tokens wanted; the database's clock times the bucket, not a replica's.
const TAKE: &str = "\
    insert into rate_allowance as held (principal, full_at, granted) \
    values ($1::uuid, now() + make_interval(secs => least($4, $3) / $2), least($4, $3)::bigint) \
    on conflict (principal) do update set \
        granted = greatest(least($4, floor($3 - \
            greatest(extract(epoch from held.full_at - now())::float8, 0) * $2)), 0)::bigint, \
        full_at = greatest(held.full_at, now()) + make_interval(secs => \
            greatest(least($4, floor($3 - \
            greatest(extract(epoch from held.full_at - now())::float8, 0) * $2)), 0) / $2) \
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
        principal: PrincipalId,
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
                .bind(conversion::principal_column(principal))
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
        principal: PrincipalId,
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
    use app::domain::organisation::principal::Identity;
    use app::port::driven::organisation::principal_directory::PrincipalDirectory;
    use test_support::TestDatabase;

    use super::*;
    use crate::organisation::principal_directory::PostgresPrincipalDirectory;

    fn number(value: u32) -> NonZeroU32 {
        NonZeroU32::new(value).unwrap()
    }

    /// The principal of the identity `subject`, kept in `database` with the id `seed` draws.
    async fn principal(database: &Database, subject: &str, seed: u8) -> PrincipalId {
        let identity = Identity::new("https://id.example", subject).unwrap();
        PostgresPrincipalDirectory::new(database)
            .resolve(&identity, PrincipalId::new_v7(1, [seed; 10]))
            .await
            .unwrap()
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
        let ada = principal(&database, "ada", 1).await;
        let bob = principal(&database, "bob", 2).await;

        let a = first.take(ada, shape, number(3)).await.unwrap();
        let b = second.take(ada, shape, number(3)).await.unwrap();
        let c = first.take(ada, shape, number(3)).await.unwrap();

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
            second.take(bob, shape, number(3)).await.unwrap(),
            Share::Granted(number(3))
        );
    }
}
