//! In-process implementations of the login module's driven ports, which its tests substitute for
//! PostgreSQL and the signing key.

mod grant_store;
mod passkey_store;
mod people_store;
mod token_signing;

pub use grant_store::MemoryGrantStore;
pub use passkey_store::MemoryPasskeyStore;
pub use people_store::MemoryPeopleStore;
pub use token_signing::RecordingTokenSigning;
