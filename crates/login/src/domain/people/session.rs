//! A signed-in person's session.

use crate::domain::provider::id::Subject;
use crate::domain::provider::secret::SecretHash;

/// A session about to be kept: its token, kept only as its hash, and when it ends.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SessionStart {
    /// The hash of the token the person's browser presents.
    pub token: SecretHash,
    /// When the person signed in, in seconds since 1970.
    pub authenticated_at: i64,
    /// When it ends, in seconds since 1970, unless the person signs out first.
    pub expires_at: i64,
}

/// A kept session: the person signed in and when it ends.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Session {
    /// The hash of its token.
    pub token: SecretHash,
    /// Who signed in.
    pub subject: Subject,
    /// When they signed in, in seconds since 1970; `None` for a session kept before the store
    /// recorded it, which counts as no recent sign-in.
    pub authenticated_at: Option<i64>,
    /// When it ends, in seconds since 1970.
    pub expires_at: i64,
}
