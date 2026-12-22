//! What a claimed job is sent and what it uploads, as the runner's conversation and the job
//! agent's both carry them.

use crate::domain::checks::job::Job;
use crate::domain::checks::job_token::JobToken;
use crate::domain::checks::run::Run;
use crate::domain::source::address::Address;
use crate::domain::source::file::FileKind;
use crate::domain::source::path::Path;
use crate::port::driven::source::object_store::Grant;
use crate::port::driving::source::chunk_download::ChunkDownload;

/// A file a runner wants to upload: the address of its bytes and their size.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Upload {
    /// The address of the file's bytes.
    pub address: Address,
    /// The file's size in bytes.
    pub size: u64,
}

/// A grant to upload the bytes of one file.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct UploadGrant {
    /// The address of the file's bytes.
    pub address: Address,
    /// A grant to upload them.
    pub grant: Grant,
}

/// A job a runner took, and the way to the files of the changeset it runs against.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Claimed {
    /// The job, running.
    pub job: Job,
    /// The job token this claim issued, which only the answer to the claim carries.
    pub token: JobToken,
    /// The files the job is granted: those its `inputs` match at the changeset, the output trees
    /// of the checks it needs and the trees of its cache refs. A file is listed once, at its path
    /// from the repository root; where more than one grant gives a path, the inputs win, then the
    /// outputs, then the caches.
    pub files: Vec<ClaimedFile>,
}

/// A run a runner took, and the files it is sent.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ClaimedRun {
    /// The run, running.
    pub run: Run,
    /// The job token this claim issued, which only the answer to the claim carries.
    pub token: JobToken,
    /// The workspace files sent with the run, each at its path from the repository root.
    pub files: Vec<ClaimedFile>,
    /// The run's cache paths, each with the files of its workspace cache ref's tree.
    pub caches: Vec<ClaimedCache>,
}

/// A cache path of a run and the files of the tree its cache ref held when the run started.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ClaimedCache {
    /// The cache path, from the repository root.
    pub path: Path,
    /// The files of the tree, each at its path under the cache path.
    pub files: Vec<ClaimedFile>,
}

/// One file a runner may download.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ClaimedFile {
    /// Where the file is in the tree.
    pub path: Path,
    /// The file's mode.
    pub kind: FileKind,
    /// Whether the file is stored as chunks (ADR 0082).
    pub chunked: bool,
    /// The address of the file's bytes, or of its chunk list, which a runner checks what it
    /// downloads against.
    pub address: Address,
    /// The file's size in bytes.
    pub size: u64,
    /// A grant to download the object at `address`.
    pub download: Grant,
    /// The chunks of a chunked file, in file order.
    pub chunks: Vec<ChunkDownload>,
}
