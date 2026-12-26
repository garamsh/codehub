//! Limits on attempts to guess a code.

use crate::domain::provider::id::Subject;

/// What one limit counts: attempts of one kind by one source.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct AttemptKey(String);

impl AttemptKey {
    /// Attempts to sign in with a recovery code from `source`, the address the requests came from:
    /// whoever tries a code is not known until it matches.
    #[must_use]
    pub fn recovery(source: &str) -> Self {
        Self(format!("recovery:{source}"))
    }

    /// Attempts by the person named `subject` to decide a device authorization by its user code
    /// (RFC 8628, section 5.1).
    #[must_use]
    pub fn user_code(subject: &Subject) -> Self {
        Self(format!("user-code:{subject}"))
    }

    /// The key as the store keeps it.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// At most `max` attempts within the last `window` seconds. A success is not counted, and the
/// failures before it stay counted.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct AttemptLimit {
    /// The most attempts admitted within the window.
    pub max: u32,
    /// The window, in seconds.
    pub window: u32,
}
