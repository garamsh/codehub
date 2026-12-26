//! What a person approved for a client, and the codes and tokens issued under it.

use crate::domain::people::person::PersonName;
use crate::domain::provider::client::{ClientId, RedirectUri};
use crate::domain::provider::code_challenge::CodeChallenge;
use crate::domain::provider::id::{GrantId, Subject};
use crate::domain::provider::issuer::{Audience, Issuer};
use crate::domain::provider::scope::Scope;
use crate::domain::provider::secret::SecretHash;

/// A grant: the subject a person signed in as, the client they approved and the scope its tokens
/// may carry. Every refresh and access token is issued under one, and revoking it ends them all at
/// once, at the token endpoint and at introspection.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Grant {
    /// The grant's id.
    pub id: GrantId,
    /// The subject its tokens name.
    pub subject: Subject,
    /// The client it was approved for.
    pub client_id: ClientId,
    /// The widest scope its tokens carry.
    pub scope: Scope,
    /// When its last token expires, in Unix seconds: after that it holds nothing usable and the
    /// store may forget it.
    pub expires_at: i64,
    /// Whether it was revoked.
    pub revoked: bool,
}

/// An authorization code, as the store keeps it until it is redeemed or expires.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct AuthorizationCode {
    /// The hash of the code.
    pub code: SecretHash,
    /// The client it was issued to.
    pub client_id: ClientId,
    /// The redirect URI it was sent to, which the token request must name again.
    pub redirect_uri: RedirectUri,
    /// The challenge the token request's verifier must meet.
    pub challenge: CodeChallenge,
    /// The scope approved.
    pub scope: Scope,
    /// The subject the person signed in as.
    pub subject: Subject,
    /// The request's `nonce`, where it carried one, which the ID token repeats.
    pub nonce: Option<String>,
    /// When the person signed in, in Unix seconds, where their session kept it.
    pub authenticated_at: Option<i64>,
    /// When it expires, in Unix seconds.
    pub expires_at: i64,
}

/// A refresh token, as the store keeps it. Each use rotates it: the token is marked used and a new
/// one issued in its place (RFC 9700, section 4.14.2).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RefreshToken {
    /// The hash of the token.
    pub token: SecretHash,
    /// The grant it was issued under.
    pub grant_id: GrantId,
    /// When it expires, in Unix seconds.
    pub expires_at: i64,
    /// Whether it was used, so that presenting it again is a reuse.
    pub used: bool,
}

/// An access token, as the store keeps it so that introspection reads its grant's state.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct AccessToken {
    /// The hash of the token as it is presented.
    pub token: SecretHash,
    /// The grant it was issued under.
    pub grant_id: GrantId,
    /// Its `jti`.
    pub token_id: String,
    /// The scope it carries, within its grant's.
    pub scope: Scope,
    /// When it was issued, in Unix seconds.
    pub issued_at: i64,
    /// When it expires, in Unix seconds.
    pub expires_at: i64,
}

/// The claims of an access token (RFC 9068, section 2.2): `aud` is codehub's one audience alone
/// (ADR 0108).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct AccessTokenClaims {
    /// `iss`.
    pub issuer: Issuer,
    /// `sub`.
    pub subject: Subject,
    /// `aud`.
    pub audience: Audience,
    /// `client_id`.
    pub client_id: ClientId,
    /// `scope`, left out where empty.
    pub scope: Scope,
    /// `iat`, in Unix seconds.
    pub issued_at: i64,
    /// `exp`, in Unix seconds.
    pub expires_at: i64,
    /// `jti`.
    pub token_id: String,
}

/// The claims of an ID token (OpenID Connect Core 1.0, section 2): `aud` is the client alone, so
/// codehub, which takes its own audience, refuses one presented as an access token.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct IdTokenClaims {
    /// `iss`.
    pub issuer: Issuer,
    /// `sub`.
    pub subject: Subject,
    /// `aud`.
    pub client_id: ClientId,
    /// `iat`, in Unix seconds.
    pub issued_at: i64,
    /// `exp`, in Unix seconds.
    pub expires_at: i64,
    /// `nonce`, where the authorization request carried one.
    pub nonce: Option<String>,
    /// `auth_time`, in Unix seconds, where it is known.
    pub authenticated_at: Option<i64>,
    /// `name`, where the scope holds `profile`.
    pub name: Option<PersonName>,
}
