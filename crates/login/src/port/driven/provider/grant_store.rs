//! Where the provider keeps its device authorizations, authorization codes, grants and the tokens
//! issued under them. Credentials are kept only as hashes.

use std::fmt;

use crate::domain::provider::device::{Decision, DeviceAuthorization, DeviceRequest};
use crate::domain::provider::grant::{AccessToken, AuthorizationCode, Grant, RefreshToken};
use crate::domain::provider::id::GrantId;
use crate::domain::provider::secret::SecretHash;
use crate::domain::provider::user_code::UserCode;

/// The provider's state. Every write that takes `now` may first forget what expired before it.
#[async_trait::async_trait]
pub trait GrantStore: Send + Sync {
    /// Keeps a new device authorization.
    ///
    /// # Errors
    ///
    /// [`GrantStoreError::UserCodeTaken`] where an authorization that has not expired holds the
    /// same user code, and [`GrantStoreError::Unavailable`] where the store fails.
    async fn put_device_authorization(
        &self,
        authorization: &DeviceAuthorization,
        now: i64,
    ) -> Result<(), GrantStoreError>;

    /// The client and scope of the pending device authorization whose user code is `user_code`,
    /// where one has not expired at `now`.
    ///
    /// # Errors
    ///
    /// [`GrantStoreError::Unavailable`] where the store fails.
    async fn pending_device_authorization(
        &self,
        user_code: &UserCode,
        now: i64,
    ) -> Result<Option<DeviceRequest>, GrantStoreError>;

    /// Records `decision` on the pending device authorization whose user code is `user_code`, and
    /// says whether there was one that had not expired at `now`.
    ///
    /// # Errors
    ///
    /// [`GrantStoreError::Unavailable`] where the store fails.
    async fn decide_device_authorization(
        &self,
        user_code: &UserCode,
        decision: Decision,
        now: i64,
    ) -> Result<bool, GrantStoreError>;

    /// Records a poll at `now` of the device authorization whose device code hashes to
    /// `device_code`, and returns it as it stood before that poll, if it is kept.
    ///
    /// # Errors
    ///
    /// [`GrantStoreError::Unavailable`] where the store fails.
    async fn poll_device_authorization(
        &self,
        device_code: &SecretHash,
        now: i64,
    ) -> Result<Option<DeviceAuthorization>, GrantStoreError>;

    /// Removes the approved device authorization whose device code hashes to `device_code`, and
    /// says whether it was there to remove, so that its tokens are issued once.
    ///
    /// # Errors
    ///
    /// [`GrantStoreError::Unavailable`] where the store fails.
    async fn take_device_authorization(
        &self,
        device_code: &SecretHash,
    ) -> Result<bool, GrantStoreError>;

    /// Keeps a new authorization code.
    ///
    /// # Errors
    ///
    /// [`GrantStoreError::Unavailable`] where the store fails.
    async fn put_authorization_code(
        &self,
        code: &AuthorizationCode,
        now: i64,
    ) -> Result<(), GrantStoreError>;

    /// Redeems the authorization code that hashes to `code`, if it is kept: one never redeemed
    /// is marked redeemed and returned; one redeemed before is marked presented again, and the
    /// grant created for it, if any, is revoked in the same step (RFC 6749, section 4.1.2). A
    /// redeemed code is kept until it expires, so that it is told from an unknown one until then.
    ///
    /// # Errors
    ///
    /// [`GrantStoreError::Unavailable`] where the store fails.
    async fn redeem_authorization_code(
        &self,
        code: &SecretHash,
    ) -> Result<CodeRedemption, GrantStoreError>;

    /// Keeps a new grant with its first access token and, where one is issued, its first refresh
    /// token, all or none of them. Where `code` is the hash of the authorization code the grant
    /// is created for, the grant is recorded as that code's, so that the code presented again
    /// revokes it; nothing is kept, and `false` is said, where that code is no longer kept or was
    /// presented again since it was redeemed, or where the person the grant names is suspended.
    ///
    /// The suspension is read in the step that keeps the grant, so that one made beside it either
    /// is found here or finds the grant and revokes it (issue #611). A subject no person has is
    /// not suspended.
    ///
    /// # Errors
    ///
    /// [`GrantStoreError::Unavailable`] where the store fails.
    async fn create_grant(
        &self,
        grant: &Grant,
        refresh: Option<&RefreshToken>,
        access: &AccessToken,
        code: Option<&SecretHash>,
        now: i64,
    ) -> Result<bool, GrantStoreError>;

    /// The refresh token that hashes to `token` and the grant it was issued under, if it is kept.
    ///
    /// # Errors
    ///
    /// [`GrantStoreError::Unavailable`] where the store fails.
    async fn refresh_token(
        &self,
        token: &SecretHash,
    ) -> Result<Option<(RefreshToken, Grant)>, GrantStoreError>;

    /// Marks the refresh token that hashes to `used` used and keeps `next` and `access` under its
    /// grant, whose expiry becomes the later of theirs, all or none of it; does nothing and says
    /// `false` where that token was already used, expired at `now`, its grant was revoked or the
    /// person the grant names is suspended, read in the same step as in
    /// [`GrantStore::create_grant`].
    ///
    /// # Errors
    ///
    /// [`GrantStoreError::Unavailable`] where the store fails.
    async fn rotate_refresh_token(
        &self,
        used: &SecretHash,
        next: &RefreshToken,
        access: &AccessToken,
        now: i64,
    ) -> Result<bool, GrantStoreError>;

    /// Revokes the grant `grant`: from now no token issued under it is refreshed or introspected
    /// as active.
    ///
    /// # Errors
    ///
    /// [`GrantStoreError::Unavailable`] where the store fails.
    async fn revoke_grant(&self, grant: &GrantId) -> Result<(), GrantStoreError>;

    /// The access token that hashes to `token` and the grant it was issued under, if it is kept.
    ///
    /// # Errors
    ///
    /// [`GrantStoreError::Unavailable`] where the store fails.
    async fn access_token(
        &self,
        token: &SecretHash,
    ) -> Result<Option<(AccessToken, Grant)>, GrantStoreError>;
}

/// What redeeming an authorization code found.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum CodeRedemption {
    /// No code that hashes to it is kept.
    Unknown,
    /// The code had not been redeemed: it is now, and this is it as it was kept.
    Redeemed(AuthorizationCode),
    /// The code was redeemed before: the grant created for it, if any, is now revoked, and none
    /// is created for it from now.
    PresentedAgain,
}

/// Why the store did not do what it was asked.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum GrantStoreError {
    /// A device authorization that has not expired holds the same user code.
    UserCodeTaken,
    /// The store failed; carries a description.
    Unavailable(String),
}

impl fmt::Display for GrantStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UserCodeTaken => f.write_str("the user code is taken"),
            Self::Unavailable(description) => write!(f, "the grant store failed: {description}"),
        }
    }
}

impl std::error::Error for GrantStoreError {}
