//! The organisation system in the domain ring (ADR 0114, ADR 0120): organisations and
//! repositories, their names, descriptions, listings, deletion and bundles, and who is calling,
//! the party acting for them, and the credential or SPIFFE ID they present.

pub mod actor;
pub mod bundle;
pub mod credential;
pub mod delegation;
pub mod deletion;
pub mod description;
pub mod listing;
pub mod name;
pub mod principal;
pub mod repository;
pub mod spiffe;
pub mod timestamp;
