//! The store's use cases: uploads and large files, files as the object store holds them, the
//! objects the server writes itself, and collection.

pub mod collection;
pub(crate) mod discarding_objects;
pub(crate) mod kept_objects;
pub mod large_files;
pub(super) mod stored_file;
pub mod upload;
