//! The passkeys' state in the tables of schema `login`.

use login::domain::passkey::ceremony::{CHALLENGE_BYTES, Challenge, PendingCeremony, Purpose};
use login::domain::passkey::credential::{Credential, CredentialId, PasskeyName, Transports};
use login::domain::passkey::public_key::CredentialPublicKey;
use login::domain::provider::id::Subject;
use login::domain::provider::secret::SecretHash;
use login::port::driven::passkey::passkey_store::{Deletion, PasskeyStore, PasskeyStoreError};
use sqlx::PgPool;

use crate::database::LoginDatabase;

/// A [`PasskeyStore`] in PostgreSQL.
#[derive(Clone, Debug)]
pub struct PostgresPasskeyStore {
    pool: PgPool,
}

impl PostgresPasskeyStore {
    /// The store over `database`'s pool.
    #[must_use]
    pub fn new(database: &LoginDatabase) -> Self {
        Self {
            pool: database.pool.clone(),
        }
    }
}

/// A driver's failure as the store's.
fn unavailable(error: sqlx::Error) -> PasskeyStoreError {
    PasskeyStoreError::Unavailable(error.to_string())
}

/// A stored value that does not read back, named `what`.
fn unreadable(what: &str) -> PasskeyStoreError {
    PasskeyStoreError::Unavailable(format!("the stored {what} does not read back"))
}

/// A row of `passkeys`: credential id, subject, public key, counter, backup eligibility, backup
/// state, AAGUID, transports, name and when registered.
type CredentialRow = (
    Vec<u8>,
    String,
    Vec<u8>,
    i64,
    bool,
    bool,
    Vec<u8>,
    Vec<String>,
    String,
    i64,
);

/// The passkey of its row.
fn credential(row: CredentialRow) -> Result<Credential, PasskeyStoreError> {
    let (
        id,
        subject,
        public_key,
        sign_count,
        backup_eligible,
        backed_up,
        aaguid,
        transports,
        name,
        created_at,
    ) = row;
    Ok(Credential {
        id: CredentialId::try_from(id).map_err(|_| unreadable("credential id"))?,
        subject: subject.parse().map_err(|_| unreadable("subject"))?,
        public_key: CredentialPublicKey::from_encoded(&public_key)
            .map_err(|_| unreadable("public key"))?,
        sign_count: u32::try_from(sign_count).map_err(|_| unreadable("signature counter"))?,
        backup_eligible,
        backed_up,
        aaguid: aaguid.try_into().map_err(|_| unreadable("AAGUID"))?,
        transports: Transports::try_from(transports).map_err(|_| unreadable("transports"))?,
        name: name.parse().map_err(|_| unreadable("passkey name"))?,
        created_at,
    })
}

#[async_trait::async_trait]
impl PasskeyStore for PostgresPasskeyStore {
    async fn put_ceremony(
        &self,
        ceremony: &PendingCeremony,
        now: i64,
    ) -> Result<(), PasskeyStoreError> {
        let mut transaction = self.pool.begin().await.map_err(unavailable)?;
        sqlx::query("delete from login.passkey_ceremonies where expires_at <= $1")
            .bind(now)
            .execute(&mut *transaction)
            .await
            .map_err(unavailable)?;
        let subject = match ceremony.purpose {
            Purpose::Register(subject) => Some(subject.to_string()),
            Purpose::SignIn => None,
        };
        sqlx::query(
            "insert into login.passkey_ceremonies (key_hash, challenge, subject, expires_at) \
             values ($1, $2, $3::uuid, $4) \
             on conflict (key_hash) do update set challenge = excluded.challenge, \
             subject = excluded.subject, expires_at = excluded.expires_at",
        )
        .bind(ceremony.key.as_bytes().as_slice())
        .bind(ceremony.challenge.as_bytes().as_slice())
        .bind(subject)
        .bind(ceremony.expires_at)
        .execute(&mut *transaction)
        .await
        .map_err(unavailable)?;
        transaction.commit().await.map_err(unavailable)
    }

    async fn take_ceremony(
        &self,
        key: &SecretHash,
        now: i64,
    ) -> Result<Option<PendingCeremony>, PasskeyStoreError> {
        // The delete locks the row, so of two finishes of one ceremony the second finds none.
        let row: Option<(Vec<u8>, Option<String>, i64)> = sqlx::query_as(
            "delete from login.passkey_ceremonies where key_hash = $1 \
             returning challenge, subject::text, expires_at",
        )
        .bind(key.as_bytes().as_slice())
        .fetch_optional(&self.pool)
        .await
        .map_err(unavailable)?;
        let Some((challenge, subject, expires_at)) = row else {
            return Ok(None);
        };
        if expires_at <= now {
            return Ok(None);
        }
        let challenge: [u8; CHALLENGE_BYTES] =
            challenge.try_into().map_err(|_| unreadable("challenge"))?;
        let purpose = match subject {
            Some(subject) => Purpose::Register(
                subject
                    .parse::<Subject>()
                    .map_err(|_| unreadable("subject"))?,
            ),
            None => Purpose::SignIn,
        };
        Ok(Some(PendingCeremony {
            key: *key,
            challenge: Challenge::from_random(challenge),
            purpose,
            expires_at,
        }))
    }

    async fn credentials(&self, subject: &Subject) -> Result<Vec<Credential>, PasskeyStoreError> {
        let rows: Vec<CredentialRow> = sqlx::query_as(
            "select credential_id, subject::text, public_key, sign_count, backup_eligible, \
             backed_up, aaguid, transports, name, created_at \
             from login.passkeys where subject = $1::uuid order by created_at, credential_id",
        )
        .bind(subject.to_string())
        .fetch_all(&self.pool)
        .await
        .map_err(unavailable)?;
        rows.into_iter().map(credential).collect()
    }

    async fn put_credential(&self, credential: &Credential) -> Result<bool, PasskeyStoreError> {
        let inserted = sqlx::query(
            "insert into login.passkeys \
             (credential_id, subject, public_key, sign_count, backup_eligible, backed_up, aaguid, \
              transports, name, created_at) \
             values ($1, $2::uuid, $3, $4, $5, $6, $7, $8, $9, $10) \
             on conflict (credential_id) do nothing",
        )
        .bind(credential.id.as_bytes())
        .bind(credential.subject.to_string())
        .bind(credential.public_key.encoded())
        .bind(i64::from(credential.sign_count))
        .bind(credential.backup_eligible)
        .bind(credential.backed_up)
        .bind(credential.aaguid.as_slice())
        .bind(credential.transports.as_slice())
        .bind(credential.name.as_str())
        .bind(credential.created_at)
        .execute(&self.pool)
        .await
        .map_err(unavailable)?;
        Ok(inserted.rows_affected() == 1)
    }

    async fn credential(&self, id: &CredentialId) -> Result<Option<Credential>, PasskeyStoreError> {
        let row: Option<CredentialRow> = sqlx::query_as(
            "select credential_id, subject::text, public_key, sign_count, backup_eligible, \
             backed_up, aaguid, transports, name, created_at \
             from login.passkeys where credential_id = $1",
        )
        .bind(id.as_bytes())
        .fetch_optional(&self.pool)
        .await
        .map_err(unavailable)?;
        row.map(credential).transpose()
    }

    async fn advance_sign_count(
        &self,
        id: &CredentialId,
        from: u32,
        to: u32,
        backed_up: bool,
    ) -> Result<bool, PasskeyStoreError> {
        let updated = sqlx::query(
            "update login.passkeys set sign_count = $3, backed_up = $4 \
             where credential_id = $1 and sign_count = $2",
        )
        .bind(id.as_bytes())
        .bind(i64::from(from))
        .bind(i64::from(to))
        .bind(backed_up)
        .execute(&self.pool)
        .await
        .map_err(unavailable)?;
        Ok(updated.rows_affected() == 1)
    }

    async fn rename_credential(
        &self,
        subject: &Subject,
        id: &CredentialId,
        name: &PasskeyName,
    ) -> Result<bool, PasskeyStoreError> {
        let updated = sqlx::query(
            "update login.passkeys set name = $3 where credential_id = $1 and subject = $2::uuid",
        )
        .bind(id.as_bytes())
        .bind(subject.to_string())
        .bind(name.as_str())
        .execute(&self.pool)
        .await
        .map_err(unavailable)?;
        Ok(updated.rows_affected() == 1)
    }

    async fn delete_credential(
        &self,
        subject: &Subject,
        id: &CredentialId,
    ) -> Result<Deletion, PasskeyStoreError> {
        let mut transaction = self.pool.begin().await.map_err(unavailable)?;
        // What decides a deletion is read once the person's row is held, for which another
        // deletion, the redemption or replacement of a recovery code and the start of a session
        // each wait.
        sqlx::query("select 1 from login.people where subject = $1::uuid for no key update")
            .bind(subject.to_string())
            .execute(&mut *transaction)
            .await
            .map_err(unavailable)?;
        let (own, others, codes): (bool, bool, bool) = sqlx::query_as(
            "select \
               exists (select 1 from login.passkeys \
                       where subject = $1::uuid and credential_id = $2), \
               exists (select 1 from login.passkeys \
                       where subject = $1::uuid and credential_id <> $2), \
               exists (select 1 from login.recovery_codes where subject = $1::uuid)",
        )
        .bind(subject.to_string())
        .bind(id.as_bytes())
        .fetch_one(&mut *transaction)
        .await
        .map_err(unavailable)?;
        if !own {
            return Ok(Deletion::Unknown);
        }
        if !others && !codes {
            return Ok(Deletion::LastWithoutRecoveryCode);
        }
        // The sessions signed in with it go with it (migration 0006).
        sqlx::query("delete from login.passkeys where credential_id = $1")
            .bind(id.as_bytes())
            .execute(&mut *transaction)
            .await
            .map_err(unavailable)?;
        transaction.commit().await.map_err(unavailable)?;
        Ok(Deletion::Deleted)
    }
}
