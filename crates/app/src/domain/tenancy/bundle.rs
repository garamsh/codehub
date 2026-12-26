//! A repository bundle: what one export or backup of a repository holds (ADR 0071).

use super::repository::RepositoryId;
use crate::domain::source::address::Address;

/// The most a layer's entries hold before compression, in bytes; an object larger than this takes
/// a layer of its own.
pub const LAYER_LIMIT: u64 = 1024 * 1024 * 1024;

/// One entry of a layer, named by the address its bytes must have.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Entry {
    /// What the bytes are.
    pub kind: EntryKind,
    /// The address the entry is named by.
    pub address: Address,
    /// An object's bytes, or a changeset's encoding.
    pub bytes: Vec<u8>,
}

impl Entry {
    /// Whether the bytes have the address the entry is named by.
    #[must_use]
    pub fn is_intact(&self) -> bool {
        Address::of(&self.bytes) == self.address
    }
}

/// What the bytes of an [`Entry`] are.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EntryKind {
    /// An object a changeset names.
    Object,
    /// A changeset's encoding.
    Changeset,
}

/// The refs a bundle holds, each where the repository had it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Refs {
    /// `main`; `None` for a repository nothing has landed in.
    pub main: Option<Address>,
    /// `last-green`.
    pub last_green: Option<Address>,
}

/// A bundle's metadata.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Metadata {
    /// The source organisation's name.
    pub organisation: String,
    /// The source repository's name.
    pub repository: String,
    /// The source repository's identifier, which an importer does not reuse.
    pub repository_id: RepositoryId,
    /// The refs the bundle holds.
    pub refs: Refs,
    /// The refs of the bundle this one is an increment of; `None` for a full bundle.
    pub base: Option<Refs>,
    /// When the bundle was made, in seconds since 1970-01-01T00:00:00Z.
    pub created_at: i64,
    /// The version of codehub that made it.
    pub codehub_version: String,
    /// The installation whose backup it is: the value its database keeps for itself, so that a
    /// new installation writing to the same destination never takes an old one's layouts for its
    /// own. `None` for an export, which no installation prunes.
    pub installation: Option<String>,
}

/// What a bundle was made by, which its name in the layout says.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BundleKind {
    /// An operator's export.
    Export,
    /// A backup, scheduled or on demand.
    Backup,
}

/// A blob of a bundle's layout: its digest and size.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Blob {
    /// The SHA-256 of the blob's bytes.
    pub digest: Address,
    /// Its length in bytes.
    pub size: u64,
}

impl Blob {
    /// The description of `bytes`.
    #[must_use]
    pub fn of(bytes: &[u8]) -> Self {
        Self {
            digest: Address::of(bytes),
            size: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
        }
    }
}

/// The blobs one bundle is made of: its metadata and its layers, in the order they are applied.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Manifest {
    /// The blob holding the [`Metadata`].
    pub metadata: Blob,
    /// The layer blobs.
    pub layers: Vec<Blob>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_is_intact_only_under_the_address_of_its_bytes() {
        let mut entry = Entry {
            kind: EntryKind::Object,
            address: Address::of(b"content"),
            bytes: b"content".to_vec(),
        };
        assert!(entry.is_intact());
        entry.bytes = b"tampered".to_vec();
        assert!(!entry.is_intact());
    }

    #[test]
    fn a_layer_holds_up_to_1_gib_as_adr_0071_sets() {
        assert_eq!(LAYER_LIMIT, 1 << 30);
    }
}
