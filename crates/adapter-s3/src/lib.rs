//! The S3-compatible implementations of the object store and bundle store ports (ADR 0023,
//! ADR 0071). Every key they build starts with a top-level namespace of the one bucket
//! (ADR 0088): `objects/` for source objects and `bundles/` for bundle layouts.

mod bundle_store;
mod object_store;

pub use bundle_store::{S3BundleDestination, S3BundleStore};

pub use object_store::{DEFAULT_EXPIRY, S3ObjectStore, SINGLE_PUT_LIMIT, Timeouts};
