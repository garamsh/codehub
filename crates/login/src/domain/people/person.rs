//! A person and the name the login module's pages call them by.

use std::fmt;
use std::str::FromStr;

use crate::domain::provider::id::Subject;

/// The most characters a name holds.
pub const NAME_MAX_CHARS: usize = 100;

/// What a person is called on the login module's pages: 1 to [`NAME_MAX_CHARS`] characters, none
/// of them a control character, with no white space at either end. Nothing outside the login
/// module reads it: a token names a person only by their subject.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PersonName(String);

impl PersonName {
    /// The name as it was given.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for PersonName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for PersonName {
    type Err = InvalidName;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let fits = !text.is_empty()
            && text.chars().count() <= NAME_MAX_CHARS
            && text.trim() == text
            && !text.chars().any(char::is_control);
        if fits {
            Ok(Self(text.to_owned()))
        } else {
            Err(InvalidName)
        }
    }
}

/// A name that [`PersonName`] refuses.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct InvalidName;

impl fmt::Display for InvalidName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "a name is 1 to {NAME_MAX_CHARS} characters, none of them a control character, with no \
             white space at either end"
        )
    }
}

impl std::error::Error for InvalidName {}

/// A person who signs in to the login module, named by an opaque subject (ADR 0108, "Subjects and
/// ids").
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Person {
    /// Their subject, every token's `sub` that names them.
    pub subject: Subject,
    /// What the pages call them.
    pub name: PersonName,
    /// Whether they may invite people and suspend them.
    pub admin: bool,
    /// Whether an admin suspended them: while they are, they sign in by no session or recovery
    /// code, the provider issues them no token, and introspection answers their tokens inactive.
    pub suspended: bool,
    /// When they accepted their invitation, in seconds since 1970.
    pub created_at: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_short_printable_and_trimmed() {
        for good in ["Ada", "김가람", &"x".repeat(NAME_MAX_CHARS)] {
            assert_eq!(
                good.parse::<PersonName>().map(|name| name.to_string()),
                Ok(good.to_owned())
            );
        }
        for bad in [
            "",
            " Ada",
            "Ada ",
            "Ada\nLovelace",
            "\u{7}",
            &"x".repeat(NAME_MAX_CHARS + 1),
        ] {
            assert_eq!(bad.parse::<PersonName>(), Err(InvalidName), "{bad:?}");
        }
    }
}
