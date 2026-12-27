//! The provider's state in the tables of schema `login`.

use std::str::FromStr;

use login::domain::provider::client::ClientId;
use login::domain::provider::code_challenge::CodeChallenge;
use login::domain::provider::device::{Decision, DeviceAuthorization, DeviceRequest, DeviceState};
use login::domain::provider::grant::{AccessToken, AuthorizationCode, Grant, RefreshToken};
use login::domain::provider::id::{GrantId, Subject};
use login::domain::provider::scope::Scope;
use login::domain::provider::secret::SecretHash;
use login::domain::provider::user_code::UserCode;
use login::port::driven::provider::grant_store::{CodeRedemption, GrantStore, GrantStoreError};
use sqlx::{PgConnection, PgPool};

use crate::database::LoginDatabase;

/// A [`GrantStore`] in PostgreSQL.
#[derive(Clone, Debug)]
pub struct PostgresGrantStore {
    pool: PgPool,
}

impl PostgresGrantStore {
    /// The store over `database`'s pool.
    #[must_use]
    pub fn new(database: &LoginDatabase) -> Self {
        Self {
            pool: database.pool.clone(),
        }
    }
}

/// A driver's failure as the store's.
fn unavailable(error: sqlx::Error) -> GrantStoreError {
    GrantStoreError::Unavailable(error.to_string())
}

/// A stored value of column `what` that does not read back as its type.
fn corrupt(what: &str) -> GrantStoreError {
    GrantStoreError::Unavailable(format!("the stored {what} does not read back"))
}

/// The stored text of column `what` read back as `T`.
fn parse<T: FromStr>(text: &str, what: &str) -> Result<T, GrantStoreError> {
    text.parse().map_err(|_| corrupt(what))
}

/// A stored `integer` that is never negative read back.
fn seconds(value: i32, what: &str) -> Result<u32, GrantStoreError> {
    u32::try_from(value).map_err(|_| corrupt(what))
}

/// A row of `device_authorizations`, all but its device code: user code, client id, scope, expiry,
/// interval, last poll, subject and whether it was denied.
type DeviceRow = (
    String,
    String,
    String,
    i64,
    i32,
    Option<i64>,
    Option<String>,
    bool,
);

/// The device authorization of `device_code` and its row.
fn device_authorization(
    device_code: SecretHash,
    row: DeviceRow,
) -> Result<DeviceAuthorization, GrantStoreError> {
    let (user_code, client_id, scope, expires_at, interval, last_polled_at, subject, denied) = row;
    let state = match (subject, denied) {
        (Some(subject), _) => DeviceState::Decided(Decision::Approve(parse(&subject, "subject")?)),
        (None, true) => DeviceState::Decided(Decision::Deny),
        (None, false) => DeviceState::Pending,
    };
    Ok(DeviceAuthorization {
        device_code,
        user_code: parse::<UserCode>(&user_code, "user code")?,
        client_id: parse::<ClientId>(&client_id, "client id")?,
        scope: parse::<Scope>(&scope, "scope")?,
        expires_at,
        interval: seconds(interval, "poll interval")?,
        last_polled_at,
        state,
    })
}

/// A row of `grants` with its id: id, subject, client id, scope, expiry and whether it was
/// revoked.
type GrantRow = (String, String, String, String, i64, bool);

/// The grant of its row.
fn grant(row: GrantRow) -> Result<Grant, GrantStoreError> {
    let (id, subject, client_id, scope, expires_at, revoked) = row;
    Ok(Grant {
        id: parse::<GrantId>(&id, "grant id")?,
        subject: parse::<Subject>(&subject, "subject")?,
        client_id: parse::<ClientId>(&client_id, "client id")?,
        scope: parse::<Scope>(&scope, "scope")?,
        expires_at,
        revoked,
    })
}

/// Keeps `access` on `connection`.
async fn insert_access_token(
    connection: &mut PgConnection,
    access: &AccessToken,
) -> Result<(), GrantStoreError> {
    sqlx::query(
        "insert into login.access_tokens \
         (token_hash, grant_id, token_id, scope, issued_at, expires_at) \
         values ($1, $2::uuid, $3, $4, $5, $6)",
    )
    .bind(access.token.as_bytes().as_slice())
    .bind(access.grant_id.to_string())
    .bind(&access.token_id)
    .bind(access.scope.to_string())
    .bind(access.issued_at)
    .bind(access.expires_at)
    .execute(connection)
    .await
    .map_err(unavailable)?;
    Ok(())
}

/// Keeps `refresh` on `connection`.
async fn insert_refresh_token(
    connection: &mut PgConnection,
    refresh: &RefreshToken,
) -> Result<(), GrantStoreError> {
    sqlx::query(
        "insert into login.refresh_tokens (token_hash, grant_id, expires_at, used) \
         values ($1, $2::uuid, $3, $4)",
    )
    .bind(refresh.token.as_bytes().as_slice())
    .bind(refresh.grant_id.to_string())
    .bind(refresh.expires_at)
    .bind(refresh.used)
    .execute(connection)
    .await
    .map_err(unavailable)?;
    Ok(())
}

/// Whether the person named `subject` is suspended, read on `connection` under a lock that a
/// suspension's update waits for, and that waits for one, until the transaction ends. A subject no
/// person has is not. Taken before any row of the grants, as a suspension takes the person's row
/// before their grants', so that the two wait for each other rather than deadlock.
async fn suspended(connection: &mut PgConnection, subject: &str) -> Result<bool, GrantStoreError> {
    let suspended: Option<bool> =
        sqlx::query_scalar("select suspended from login.people where subject = $1::uuid for share")
            .bind(subject)
            .fetch_optional(connection)
            .await
            .map_err(unavailable)?;
    Ok(suspended == Some(true))
}

#[async_trait::async_trait]
impl GrantStore for PostgresGrantStore {
    async fn put_device_authorization(
        &self,
        authorization: &DeviceAuthorization,
        now: i64,
    ) -> Result<(), GrantStoreError> {
        let mut transaction = self.pool.begin().await.map_err(unavailable)?;
        sqlx::query("delete from login.device_authorizations where expires_at <= $1")
            .bind(now)
            .execute(&mut *transaction)
            .await
            .map_err(unavailable)?;
        let (subject, denied) = match authorization.state {
            DeviceState::Pending => (None, false),
            DeviceState::Decided(Decision::Approve(subject)) => (Some(subject.to_string()), false),
            DeviceState::Decided(Decision::Deny) => (None, true),
        };
        let inserted = sqlx::query(
            "insert into login.device_authorizations \
             (device_code_hash, user_code, client_id, scope, expires_at, poll_interval, \
              last_polled_at, subject, denied) \
             values ($1, $2, $3, $4, $5, $6, $7, $8::uuid, $9)",
        )
        .bind(authorization.device_code.as_bytes().as_slice())
        .bind(authorization.user_code.as_stored())
        .bind(authorization.client_id.as_str())
        .bind(authorization.scope.to_string())
        .bind(authorization.expires_at)
        .bind(i32::try_from(authorization.interval).unwrap_or(i32::MAX))
        .bind(authorization.last_polled_at)
        .bind(subject)
        .bind(denied)
        .execute(&mut *transaction)
        .await;
        match inserted {
            Ok(_) => transaction.commit().await.map_err(unavailable),
            Err(sqlx::Error::Database(error)) if error.is_unique_violation() => {
                Err(GrantStoreError::UserCodeTaken)
            }
            Err(error) => Err(unavailable(error)),
        }
    }

    async fn pending_device_authorization(
        &self,
        user_code: &UserCode,
        now: i64,
    ) -> Result<Option<DeviceRequest>, GrantStoreError> {
        let row: Option<(String, String)> = sqlx::query_as(
            "select client_id, scope from login.device_authorizations \
             where user_code = $1 and subject is null and not denied and expires_at > $2",
        )
        .bind(user_code.as_stored())
        .bind(now)
        .fetch_optional(&self.pool)
        .await
        .map_err(unavailable)?;
        row.map(|(client_id, scope)| {
            Ok(DeviceRequest {
                user_code: *user_code,
                client_id: parse::<ClientId>(&client_id, "client id")?,
                scope: parse::<Scope>(&scope, "scope")?,
            })
        })
        .transpose()
    }

    async fn decide_device_authorization(
        &self,
        user_code: &UserCode,
        decision: Decision,
        now: i64,
    ) -> Result<bool, GrantStoreError> {
        let (subject, denied) = match decision {
            Decision::Approve(subject) => (Some(subject.to_string()), false),
            Decision::Deny => (None, true),
        };
        let decided = sqlx::query(
            "update login.device_authorizations set subject = $2::uuid, denied = $3 \
             where user_code = $1 and subject is null and not denied and expires_at > $4",
        )
        .bind(user_code.as_stored())
        .bind(subject)
        .bind(denied)
        .bind(now)
        .execute(&self.pool)
        .await
        .map_err(unavailable)?;
        Ok(decided.rows_affected() == 1)
    }

    async fn poll_device_authorization(
        &self,
        device_code: &SecretHash,
        now: i64,
    ) -> Result<Option<DeviceAuthorization>, GrantStoreError> {
        let mut transaction = self.pool.begin().await.map_err(unavailable)?;
        // The row is locked as it is read, so of two concurrent polls the second reads the first's
        // time and is told to slow down.
        let row: Option<DeviceRow> = sqlx::query_as(
            "select user_code, client_id, scope, expires_at, poll_interval, last_polled_at, \
               subject::text, denied \
             from login.device_authorizations where device_code_hash = $1 for update",
        )
        .bind(device_code.as_bytes().as_slice())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(unavailable)?;
        let Some(row) = row else {
            return Ok(None);
        };
        sqlx::query(
            "update login.device_authorizations set last_polled_at = $2 \
             where device_code_hash = $1",
        )
        .bind(device_code.as_bytes().as_slice())
        .bind(now)
        .execute(&mut *transaction)
        .await
        .map_err(unavailable)?;
        transaction.commit().await.map_err(unavailable)?;
        device_authorization(*device_code, row).map(Some)
    }

    async fn take_device_authorization(
        &self,
        device_code: &SecretHash,
    ) -> Result<bool, GrantStoreError> {
        let taken = sqlx::query(
            "delete from login.device_authorizations \
             where device_code_hash = $1 and subject is not null",
        )
        .bind(device_code.as_bytes().as_slice())
        .execute(&self.pool)
        .await
        .map_err(unavailable)?;
        Ok(taken.rows_affected() == 1)
    }

    async fn put_authorization_code(
        &self,
        code: &AuthorizationCode,
        now: i64,
    ) -> Result<(), GrantStoreError> {
        let mut transaction = self.pool.begin().await.map_err(unavailable)?;
        sqlx::query("delete from login.authorization_codes where expires_at <= $1")
            .bind(now)
            .execute(&mut *transaction)
            .await
            .map_err(unavailable)?;
        sqlx::query(
            "insert into login.authorization_codes \
             (code_hash, client_id, redirect_uri, code_challenge, scope, subject, expires_at, \
              nonce, authenticated_at) \
             values ($1, $2, $3, $4, $5, $6::uuid, $7, $8, $9)",
        )
        .bind(code.code.as_bytes().as_slice())
        .bind(code.client_id.as_str())
        .bind(code.redirect_uri.as_str())
        .bind(code.challenge.as_str())
        .bind(code.scope.to_string())
        .bind(code.subject.to_string())
        .bind(code.expires_at)
        .bind(code.nonce.as_deref())
        .bind(code.authenticated_at)
        .execute(&mut *transaction)
        .await
        .map_err(unavailable)?;
        transaction.commit().await.map_err(unavailable)
    }

    async fn redeem_authorization_code(
        &self,
        code: &SecretHash,
    ) -> Result<CodeRedemption, GrantStoreError> {
        type Row = (
            String,
            String,
            String,
            String,
            String,
            i64,
            bool,
            Option<String>,
            Option<String>,
            Option<i64>,
        );
        let mut transaction = self.pool.begin().await.map_err(unavailable)?;
        // The row is locked as it is read, so of two redemptions of one code the second finds it
        // redeemed, and a grant being created for it is revoked once that commits.
        let row: Option<Row> = sqlx::query_as(
            "select client_id, redirect_uri, code_challenge, scope, subject::text, expires_at, \
               redeemed, grant_id::text, nonce, authenticated_at \
             from login.authorization_codes where code_hash = $1 for update",
        )
        .bind(code.as_bytes().as_slice())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(unavailable)?;
        let Some((
            client_id,
            redirect_uri,
            challenge,
            scope,
            subject,
            expires_at,
            redeemed,
            grant,
            nonce,
            authenticated_at,
        )) = row
        else {
            return Ok(CodeRedemption::Unknown);
        };
        if redeemed {
            sqlx::query(
                "update login.authorization_codes set presented_again = true \
                 where code_hash = $1",
            )
            .bind(code.as_bytes().as_slice())
            .execute(&mut *transaction)
            .await
            .map_err(unavailable)?;
            if let Some(grant) = grant {
                sqlx::query("update login.grants set revoked = true where id = $1::uuid")
                    .bind(grant)
                    .execute(&mut *transaction)
                    .await
                    .map_err(unavailable)?;
            }
            transaction.commit().await.map_err(unavailable)?;
            return Ok(CodeRedemption::PresentedAgain);
        }
        let kept = AuthorizationCode {
            code: *code,
            client_id: parse(&client_id, "client id")?,
            redirect_uri: parse(&redirect_uri, "redirect URI")?,
            challenge: CodeChallenge::from_stored(&challenge)
                .map_err(|_| corrupt("code challenge"))?,
            scope: parse(&scope, "scope")?,
            subject: parse(&subject, "subject")?,
            nonce,
            authenticated_at,
            expires_at,
        };
        sqlx::query("update login.authorization_codes set redeemed = true where code_hash = $1")
            .bind(code.as_bytes().as_slice())
            .execute(&mut *transaction)
            .await
            .map_err(unavailable)?;
        transaction.commit().await.map_err(unavailable)?;
        Ok(CodeRedemption::Redeemed(kept))
    }

    async fn create_grant(
        &self,
        grant: &Grant,
        refresh: Option<&RefreshToken>,
        access: &AccessToken,
        code: Option<&SecretHash>,
        now: i64,
    ) -> Result<bool, GrantStoreError> {
        let mut transaction = self.pool.begin().await.map_err(unavailable)?;
        if suspended(&mut transaction, &grant.subject.to_string()).await? {
            return Ok(false);
        }
        // A forgotten grant takes its tokens with it.
        sqlx::query("delete from login.grants where expires_at <= $1")
            .bind(now)
            .execute(&mut *transaction)
            .await
            .map_err(unavailable)?;
        sqlx::query("delete from login.access_tokens where expires_at <= $1")
            .bind(now)
            .execute(&mut *transaction)
            .await
            .map_err(unavailable)?;
        sqlx::query(
            "insert into login.grants (id, subject, client_id, scope, expires_at, revoked) \
             values ($1::uuid, $2::uuid, $3, $4, $5, $6)",
        )
        .bind(grant.id.to_string())
        .bind(grant.subject.to_string())
        .bind(grant.client_id.as_str())
        .bind(grant.scope.to_string())
        .bind(grant.expires_at)
        .bind(grant.revoked)
        .execute(&mut *transaction)
        .await
        .map_err(unavailable)?;
        if let Some(code) = code {
            // The update locks the code's row: a redemption that found it redeemed before this
            // revokes the grant once this commits, and one that committed first leaves it
            // presented again, so nothing is kept.
            let recorded = sqlx::query(
                "update login.authorization_codes set grant_id = $2::uuid \
                 where code_hash = $1 and redeemed and not presented_again and grant_id is null",
            )
            .bind(code.as_bytes().as_slice())
            .bind(grant.id.to_string())
            .execute(&mut *transaction)
            .await
            .map_err(unavailable)?;
            if recorded.rows_affected() != 1 {
                return Ok(false);
            }
        }
        if let Some(refresh) = refresh {
            insert_refresh_token(&mut transaction, refresh).await?;
        }
        insert_access_token(&mut transaction, access).await?;
        transaction.commit().await.map_err(unavailable)?;
        Ok(true)
    }

    async fn refresh_token(
        &self,
        token: &SecretHash,
    ) -> Result<Option<(RefreshToken, Grant)>, GrantStoreError> {
        let row: Option<(i64, bool, String, String, String, String, i64, bool)> = sqlx::query_as(
            "select r.expires_at, r.used, \
               g.id::text, g.subject::text, g.client_id, g.scope, g.expires_at, g.revoked \
             from login.refresh_tokens r join login.grants g on g.id = r.grant_id \
             where r.token_hash = $1",
        )
        .bind(token.as_bytes().as_slice())
        .fetch_optional(&self.pool)
        .await
        .map_err(unavailable)?;
        let Some((expires_at, used, id, subject, client_id, scope, grant_expiry, revoked)) = row
        else {
            return Ok(None);
        };
        let grant = grant((id, subject, client_id, scope, grant_expiry, revoked))?;
        Ok(Some((
            RefreshToken {
                token: *token,
                grant_id: grant.id,
                expires_at,
                used,
            },
            grant,
        )))
    }

    async fn rotate_refresh_token(
        &self,
        used: &SecretHash,
        next: &RefreshToken,
        access: &AccessToken,
        now: i64,
    ) -> Result<bool, GrantStoreError> {
        let mut transaction = self.pool.begin().await.map_err(unavailable)?;
        // The subject of a grant never changes, so it is read before the person's row is locked.
        let subject: Option<String> = sqlx::query_scalar(
            "select g.subject::text \
             from login.refresh_tokens r join login.grants g on g.id = r.grant_id \
             where r.token_hash = $1",
        )
        .bind(used.as_bytes().as_slice())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(unavailable)?;
        let Some(subject) = subject else {
            return Ok(false);
        };
        if suspended(&mut transaction, &subject).await? {
            return Ok(false);
        }
        // The update locks the token's row, so of two rotations of one token the second finds it
        // used.
        let grant: Option<String> = sqlx::query_scalar(
            "update login.refresh_tokens r set used = true from login.grants g \
             where r.token_hash = $1 and g.id = r.grant_id \
               and not r.used and r.expires_at > $2 and not g.revoked \
             returning r.grant_id::text",
        )
        .bind(used.as_bytes().as_slice())
        .bind(now)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(unavailable)?;
        let Some(grant) = grant else {
            return Ok(false);
        };
        if parse::<GrantId>(&grant, "grant id")? != next.grant_id {
            return Err(corrupt("refresh token's grant"));
        }
        insert_refresh_token(&mut transaction, next).await?;
        insert_access_token(&mut transaction, access).await?;
        // The update of the token locks no row of the grant, so a revocation may have come since.
        let extended = sqlx::query(
            "update login.grants set expires_at = $2 where id = $1::uuid and not revoked",
        )
        .bind(grant)
        .bind(next.expires_at.max(access.expires_at))
        .execute(&mut *transaction)
        .await
        .map_err(unavailable)?;
        if extended.rows_affected() != 1 {
            return Ok(false);
        }
        transaction.commit().await.map_err(unavailable)?;
        Ok(true)
    }

    async fn revoke_grant(&self, grant: &GrantId) -> Result<(), GrantStoreError> {
        sqlx::query("update login.grants set revoked = true where id = $1::uuid")
            .bind(grant.to_string())
            .execute(&self.pool)
            .await
            .map_err(unavailable)?;
        Ok(())
    }

    async fn access_token(
        &self,
        token: &SecretHash,
    ) -> Result<Option<(AccessToken, Grant)>, GrantStoreError> {
        type Row = (
            String,
            String,
            i64,
            i64,
            String,
            String,
            String,
            String,
            i64,
            bool,
        );
        let row: Option<Row> = sqlx::query_as(
            "select a.token_id, a.scope, a.issued_at, a.expires_at, \
               g.id::text, g.subject::text, g.client_id, g.scope, g.expires_at, g.revoked \
             from login.access_tokens a join login.grants g on g.id = a.grant_id \
             where a.token_hash = $1",
        )
        .bind(token.as_bytes().as_slice())
        .fetch_optional(&self.pool)
        .await
        .map_err(unavailable)?;
        let Some((
            token_id,
            scope,
            issued_at,
            expires_at,
            id,
            subject,
            client_id,
            grant_scope,
            grant_expiry,
            revoked,
        )) = row
        else {
            return Ok(None);
        };
        let grant = grant((id, subject, client_id, grant_scope, grant_expiry, revoked))?;
        Ok(Some((
            AccessToken {
                token: *token,
                grant_id: grant.id,
                token_id,
                scope: parse(&scope, "scope")?,
                issued_at,
                expires_at,
            },
            grant,
        )))
    }
}
