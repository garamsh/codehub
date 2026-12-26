//! What a token with `act` delegates to the party acting for its principal, and the rules such a
//! token is held to before it is used (ADR 0102): one audience, a short life, a scope and a key it
//! is bound to.

use std::collections::BTreeSet;
use std::fmt;

/// The longest a token with `act` may live, from its `iat` to its `exp`, in seconds (ADR 0102).
pub const MAX_ACTING_LIFETIME: u64 = 600;

/// How far a token's times may be from the verifier's clock, in seconds: the JWT verifier takes a
/// token this long past its `exp`, and a token with `act` is refused when its `iat` is more than
/// this ahead of now, since it would otherwise be taken for longer than [`MAX_ACTING_LIFETIME`]
/// (ADR 0102).
pub const CLOCK_SKEW: u64 = 60;

/// The actions a token's `scope` names: its space-separated values, each the name of an action in
/// the `grn` profile, such as `codehub:repo.read` (ADR 0102).
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Scope(BTreeSet<String>);

impl Scope {
    /// The scope written as `text`, its values separated by spaces (RFC 6749 §3.3); an empty text
    /// names no action.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        Self(
            text.split(' ')
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .collect(),
        )
    }

    /// Whether the scope names the action `name`.
    #[must_use]
    pub fn names(&self, name: &str) -> bool {
        self.0.contains(name)
    }
}

/// The scope's values in order, separated by spaces, which [`Scope::parse`] reads back.
impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut values = self.0.iter();
        if let Some(first) = values.next() {
            f.write_str(first)?;
        }
        for value in values {
            write!(f, " {value}")?;
        }
        Ok(())
    }
}

/// What a token with `act` delegates: the actions its scope names, until it expires (ADR 0102).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Delegation {
    scope: Scope,
    expires_at: u64,
}

impl Delegation {
    /// A delegation of `scope` until `expires_at`, in seconds since the Unix epoch.
    #[must_use]
    pub const fn new(scope: Scope, expires_at: u64) -> Self {
        Self { scope, expires_at }
    }

    /// The actions delegated.
    #[must_use]
    pub const fn scope(&self) -> &Scope {
        &self.scope
    }

    /// When the token expires, in seconds since the Unix epoch.
    #[must_use]
    pub const fn expires_at(&self) -> u64 {
        self.expires_at
    }
}

/// The key a token is bound to by its `cnf` (ADR 0102).
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Binding {
    /// `cnf.jkt`: the RFC 7638 SHA-256 thumbprint of the key a DPoP proof is signed with
    /// (RFC 9449).
    Key(String),
    /// `cnf.x5t#S256`: the SHA-256 thumbprint of the client certificate the connection presents
    /// (RFC 8705).
    Certificate(String),
}

/// What a verified token says of its audience, its life, its scope and its binding, as a verifier
/// read them from its claims or its introspection response.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct TokenTerms {
    /// Whether `aud` is codehub's one audience, as a single string, and nothing else.
    pub sole_audience: bool,
    /// `iat`, in seconds since the Unix epoch, where present.
    pub issued_at: Option<u64>,
    /// `exp`, in seconds since the Unix epoch, where present.
    pub expires_at: Option<u64>,
    /// `scope`, where present.
    pub scope: Option<Scope>,
    /// `cnf`, where present.
    pub binding: Option<Binding>,
}

/// Why a token with `act` is refused before it is used (ADR 0102).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refusal {
    /// `aud` is not codehub's one audience alone.
    Audience,
    /// `iat` or `exp` is absent, or `exp` is more than [`MAX_ACTING_LIFETIME`] after `iat`.
    Lifetime,
    /// `iat` is more than [`CLOCK_SKEW`] ahead of now, so the token would be taken for longer
    /// than [`MAX_ACTING_LIFETIME`].
    IssuedAhead,
    /// `scope` is absent.
    Scope,
    /// `cnf` is absent.
    Unbound,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Audience => "a token with act names an audience other than codehub's alone",
            Self::Lifetime => "a token with act lives longer than 600 seconds or states no iat",
            Self::IssuedAhead => "a token with act is issued more than 60 seconds ahead of now",
            Self::Scope => "a token with act carries no scope",
            Self::Unbound => "a token with act is bound to no key",
        })
    }
}

impl std::error::Error for Refusal {}

impl TokenTerms {
    /// What a token with `act` delegates at `now`, in seconds since the Unix epoch, once its terms
    /// meet ADR 0102's rules: `aud` codehub's one audience alone, `exp` at most 600 seconds after
    /// a present `iat`, that `iat` at most [`CLOCK_SKEW`] ahead of `now`, a `scope` and a `cnf`.
    /// Whether the `cnf` is proved is the request's to show, not the token's.
    ///
    /// # Errors
    ///
    /// The [`Refusal`] of the first rule the terms break, in the order above.
    pub fn delegation(&self, now: u64) -> Result<Delegation, Refusal> {
        if !self.sole_audience {
            return Err(Refusal::Audience);
        }
        let (Some(issued_at), Some(expires_at)) = (self.issued_at, self.expires_at) else {
            return Err(Refusal::Lifetime);
        };
        if expires_at.saturating_sub(issued_at) > MAX_ACTING_LIFETIME {
            return Err(Refusal::Lifetime);
        }
        if issued_at > now.saturating_add(CLOCK_SKEW) {
            return Err(Refusal::IssuedAhead);
        }
        let scope = self.scope.clone().ok_or(Refusal::Scope)?;
        if self.binding.is_none() {
            return Err(Refusal::Unbound);
        }
        Ok(Delegation::new(scope, expires_at))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IAT: u64 = 1_800_000_000;

    /// The terms of a token garam issues for a bot (ADR 0100): one audience, ten minutes, a scope
    /// and a DPoP key.
    fn bots() -> TokenTerms {
        TokenTerms {
            sole_audience: true,
            issued_at: Some(IAT),
            expires_at: Some(IAT + MAX_ACTING_LIFETIME),
            scope: Some(Scope::parse("codehub:repo.read codehub:repo.write")),
            binding: Some(Binding::Key("jkt".to_owned())),
        }
    }

    #[test]
    fn a_bots_token_delegates_its_scope_until_it_expires() {
        let delegation = bots().delegation(IAT).unwrap();

        assert!(delegation.scope().names("codehub:repo.read"));
        assert!(delegation.scope().names("codehub:repo.write"));
        assert!(!delegation.scope().names("codehub:repo.release"));
        assert_eq!(delegation.expires_at(), IAT + MAX_ACTING_LIFETIME);
    }

    #[test]
    fn refuses_each_broken_rule_and_accepts_the_same_token_without_it() {
        let control = bots();
        assert!(control.delegation(IAT).is_ok());

        let shared = TokenTerms {
            sole_audience: false,
            ..bots()
        };
        assert_eq!(shared.delegation(IAT), Err(Refusal::Audience));
        let long = TokenTerms {
            expires_at: Some(IAT + MAX_ACTING_LIFETIME + 1),
            ..bots()
        };
        assert_eq!(long.delegation(IAT), Err(Refusal::Lifetime));
        let undated = TokenTerms {
            issued_at: None,
            ..bots()
        };
        assert_eq!(undated.delegation(IAT), Err(Refusal::Lifetime));
        let ahead = TokenTerms {
            issued_at: Some(IAT + CLOCK_SKEW + 1),
            expires_at: Some(IAT + CLOCK_SKEW + 1 + MAX_ACTING_LIFETIME),
            ..bots()
        };
        assert_eq!(ahead.delegation(IAT), Err(Refusal::IssuedAhead));
        let skewed = TokenTerms {
            issued_at: Some(IAT + CLOCK_SKEW),
            expires_at: Some(IAT + CLOCK_SKEW + MAX_ACTING_LIFETIME),
            ..bots()
        };
        assert!(skewed.delegation(IAT).is_ok());
        let unscoped = TokenTerms {
            scope: None,
            ..bots()
        };
        assert_eq!(unscoped.delegation(IAT), Err(Refusal::Scope));
        let unbound = TokenTerms {
            binding: None,
            ..bots()
        };
        assert_eq!(unbound.delegation(IAT), Err(Refusal::Unbound));
    }

    #[test]
    fn refuses_the_old_service_token_that_lives_an_hour_unscoped_and_unbound() {
        let service = TokenTerms {
            sole_audience: true,
            issued_at: Some(IAT),
            expires_at: Some(IAT + 3600),
            scope: None,
            binding: None,
        };

        assert_eq!(service.delegation(IAT), Err(Refusal::Lifetime));
        assert_eq!(
            TokenTerms {
                expires_at: Some(IAT + 600),
                ..service
            }
            .delegation(IAT),
            Err(Refusal::Scope)
        );
    }

    #[test]
    fn a_scope_is_its_space_separated_values() {
        let scope = Scope::parse(" codehub:repo.read  codehub:repo.write ");

        assert!(scope.names("codehub:repo.read"));
        assert!(scope.names("codehub:repo.write"));
        assert!(!scope.names(""));
        assert_eq!(Scope::parse(""), Scope::default());
    }

    #[test]
    fn writes_a_scope_as_its_values_in_order_separated_by_single_spaces() {
        let scope = Scope::parse(" codehub:repo.write  codehub:repo.read ");

        assert_eq!(scope.to_string(), "codehub:repo.read codehub:repo.write");
        assert_eq!(Scope::parse(&scope.to_string()), scope);
        assert_eq!(Scope::default().to_string(), "");
    }

    #[test]
    fn says_which_rule_each_refusal_broke() {
        assert_eq!(
            Refusal::Audience.to_string(),
            "a token with act names an audience other than codehub's alone"
        );
        assert_eq!(
            Refusal::Lifetime.to_string(),
            "a token with act lives longer than 600 seconds or states no iat"
        );
        assert_eq!(
            Refusal::IssuedAhead.to_string(),
            "a token with act is issued more than 60 seconds ahead of now"
        );
        assert_eq!(
            Refusal::Scope.to_string(),
            "a token with act carries no scope"
        );
        assert_eq!(
            Refusal::Unbound.to_string(),
            "a token with act is bound to no key"
        );
    }
}
