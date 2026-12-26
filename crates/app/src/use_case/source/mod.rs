//! The source-control use cases: uploads and large files, workspaces, landing, refs, and reading
//! files and history.

pub mod ancestry;
pub mod blame;
mod close;
pub mod collection;
pub mod expiry;
pub mod history;
pub(crate) mod kept_objects;
pub mod land;
pub mod landing_attempts;
pub mod landing_gates;
pub mod large_files;
pub mod list_files;
pub mod proposal_refs;
pub mod read_file;
pub mod release_refs;
pub mod source_control;
pub(super) mod stored_file;
pub mod upload;
pub mod workspace;
