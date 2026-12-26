//! A check's job's identity token as a JWT (RFC 7519) signed through a signer of `jwt-signer`
//! (ADR 0094, ADR 0122).

mod identity_token_issuance;

pub use identity_token_issuance::JwtIdentityTokenIssuance;
