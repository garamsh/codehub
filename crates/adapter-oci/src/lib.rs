//! The bundle format as an OCI image layout (image-spec v1.1.0, ADR 0071): zstd tar layers, a
//! JSON config of codehub's own media type, an image manifest and the layout's index.

mod bundle_format;

pub use bundle_format::OciBundleFormat;
