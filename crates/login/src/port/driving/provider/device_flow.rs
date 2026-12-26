//! The device authorization grant (RFC 8628): a client starts it, and a person decides it.

use std::fmt;

use crate::domain::people::attempt::RequestSource;
use crate::domain::provider::device::{Decision, DeviceRequest};
use crate::domain::provider::scope::InvalidScope;
use crate::domain::provider::secret::Secret;
use crate::domain::provider::user_code::UserCode;
use crate::port::driven::provider::directory::DirectoryError;
use crate::port::driven::provider::grant_store::GrantStoreError;

/// What the outside asks of a device authorization.
#[async_trait::async_trait]
pub trait DeviceFlow: Send + Sync {
    /// Starts a device authorization for the client `client_id` asking for `scope`, at `now`
    /// (RFC 8628, section 3.1). Nobody is signed in, so each one kept is counted against `source`,
    /// where the request came from.
    ///
    /// # Errors
    ///
    /// [`DeviceStartError::InvalidClient`] where no client has that id,
    /// [`DeviceStartError::UnauthorizedClient`] where the client may not use this grant,
    /// [`DeviceStartError::InvalidScope`] where the scope is not one the provider grants,
    /// [`DeviceStartError::TooManyRequests`] where `source` started too many lately, and
    /// [`DeviceStartError::Entropy`], [`DeviceStartError::Store`] or
    /// [`DeviceStartError::Directory`] where nothing could be kept.
    async fn start(
        &self,
        client_id: &str,
        scope: Option<&str>,
        source: RequestSource,
        now: i64,
    ) -> Result<DeviceStart, DeviceStartError>;

    /// What the pending device authorization whose user code is `user_code` asks, for a person to
    /// see before deciding it.
    ///
    /// # Errors
    ///
    /// [`DeviceDecisionError::UnknownCode`] where no pending authorization that has not expired
    /// holds that code, and [`DeviceDecisionError::Store`] where the store fails.
    async fn pending(
        &self,
        user_code: &str,
        now: i64,
    ) -> Result<DeviceRequest, DeviceDecisionError>;

    /// Records a person's `decision` on the device authorization whose user code is `user_code`.
    ///
    /// # Errors
    ///
    /// [`DeviceDecisionError::UnknownCode`] where no pending authorization that has not expired
    /// holds that code, and [`DeviceDecisionError::Store`] where the store fails.
    async fn decide(
        &self,
        user_code: &str,
        decision: Decision,
        now: i64,
    ) -> Result<(), DeviceDecisionError>;
}

/// A started device authorization: what the client is answered (RFC 8628, section 3.2). Its
/// `Debug` prints the device code as `<redacted>`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DeviceStart {
    /// The code the client polls the token endpoint with.
    pub device_code: Secret,
    /// The code the person types.
    pub user_code: UserCode,
    /// Where the person types it.
    pub verification_uri: String,
    /// The same, with the code filled in.
    pub verification_uri_complete: String,
    /// How many seconds the codes are valid for.
    pub expires_in: u32,
    /// The fewest seconds the client waits between two polls.
    pub interval: u32,
}

/// Why no device authorization was started.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum DeviceStartError {
    /// No client has the id: `invalid_client`.
    InvalidClient,
    /// The client may not use the device authorization grant: `unauthorized_client`.
    UnauthorizedClient,
    /// The scope is not one the provider grants: `invalid_scope`.
    InvalidScope(InvalidScope),
    /// The source started too many lately. It may start another once those counted are older than
    /// `window` seconds.
    TooManyRequests {
        /// The limit's window, in seconds.
        window: u32,
    },
    /// The system's random number generator failed.
    Entropy,
    /// The store failed.
    Store(GrantStoreError),
    /// The source's requests could not be counted.
    Directory(DirectoryError),
}

impl fmt::Display for DeviceStartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidClient => f.write_str("no client has this id"),
            Self::UnauthorizedClient => {
                f.write_str("the client may not use the device authorization grant")
            }
            Self::InvalidScope(error) => write!(f, "{error}"),
            Self::TooManyRequests { window } => write!(
                f,
                "too many device authorizations were started from this address within {window} seconds"
            ),
            Self::Entropy => f.write_str("no random bytes for the codes"),
            Self::Store(error) => write!(f, "{error}"),
            Self::Directory(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for DeviceStartError {}

/// Why a decision was not recorded.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum DeviceDecisionError {
    /// No pending device authorization that has not expired holds the user code.
    UnknownCode,
    /// The store failed.
    Store(GrantStoreError),
}

impl fmt::Display for DeviceDecisionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownCode => f.write_str("no pending device authorization has this code"),
            Self::Store(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for DeviceDecisionError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::provider::secret::SECRET_BYTES;

    #[test]
    fn a_device_start_debugs_its_device_code_as_redacted() {
        let device_code = Secret::from_random([0xfb; SECRET_BYTES]);
        let started = DeviceStart {
            device_code: device_code.clone(),
            user_code: "BCDFGHJK".parse().unwrap(),
            verification_uri: "https://login.example.com/device".to_owned(),
            verification_uri_complete: "https://login.example.com/device?user_code=BCDFGHJK"
                .to_owned(),
            expires_in: 600,
            interval: 5,
        };

        let printed = format!("{started:?}");
        assert!(!printed.contains(device_code.as_str()), "{printed}");
        assert!(printed.contains("<redacted>"), "{printed}");
    }
}
