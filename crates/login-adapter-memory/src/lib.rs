//! In-process implementations of the login module's driven ports, which its tests substitute for
//! PostgreSQL and the signing key.

mod access_token_signing;
mod grant_store;
mod people_store;

pub use access_token_signing::RecordingAccessTokenSigning;
pub use grant_store::MemoryGrantStore;
pub use people_store::MemoryPeopleStore;
