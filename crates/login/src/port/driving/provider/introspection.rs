//! Token introspection (RFC 7662): whether an access token is active now, which a revoked grant
//! ends at once and a suspension of the person it names ends while it lasts.

use std::fmt;

use crate::domain::provider::grant::AccessTokenClaims;
use crate::port::driven::provider::directory::DirectoryError;
use crate::port::driven::provider::grant_store::GrantStoreError;

/// What a protected resource asks of an access token.
#[async_trait::async_trait]
pub trait Introspection: Send + Sync {
    /// Whether `token` is an access token the provider issued that is active at `now`, asked by
    /// the client `client_id` authenticating with `client_secret`.
    ///
    /// # Errors
    ///
    /// [`IntrospectionError::Unauthenticated`] where the client is not the one introspection is
    /// configured for or its secret is wrong, [`IntrospectionError::Store`] where the store fails,
    /// and [`IntrospectionError::Directory`] where whether the person is suspended cannot be read.
    async fn introspect(
        &self,
        client_id: &str,
        client_secret: &str,
        token: &str,
        now: i64,
    ) -> Result<Introspected, IntrospectionError>;
}

/// What introspection answers about a token.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Introspected {
    /// The token is not one the provider issued, has expired, its grant was revoked or the person
    /// it names is suspended:
    /// `active: false` and nothing more (RFC 7662, section 2.2).
    Inactive,
    /// The token is active, with its claims.
    Active(AccessTokenClaims),
}

/// Why introspection was refused.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum IntrospectionError {
    /// The caller is not the client introspection is configured for, or its secret is wrong.
    Unauthenticated,
    /// The store failed.
    Store(GrantStoreError),
    /// Whether the person the token names is suspended could not be read.
    Directory(DirectoryError),
}

impl fmt::Display for IntrospectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unauthenticated => f.write_str("the introspecting client is not authenticated"),
            Self::Store(error) => write!(f, "{error}"),
            Self::Directory(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for IntrospectionError {}
