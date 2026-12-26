//! Uploads as both the user API's and the job API's conversations carry them (ADR 0113): the
//! content a caller asks to upload, what it is told of each, how each acceptance is answered, and
//! why uploads were not granted or accepted.

use std::fmt;

use chunking::ChunkList;

use crate::domain::source::address::Address;
use crate::domain::source::upload::UploadId;
use crate::port::driven::source::content_holds::ContentHoldsError;
use crate::port::driven::source::incoming_uploads::IncomingUploadsError;
use crate::port::driven::source::object_store::{Grant, ObjectStoreError};

/// The most uploads one request for grants, or one acceptance, takes.
pub const ACCEPT_LIMIT: usize = 1000;
/// The most bytes, in all, one acceptance takes.
pub const ACCEPT_BYTES: u64 = 256 * 1024 * 1024;

/// Content a caller asks to upload: the address of its bytes and their size.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Upload {
    /// The address of the bytes.
    pub address: Address,
    /// Their size in bytes.
    pub size: u64,
}

/// A file above 8 MiB a holder registers (ADR 0113 "Large files"): its chunks, and the size it
/// states.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Registering {
    /// The chunks, in file order.
    pub list: ChunkList,
    /// The file's size as its holder states it, which must be what the chunks add up to.
    pub size: u64,
}

/// What a holder is told of one content it asked to upload.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum UploadAnswer {
    /// The holder holds it already, so it is not uploaded again.
    Held(Address),
    /// Upload it under this grant, then ask for its acceptance by `upload`.
    Granted {
        /// The content.
        address: Address,
        /// The upload's own id.
        upload: UploadId,
        /// Where and how to send the bytes.
        grant: Grant,
    },
}

impl UploadAnswer {
    /// The content the answer is for.
    #[must_use]
    pub const fn address(&self) -> Address {
        match self {
            Self::Held(address) | Self::Granted { address, .. } => *address,
        }
    }
}

/// How one upload was answered by its acceptance.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Acceptance {
    /// The holder holds the content now.
    Accepted(Address),
    /// The upload was not granted to the holder, or no bytes that match its grant arrived. A grant
    /// another holder was given, and one that never was, are answered alike.
    Missing,
}

/// Why uploads were not granted or accepted.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum UploadsError {
    /// A content is larger than the maximum the server accepts.
    TooLarge {
        /// The content's size, in bytes.
        size: u64,
        /// The largest size accepted, in bytes.
        max_size: u64,
    },
    /// One request for grants, or one acceptance, names more uploads than [`ACCEPT_LIMIT`];
    /// carries how many.
    TooMany(usize),
    /// One acceptance names more bytes in all than [`ACCEPT_BYTES`]; carries how many.
    TooManyBytes(u64),
    /// A sweep is removing the content from the store: try again once it has.
    Busy(Address),
    /// No random bytes were to be had for an upload's id.
    Entropy,
    /// The grants or holds failed.
    Holds(ContentHoldsError),
    /// The store's `incoming/` namespace failed.
    Incoming(IncomingUploadsError),
    /// The object store or the marks failed.
    Objects(ObjectStoreError),
}

impl fmt::Display for UploadsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge { size, max_size } => {
                write!(f, "{size} bytes exceed the {max_size} byte maximum")
            }
            Self::TooMany(count) => write!(
                f,
                "{count} uploads exceed the {ACCEPT_LIMIT} one request takes"
            ),
            Self::TooManyBytes(bytes) => write!(
                f,
                "{bytes} bytes exceed the {ACCEPT_BYTES} one acceptance takes"
            ),
            Self::Busy(address) => write!(f, "object {address} is being collected; try again"),
            Self::Entropy => f.write_str("no random bytes were to be had for an upload's id"),
            Self::Holds(error) => write!(f, "{error}"),
            Self::Incoming(error) => write!(f, "{error}"),
            Self::Objects(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for UploadsError {}

impl From<ContentHoldsError> for UploadsError {
    fn from(error: ContentHoldsError) -> Self {
        Self::Holds(error)
    }
}

impl From<IncomingUploadsError> for UploadsError {
    fn from(error: IncomingUploadsError) -> Self {
        Self::Incoming(error)
    }
}

impl From<ObjectStoreError> for UploadsError {
    fn from(error: ObjectStoreError) -> Self {
        Self::Objects(error)
    }
}
