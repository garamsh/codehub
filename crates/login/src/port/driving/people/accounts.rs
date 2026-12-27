//! Inviting people, accepting an invitation, signing in with a recovery code, sessions, a
//! signed-in person's decision on a device authorization, and an admin's suspension of a person
//! (ADR 0108, step 2).

use std::fmt;

use crate::domain::people::attempt::RequestSource;
use crate::domain::people::person::{InvalidName, Person};
use crate::domain::people::recovery_code::RecoveryCode;
use crate::domain::people::session::Session;
use crate::domain::provider::device::DeviceRequest;
use crate::domain::provider::id::Subject;
use crate::domain::provider::secret::Secret;
use crate::port::driven::people::people_store::PeopleStoreError;

/// The people's operations. A session is presented as the token its browser holds.
#[async_trait::async_trait]
pub trait People: Send + Sync {
    /// Invites a person called `name`, an admin where `admin` says so, on behalf of the admin
    /// signed in by `session`: the invitation's token, handed out once.
    ///
    /// # Errors
    ///
    /// [`PeopleError::NotSignedIn`], [`PeopleError::NotAdmin`], [`PeopleError::InvalidName`],
    /// [`PeopleError::Entropy`] or [`PeopleError::Store`].
    async fn invite(
        &self,
        session: &str,
        name: &str,
        admin: bool,
        now: i64,
    ) -> Result<Secret, PeopleError>;

    /// Accepts the invitation of `token`: the new person, signed in, with their recovery codes,
    /// handed out once.
    ///
    /// # Errors
    ///
    /// [`PeopleError::UnknownInvitation`] where no invitation that has not expired has the token,
    /// and [`PeopleError::Entropy`] or [`PeopleError::Store`].
    async fn accept(&self, token: &str, now: i64) -> Result<Accepted, PeopleError>;

    /// Signs in with the recovery code `code`, typed by whoever is at `source`: the session's
    /// token. The code is used up. `request` is the address of the authorization request that sent
    /// them to sign in, where one did, which the session is then for ([`Session::is_for`]).
    ///
    /// # Errors
    ///
    /// [`PeopleError::TooManyAttempts`] where `source` tried too many codes lately,
    /// [`PeopleError::UnknownCode`] where no kept code matches or its person is suspended, and [`PeopleError::Entropy`] or
    /// [`PeopleError::Store`].
    async fn recover(
        &self,
        code: &str,
        source: RequestSource,
        request: Option<&str>,
        now: i64,
    ) -> Result<Secret, PeopleError>;

    /// Replaces the recovery codes of the person signed in by `session`: the new codes, handed
    /// out once.
    ///
    /// # Errors
    ///
    /// [`PeopleError::NotSignedIn`], [`PeopleError::NotRecent`], [`PeopleError::Entropy`] or
    /// [`PeopleError::Store`].
    async fn replace_recovery_codes(
        &self,
        session: &str,
        now: i64,
    ) -> Result<Vec<RecoveryCode>, PeopleError>;

    /// The person `session` signs in, if it has not ended and they are not suspended.
    ///
    /// # Errors
    ///
    /// [`PeopleError::Store`] where the store fails.
    async fn signed_in(&self, session: &str, now: i64) -> Result<Option<SignedIn>, PeopleError>;

    /// Ends `session`.
    ///
    /// # Errors
    ///
    /// [`PeopleError::Store`] where the store fails.
    async fn sign_out(&self, session: &str) -> Result<(), PeopleError>;

    /// What the pending device authorization of `user_code` asks, for the person signed in by
    /// `session` to see before deciding it. A code that names one is not counted against the
    /// person's limit, as a decision is not; one that names none is.
    ///
    /// # Errors
    ///
    /// [`PeopleError::NotSignedIn`], [`PeopleError::TooManyAttempts`] where the person tried too
    /// many user codes lately, [`PeopleError::UnknownCode`] where no pending authorization has the
    /// code, and [`PeopleError::Store`].
    async fn device_request(
        &self,
        session: &str,
        user_code: &str,
        now: i64,
    ) -> Result<DeviceRequest, PeopleError>;

    /// Approves, or where `approve` is false denies, the device authorization of `user_code` on
    /// behalf of the person signed in by `session`, whose tokens it then names. A recorded decision
    /// is answered as made; where its attempt cannot then be withdrawn, it stays counted against
    /// the person's limit until its window passes.
    ///
    /// # Errors
    ///
    /// [`PeopleError::NotSignedIn`], [`PeopleError::TooManyAttempts`] where the person tried too
    /// many user codes lately, [`PeopleError::UnknownCode`] where no pending authorization has the
    /// code, and [`PeopleError::Store`].
    async fn decide_device(
        &self,
        session: &str,
        user_code: &str,
        approve: bool,
        now: i64,
    ) -> Result<(), PeopleError>;

    /// Every person, by name, for the admin signed in by `session`.
    ///
    /// # Errors
    ///
    /// [`PeopleError::NotSignedIn`], [`PeopleError::NotAdmin`] and [`PeopleError::Store`].
    async fn list(&self, session: &str, now: i64) -> Result<Vec<Person>, PeopleError>;

    /// Suspends the person named `subject` on behalf of the admin signed in by `session`: their
    /// sessions, the invitations they made and what they approved and no token was issued for yet
    /// are forgotten and their grants revoked at once, and
    /// no recovery code signs them in, the provider issues them no token and introspection answers
    /// their tokens inactive, until [`People::unsuspend`]. An admin suspended since `session` was
    /// read suspends nobody.
    ///
    /// # Errors
    ///
    /// [`PeopleError::NotSignedIn`], [`PeopleError::NotAdmin`], [`PeopleError::UnknownPerson`]
    /// and [`PeopleError::Store`].
    async fn suspend(&self, session: &str, subject: &Subject, now: i64) -> Result<(), PeopleError>;

    /// Ends the suspension of the person named `subject` on behalf of the admin signed in by
    /// `session`, unless that admin was suspended since `session` was read. They sign in again
    /// with a passkey they had or a recovery code: the sessions the suspension forgot stay
    /// forgotten, and the grants it revoked revoked.
    ///
    /// # Errors
    ///
    /// [`PeopleError::NotSignedIn`], [`PeopleError::NotAdmin`], [`PeopleError::UnknownPerson`]
    /// and [`PeopleError::Store`].
    async fn unsuspend(
        &self,
        session: &str,
        subject: &Subject,
        now: i64,
    ) -> Result<(), PeopleError>;
}

/// A signed-in person.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SignedIn {
    /// The person.
    pub person: Person,
    /// The session they are signed in by.
    pub session: Session,
}

/// An accepted invitation: the new person, the token of their session and their recovery codes.
/// Its `Debug` prints neither the token nor the codes.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Accepted {
    /// The new person.
    pub person: Person,
    /// The token of the session they are signed in by.
    pub session: Secret,
    /// Their recovery codes.
    pub recovery_codes: Vec<RecoveryCode>,
}

/// Why a people operation was refused.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum PeopleError {
    /// No session that has not ended has the token.
    NotSignedIn,
    /// The person signed in longer ago than replacing their recovery codes takes; they sign in
    /// again first.
    NotRecent,
    /// The signed-in person is not an admin.
    NotAdmin,
    /// The name is refused.
    InvalidName(InvalidName),
    /// No invitation that has not expired has the token.
    UnknownInvitation,
    /// No person has the subject.
    UnknownPerson,
    /// No kept recovery code, or no pending device authorization, matches the code.
    UnknownCode,
    /// Too many attempts lately; the caller may try again once the limit's window has passed.
    TooManyAttempts,
    /// The system's random number generator failed.
    Entropy,
    /// The store failed.
    Store(PeopleStoreError),
}

impl fmt::Display for PeopleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotSignedIn => f.write_str("not signed in"),
            Self::NotRecent => f.write_str("sign in again first"),
            Self::NotAdmin => f.write_str("only an admin may do this"),
            Self::InvalidName(error) => write!(f, "{error}"),
            Self::UnknownInvitation => f.write_str("the invitation is unknown, used or expired"),
            Self::UnknownPerson => f.write_str("no person has the subject"),
            Self::UnknownCode => f.write_str("the code matches nothing"),
            Self::TooManyAttempts => f.write_str("too many attempts; try again later"),
            Self::Entropy => f.write_str("no random bytes could be drawn"),
            Self::Store(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for PeopleError {}
