//! Where people, their invitations, recovery codes and sessions, and the attempts to guess a code
//! are kept.

use std::fmt;

use crate::domain::people::attempt::{AttemptKey, AttemptLimit};
use crate::domain::people::invitation::Invitation;
use crate::domain::people::person::Person;
use crate::domain::people::session::{Session, SessionStart};
use crate::domain::provider::id::Subject;
use crate::domain::provider::secret::SecretHash;

/// The people's state. Every code and token is kept as its hash.
#[async_trait::async_trait]
pub trait PeopleStore: Send + Sync {
    /// The person named `subject`, if kept.
    ///
    /// # Errors
    ///
    /// [`PeopleStoreError::Unavailable`] where the store fails.
    async fn person(&self, subject: &Subject) -> Result<Option<Person>, PeopleStoreError>;

    /// Every person kept, in no order that means anything.
    ///
    /// # Errors
    ///
    /// [`PeopleStoreError::Unavailable`] where the store fails.
    async fn people(&self) -> Result<Vec<Person>, PeopleStoreError>;

    /// Keeps `invitation`, and forgets the invitations that expired by `now`; whether it was kept.
    /// An invitation whose inviter is not kept or is suspended is not, so that none outlives a
    /// suspension that ran beside it.
    ///
    /// # Errors
    ///
    /// [`PeopleStoreError::Unavailable`] where the store fails.
    async fn put_invitation(
        &self,
        invitation: &Invitation,
        now: i64,
    ) -> Result<bool, PeopleStoreError>;

    /// Accepts the invitation whose token hashes to `token`, where it has not expired by `now`: it
    /// is forgotten, and in the same step a person named `subject` is kept with its name and admin
    /// flag, created at `now`, holding the recovery codes that hash to `codes` and signed in by
    /// `session`. `None` where no such invitation is kept, and nothing is kept then.
    ///
    /// # Errors
    ///
    /// [`PeopleStoreError::Unavailable`] where the store fails.
    async fn accept_invitation(
        &self,
        token: &SecretHash,
        subject: &Subject,
        codes: &[SecretHash],
        session: &SessionStart,
        now: i64,
    ) -> Result<Option<Person>, PeopleStoreError>;

    /// Redeems the recovery code that hashes to `code`: it is forgotten, so that it is used once,
    /// and in the same step `session` is kept for its person, whose subject is answered, the
    /// sessions that ended by `now` are forgotten and one attempt counted under `attempt` and
    /// admitted at `now` is withdrawn, as [`Self::withdraw_attempt`] does. `None` where no such
    /// code is kept or its person is suspended, and the code is kept and the attempt counted then.
    ///
    /// # Errors
    ///
    /// [`PeopleStoreError::Unavailable`] where the store fails.
    async fn redeem_recovery_code(
        &self,
        code: &SecretHash,
        session: &SessionStart,
        attempt: &AttemptKey,
        now: i64,
    ) -> Result<Option<Subject>, PeopleStoreError>;

    /// Keeps `session` for the person named `subject`, and forgets the sessions that ended by
    /// `now`; whether it was kept, which it is not where the person is not kept or is suspended,
    /// or where the passkey it was signed in with is no longer kept.
    ///
    /// # Errors
    ///
    /// [`PeopleStoreError::Unavailable`] where the store fails.
    async fn start_session(
        &self,
        subject: &Subject,
        session: &SessionStart,
        now: i64,
    ) -> Result<bool, PeopleStoreError>;

    /// Replaces every recovery code of the person named `subject` with the codes that hash to
    /// `codes`.
    ///
    /// # Errors
    ///
    /// [`PeopleStoreError::Unavailable`] where the store fails.
    async fn replace_recovery_codes(
        &self,
        subject: &Subject,
        codes: &[SecretHash],
    ) -> Result<(), PeopleStoreError>;

    /// The session whose token hashes to `token`, where it has not ended by `now` and its person is
    /// not suspended, and its person.
    ///
    /// # Errors
    ///
    /// [`PeopleStoreError::Unavailable`] where the store fails.
    async fn session(
        &self,
        token: &SecretHash,
        now: i64,
    ) -> Result<Option<(Session, Person)>, PeopleStoreError>;

    /// Forgets the session whose token hashes to `token`, if kept.
    ///
    /// # Errors
    ///
    /// [`PeopleStoreError::Unavailable`] where the store fails.
    async fn end_session(&self, token: &SecretHash) -> Result<(), PeopleStoreError>;

    /// Suspends the person named `subject` on behalf of the person named `by`, and in the same
    /// step forgets their sessions and the invitations they made and revokes the provider's grants
    /// that name them. Whether `by` is a kept admin not suspended is read in that step too, so
    /// that a suspension of `by` running beside it orders the two.
    ///
    /// # Errors
    ///
    /// [`PeopleStoreError::Unavailable`] where the store fails.
    async fn suspend(
        &self,
        by: &Subject,
        subject: &Subject,
    ) -> Result<StandingChange, PeopleStoreError>;

    /// Ends the suspension of the person named `subject` on behalf of the person named `by`, read
    /// in the same step as for [`PeopleStore::suspend`]. What the suspension forgot or revoked
    /// stays so.
    ///
    /// # Errors
    ///
    /// [`PeopleStoreError::Unavailable`] where the store fails.
    async fn unsuspend(
        &self,
        by: &Subject,
        subject: &Subject,
    ) -> Result<StandingChange, PeopleStoreError>;

    /// Admits one more attempt counted under `key` at `now`, unless `limit.max` attempts were
    /// admitted under it within the last `limit.window` seconds; admitting and counting are one
    /// step, so concurrent attempts cannot pass the limit together. Whether it was admitted.
    ///
    /// # Errors
    ///
    /// [`PeopleStoreError::Unavailable`] where the store fails.
    async fn admit_attempt(
        &self,
        key: &AttemptKey,
        limit: AttemptLimit,
        now: i64,
    ) -> Result<bool, PeopleStoreError>;

    /// Withdraws one attempt counted under `key` and admitted at `admitted_at`, after it
    /// succeeded, so that a success is not counted; the attempts before it stay counted.
    ///
    /// # Errors
    ///
    /// [`PeopleStoreError::Unavailable`] where the store fails.
    async fn withdraw_attempt(
        &self,
        key: &AttemptKey,
        admitted_at: i64,
    ) -> Result<(), PeopleStoreError>;
}

/// What became of a suspension, or of its end, that the store was asked for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StandingChange {
    /// It was made.
    Made,
    /// The person acting is not kept or is suspended; nothing changed.
    ActorNotInGoodStanding,
    /// The person acting is not an admin; nothing changed.
    ActorNotAdmin,
    /// No person is named the subject; nothing changed.
    UnknownPerson,
}

/// Why the store did not do what it was asked.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum PeopleStoreError {
    /// The store failed; carries why.
    Unavailable(String),
}

impl fmt::Display for PeopleStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(reason) => write!(f, "the people store failed: {reason}"),
        }
    }
}

impl std::error::Error for PeopleStoreError {}
