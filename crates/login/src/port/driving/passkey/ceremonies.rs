//! Registering a passkey while signed in and signing in with one (ADR 0108, step 2; WebAuthn
//! Level 3, sections 7.1 and 7.2). A ceremony is started and finished by the browser that holds
//! what binds it: the session for a registration, the ceremony's token for a sign-in.

use std::fmt;

use crate::domain::passkey::ceremony::{
    AssertionResponse, Challenge, Refusal, RegistrationResponse,
};
use crate::domain::passkey::credential::{CredentialId, PasskeyName};
use crate::domain::people::attempt::RequestSource;
use crate::domain::people::person::PersonName;
use crate::domain::provider::secret::Secret;
use crate::port::driven::passkey::passkey_store::PasskeyStoreError;
use crate::port::driven::people::people_store::PeopleStoreError;

/// The passkey ceremonies.
#[async_trait::async_trait]
pub trait Ceremonies: Send + Sync {
    /// Starts registering a passkey for the person signed in by `session`: what the page passes
    /// to `navigator.credentials.create()`. A registration this session started before and did
    /// not finish can no longer be finished.
    ///
    /// # Errors
    ///
    /// [`PasskeyError::NotSignedIn`], [`PasskeyError::NotRecent`], [`PasskeyError::Entropy`],
    /// [`PasskeyError::Store`] or [`PasskeyError::People`].
    async fn begin_registration(
        &self,
        session: &str,
        now: i64,
    ) -> Result<CreationOptions, PasskeyError>;

    /// Finishes the registration `session` started with the browser's `response`: the id of the
    /// passkey now kept for its person, under `name`, with the AAGUID, transports and backup state
    /// the registration reported. How long ago the person signed in is asked at the start alone: a
    /// refusal here would leave a passkey in the authenticator that signs nobody in.
    ///
    /// # Errors
    ///
    /// [`PasskeyError::NotSignedIn`], [`PasskeyError::UnknownCeremony`] where `session` started
    /// none that has not expired or been finished, [`PasskeyError::Refused`] where `response` fails
    /// a check, [`PasskeyError::CredentialTaken`], [`PasskeyError::Store`] or
    /// [`PasskeyError::People`].
    async fn finish_registration(
        &self,
        session: &str,
        response: &RegistrationResponse,
        name: &PasskeyName,
        now: i64,
    ) -> Result<CredentialId, PasskeyError>;

    /// Starts signing in with a passkey: the ceremony's token, which the browser holds until it
    /// finishes, and what the page passes to `navigator.credentials.get()`. Nobody is signed in,
    /// so each one kept is counted against `source`, where the request came from.
    ///
    /// # Errors
    ///
    /// [`PasskeyError::TooManyRequests`] where `source` started too many lately,
    /// [`PasskeyError::Entropy`], [`PasskeyError::Store`] or [`PasskeyError::People`].
    async fn begin_sign_in(
        &self,
        source: RequestSource,
        now: i64,
    ) -> Result<SignInStart, PasskeyError>;

    /// Finishes the sign-in of `ceremony` with the browser's `response`: the token of the session
    /// the passkey's person is now signed in by. `request` is the address of the authorization
    /// request that sent them to sign in, where one did, which the session is then for
    /// ([`Session::is_for`](crate::domain::people::session::Session::is_for)).
    ///
    /// # Errors
    ///
    /// [`PasskeyError::UnknownCeremony`] where `ceremony` names none that has not expired or been
    /// finished, [`PasskeyError::UnknownCredential`] where no passkey has the response's id or
    /// its person is suspended, [`PasskeyError::Refused`] where `response` fails a check,
    /// [`PasskeyError::Entropy`], [`PasskeyError::Store`] or [`PasskeyError::People`].
    async fn finish_sign_in(
        &self,
        ceremony: &str,
        response: &AssertionResponse,
        request: Option<&str>,
        now: i64,
    ) -> Result<Secret, PasskeyError>;
}

/// What the page passes to `navigator.credentials.create()` (WebAuthn Level 3, section 5.4).
/// Besides these, the login module always asks for attestation `none`, a discoverable credential
/// (`residentKey` `required`) and user verification (`userVerification` `required`).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct CreationOptions {
    /// `challenge`.
    pub challenge: Challenge,
    /// `rp.id`.
    pub rp_id: String,
    /// `user.id`: the person's subject, as its 16 bytes.
    pub user_id: [u8; 16],
    /// `user.name` and `user.displayName`.
    pub user_name: PersonName,
    /// `pubKeyCredParams`: the COSE algorithms taken, in the order preferred.
    pub algorithms: [i64; 3],
    /// `excludeCredentials`: the ids of the person's passkeys, so that one authenticator is not
    /// registered twice.
    pub exclude: Vec<CredentialId>,
    /// `timeout`, in seconds: how long the ceremony may be finished.
    pub timeout: u32,
}

/// What the page passes to `navigator.credentials.get()` (WebAuthn Level 3, section 5.5), with
/// no `allowCredentials`, so that the authenticator offers its discoverable credentials, and
/// `userVerification` `required`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RequestOptions {
    /// `challenge`.
    pub challenge: Challenge,
    /// `rpId`.
    pub rp_id: String,
    /// `timeout`, in seconds: how long the ceremony may be finished.
    pub timeout: u32,
}

/// A sign-in started: the ceremony's token, handed out once, and the options for the page.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SignInStart {
    /// The token that binds the ceremony to the browser that started it.
    pub ceremony: Secret,
    /// What the page passes to `navigator.credentials.get()`.
    pub options: RequestOptions,
}

/// Why a passkey operation was refused.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum PasskeyError {
    /// No session that has not ended has the token.
    NotSignedIn,
    /// The person signed in longer ago than a change of their passkeys takes; they sign in again
    /// first.
    NotRecent,
    /// No ceremony that has not expired or been finished is bound to the token, or it was
    /// started for the other ceremony or another person.
    UnknownCeremony,
    /// No passkey has the id, or its person is suspended.
    UnknownCredential,
    /// A passkey of the id is kept already.
    CredentialTaken,
    /// The passkey is the person's last, and they have no unused recovery code to sign in with.
    LastPasskey,
    /// The browser's response fails a check.
    Refused(Refusal),
    /// Too many sign-ins were started from the source lately. It may start another once those
    /// counted are older than `window` seconds.
    TooManyRequests {
        /// The limit's window, in seconds.
        window: u32,
    },
    /// The system's random number generator failed.
    Entropy,
    /// The passkey store failed.
    Store(PasskeyStoreError),
    /// The people store failed.
    People(PeopleStoreError),
}

impl fmt::Display for PasskeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotSignedIn => f.write_str("not signed in"),
            Self::NotRecent => f.write_str("sign in again first"),
            Self::UnknownCeremony => {
                f.write_str("the ceremony is unknown, finished or expired; start it again")
            }
            Self::UnknownCredential => f.write_str("the passkey is unknown"),
            Self::CredentialTaken => f.write_str("the passkey is registered already"),
            Self::LastPasskey => {
                f.write_str("the passkey is the last, and no recovery code is left to sign in with")
            }
            Self::Refused(refusal) => write!(f, "the passkey is refused: {refusal}"),
            Self::TooManyRequests { .. } => {
                f.write_str("too many sign-ins were started from here lately; try again later")
            }
            Self::Entropy => f.write_str("no random bytes could be drawn"),
            Self::Store(error) => write!(f, "{error}"),
            Self::People(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for PasskeyError {}
