//! Passkeys: the WebAuthn ceremonies by which a person registers a passkey and signs in with it,
//! verified with ES256, EdDSA or RS256 and attestation `none` only (ADR 0108, step 2; issue #470,
//! lead decision of 2026-12-26).

pub mod authenticator_data;
pub mod cbor;
pub mod ceremony;
pub mod client_data;
pub mod credential;
pub mod public_key;
pub mod relying_party;
