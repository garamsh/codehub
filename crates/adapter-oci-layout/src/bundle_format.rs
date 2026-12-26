use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Display;
use std::io::Read;
use std::str::FromStr;

use app::domain::organisation::bundle::{
    Blob, BundleKind, Entry, EntryKind, Manifest, Metadata, Refs,
};
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::port::driven::organisation::bundle_format::{BundleFormat, BundleFormatError};
use oci_spec::image::{
    Descriptor, Digest, ImageIndex, ImageIndexBuilder, ImageManifest, ImageManifestBuilder,
    MediaType,
};
use serde::{Deserialize, Serialize};
use time::format_description::well_known::Rfc3339;
use time::macros::format_description;
use time::{OffsetDateTime, PrimitiveDateTime};

const ARTIFACT_TYPE: &str = "application/vnd.garamsh.codehub.bundle.v1";
const CONFIG_TYPE: &str = "application/vnd.garamsh.codehub.bundle.config.v1+json";
const LAYER_TYPE: &str = "application/vnd.garamsh.codehub.bundle.layer.v1.tar+zstd";
/// The annotation naming a manifest in an index.
const REF_NAME: &str = "org.opencontainers.image.ref.name";
const MARKER: &str = r#"{"imageLayoutVersion":"1.0.0"}"#;
const OBJECTS: &str = "objects/";
const CHANGESETS: &str = "changesets/";

/// The bundle format of ADR 0071.
#[derive(Clone, Copy, Debug, Default)]
pub struct OciBundleFormat;

/// The config blob. Unknown fields are ignored, so v1 can gain them.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Config {
    organisation: String,
    repository: String,
    repository_id: u64,
    refs: ConfigRefs,
    base: Option<ConfigRefs>,
    created_at: String,
    codehub_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    installation: Option<String>,
}

/// Each ref a bundle holds, by name, to its changeset's hex address.
#[derive(Serialize, Deserialize)]
struct ConfigRefs {
    #[serde(skip_serializing_if = "Option::is_none")]
    main: Option<String>,
    #[serde(rename = "last-green", skip_serializing_if = "Option::is_none")]
    last_green: Option<String>,
}

fn invalid(failure: impl Display) -> BundleFormatError {
    BundleFormatError::Invalid(failure.to_string())
}

fn hex(address: Address) -> String {
    let text = address.to_string();
    text.strip_prefix("sha256:").unwrap_or(&text).to_owned()
}

fn address(hex: &str) -> Result<Address, BundleFormatError> {
    Address::from_str(&format!("sha256:{hex}")).map_err(invalid)
}

fn config_refs(refs: Refs) -> ConfigRefs {
    ConfigRefs {
        main: refs.main.map(hex),
        last_green: refs.last_green.map(hex),
    }
}

fn refs(refs: &ConfigRefs) -> Result<Refs, BundleFormatError> {
    Ok(Refs {
        main: refs.main.as_deref().map(address).transpose()?,
        last_green: refs.last_green.as_deref().map(address).transpose()?,
    })
}

fn descriptor(media_type: &str, blob: Blob) -> Result<Descriptor, BundleFormatError> {
    let digest = Digest::from_str(&blob.digest.to_string()).map_err(invalid)?;
    Ok(Descriptor::new(
        MediaType::from(media_type),
        blob.size,
        digest,
    ))
}

/// The blob `descriptor` describes, refusing any media type but `expected`.
fn blob(descriptor: &Descriptor, expected: &str) -> Result<Blob, BundleFormatError> {
    known(descriptor.media_type().as_ref(), expected)?;
    Ok(Blob {
        digest: Address::from_str(descriptor.digest().as_ref()).map_err(invalid)?,
        size: descriptor.size(),
    })
}

fn known(media_type: &str, expected: &str) -> Result<(), BundleFormatError> {
    if media_type == expected {
        Ok(())
    } else {
        Err(BundleFormatError::UnknownMediaType(media_type.to_owned()))
    }
}

fn read_index(index: &[u8]) -> Result<ImageIndex, BundleFormatError> {
    ImageIndex::from_reader(index).map_err(invalid)
}

fn write_index(manifests: Vec<Descriptor>) -> Result<Vec<u8>, BundleFormatError> {
    let index = ImageIndexBuilder::default()
        .schema_version(2_u32)
        .media_type(MediaType::ImageIndex)
        .manifests(manifests)
        .build()
        .map_err(invalid)?;
    serde_json::to_vec(&index).map_err(invalid)
}

/// The time `stamp`, as [`BundleFormat::add`] writes it in a bundle's name; `None` where it is
/// not one.
fn stamped(stamp: &str) -> Option<i64> {
    PrimitiveDateTime::parse(
        stamp,
        format_description!("[year][month][day]T[hour][minute][second]Z"),
    )
    .ok()
    .map(|at| at.assume_utc().unix_timestamp())
}

fn ref_name(descriptor: &Descriptor) -> Option<&str> {
    descriptor
        .annotations()
        .as_ref()
        .and_then(|annotations| annotations.get(REF_NAME))
        .map(String::as_str)
}

#[async_trait::async_trait]
impl BundleFormat for OciBundleFormat {
    fn marker(&self) -> Vec<u8> {
        MARKER.as_bytes().to_vec()
    }

    fn layer(&self, entries: &[Entry]) -> Result<Vec<u8>, BundleFormatError> {
        let compressed =
            zstd::Encoder::new(Vec::new(), zstd::DEFAULT_COMPRESSION_LEVEL).map_err(invalid)?;
        let mut archive = tar::Builder::new(compressed);
        for entry in entries {
            let directory = match entry.kind {
                EntryKind::Object => OBJECTS,
                EntryKind::Changeset => CHANGESETS,
            };
            let mut header = tar::Header::new_gnu();
            header.set_size(u64::try_from(entry.bytes.len()).map_err(invalid)?);
            header.set_mode(0o644);
            archive
                .append_data(
                    &mut header,
                    format!("{directory}{}", hex(entry.address)),
                    entry.bytes.as_slice(),
                )
                .map_err(invalid)?;
        }
        archive
            .into_inner()
            .map_err(invalid)?
            .finish()
            .map_err(invalid)
    }

    fn entries(&self, layer: &[u8]) -> Result<Vec<Entry>, BundleFormatError> {
        let mut archive = tar::Archive::new(zstd::Decoder::new(layer).map_err(invalid)?);
        let mut entries = Vec::new();
        for entry in archive.entries().map_err(invalid)? {
            let mut entry = entry.map_err(invalid)?;
            let path = String::from_utf8(entry.path_bytes().into_owned()).map_err(invalid)?;
            let (kind, name) = if let Some(name) = path.strip_prefix(OBJECTS) {
                (EntryKind::Object, name)
            } else if let Some(name) = path.strip_prefix(CHANGESETS) {
                (EntryKind::Changeset, name)
            } else {
                return Err(invalid(format!("unknown layer entry {path:?}")));
            };
            let address = address(name)?;
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).map_err(invalid)?;
            entries.push(Entry {
                kind,
                address,
                bytes,
            });
        }
        Ok(entries)
    }

    fn metadata(&self, metadata: &Metadata) -> Result<Vec<u8>, BundleFormatError> {
        let created_at = OffsetDateTime::from_unix_timestamp(metadata.created_at)
            .map_err(invalid)?
            .format(&Rfc3339)
            .map_err(invalid)?;
        serde_json::to_vec(&Config {
            organisation: metadata.organisation.clone(),
            repository: metadata.repository.clone(),
            repository_id: metadata.repository_id.value(),
            refs: config_refs(metadata.refs),
            base: metadata.base.map(config_refs),
            created_at,
            codehub_version: metadata.codehub_version.clone(),
            installation: metadata.installation.clone(),
        })
        .map_err(invalid)
    }

    fn read_metadata(&self, blob: &[u8]) -> Result<Metadata, BundleFormatError> {
        let config: Config = serde_json::from_slice(blob).map_err(invalid)?;
        Ok(Metadata {
            refs: refs(&config.refs)?,
            base: config.base.as_ref().map(refs).transpose()?,
            created_at: OffsetDateTime::parse(&config.created_at, &Rfc3339)
                .map_err(invalid)?
                .unix_timestamp(),
            organisation: config.organisation,
            repository: config.repository,
            repository_id: RepositoryId::new(config.repository_id),
            codehub_version: config.codehub_version,
            installation: config.installation,
        })
    }

    fn manifest(&self, manifest: &Manifest) -> Result<Vec<u8>, BundleFormatError> {
        let layers = manifest
            .layers
            .iter()
            .map(|layer| descriptor(LAYER_TYPE, *layer))
            .collect::<Result<Vec<_>, _>>()?;
        let image = ImageManifestBuilder::default()
            .schema_version(2_u32)
            .media_type(MediaType::ImageManifest)
            .artifact_type(MediaType::from(ARTIFACT_TYPE))
            .config(descriptor(CONFIG_TYPE, manifest.metadata)?)
            .layers(layers)
            .build()
            .map_err(invalid)?;
        serde_json::to_vec(&image).map_err(invalid)
    }

    fn read_manifest(&self, bytes: &[u8]) -> Result<Manifest, BundleFormatError> {
        let image = ImageManifest::from_reader(bytes).map_err(invalid)?;
        let artifact_type = image
            .artifact_type()
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default();
        known(&artifact_type, ARTIFACT_TYPE)?;
        Ok(Manifest {
            metadata: blob(image.config(), CONFIG_TYPE)?,
            layers: image
                .layers()
                .iter()
                .map(|layer| blob(layer, LAYER_TYPE))
                .collect::<Result<Vec<_>, _>>()?,
        })
    }

    fn add(
        &self,
        index: Option<&[u8]>,
        manifest: Blob,
        kind: BundleKind,
        created_at: i64,
    ) -> Result<Vec<u8>, BundleFormatError> {
        let stamp = OffsetDateTime::from_unix_timestamp(created_at)
            .map_err(invalid)?
            .format(format_description!(
                "[year][month][day]T[hour][minute][second]Z"
            ))
            .map_err(invalid)?;
        let name = match kind {
            BundleKind::Export => format!("export-{stamp}"),
            BundleKind::Backup => format!("backup-{stamp}"),
        };
        let mut manifests = match index {
            Some(index) => read_index(index)?.manifests().clone(),
            None => Vec::new(),
        };
        // A name names one manifest: a second bundle of a kind within the second replaces the
        // first.
        manifests.retain(|held| ref_name(held) != Some(&name));
        let mut added = descriptor(MediaType::ImageManifest.as_ref(), manifest)?;
        added.set_artifact_type(Some(MediaType::from(ARTIFACT_TYPE)));
        added.set_annotations(Some(HashMap::from([(REF_NAME.to_owned(), name)])));
        manifests.push(added);
        write_index(manifests)
    }

    fn bundles(&self, index: &[u8]) -> Result<Vec<Blob>, BundleFormatError> {
        read_index(index)?
            .manifests()
            .iter()
            .map(|held| blob(held, MediaType::ImageManifest.as_ref()))
            .collect()
    }

    fn exports(&self, index: &[u8]) -> Result<BTreeSet<Address>, BundleFormatError> {
        read_index(index)?
            .manifests()
            .iter()
            .filter(|held| ref_name(held).is_some_and(|name| name.starts_with("export-")))
            .map(|held| blob(held, MediaType::ImageManifest.as_ref()).map(|found| found.digest))
            .collect()
    }

    fn created(&self, index: &[u8]) -> Result<BTreeMap<Address, i64>, BundleFormatError> {
        let mut created = BTreeMap::new();
        for held in read_index(index)?.manifests() {
            let stamp = ref_name(held).and_then(|name| {
                name.strip_prefix("backup-")
                    .or_else(|| name.strip_prefix("export-"))
            });
            let Some(at) = stamp.and_then(stamped) else {
                continue;
            };
            created.insert(blob(held, MediaType::ImageManifest.as_ref())?.digest, at);
        }
        Ok(created)
    }

    fn without(
        &self,
        index: &[u8],
        removed: &BTreeSet<Address>,
    ) -> Result<Vec<u8>, BundleFormatError> {
        let mut manifests = read_index(index)?.manifests().clone();
        let mut kept = Vec::with_capacity(manifests.len());
        for held in manifests.drain(..) {
            let digest = blob(&held, MediaType::ImageManifest.as_ref())?.digest;
            if !removed.contains(&digest) {
                kept.push(held);
            }
        }
        write_index(kept)
    }

    fn bundle(&self, index: &[u8], name: Option<&str>) -> Result<Option<Blob>, BundleFormatError> {
        let index = read_index(index)?;
        let found = match name {
            Some(name) => index
                .manifests()
                .iter()
                .find(|held| ref_name(held) == Some(name)),
            None => index.manifests().last(),
        };
        found
            .map(|found| blob(found, MediaType::ImageManifest.as_ref()))
            .transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(kind: EntryKind, bytes: &[u8]) -> Entry {
        Entry {
            kind,
            address: Address::of(bytes),
            bytes: bytes.to_vec(),
        }
    }

    fn metadata() -> Metadata {
        Metadata {
            organisation: "acme".to_owned(),
            repository: "widgets".to_owned(),
            repository_id: RepositoryId::new(7),
            refs: Refs {
                main: Some(Address::of(b"main")),
                last_green: None,
            },
            base: None,
            created_at: 1_700_000_000,
            codehub_version: "0.0.0".to_owned(),
            installation: Some("installation".to_owned()),
        }
    }

    #[test]
    fn the_index_gives_each_bundle_the_time_it_was_added_at() {
        let backup = Blob::of(b"backup");
        let export = Blob::of(b"export");
        let index = OciBundleFormat
            .add(None, backup, BundleKind::Backup, 1_700_000_000)
            .unwrap();
        let index = OciBundleFormat
            .add(Some(&index), export, BundleKind::Export, 1_700_000_061)
            .unwrap();

        let created = OciBundleFormat.created(&index).unwrap();

        assert_eq!(
            created,
            BTreeMap::from([
                (backup.digest, 1_700_000_000),
                (export.digest, 1_700_000_061)
            ])
        );
    }

    #[test]
    fn a_layer_returns_its_entries_in_the_order_written() {
        let entries = [
            entry(EntryKind::Object, b"object"),
            entry(EntryKind::Changeset, b"changeset"),
        ];
        let layer = OciBundleFormat.layer(&entries).unwrap();
        assert_eq!(OciBundleFormat.entries(&layer).unwrap(), entries);
    }

    #[test]
    fn metadata_with_an_unknown_field_is_read() {
        let written = OciBundleFormat.metadata(&metadata()).unwrap();
        let mut json: serde_json::Value = serde_json::from_slice(&written).unwrap();
        json.as_object_mut()
            .unwrap()
            .insert("added".to_owned(), serde_json::json!(true));
        let read = OciBundleFormat
            .read_metadata(&serde_json::to_vec(&json).unwrap())
            .unwrap();
        assert_eq!(read, metadata());
    }

    #[test]
    fn refuses_a_config_media_type_it_does_not_know() {
        let manifest = OciBundleFormat
            .manifest(&Manifest {
                metadata: Blob::of(b"config"),
                layers: vec![Blob::of(b"layer")],
            })
            .unwrap();
        let newer = String::from_utf8(manifest)
            .unwrap()
            .replace("config.v1+json", "config.v2+json");
        assert!(matches!(
            OciBundleFormat.read_manifest(newer.as_bytes()),
            Err(BundleFormatError::UnknownMediaType(_))
        ));
    }

    #[test]
    fn names_a_bundle_by_its_kind_and_time_and_finds_it_as_the_newest() {
        let first = Blob::of(b"first");
        let second = Blob::of(b"second");
        let index = OciBundleFormat
            .add(None, first, BundleKind::Export, 0)
            .unwrap();
        let index = OciBundleFormat
            .add(Some(&index), second, BundleKind::Backup, 1)
            .unwrap();
        let named = |name| OciBundleFormat.bundle(&index, name).unwrap();
        assert_eq!(named(None), Some(second));
        assert_eq!(named(Some("export-19700101T000000Z")), Some(first));
        assert_eq!(named(Some("backup-19700101T000001Z")), Some(second));
        assert_eq!(named(Some("export-19700101T000001Z")), None);
    }

    #[test]
    fn tells_the_exports_of_an_index_from_its_backups() {
        let exported = Blob::of(b"exported");
        let backed_up = Blob::of(b"backed up");
        let index = OciBundleFormat
            .add(None, exported, BundleKind::Export, 0)
            .unwrap();
        let index = OciBundleFormat
            .add(Some(&index), backed_up, BundleKind::Backup, 1)
            .unwrap();
        assert_eq!(
            OciBundleFormat.exports(&index).unwrap(),
            BTreeSet::from([exported.digest])
        );
    }

    #[test]
    fn metadata_keeps_its_installation_and_reads_without_one() {
        let kept = metadata();
        let read = OciBundleFormat
            .read_metadata(&OciBundleFormat.metadata(&kept).unwrap())
            .unwrap();
        assert_eq!(read, kept);
        let exported = Metadata {
            installation: None,
            ..metadata()
        };
        let bytes = OciBundleFormat.metadata(&exported).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("installation"));
        assert_eq!(OciBundleFormat.read_metadata(&bytes).unwrap(), exported);
    }

    #[test]
    fn lists_the_bundles_oldest_first_and_removes_the_ones_named() {
        let blobs = [Blob::of(b"a"), Blob::of(b"b"), Blob::of(b"c")];
        let mut index = None;
        for (at, blob) in (0_i64..).zip(blobs) {
            index = Some(
                OciBundleFormat
                    .add(index.as_deref(), blob, BundleKind::Backup, at)
                    .unwrap(),
            );
        }
        let index = index.unwrap();
        assert_eq!(OciBundleFormat.bundles(&index).unwrap(), blobs.to_vec());

        let removed = BTreeSet::from([blobs[0].digest, blobs[2].digest]);
        let left = OciBundleFormat.without(&index, &removed).unwrap();
        assert_eq!(OciBundleFormat.bundles(&left).unwrap(), vec![blobs[1]]);
        assert_eq!(
            OciBundleFormat
                .bundle(&left, Some("backup-19700101T000001Z"))
                .unwrap(),
            Some(blobs[1])
        );
    }
}
