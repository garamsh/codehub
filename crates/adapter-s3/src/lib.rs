//! The S3-compatible implementations of the object store, bundle store and package tarball ports
//! (ADR 0023, ADR 0071, ADR 0109), and of the installation's mark (issue #468). Every key they
//! build starts with a top-level namespace of the one bucket (ADR 0088): `objects/` for source
//! objects, `bundles/` for bundle layouts, `npm/` for package tarballs and `installation/` for the
//! mark.

mod bundle_store;
mod object_store;
mod package_tarballs;
mod store_marker;

pub use bundle_store::{S3BundleDestination, S3BundleStore};
pub use package_tarballs::S3PackageTarballs;
pub use store_marker::{MARK, S3StoreMarker};

pub use object_store::{DEFAULT_EXPIRY, S3ObjectStore, SINGLE_PUT_LIMIT, Timeouts};
