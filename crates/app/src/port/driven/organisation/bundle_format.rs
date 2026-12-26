//! The bundle format: how a bundle's layers, metadata, manifest and index are written as bytes
//! and read back (ADR 0071). The format itself is the adapter's.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::domain::organisation::bundle::{Blob, BundleKind, Entry, Manifest, Metadata};
use crate::domain::store::address::Address;

/// Encodes and decodes the files of a bundle layout.
#[async_trait::async_trait]
pub trait BundleFormat: Send + Sync {
    /// The content of the file that marks a layout.
    fn marker(&self) -> Vec<u8>;

    /// A layer holding `entries` in the order given.
    ///
    /// # Errors
    ///
    /// [`BundleFormatError::Invalid`] where the entries cannot be written.
    fn layer(&self, entries: &[Entry]) -> Result<Vec<u8>, BundleFormatError>;

    /// The entries of `layer`, in its order. Their bytes are not checked against their names.
    ///
    /// # Errors
    ///
    /// [`BundleFormatError::Invalid`] where `layer` is not a layer.
    fn entries(&self, layer: &[u8]) -> Result<Vec<Entry>, BundleFormatError>;

    /// The metadata's blob.
    ///
    /// # Errors
    ///
    /// [`BundleFormatError::Invalid`] where `metadata` cannot be written.
    fn metadata(&self, metadata: &Metadata) -> Result<Vec<u8>, BundleFormatError>;

    /// The metadata `blob` holds; a field this version does not know is ignored.
    ///
    /// # Errors
    ///
    /// [`BundleFormatError::Invalid`] where `blob` is not metadata.
    fn read_metadata(&self, blob: &[u8]) -> Result<Metadata, BundleFormatError>;

    /// The manifest's blob.
    ///
    /// # Errors
    ///
    /// [`BundleFormatError::Invalid`] where `manifest` cannot be written.
    fn manifest(&self, manifest: &Manifest) -> Result<Vec<u8>, BundleFormatError>;

    /// The manifest `blob` holds.
    ///
    /// # Errors
    ///
    /// [`BundleFormatError::UnknownMediaType`] where the bundle, its metadata or a layer has a
    /// media type this version does not know, and [`BundleFormatError::Invalid`] where `blob` is
    /// not a manifest.
    fn read_manifest(&self, blob: &[u8]) -> Result<Manifest, BundleFormatError>;

    /// `index`, or an empty one, with `manifest` added as the newest bundle under the name of a
    /// bundle of `kind` made at `created_at`.
    ///
    /// # Errors
    ///
    /// [`BundleFormatError::Invalid`] where `index` is not an index.
    fn add(
        &self,
        index: Option<&[u8]>,
        manifest: Blob,
        kind: BundleKind,
        created_at: i64,
    ) -> Result<Vec<u8>, BundleFormatError>;

    /// The manifests of the bundles `index` names, the oldest first.
    ///
    /// # Errors
    ///
    /// [`BundleFormatError::Invalid`] where `index` is not an index.
    fn bundles(&self, index: &[u8]) -> Result<Vec<Blob>, BundleFormatError>;

    /// The manifests of `index` an operator exported, by digest: a prune never removes them.
    ///
    /// # Errors
    ///
    /// [`BundleFormatError`] where `index` is not an index of this format.
    fn exports(&self, index: &[u8]) -> Result<BTreeSet<Address>, BundleFormatError>;

    /// When `index` says each bundle was made, in seconds since 1970-01-01T00:00:00Z, by the
    /// digest of its manifest: the time the index names it by, to the second. A bundle whose name
    /// gives no time is not listed.
    ///
    /// # Errors
    ///
    /// [`BundleFormatError::Invalid`] where `index` is not an index.
    fn created(&self, index: &[u8]) -> Result<BTreeMap<Address, i64>, BundleFormatError>;

    /// `index` without the bundles whose manifest is one of `removed`.
    ///
    /// # Errors
    ///
    /// [`BundleFormatError::Invalid`] where `index` is not an index.
    fn without(
        &self,
        index: &[u8],
        removed: &BTreeSet<Address>,
    ) -> Result<Vec<u8>, BundleFormatError>;

    /// The manifest of the bundle `index` names `name`, or of its newest bundle where `name` is
    /// `None`; `None` where it holds no such bundle.
    ///
    /// # Errors
    ///
    /// [`BundleFormatError::Invalid`] where `index` is not an index.
    fn bundle(&self, index: &[u8], name: Option<&str>) -> Result<Option<Blob>, BundleFormatError>;
}

/// Why bytes are not read or written as a bundle's.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum BundleFormatError {
    /// A media type this version does not know; carries it.
    UnknownMediaType(String),
    /// The bytes or the value are not valid; carries a description.
    Invalid(String),
}

impl fmt::Display for BundleFormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownMediaType(media_type) => {
                write!(f, "unknown media type {media_type:?}")
            }
            Self::Invalid(description) => write!(f, "not a valid bundle: {description}"),
        }
    }
}

impl std::error::Error for BundleFormatError {}
