//! The body of a request to publish, read as the fields the registry uses and no others, so that
//! reading a hostile body takes little more than the body itself:
//!
//! - JSON of many small values takes many times its size as a value tree, so nothing of the body
//!   becomes one but the manifest, which is bounded first. Every other field is skipped.
//! - A typed read that meets another type quotes the value in its error, several times its size
//!   for some bytes. Every field is therefore taken as the text it is written in, and read only
//!   once that text begins as its type does.
//! - A string written with an escape is copied to be read, so only a short one is.

use std::borrow::Cow;
use std::fmt;
use std::marker::PhantomData;

use app::domain::registry::package::{DistTag, PackageName, PackageVersion, TarballDigest};
use app::port::driving::registry::packages::Publication;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::de::{Deserialize, Deserializer, IgnoredAny, MapAccess, Visitor};
use serde_json::value::RawValue;
use serde_json::{Map, Value};

use crate::problem::Problem;

/// The largest manifest of a published version, in bytes as sent. It is stored, and every read of
/// the package carries it; npm puts the package's README in it.
const MANIFEST_LIMIT: usize = 1 << 20;

/// The most dist-tags one publication may name.
const TAGS_LIMIT: usize = 16;

/// The longest string written with an escape that is read, in bytes unescaped: longer than any
/// name, version or dist-tag.
const ESCAPED_LIMIT: usize = 256;

#[derive(serde::Deserialize)]
struct Body<'a> {
    #[serde(borrow)]
    name: Option<&'a RawValue>,
    #[serde(borrow, rename = "dist-tags")]
    dist_tags: Option<&'a RawValue>,
    #[serde(borrow)]
    versions: Option<&'a RawValue>,
    #[serde(borrow, rename = "_attachments")]
    attachments: Option<&'a RawValue>,
}

#[derive(serde::Deserialize)]
struct Attachment<'a> {
    #[serde(borrow)]
    data: Option<&'a RawValue>,
    #[serde(borrow)]
    length: Option<&'a RawValue>,
}

/// A string, borrowed from the body where it is written without an escape. One with an escape
/// and longer than [`ESCAPED_LIMIT`] reads as empty, which names nothing.
struct Text<'a>(Cow<'a, str>);

impl<'de: 'a, 'a> Deserialize<'de> for Text<'a> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Read<'a>(PhantomData<&'a ()>);

        impl<'de: 'a, 'a> Visitor<'de> for Read<'a> {
            type Value = Text<'a>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a string")
            }

            fn visit_borrowed_str<E>(self, text: &'de str) -> Result<Self::Value, E> {
                Ok(Text(Cow::Borrowed(text)))
            }

            fn visit_str<E>(self, text: &str) -> Result<Self::Value, E> {
                Ok(Text(if text.len() > ESCAPED_LIMIT {
                    Cow::Borrowed("")
                } else {
                    Cow::Owned(text.to_owned())
                }))
            }
        }

        deserializer.deserialize_str(Read(PhantomData))
    }
}

/// `raw` read as a `T`, where its text begins with `opening`, as every `T` does.
fn read<'a, T: Deserialize<'a>>(raw: &'a RawValue, opening: char) -> Option<T> {
    let text = raw.get();
    text.starts_with(opening)
        .then(|| serde_json::from_str(text).ok())
        .flatten()
}

/// The characters of `raw`, a string written without an escape, as they stand in the body.
fn unescaped(raw: &RawValue) -> Option<&str> {
    raw.get()
        .strip_prefix('"')?
        .strip_suffix('"')
        .filter(|text| !text.contains('\\'))
}

/// The first `N` entries of an object, and whether it holds more; the rest are not kept.
struct First<'a, T, const N: usize> {
    entries: Vec<(Cow<'a, str>, T)>,
    more: bool,
}

impl<'de: 'a, 'a, T: Deserialize<'de>, const N: usize> Deserialize<'de> for First<'a, T, N> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Entries<'a, T, const N: usize>(PhantomData<(&'a (), T)>);

        impl<'de: 'a, 'a, T: Deserialize<'de>, const N: usize> Visitor<'de> for Entries<'a, T, N> {
            type Value = First<'a, T, N>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut entries = Vec::new();
                while entries.len() < N {
                    let Some(key) = map.next_key::<Text<'a>>()? else {
                        return Ok(First {
                            entries,
                            more: false,
                        });
                    };
                    entries.push((key.0, map.next_value()?));
                }
                let mut more = false;
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {
                    more = true;
                }
                Ok(First { entries, more })
            }
        }

        deserializer.deserialize_map(Entries(PhantomData))
    }
}

impl<T, const N: usize> First<'_, T, N> {
    /// The one entry of an object that holds exactly one.
    fn only(mut self) -> Option<(String, T)> {
        if self.more || self.entries.len() != 1 {
            return None;
        }
        self.entries
            .pop()
            .map(|(key, value)| (key.into_owned(), value))
    }
}

/// The publication `bytes` carry of one version of `name`: npm sends the version's manifest, the
/// dist-tags to point at it, and its tarball as the one attachment.
pub(super) fn parse(name: &PackageName, bytes: &[u8]) -> Result<Publication, Problem> {
    let bad = |detail: &str| Problem::bad_request(detail).for_npm();
    let not_publication = || bad("the body is not a publication as a JSON object");
    if bytes.trim_ascii_start().first() != Some(&b'{') {
        return Err(not_publication());
    }
    let body: Body<'_> = serde_json::from_slice(bytes).map_err(|_| not_publication())?;
    let package = name.to_string();
    if body
        .name
        .and_then(|name| read::<Text<'_>>(name, '"'))
        .is_none_or(|named| named.0 != package.as_str())
    {
        return Err(bad("the body names another package than the path"));
    }
    let attachments = body
        .attachments
        .and_then(|attachments| read::<First<'_, &RawValue, 1>>(attachments, '{'))
        .filter(|attachments| !attachments.entries.is_empty())
        .ok_or_else(|| {
            Problem::method_not_allowed(
                "a published version is not changed: this registry neither deprecates nor \
                 unpublishes; publish a new version",
            )
            .for_npm()
        })?;
    let (version, manifest) = body
        .versions
        .and_then(|versions| read::<First<'_, &RawValue, 1>>(versions, '{'))
        .and_then(First::only)
        .ok_or_else(|| bad("a publication carries one version"))?;
    let version: PackageVersion = version
        .parse()
        .map_err(|error| Problem::bad_request(format!("{error}")).for_npm())?;
    if manifest.get().len() > MANIFEST_LIMIT {
        return Err(Problem::manifest_too_large(MANIFEST_LIMIT).for_npm());
    }
    let mut manifest: Map<String, Value> = serde_json::from_str(manifest.get())
        .map_err(|_| bad("the version's manifest is not an object"))?;
    if manifest.get("name").and_then(Value::as_str) != Some(package.as_str())
        || manifest.get("version").and_then(Value::as_str) != Some(version.as_str())
    {
        return Err(bad("the manifest names another package or version"));
    }
    let (_, attachment) = attachments
        .only()
        .ok_or_else(|| bad("a publication carries one tarball"))?;
    let attachment: Attachment<'_> =
        read(attachment, '{').ok_or_else(|| bad("the attachment is not an object"))?;
    // Base64 needs no escape, and a copy to remove one would be as large as the body.
    let tarball = attachment
        .data
        .and_then(unescaped)
        .and_then(|data| STANDARD.decode(data).ok())
        .ok_or_else(|| bad("the tarball is not base64"))?;
    if attachment
        .length
        .is_some_and(|length| length.get().parse::<u64>().ok() != u64::try_from(tarball.len()).ok())
    {
        return Err(bad("the tarball is not as long as the publication states"));
    }
    let dist = manifest.remove("dist");
    let integrity = dist
        .as_ref()
        .and_then(|dist| dist.get("integrity"))
        .and_then(Value::as_str)
        .and_then(|integrity| {
            integrity
                .split_whitespace()
                .find_map(|hash| hash.strip_prefix("sha512-"))
        })
        .and_then(|encoded| STANDARD.decode(encoded).ok())
        .and_then(|bytes| <[u8; 64]>::try_from(bytes).ok())
        .map(TarballDigest::from_bytes);
    let repository_url = match manifest.get("repository") {
        Some(Value::String(url)) => Some(url.clone()),
        Some(Value::Object(repository)) => repository
            .get("url")
            .and_then(Value::as_str)
            .map(str::to_owned),
        Some(_) | None => None,
    };
    let mut tags = Vec::new();
    if let Some(named) = body.dist_tags {
        let named: First<'_, &RawValue, TAGS_LIMIT> =
            read(named, '{').ok_or_else(|| bad("the dist-tags are not an object"))?;
        if named.more {
            return Err(bad("the publication names too many dist-tags"));
        }
        for (tag, pointed) in named.entries {
            if read::<Text<'_>>(pointed, '"').is_some_and(|pointed| pointed.0 == version.as_str()) {
                let tag: DistTag = tag
                    .parse()
                    .map_err(|error| Problem::bad_request(format!("{error}")).for_npm())?;
                tags.push(tag);
            }
        }
    }
    Ok(Publication {
        name: name.clone(),
        version,
        manifest: Value::Object(manifest).to_string(),
        repository_url,
        tags,
        integrity,
        tarball,
    })
}
