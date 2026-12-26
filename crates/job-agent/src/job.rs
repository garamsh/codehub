//! A job as its agent holds it: what the job API describes, and what running it leaves.

use std::borrow::Cow;
use std::fmt;
use std::io;
use std::path::{Component, Path};
use std::str::FromStr;

use chunking::{ChunkList, WHOLE_FILE_MAX};
pub use object_cache::{Address, AddressError};
use sha2::{Digest, Sha256};

use crate::identity::IdentityFile;

/// Names a job on the server.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct JobId(u64);

impl JobId {
    /// The job the server numbers `value`.
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// The server's number.
    #[must_use]
    pub const fn value(self) -> u64 {
        self.0
    }
}

impl fmt::Display for JobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// How a file is fetched: a URL and the headers its grant requires.
#[derive(Clone, Debug)]
pub struct Download {
    /// Where to `GET` the bytes.
    pub url: String,
    /// The headers to send with the request.
    pub headers: Vec<(String, String)>,
}

/// Why text is not a relative path.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct RelativePathError;

impl fmt::Display for RelativePathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a file path is not empty, not absolute, and has only normal components")
    }
}

impl std::error::Error for RelativePathError {}

/// A path that stays inside the directory it is joined to: not empty, not absolute, made of
/// normal components only.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RelativePath(String);

impl RelativePath {
    /// The path as a [`Path`], to join to a directory.
    #[must_use]
    pub fn as_path(&self) -> &Path {
        Path::new(&self.0)
    }
}

impl fmt::Display for RelativePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for RelativePath {
    type Err = RelativePathError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.is_empty()
            || !Path::new(text)
                .components()
                .all(|component| matches!(component, Component::Normal(_)))
        {
            return Err(RelativePathError);
        }
        Ok(Self(text.to_owned()))
    }
}

/// One file of the changeset a job checks.
#[derive(Clone, Debug)]
pub struct JobFile {
    /// Where the file sits in the tree, `/`-separated.
    pub path: RelativePath,
    /// What its bytes hash to, or its chunk list's where it is chunked.
    pub address: Address,
    /// Whether it is written executable.
    pub executable: bool,
    /// Whether it is a symbolic link (ADR 0107), whose target is the object at `address`.
    pub symlink: bool,
    /// How to fetch the object at `address`.
    pub download: Download,
    /// Whether that object is a chunk list (ADR 0082), the file being its chunks.
    pub chunked: bool,
    /// The chunks to fetch, in list order; none for a file stored whole.
    pub chunks: Vec<JobChunk>,
}

/// One chunk of a chunked file a job is sent.
#[derive(Clone, Debug)]
pub struct JobChunk {
    /// What its bytes hash to.
    pub address: Address,
    /// How to fetch it.
    pub download: Download,
}

/// A file a command left under a path its check declares as an output or a cache.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ProducedFile {
    /// Where the file sits in the tree, `/`-separated.
    pub path: RelativePath,
    /// Its content address: its bytes', or its chunk list's.
    pub address: Address,
    /// Whether it is executable.
    pub executable: bool,
    /// Its bytes.
    pub bytes: Vec<u8>,
    /// Its chunk list, where it is stored as chunks (ADR 0082).
    pub list: Option<ChunkList>,
}

impl ProducedFile {
    /// The file of `bytes` at `path`, chunked where it is above the largest stored whole.
    ///
    /// # Errors
    ///
    /// The failure to chunk the bytes.
    pub fn new(path: RelativePath, executable: bool, bytes: Vec<u8>) -> io::Result<Self> {
        let list = if bytes.len() as u64 > WHOLE_FILE_MAX {
            Some(ChunkList::of(bytes.as_slice())?)
        } else {
            None
        };
        let address = list.as_ref().map_or_else(
            || Address::new(Sha256::digest(&bytes).into()),
            |list| Address::new(Sha256::digest(list.encode()).into()),
        );
        Ok(Self {
            path,
            address,
            executable,
            bytes,
            list,
        })
    }

    /// Whether it is stored as chunks.
    #[must_use]
    pub const fn chunked(&self) -> bool {
        self.list.is_some()
    }

    /// The objects the file is stored as, with their bytes: itself, or its chunks and then
    /// their list.
    #[must_use]
    pub fn objects(&self) -> Vec<(Address, Cow<'_, [u8]>)> {
        let Some(list) = &self.list else {
            return vec![(self.address, Cow::Borrowed(self.bytes.as_slice()))];
        };
        let mut rest = self.bytes.as_slice();
        let mut objects: Vec<(Address, Cow<'_, [u8]>)> = Vec::new();
        for chunk in list.chunks() {
            let length = usize::try_from(chunk.length).unwrap_or(usize::MAX);
            let (bytes, tail) = rest.split_at(rest.len().min(length));
            objects.push((Address::new(chunk.digest), Cow::Borrowed(bytes)));
            rest = tail;
        }
        objects.push((self.address, Cow::Owned(list.encode())));
        objects
    }
}

/// The files a command left under the paths its check declares as outputs and as caches.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Produced {
    /// The files under the check's outputs.
    pub outputs: Vec<ProducedFile>,
    /// The files under the check's caches.
    pub caches: Vec<ProducedFile>,
}

/// A standard stream a run's command wrote: the last 64 MiB of it at most.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Stream {
    /// What its bytes hash to.
    pub address: Address,
    /// Its bytes.
    pub bytes: Vec<u8>,
    /// Whether the start of the stream was dropped at the bound.
    pub cut: bool,
}

impl Stream {
    /// The stream of `bytes`, cut or not.
    #[must_use]
    pub fn new(bytes: Vec<u8>, cut: bool) -> Self {
        Self {
            address: Address::new(Sha256::digest(&bytes).into()),
            bytes,
            cut,
        }
    }
}

/// A path of a run's workspace the command changed.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Change {
    /// The path holds a regular file whose content or executable bit differs from what was
    /// sent, or which was added.
    Written(ProducedFile),
    /// The path was sent and is gone.
    Deleted(RelativePath),
}

/// What a run's command left in its directory, apart from the files under outputs and caches.
#[derive(Clone, PartialEq, Eq, Default, Debug)]
pub struct RunOutcome {
    /// What it wrote to standard output.
    pub stdout: Option<Stream>,
    /// What it wrote to standard error.
    pub stderr: Option<Stream>,
    /// The sent and `add` paths it changed.
    pub changes: Vec<Change>,
    /// The sent and `add` paths that hold something other than a regular file.
    pub refused: Vec<String>,
}

/// A cache path of a run and the files of its cache ref's tree.
#[derive(Clone, Debug)]
pub struct RunCache {
    /// The cache path, from the repository root.
    pub path: RelativePath,
    /// The tree's files, each at its path under the cache path.
    pub files: Vec<JobFile>,
}

/// What a run's job has beyond a check's.
#[derive(Clone, Debug)]
pub struct RunWork {
    /// The paths where the run's changes may add files.
    pub add: Vec<RelativePath>,
    /// The workspace's cache refs, by cache path.
    pub caches: Vec<RunCache>,
}

/// A trusted job's repository's secrets, each passed to the command as the environment variable
/// of its name (ADR 0095). Its `Debug` shows the names alone, and no value reaches the report:
/// each is masked out of the output's tail.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Secrets(Vec<(String, String)>);

impl Secrets {
    /// `secrets`, each a name and a value.
    #[must_use]
    pub const fn new(secrets: Vec<(String, String)>) -> Self {
        Self(secrets)
    }

    /// Each name with its value.
    pub fn variables(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
    }

    /// The values, longest first, so that a value holding another is masked whole.
    #[must_use]
    pub fn values(&self) -> Vec<&str> {
        let mut values: Vec<&str> = self.0.iter().map(|(_, value)| value.as_str()).collect();
        values.sort_by_key(|value| std::cmp::Reverse(value.len()));
        values
    }
}

impl std::fmt::Debug for Secrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.0.iter().map(|(name, _)| name))
            .finish()
    }
}

/// A job as the job API describes it.
///
/// A run's job fills the check fields as far as they mean the same: `outputs` and `caches` are
/// the run's output and cache paths, and `files` the workspace's files.
#[derive(Clone, Debug)]
pub struct Job {
    /// Names the job.
    pub id: JobId,
    /// The command's `CODEHUB_*` variables, the whole of them.
    pub env: Vec<(String, String)>,
    /// The paths the job declares as outputs, from the repository root.
    pub outputs: Vec<RelativePath>,
    /// The paths the job declares as caches, from the repository root.
    pub caches: Vec<RelativePath>,
    /// The command to run under `/bin/sh -c`.
    pub command: String,
    /// The files the command starts with.
    pub files: Vec<JobFile>,
    /// What makes the job a run's.
    pub run: Option<RunWork>,
    /// The repository's secrets, which a trusted job is handed and no other.
    pub secrets: Secrets,
    /// The file of a check's job's identity token, where the job API issued one.
    pub identity: Option<IdentityFile>,
}

/// Why the agent was told to stop its job.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StopReason {
    /// The environment is being stopped, for a cancel or a timeout the runner was told of.
    Stopped,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_round_trips_through_its_text() {
        let text = format!("sha256:{}", "0123456789abcdef".repeat(4));
        let address: Address = text.parse().unwrap();
        assert_eq!(address.to_string(), text);
    }

    #[test]
    fn a_relative_path_stays_inside_its_directory() {
        for text in ["../escape", "/abs", "", "a/../../b", "./a"] {
            assert!(text.parse::<RelativePath>().is_err(), "{text:?}");
        }
        for text in ["a", "a/b", ".codehub/checks.toml"] {
            assert_eq!(text.parse::<RelativePath>().unwrap().to_string(), text);
        }
    }

    #[test]
    fn refuses_text_that_is_not_an_address() {
        let hex = "0".repeat(64);
        for text in [
            hex.clone(),
            format!("sha1:{hex}"),
            format!("sha256:{}", "0".repeat(63)),
            format!("sha256:{}", "A".repeat(64)),
            format!("sha256:{}", "g".repeat(64)),
        ] {
            assert!(text.parse::<Address>().is_err(), "{text}");
        }
        assert!(format!("sha256:{hex}").parse::<Address>().is_ok());
    }
}
