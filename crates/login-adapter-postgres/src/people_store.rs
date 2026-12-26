//! The people's state in the tables of schema `login`.

use login::domain::people::attempt::{AttemptKey, AttemptLimit};
use login::domain::people::invitation::Invitation;
use login::domain::people::person::Person;
use login::domain::people::session::{Session, SessionStart};
use login::domain::provider::id::Subject;
use login::domain::provider::secret::SecretHash;
use login::port::driven::people::people_store::{PeopleStore, PeopleStoreError};
use sqlx::{PgConnection, PgPool};

use crate::database::LoginDatabase;

/// A [`PeopleStore`] in PostgreSQL.
#[derive(Clone, Debug)]
pub struct PostgresPeopleStore {
    pool: PgPool,
}

impl PostgresPeopleStore {
    /// The store over `database`'s pool.
    #[must_use]
    pub fn new(database: &LoginDatabase) -> Self {
        Self {
            pool: database.pool.clone(),
        }
    }
}

/// A driver's failure as the store's.
fn unavailable(error: sqlx::Error) -> PeopleStoreError {
    PeopleStoreError::Unavailable(error.to_string())
}

/// The stored text of column `what` read back as `T`.
fn parse<T: std::str::FromStr>(text: &str, what: &str) -> Result<T, PeopleStoreError> {
    text.parse()
        .map_err(|_| PeopleStoreError::Unavailable(format!("the stored {what} does not read back")))
}

/// A row of `people`: subject, name, whether an admin, and when created.
type PersonRow = (String, String, bool, i64);

/// The person of its row.
fn person(row: PersonRow) -> Result<Person, PeopleStoreError> {
    let (subject, name, admin, created_at) = row;
    Ok(Person {
        subject: parse(&subject, "subject")?,
        name: parse(&name, "name")?,
        admin,
        created_at,
    })
}

/// Keeps `session` for `subject` on `connection`, and forgets the sessions that ended by `now`.
async fn start_session(
    connection: &mut PgConnection,
    subject: &Subject,
    session: &SessionStart,
    now: i64,
) -> Result<(), PeopleStoreError> {
    sqlx::query("delete from login.sessions where expires_at <= $1")
        .bind(now)
        .execute(&mut *connection)
        .await
        .map_err(unavailable)?;
    sqlx::query(
        "insert into login.sessions (token_hash, subject, expires_at) values ($1, $2::uuid, $3)",
    )
    .bind(session.token.as_bytes().as_slice())
    .bind(subject.to_string())
    .bind(session.expires_at)
    .execute(connection)
    .await
    .map_err(unavailable)?;
    Ok(())
}

/// Keeps the recovery codes that hash to `codes` for `subject` on `connection`.
async fn insert_codes(
    connection: &mut PgConnection,
    subject: &Subject,
    codes: &[SecretHash],
) -> Result<(), PeopleStoreError> {
    let codes: Vec<&[u8]> = codes
        .iter()
        .map(|code| code.as_bytes().as_slice())
        .collect();
    sqlx::query(
        "insert into login.recovery_codes (code_hash, subject) \
         select code, $2::uuid from unnest($1::bytea[]) as code",
    )
    .bind(codes)
    .bind(subject.to_string())
    .execute(connection)
    .await
    .map_err(unavailable)?;
    Ok(())
}

#[async_trait::async_trait]
impl PeopleStore for PostgresPeopleStore {
    async fn person(&self, subject: &Subject) -> Result<Option<Person>, PeopleStoreError> {
        let row: Option<PersonRow> = sqlx::query_as(
            "select subject::text, name, admin, created_at from login.people \
             where subject = $1::uuid",
        )
        .bind(subject.to_string())
        .fetch_optional(&self.pool)
        .await
        .map_err(unavailable)?;
        row.map(person).transpose()
    }

    async fn put_invitation(
        &self,
        invitation: &Invitation,
        now: i64,
    ) -> Result<(), PeopleStoreError> {
        let mut transaction = self.pool.begin().await.map_err(unavailable)?;
        sqlx::query("delete from login.invitations where expires_at <= $1")
            .bind(now)
            .execute(&mut *transaction)
            .await
            .map_err(unavailable)?;
        sqlx::query(
            "insert into login.invitations (token_hash, name, admin, invited_by, expires_at) \
             values ($1, $2, $3, $4::uuid, $5)",
        )
        .bind(invitation.token.as_bytes().as_slice())
        .bind(invitation.name.as_str())
        .bind(invitation.admin)
        .bind(invitation.invited_by.to_string())
        .bind(invitation.expires_at)
        .execute(&mut *transaction)
        .await
        .map_err(unavailable)?;
        transaction.commit().await.map_err(unavailable)
    }

    async fn accept_invitation(
        &self,
        token: &SecretHash,
        subject: &Subject,
        codes: &[SecretHash],
        session: &SessionStart,
        now: i64,
    ) -> Result<Option<Person>, PeopleStoreError> {
        let mut transaction = self.pool.begin().await.map_err(unavailable)?;
        // The delete locks the row, so of two acceptances of one invitation the second finds none.
        let row: Option<PersonRow> = sqlx::query_as(
            "with taken as ( \
               delete from login.invitations where token_hash = $1 and expires_at > $3 \
               returning name, admin) \
             insert into login.people (subject, name, admin, created_at) \
             select $2::uuid, name, admin, $3 from taken \
             returning subject::text, name, admin, created_at",
        )
        .bind(token.as_bytes().as_slice())
        .bind(subject.to_string())
        .bind(now)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(unavailable)?;
        let Some(row) = row else {
            return Ok(None);
        };
        insert_codes(&mut transaction, subject, codes).await?;
        start_session(&mut transaction, subject, session, now).await?;
        transaction.commit().await.map_err(unavailable)?;
        person(row).map(Some)
    }

    async fn redeem_recovery_code(
        &self,
        code: &SecretHash,
        session: &SessionStart,
        now: i64,
    ) -> Result<Option<Subject>, PeopleStoreError> {
        let mut transaction = self.pool.begin().await.map_err(unavailable)?;
        // The delete locks the row, so of two redemptions of one code the second finds none.
        let subject: Option<String> = sqlx::query_scalar(
            "delete from login.recovery_codes where code_hash = $1 returning subject::text",
        )
        .bind(code.as_bytes().as_slice())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(unavailable)?;
        let Some(subject) = subject else {
            return Ok(None);
        };
        let subject: Subject = parse(&subject, "subject")?;
        start_session(&mut transaction, &subject, session, now).await?;
        transaction.commit().await.map_err(unavailable)?;
        Ok(Some(subject))
    }

    async fn replace_recovery_codes(
        &self,
        subject: &Subject,
        codes: &[SecretHash],
    ) -> Result<(), PeopleStoreError> {
        let mut transaction = self.pool.begin().await.map_err(unavailable)?;
        sqlx::query("delete from login.recovery_codes where subject = $1::uuid")
            .bind(subject.to_string())
            .execute(&mut *transaction)
            .await
            .map_err(unavailable)?;
        insert_codes(&mut transaction, subject, codes).await?;
        transaction.commit().await.map_err(unavailable)
    }

    async fn session(
        &self,
        token: &SecretHash,
        now: i64,
    ) -> Result<Option<(Session, Person)>, PeopleStoreError> {
        let row: Option<(i64, String, String, bool, i64)> = sqlx::query_as(
            "select s.expires_at, p.subject::text, p.name, p.admin, p.created_at \
             from login.sessions s join login.people p on p.subject = s.subject \
             where s.token_hash = $1 and s.expires_at > $2",
        )
        .bind(token.as_bytes().as_slice())
        .bind(now)
        .fetch_optional(&self.pool)
        .await
        .map_err(unavailable)?;
        let Some((expires_at, subject, name, admin, created_at)) = row else {
            return Ok(None);
        };
        let person = person((subject, name, admin, created_at))?;
        let session = Session {
            token: *token,
            subject: person.subject,
            expires_at,
        };
        Ok(Some((session, person)))
    }

    async fn end_session(&self, token: &SecretHash) -> Result<(), PeopleStoreError> {
        sqlx::query("delete from login.sessions where token_hash = $1")
            .bind(token.as_bytes().as_slice())
            .execute(&self.pool)
            .await
            .map_err(unavailable)?;
        Ok(())
    }

    async fn admit_attempt(
        &self,
        key: &AttemptKey,
        limit: AttemptLimit,
        now: i64,
    ) -> Result<bool, PeopleStoreError> {
        let mut transaction = self.pool.begin().await.map_err(unavailable)?;
        // Attempts under one key wait for each other here, so that counting and admitting are one
        // step; the lock ends with the transaction.
        sqlx::query("select pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(key.as_str())
            .execute(&mut *transaction)
            .await
            .map_err(unavailable)?;
        let since = now - i64::from(limit.window);
        sqlx::query("delete from login.attempts where key = $1 and admitted_at <= $2")
            .bind(key.as_str())
            .bind(since)
            .execute(&mut *transaction)
            .await
            .map_err(unavailable)?;
        let admitted: i64 =
            sqlx::query_scalar("select count(*) from login.attempts where key = $1")
                .bind(key.as_str())
                .fetch_one(&mut *transaction)
                .await
                .map_err(unavailable)?;
        if admitted >= i64::from(limit.max) {
            return Ok(false);
        }
        sqlx::query("insert into login.attempts (key, admitted_at) values ($1, $2)")
            .bind(key.as_str())
            .bind(now)
            .execute(&mut *transaction)
            .await
            .map_err(unavailable)?;
        transaction.commit().await.map_err(unavailable)?;
        Ok(true)
    }

    async fn forget_attempts(&self, key: &AttemptKey) -> Result<(), PeopleStoreError> {
        sqlx::query("delete from login.attempts where key = $1")
            .bind(key.as_str())
            .execute(&self.pool)
            .await
            .map_err(unavailable)?;
        Ok(())
    }
}
