//! The S3-compatible implementations of the object store, bundle store and package tarball ports
//! (ADR 0023, ADR 0071, ADR 0109). Every key they build starts with a top-level namespace of the
//! one bucket (ADR 0088): `objects/` for source objects, `bundles/` for bundle layouts and `npm/`
//! for package tarballs.

mod bundle_store;
mod object_store;
mod package_tarballs;

pub use bundle_store::{S3BundleDestination, S3BundleStore};
pub use package_tarballs::S3PackageTarballs;

pub use object_store::{DEFAULT_EXPIRY, S3ObjectStore, SINGLE_PUT_LIMIT, Timeouts};
