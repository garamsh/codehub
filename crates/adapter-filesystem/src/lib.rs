//! Adapters over a local filesystem: the bundle store, and the job secrets' sealer of a key file.

mod bundle_store;
mod secret_sealer;

pub use bundle_store::{FilesystemBundleDestination, FilesystemBundleStore};
pub use secret_sealer::FileKeySecretSealer;
