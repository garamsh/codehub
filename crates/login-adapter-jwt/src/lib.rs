//! Access tokens as JWTs (RFC 9068), signed through `jwt-signer` with the login module's own key,
//! whose public half its JWKS publishes (ADR 0068, ADR 0108).

mod access_token_signing;

pub use access_token_signing::{ACCESS_TOKEN_TYPE, JwtAccessTokenSigning};
