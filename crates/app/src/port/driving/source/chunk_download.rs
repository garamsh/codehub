//! Permission to download one chunk of a chunked file (ADR 0082).

use crate::domain::source::address::Address;
use crate::port::driven::source::object_store::Grant;

/// One chunk of a chunked file, in the order of its chunk list.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ChunkDownload {
    /// The address of the chunk's bytes.
    pub address: Address,
    /// A grant to download them.
    pub download: Grant,
}
