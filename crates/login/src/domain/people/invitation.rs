//! An invitation, which adds a person.

use crate::domain::people::person::PersonName;
use crate::domain::provider::id::Subject;
use crate::domain::provider::secret::SecretHash;

/// An invitation an admin made: whoever presents its token once, before it expires, becomes a
/// person with its name and, where it says so, an admin (ADR 0108, step 2). Its token is kept only
/// as its hash.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Invitation {
    /// The hash of the token the invitation's link carries.
    pub token: SecretHash,
    /// The name the person is given.
    pub name: PersonName,
    /// Whether the person is made an admin.
    pub admin: bool,
    /// The admin who made it; `None` for one no person made, as the operator's command makes the
    /// first admin's.
    pub invited_by: Option<Subject>,
    /// When it expires, in seconds since 1970.
    pub expires_at: i64,
}
