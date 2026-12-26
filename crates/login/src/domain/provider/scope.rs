//! The scope a request asks for and a token carries (RFC 6749, section 3.3).

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

/// A scope value the provider grants.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum ScopeValue {
    /// `openid`: the request is an OpenID Connect request (OpenID Connect Core 1.0, section 3.1.2.1).
    OpenId,
    /// `profile`: the ID token carries the person's name (OpenID Connect Core 1.0, section 5.4).
    Profile,
    /// `offline_access`: a refresh token is asked for (OpenID Connect Core 1.0, section 11).
    OfflineAccess,
}

impl ScopeValue {
    /// The value as a scope string carries it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::OpenId => "openid",
            Self::Profile => "profile",
            Self::OfflineAccess => "offline_access",
        }
    }

    fn of(name: &str) -> Option<Self> {
        match name {
            "openid" => Some(Self::OpenId),
            "profile" => Some(Self::Profile),
            "offline_access" => Some(Self::OfflineAccess),
            _ => None,
        }
    }
}

/// A set of scope values, written space-separated in a fixed order.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Scope(BTreeSet<ScopeValue>);

/// Why a text is not a scope.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum InvalidScope {
    /// Two values are separated by more than one space, or the text starts or ends with one.
    Form,
    /// The value is not one the provider grants.
    Unknown(String),
}

impl fmt::Display for InvalidScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Form => f.write_str("scope values are separated by single spaces"),
            Self::Unknown(value) => write!(f, "the scope value {value} is not granted here"),
        }
    }
}

impl std::error::Error for InvalidScope {}

impl FromStr for Scope {
    type Err = InvalidScope;

    /// The scope `text` names. An empty text is the empty scope.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.is_empty() {
            return Ok(Self::default());
        }
        text.split(' ')
            .map(|name| {
                if name.is_empty() {
                    return Err(InvalidScope::Form);
                }
                ScopeValue::of(name).ok_or_else(|| InvalidScope::Unknown(name.to_owned()))
            })
            .collect::<Result<BTreeSet<_>, _>>()
            .map(Self)
    }
}

impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, value) in self.0.iter().enumerate() {
            if index > 0 {
                f.write_str(" ")?;
            }
            f.write_str(value.name())?;
        }
        Ok(())
    }
}

impl Scope {
    /// Whether the scope holds `value`.
    #[must_use]
    pub fn contains(&self, value: ScopeValue) -> bool {
        self.0.contains(&value)
    }

    /// Whether every value of this scope is also in `other`.
    #[must_use]
    pub fn is_within(&self, other: &Self) -> bool {
        self.0.is_subset(&other.0)
    }

    /// Whether the scope holds no value.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_values_in_any_order_and_writes_them_in_one() {
        let scope: Scope = "offline_access profile openid".parse().unwrap();

        assert_eq!(scope.to_string(), "openid profile offline_access");
        assert!(scope.contains(ScopeValue::OfflineAccess));
    }

    #[test]
    fn an_empty_text_is_the_empty_scope() {
        let scope: Scope = "".parse().unwrap();

        assert!(scope.is_empty());
        assert_eq!(scope.to_string(), "");
    }

    #[test]
    fn refuses_an_unknown_value_and_a_doubled_space() {
        assert!("openid offline_access".parse::<Scope>().is_ok());

        assert_eq!(
            "openid email".parse::<Scope>(),
            Err(InvalidScope::Unknown("email".to_owned()))
        );
        assert_eq!(
            "openid  offline_access".parse::<Scope>(),
            Err(InvalidScope::Form)
        );
    }

    #[test]
    fn a_narrower_scope_is_within_a_wider_one_and_not_the_reverse() {
        let wide: Scope = "openid offline_access".parse().unwrap();
        let narrow: Scope = "openid".parse().unwrap();

        assert!(narrow.is_within(&wide));
        assert!(!wide.is_within(&narrow));
    }
}
