//! The people's state in the tables of schema `login`, which answer the provider's
//! [`Directory`] too.

use login::domain::passkey::credential::CredentialId;
use login::domain::people::attempt::{AttemptKey, AttemptLimit};
use login::domain::people::invitation::Invitation;
use login::domain::people::person::{Person, PersonName};
use login::domain::people::session::{Session, SessionStart};
use login::domain::provider::id::Subject;
use login::domain::provider::secret::SecretHash;
use login::port::driven::people::people_store::{PeopleStore, PeopleStoreError, StandingChange};
use login::port::driven::provider::directory::{Directory, DirectoryError};
use sqlx::{PgConnection, PgPool};

use crate::database::LoginDatabase;

/// A [`PeopleStore`] in PostgreSQL, which serves [`Directory`] from table `people`.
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

/// The failure of a stored `what` that does not read back.
fn unreadable(what: &str) -> PeopleStoreError {
    PeopleStoreError::Unavailable(format!("the stored {what} does not read back"))
}

/// The stored text of column `what` read back as `T`.
fn parse<T: std::str::FromStr>(text: &str, what: &str) -> Result<T, PeopleStoreError> {
    text.parse().map_err(|_| unreadable(what))
}

/// A row of `people`: subject, name, whether an admin, whether suspended, and when created.
type PersonRow = (String, String, bool, bool, i64);

/// The person of its row.
fn person(row: PersonRow) -> Result<Person, PeopleStoreError> {
    let (subject, name, admin, suspended, created_at) = row;
    Ok(Person {
        subject: parse(&subject, "subject")?,
        name: parse(&name, "name")?,
        admin,
        suspended,
        created_at,
    })
}

/// Whether the person named `subject` is kept and not suspended, read on `connection` under a
/// lock that a suspension's update waits for, and that waits for one: a session or an invitation
/// kept beside a suspension is either kept before it, and forgotten by it, or not kept.
async fn in_good_standing(
    connection: &mut PgConnection,
    subject: &str,
) -> Result<bool, PeopleStoreError> {
    let suspended: Option<bool> =
        sqlx::query_scalar("select suspended from login.people where subject = $1::uuid for share")
            .bind(subject)
            .fetch_optional(connection)
            .await
            .map_err(unavailable)?;
    Ok(suspended == Some(false))
}

/// Whether the person named `by` may suspend or unsuspend the person named `subject`, or why not;
/// [`StandingChange::Made`] where they may. Both rows are locked until `connection`'s transaction
/// ends, in the order of their subjects, so that two such changes naming the same two people wait
/// for each other rather than deadlock, and a suspension of `by` either commits before this reads
/// them suspended or waits for this to end.
async fn may_change_standing(
    connection: &mut PgConnection,
    by: &Subject,
    subject: &Subject,
) -> Result<StandingChange, PeopleStoreError> {
    let rows: Vec<(String, bool, bool)> = sqlx::query_as(
        "select subject::text, admin, suspended from login.people \
         where subject = any($1::uuid[]) order by subject for update",
    )
    .bind(vec![by.to_string(), subject.to_string()])
    .fetch_all(connection)
    .await
    .map_err(unavailable)?;
    let mut actor = None;
    let mut subject_kept = false;
    for (kept, admin, suspended) in rows {
        let kept: Subject = parse(&kept, "subject")?;
        if kept == *by {
            actor = Some((admin, suspended));
        }
        subject_kept |= kept == *subject;
    }
    Ok(match actor {
        None | Some((_, true)) => StandingChange::ActorNotInGoodStanding,
        Some((false, false)) => StandingChange::ActorNotAdmin,
        Some((true, false)) if subject_kept => StandingChange::Made,
        Some((true, false)) => StandingChange::UnknownPerson,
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
        "insert into login.sessions \
         (token_hash, subject, expires_at, authenticated_at, passkey, signed_in_for) \
         values ($1, $2::uuid, $3, $4, $5, $6)",
    )
    .bind(session.token.as_bytes().as_slice())
    .bind(subject.to_string())
    .bind(session.expires_at)
    .bind(session.authenticated_at)
    .bind(session.passkey.as_ref().map(CredentialId::as_bytes))
    .bind(
        session
            .signed_in_for
            .as_ref()
            .map(|request| request.as_bytes().as_slice()),
    )
    .execute(connection)
    .await
    .map_err(unavailable)?;
    Ok(())
}

/// Forgets the device authorizations and authorization codes the person named `subject` approved,
/// on `connection`. Taken before the grants, as a redemption takes a code's row before its grant's.
async fn forget_approvals(
    connection: &mut PgConnection,
    subject: &Subject,
) -> Result<(), PeopleStoreError> {
    sqlx::query("delete from login.device_authorizations where subject = $1::uuid")
        .bind(subject.to_string())
        .execute(&mut *connection)
        .await
        .map_err(unavailable)?;
    sqlx::query("delete from login.authorization_codes where subject = $1::uuid")
        .bind(subject.to_string())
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

/// Withdraws one attempt counted under `key` and admitted at `admitted_at` on `connection`.
async fn withdraw_attempt(
    connection: &mut PgConnection,
    key: &AttemptKey,
    admitted_at: i64,
) -> Result<(), PeopleStoreError> {
    // Attempts under one key and one second are alike, so any one of them is the one withdrawn.
    sqlx::query(
        "delete from login.attempts where ctid = ( \
           select ctid from login.attempts where key = $1 and admitted_at = $2 limit 1)",
    )
    .bind(key.as_str())
    .bind(admitted_at)
    .execute(connection)
    .await
    .map_err(unavailable)?;
    Ok(())
}

#[async_trait::async_trait]
impl PeopleStore for PostgresPeopleStore {
    async fn person(&self, subject: &Subject) -> Result<Option<Person>, PeopleStoreError> {
        let row: Option<PersonRow> = sqlx::query_as(
            "select subject::text, name, admin, suspended, created_at from login.people \
             where subject = $1::uuid",
        )
        .bind(subject.to_string())
        .fetch_optional(&self.pool)
        .await
        .map_err(unavailable)?;
        row.map(person).transpose()
    }

    async fn people(&self) -> Result<Vec<Person>, PeopleStoreError> {
        let rows: Vec<PersonRow> = sqlx::query_as(
            "select subject::text, name, admin, suspended, created_at from login.people",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(unavailable)?;
        rows.into_iter().map(person).collect()
    }

    async fn put_invitation(
        &self,
        invitation: &Invitation,
        now: i64,
    ) -> Result<bool, PeopleStoreError> {
        let mut transaction = self.pool.begin().await.map_err(unavailable)?;
        let inviter = invitation.invited_by.map(|inviter| inviter.to_string());
        if let Some(inviter) = &inviter
            && !in_good_standing(&mut transaction, inviter).await?
        {
            return Ok(false);
        }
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
        .bind(inviter)
        .bind(invitation.expires_at)
        .execute(&mut *transaction)
        .await
        .map_err(unavailable)?;
        transaction.commit().await.map_err(unavailable)?;
        Ok(true)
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
             returning subject::text, name, admin, suspended, created_at",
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
        attempt: &AttemptKey,
        now: i64,
    ) -> Result<Option<Subject>, PeopleStoreError> {
        let mut transaction = self.pool.begin().await.map_err(unavailable)?;
        let owner: Option<String> = sqlx::query_scalar(
            "select subject::text from login.recovery_codes where code_hash = $1",
        )
        .bind(code.as_bytes().as_slice())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(unavailable)?;
        let Some(owner) = owner else {
            return Ok(None);
        };
        // The person's row is locked before their code, in the order a replacement of their codes
        // takes, so a redemption and a replacement wait for each other rather than deadlock. A
        // suspended person's code is not deleted, so it is kept.
        if !in_good_standing(&mut transaction, &owner).await? {
            return Ok(None);
        }
        // The delete locks the code's row, so of two redemptions of one code the second finds
        // none, and a code a replacement took while this waited is not found either.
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
        withdraw_attempt(&mut transaction, attempt, now).await?;
        transaction.commit().await.map_err(unavailable)?;
        Ok(Some(subject))
    }

    async fn start_session(
        &self,
        subject: &Subject,
        session: &SessionStart,
        now: i64,
    ) -> Result<bool, PeopleStoreError> {
        let mut transaction = self.pool.begin().await.map_err(unavailable)?;
        if !in_good_standing(&mut transaction, &subject.to_string()).await? {
            return Ok(false);
        }
        // A deletion of the passkey waits for the person's row, held above, so the passkey found
        // here is kept until the session is, which the deletion then ends.
        if let Some(passkey) = &session.passkey {
            let kept: bool = sqlx::query_scalar(
                "select exists (select 1 from login.passkeys where credential_id = $1)",
            )
            .bind(passkey.as_bytes())
            .fetch_one(&mut *transaction)
            .await
            .map_err(unavailable)?;
            if !kept {
                return Ok(false);
            }
        }
        start_session(&mut transaction, subject, session, now).await?;
        transaction.commit().await.map_err(unavailable)?;
        Ok(true)
    }

    async fn replace_recovery_codes(
        &self,
        subject: &Subject,
        codes: &[SecretHash],
    ) -> Result<(), PeopleStoreError> {
        let mut transaction = self.pool.begin().await.map_err(unavailable)?;
        // Two replacements of one person's codes take turns here, so the second deletes what the
        // first kept rather than leaving both sets.
        sqlx::query("select 1 from login.people where subject = $1::uuid for no key update")
            .bind(subject.to_string())
            .execute(&mut *transaction)
            .await
            .map_err(unavailable)?;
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
        type Row = (
            i64,
            Option<i64>,
            Option<Vec<u8>>,
            String,
            String,
            bool,
            bool,
            i64,
        );
        let row: Option<Row> = sqlx::query_as(
            "select s.expires_at, s.authenticated_at, s.signed_in_for, \
               p.subject::text, p.name, p.admin, p.suspended, p.created_at \
             from login.sessions s join login.people p on p.subject = s.subject \
             where s.token_hash = $1 and s.expires_at > $2 and not p.suspended",
        )
        .bind(token.as_bytes().as_slice())
        .bind(now)
        .fetch_optional(&self.pool)
        .await
        .map_err(unavailable)?;
        let Some((
            expires_at,
            authenticated_at,
            signed_in_for,
            subject,
            name,
            admin,
            suspended,
            created_at,
        )) = row
        else {
            return Ok(None);
        };
        let person = person((subject, name, admin, suspended, created_at))?;
        let session = Session {
            token: *token,
            subject: person.subject,
            authenticated_at,
            expires_at,
            signed_in_for: signed_in_for
                .map(|kept| <[u8; 32]>::try_from(kept).map(SecretHash::from_bytes))
                .transpose()
                .map_err(|_| unreadable("session's request"))?,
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

    async fn suspend(
        &self,
        by: &Subject,
        subject: &Subject,
    ) -> Result<StandingChange, PeopleStoreError> {
        let mut transaction = self.pool.begin().await.map_err(unavailable)?;
        // The rows stay locked, so a session or an invitation kept beside this waits for the
        // commit and then finds the person suspended, or was kept first and is forgotten below.
        let change = may_change_standing(&mut transaction, by, subject).await?;
        if change != StandingChange::Made {
            return Ok(change);
        }
        sqlx::query("update login.people set suspended = true where subject = $1::uuid")
            .bind(subject.to_string())
            .execute(&mut *transaction)
            .await
            .map_err(unavailable)?;
        sqlx::query("delete from login.sessions where subject = $1::uuid")
            .bind(subject.to_string())
            .execute(&mut *transaction)
            .await
            .map_err(unavailable)?;
        sqlx::query("delete from login.invitations where invited_by = $1::uuid")
            .bind(subject.to_string())
            .execute(&mut *transaction)
            .await
            .map_err(unavailable)?;
        forget_approvals(&mut transaction, subject).await?;
        sqlx::query("update login.grants set revoked = true where subject = $1::uuid")
            .bind(subject.to_string())
            .execute(&mut *transaction)
            .await
            .map_err(unavailable)?;
        transaction.commit().await.map_err(unavailable)?;
        Ok(StandingChange::Made)
    }

    async fn unsuspend(
        &self,
        by: &Subject,
        subject: &Subject,
    ) -> Result<StandingChange, PeopleStoreError> {
        let mut transaction = self.pool.begin().await.map_err(unavailable)?;
        let change = may_change_standing(&mut transaction, by, subject).await?;
        if change != StandingChange::Made {
            return Ok(change);
        }
        sqlx::query("update login.people set suspended = false where subject = $1::uuid")
            .bind(subject.to_string())
            .execute(&mut *transaction)
            .await
            .map_err(unavailable)?;
        // One whose session was read just before the suspension is recorded after it.
        forget_approvals(&mut transaction, subject).await?;
        transaction.commit().await.map_err(unavailable)?;
        Ok(StandingChange::Made)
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
        // Every key's expired attempts go, so keys tried once each do not pile up. A row another
        // admission is deleting is skipped rather than waited for: that one forgets it.
        sqlx::query(
            "delete from login.attempts where ctid in ( \
               select ctid from login.attempts where expires_at <= $1 for update skip locked)",
        )
        .bind(now)
        .execute(&mut *transaction)
        .await
        .map_err(unavailable)?;
        let admitted: i64 = sqlx::query_scalar(
            "select count(*) from login.attempts where key = $1 and expires_at > $2",
        )
        .bind(key.as_str())
        .bind(now)
        .fetch_one(&mut *transaction)
        .await
        .map_err(unavailable)?;
        if admitted >= i64::from(limit.max) {
            return Ok(false);
        }
        sqlx::query(
            "insert into login.attempts (key, admitted_at, expires_at) values ($1, $2, $3)",
        )
        .bind(key.as_str())
        .bind(now)
        .bind(now + i64::from(limit.window))
        .execute(&mut *transaction)
        .await
        .map_err(unavailable)?;
        transaction.commit().await.map_err(unavailable)?;
        Ok(true)
    }

    async fn withdraw_attempt(
        &self,
        key: &AttemptKey,
        admitted_at: i64,
    ) -> Result<(), PeopleStoreError> {
        let mut connection = self.pool.acquire().await.map_err(unavailable)?;
        withdraw_attempt(&mut connection, key, admitted_at).await
    }
}

#[async_trait::async_trait]
impl Directory for PostgresPeopleStore {
    async fn suspended(&self, subject: &Subject) -> Result<bool, DirectoryError> {
        let suspended: Option<bool> =
            sqlx::query_scalar("select suspended from login.people where subject = $1::uuid")
                .bind(subject.to_string())
                .fetch_optional(&self.pool)
                .await
                .map_err(|error| DirectoryError(error.to_string()))?;
        Ok(suspended == Some(true))
    }

    async fn name(&self, subject: &Subject) -> Result<Option<PersonName>, DirectoryError> {
        let person = PeopleStore::person(self, subject)
            .await
            .map_err(|error| DirectoryError(error.to_string()))?;
        Ok(person.map(|person| person.name))
    }

    async fn admit(
        &self,
        key: &AttemptKey,
        limit: AttemptLimit,
        now: i64,
    ) -> Result<bool, DirectoryError> {
        self.admit_attempt(key, limit, now)
            .await
            .map_err(|error| DirectoryError(error.to_string()))
    }
}
