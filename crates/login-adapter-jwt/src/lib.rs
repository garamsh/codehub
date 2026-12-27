//! Access tokens (RFC 9068) and ID tokens as JWTs, signed through `jwt-signer` with the login
//! module's own key, whose public half its JWKS publishes (ADR 0068, ADR 0108).

mod token_signing;

pub use token_signing::{ACCESS_TOKEN_TYPE, ID_TOKEN_TYPE, JwtTokenSigning};
