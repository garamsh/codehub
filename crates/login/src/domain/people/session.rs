//! A signed-in person's session.

use crate::domain::passkey::credential::CredentialId;
use crate::domain::provider::id::Subject;
use crate::domain::provider::secret::SecretHash;

/// How long after signing in a session may change what its person signs in with, in seconds: a
/// passkey registered or deleted, or new recovery codes (issue #470, lead decision of 2026-12-26).
pub const RECENT_SIGN_IN: u32 = 10 * 60;

/// A session about to be kept: its token, kept only as its hash, and when it ends.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SessionStart {
    /// The hash of the token the person's browser presents.
    pub token: SecretHash,
    /// When the person signed in, in seconds since 1970.
    pub authenticated_at: i64,
    /// When it ends, in seconds since 1970, unless the person signs out first.
    pub expires_at: i64,
    /// The passkey the person signed in with, whose deletion ends the session; `None` where they
    /// signed in with a recovery code or an invitation.
    pub passkey: Option<CredentialId>,
    /// The hash of the authorization request that sent the person to this sign-in, where one did.
    pub signed_in_for: Option<SecretHash>,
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
    /// The hash of the authorization request that sent them to this sign-in, where one did.
    pub signed_in_for: Option<SecretHash>,
}

impl Session {
    /// Whether the person signed in at most [`RECENT_SIGN_IN`] seconds before `now`.
    #[must_use]
    pub fn is_recent(&self, now: i64) -> bool {
        self.authenticated_at
            .is_some_and(|at| now.saturating_sub(at) <= i64::from(RECENT_SIGN_IN))
    }

    /// Whether the person signed in for the authorization request `request`, as its address, at
    /// most [`RECENT_SIGN_IN`] seconds before `now`. The session says so and the request does not,
    /// so whoever wrote the request cannot pass an earlier sign-in off as the one it asks for.
    #[must_use]
    pub fn is_for(&self, request: &str, now: i64) -> bool {
        self.signed_in_for == Some(SecretHash::of(request)) && self.is_recent(now)
    }
}
