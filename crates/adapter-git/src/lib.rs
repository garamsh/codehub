//! Git's pack format and the server's side of `git-upload-pack` over smart HTTP (ADR 0098, ADR
//! 0112), over the objects of `git-object`. It holds the formats and the protocol alone: no
//! route serves them, and nothing maps a repository's refs onto what is served yet.

mod pack;
mod protocol;

pub use pack::{PackError, Packed, read_pack, write_pack};
pub use protocol::{
    ADVERTISEMENT_TYPE, RESULT_TYPE, Served, ServedRef, UploadPackError, Version, advertise,
    upload_pack,
};
