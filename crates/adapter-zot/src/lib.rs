//! The zot registry, which fronts OCI images (ADR 0097): the removal of a repository's images
//! through the OCI Distribution API, every manifest of every name under the repository deleted by
//! digest, tagged or not, and the blobs left to zot's online garbage collection (issue #447,
//! item 20).
//!
//! The catalogue names the repository's images, but the API lists a name's tags and not its
//! manifests, so a manifest pushed by digest alone, or one platform of a multi-platform image, is
//! out of its reach. zot keeps each name as an OCI image layout under `oci/` of the bucket
//! (ADR 0088), and a layout's `index.json` lists every manifest the name holds, tagged or not. The
//! adapter reads the manifests from there, and deletes through zot alone.

mod layout;
mod repository_images;

pub use layout::Store;
pub use repository_images::{InvalidSettings, Settings, ZotImages};
