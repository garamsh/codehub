//! Git's pack format, version 2: reading a pack, deltas included, into objects, and writing
//! objects into a pack (`Documentation/gitformat-pack.adoc` in git/git).

use std::collections::HashMap;
use std::fmt;

use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};
use git_object::{CollisionDetected, Object, ObjectFormat, ObjectKind, ObjectName, ParseError};
use sha2::{Digest, Sha256};

const SIGNATURE: &[u8] = b"PACK";
const OFS_DELTA: u8 = 6;
const REF_DELTA: u8 = 7;

/// An object read from a pack, with the name it was given.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Packed {
    /// The object's name in the pack's format.
    pub name: ObjectName,
    /// The object.
    pub object: Object,
}

/// Why bytes are not a pack that can be read.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PackError {
    /// The pack ends before what its header or an entry says it holds.
    Truncated,
    /// The pack does not start with `PACK` and version 2 or 3.
    Header,
    /// The checksum at the pack's end is not that of the bytes before it.
    Checksum,
    /// An entry's type is not one Git writes; the offset of the entry.
    EntryType(usize),
    /// An entry's compressed data does not inflate to the size its header gives; the offset of
    /// the entry.
    Inflate(usize),
    /// A delta does not apply to its base; the offset of the entry.
    Delta(usize),
    /// A delta's base is neither in the pack nor given; the base's name, or none for an offset
    /// that leads to no entry.
    MissingBase(Option<ObjectName>),
    /// More bytes follow the pack's last entry than its checksum.
    TrailingBytes,
    /// An object does not parse as its type.
    Object(ObjectName, ParseError),
    /// An object's bytes show a known collision attack on SHA-1.
    Collision,
    /// An object could not be compressed into a pack.
    Compress,
}

impl fmt::Display for PackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("the pack ends before what it says it holds"),
            Self::Header => f.write_str("the bytes are not a pack of version 2 or 3"),
            Self::Checksum => f.write_str("the pack's checksum does not match its bytes"),
            Self::EntryType(offset) => write!(f, "the pack entry at {offset} has an unknown type"),
            Self::Inflate(offset) => {
                write!(f, "the pack entry at {offset} does not inflate to its size")
            }
            Self::Delta(offset) => write!(f, "the delta at {offset} does not apply to its base"),
            Self::MissingBase(Some(name)) => write!(f, "a delta's base {name} is missing"),
            Self::MissingBase(None) => f.write_str("a delta's base offset leads to no entry"),
            Self::TrailingBytes => f.write_str("bytes follow the pack's checksum"),
            Self::Object(name, error) => write!(f, "{name}: {error}"),
            Self::Collision => CollisionDetected.fmt(f),
            Self::Compress => f.write_str("an object could not be compressed into a pack"),
        }
    }
}

impl std::error::Error for PackError {}

/// An entry as it is stored: whole, or a delta against a base found by offset or by name.
enum Stored {
    Whole(ObjectKind, Vec<u8>),
    OffsetDelta(usize, Vec<u8>),
    NameDelta(ObjectName, Vec<u8>),
}

/// Reads every object of `pack`, a pack of a repository of `format`, in the order the pack holds
/// them. A delta whose base is not in the pack, as in a thin pack, takes it from `base`, which
/// gives the base's type and bytes where it has them.
///
/// # Errors
///
/// [`PackError`] where the pack is malformed, a base is missing, or an object does not parse or
/// shows a collision.
pub fn read_pack(
    format: ObjectFormat,
    pack: &[u8],
    mut base: impl FnMut(&ObjectName) -> Option<(ObjectKind, Vec<u8>)>,
) -> Result<Vec<Packed>, PackError> {
    let checksum_len = format.name_len();
    let body_len = pack
        .len()
        .checked_sub(checksum_len)
        .ok_or(PackError::Truncated)?;
    let (body, trailer) = pack.split_at(body_len);
    if checksum(format, body) != trailer {
        return Err(PackError::Checksum);
    }
    let header = body.get(..12).ok_or(PackError::Truncated)?;
    let (signature, rest) = header.split_at(4);
    let (version, count) = rest.split_at(4);
    if signature != SIGNATURE || !matches!(be_u32(version), 2 | 3) {
        return Err(PackError::Header);
    }
    let count = usize::try_from(be_u32(count)).map_err(|_| PackError::Header)?;

    let mut offsets = Vec::new();
    let mut stored = Vec::new();
    let mut at = 12;
    for _ in 0..count {
        let (entry, next) = read_entry(format, body, at)?;
        offsets.push(at);
        stored.push(entry);
        at = next;
    }
    if at != body.len() {
        return Err(PackError::TrailingBytes);
    }

    let mut stored: Vec<Option<Stored>> = stored.into_iter().map(Some).collect();
    let mut resolved: Vec<Option<Resolved>> = (0..count).map(|_| None).collect();
    let mut by_name = HashMap::new();
    let mut waiting: Vec<usize> = (0..count).collect();
    while !waiting.is_empty() {
        let before = waiting.len();
        let mut still = Vec::new();
        for index in waiting {
            let offset = offsets.get(index).copied().unwrap_or(0);
            let base = match stored.get(index).and_then(Option::as_ref) {
                Some(Stored::Whole(..)) | None => None,
                Some(Stored::OffsetDelta(base_offset, _)) => {
                    let base_index = offsets
                        .binary_search(base_offset)
                        .map_err(|_| PackError::MissingBase(None))?;
                    Some(resolved.get(base_index).and_then(Option::as_ref))
                }
                Some(Stored::NameDelta(base_name, _)) => Some(
                    by_name
                        .get(base_name)
                        .and_then(|base_index: &usize| resolved.get(*base_index))
                        .and_then(Option::as_ref),
                ),
            };
            let entry = match (base, stored.get_mut(index).and_then(Option::take)) {
                (None, Some(Stored::Whole(kind, bytes))) => (kind, bytes),
                (
                    Some(Some(base)),
                    Some(Stored::OffsetDelta(_, delta) | Stored::NameDelta(_, delta)),
                ) => (base.kind, apply_delta(&base.bytes, &delta, offset)?),
                (_, entry) => {
                    if let Some(slot) = stored.get_mut(index) {
                        *slot = entry;
                    }
                    still.push(index);
                    continue;
                }
            };
            settle(format, index, entry, &mut resolved, &mut by_name)?;
        }
        if still.len() == before {
            // Nothing was resolved in this pass: the first delta left has its base outside the
            // pack.
            let first = still.remove(0);
            let offset = offsets.get(first).copied().unwrap_or(0);
            let Some(Some(Stored::NameDelta(base_name, delta))) =
                stored.get_mut(first).map(Option::take)
            else {
                return Err(PackError::MissingBase(None));
            };
            let (kind, base_bytes) =
                base(&base_name).ok_or(PackError::MissingBase(Some(base_name)))?;
            let entry = (kind, apply_delta(&base_bytes, &delta, offset)?);
            settle(format, first, entry, &mut resolved, &mut by_name)?;
        }
        waiting = still;
    }

    resolved
        .into_iter()
        .flatten()
        .map(|entry| {
            let object = Object::parse(format, entry.kind, entry.bytes)
                .map_err(|error| PackError::Object(entry.name, error))?;
            Ok(Packed {
                name: entry.name,
                object,
            })
        })
        .collect()
}

/// An entry whose bytes are known.
struct Resolved {
    kind: ObjectKind,
    bytes: Vec<u8>,
    name: ObjectName,
}

/// Names the entry at `index` and records it.
fn settle(
    format: ObjectFormat,
    index: usize,
    (kind, bytes): (ObjectKind, Vec<u8>),
    resolved: &mut [Option<Resolved>],
    by_name: &mut HashMap<ObjectName, usize>,
) -> Result<(), PackError> {
    let name = git_object::name_object(format, kind, &bytes).map_err(|_| PackError::Collision)?;
    by_name.insert(name, index);
    if let Some(slot) = resolved.get_mut(index) {
        *slot = Some(Resolved { kind, bytes, name });
    }
    Ok(())
}

/// Reads the entry at `at` and returns it with the offset of the next.
fn read_entry(format: ObjectFormat, body: &[u8], at: usize) -> Result<(Stored, usize), PackError> {
    let mut cursor = at;
    let mut byte = next_byte(body, &mut cursor)?;
    let kind_code = (byte >> 4) & 0x07;
    let mut size = u64::from(byte & 0x0f);
    let mut shift = 4_u32;
    while byte & 0x80 != 0 {
        byte = next_byte(body, &mut cursor)?;
        size |= u64::from(byte & 0x7f)
            .checked_shl(shift)
            .ok_or(PackError::Inflate(at))?;
        shift += 7;
        if shift > 63 {
            return Err(PackError::Inflate(at));
        }
    }
    let size = usize::try_from(size).map_err(|_| PackError::Inflate(at))?;
    let kind = match kind_code {
        1 => Some(ObjectKind::Commit),
        2 => Some(ObjectKind::Folder),
        3 => Some(ObjectKind::File),
        4 => Some(ObjectKind::Tag),
        OFS_DELTA | REF_DELTA => None,
        _ => return Err(PackError::EntryType(at)),
    };
    let base = match kind_code {
        OFS_DELTA => {
            let mut byte = next_byte(body, &mut cursor)?;
            let mut distance = u64::from(byte & 0x7f);
            while byte & 0x80 != 0 {
                byte = next_byte(body, &mut cursor)?;
                distance = distance
                    .checked_add(1)
                    .and_then(|value| value.checked_mul(128))
                    .ok_or(PackError::MissingBase(None))?
                    | u64::from(byte & 0x7f);
            }
            let distance = usize::try_from(distance).map_err(|_| PackError::MissingBase(None))?;
            Some(Base::Offset(
                at.checked_sub(distance)
                    .filter(|_| distance > 0)
                    .ok_or(PackError::MissingBase(None))?,
            ))
        }
        REF_DELTA => {
            let end = cursor + format.name_len();
            let name = body
                .get(cursor..end)
                .ok_or(PackError::Truncated)
                .and_then(|bytes| {
                    ObjectName::from_bytes(format, bytes).map_err(|_| PackError::Truncated)
                })?;
            cursor = end;
            Some(Base::Name(name))
        }
        _ => None,
    };
    let (data, used) = inflate(body.get(cursor..).ok_or(PackError::Truncated)?, size)
        .ok_or(PackError::Inflate(at))?;
    let next = cursor + used;
    let stored = match (kind, base) {
        (Some(kind), _) => Stored::Whole(kind, data),
        (None, Some(Base::Offset(offset))) => Stored::OffsetDelta(offset, data),
        (None, Some(Base::Name(name))) => Stored::NameDelta(name, data),
        (None, None) => return Err(PackError::EntryType(at)),
    };
    Ok((stored, next))
}

enum Base {
    Offset(usize),
    Name(ObjectName),
}

fn next_byte(body: &[u8], cursor: &mut usize) -> Result<u8, PackError> {
    let byte = body.get(*cursor).copied().ok_or(PackError::Truncated)?;
    *cursor += 1;
    Ok(byte)
}

/// Inflates the zlib stream at the start of `input`, which must give exactly `size` bytes, and
/// returns them with how many bytes of `input` the stream took.
fn inflate(input: &[u8], size: usize) -> Option<(Vec<u8>, usize)> {
    let mut inflater = Decompress::new(true);
    // A header can claim any size; what is reserved ahead is bounded, and the rest grows.
    let mut output = Vec::with_capacity(size.min(1 << 20));
    loop {
        let consumed = usize::try_from(inflater.total_in()).ok()?;
        let produced = output.len();
        if output.len() == output.capacity() {
            output.reserve(size.saturating_sub(output.len()).clamp(1, 1 << 20));
        }
        let status = inflater
            .decompress_vec(input.get(consumed..)?, &mut output, FlushDecompress::Finish)
            .ok()?;
        if output.len() > size {
            return None;
        }
        match status {
            Status::StreamEnd => break,
            Status::Ok | Status::BufError => {
                let moved = usize::try_from(inflater.total_in()).ok()? != consumed;
                if !moved && output.len() == produced {
                    return None;
                }
            }
        }
    }
    let used = usize::try_from(inflater.total_in()).ok()?;
    (output.len() == size).then_some((output, used))
}

/// The bytes `delta` makes of `base`: two sizes, then instructions that copy a range of the base
/// or insert bytes of their own.
fn apply_delta(base: &[u8], delta: &[u8], at: usize) -> Result<Vec<u8>, PackError> {
    let error = PackError::Delta(at);
    let mut cursor = 0;
    let base_size = delta_size(delta, &mut cursor).ok_or(error)?;
    let result_size = delta_size(delta, &mut cursor).ok_or(error)?;
    if base_size != base.len() {
        return Err(error);
    }
    let mut result = Vec::with_capacity(result_size.min(1 << 20));
    while let Some(op) = delta.get(cursor).copied() {
        cursor += 1;
        if op & 0x80 != 0 {
            let mut fields = [0_usize; 7];
            for (bit, field) in fields.iter_mut().enumerate() {
                if op & (1 << bit) != 0 {
                    *field = usize::from(*delta.get(cursor).ok_or(error)?);
                    cursor += 1;
                }
            }
            let [o0, o1, o2, o3, s0, s1, s2] = fields;
            let offset = o0 | o1 << 8 | o2 << 16 | o3 << 24;
            let size = match s0 | s1 << 8 | s2 << 16 {
                0 => 0x10000,
                size => size,
            };
            let copied = offset
                .checked_add(size)
                .and_then(|end| base.get(offset..end))
                .ok_or(error)?;
            result.extend_from_slice(copied);
        } else if op != 0 {
            let end = cursor + usize::from(op);
            result.extend_from_slice(delta.get(cursor..end).ok_or(error)?);
            cursor = end;
        } else {
            return Err(error);
        }
        if result.len() > result_size {
            return Err(error);
        }
    }
    if result.len() != result_size {
        return Err(error);
    }
    Ok(result)
}

fn delta_size(delta: &[u8], cursor: &mut usize) -> Option<usize> {
    let mut size = 0_u64;
    let mut shift = 0_u32;
    loop {
        let byte = *delta.get(*cursor)?;
        *cursor += 1;
        size |= u64::from(byte & 0x7f).checked_shl(shift)?;
        if byte & 0x80 == 0 {
            return usize::try_from(size).ok();
        }
        shift += 7;
        if shift > 63 {
            return None;
        }
    }
}

/// Writes `objects` into a pack of a repository of `format`, each whole and compressed. Git
/// takes such a pack as it takes one with deltas.
///
/// # Errors
///
/// [`PackError::Header`] where there are more objects than a pack's header can count, and
/// [`PackError::Compress`] where an object could not be compressed.
pub fn write_pack<'a>(
    format: ObjectFormat,
    objects: impl ExactSizeIterator<Item = &'a Object>,
) -> Result<Vec<u8>, PackError> {
    let count = u32::try_from(objects.len()).map_err(|_| PackError::Header)?;
    let mut pack = Vec::new();
    pack.extend_from_slice(SIGNATURE);
    pack.extend_from_slice(&2_u32.to_be_bytes());
    pack.extend_from_slice(&count.to_be_bytes());
    for object in objects {
        let bytes = object.to_bytes();
        let code: u8 = match object.kind() {
            ObjectKind::Commit => 1,
            ObjectKind::Folder => 2,
            ObjectKind::File => 3,
            ObjectKind::Tag => 4,
        };
        let mut size = bytes.len();
        let mut first = code << 4 | u8::try_from(size & 0x0f).unwrap_or(0);
        size >>= 4;
        while size != 0 {
            pack.push(first | 0x80);
            first = u8::try_from(size & 0x7f).unwrap_or(0);
            size >>= 7;
        }
        pack.push(first);
        deflate(&bytes, &mut pack)?;
    }
    let trailer = checksum(format, &pack);
    pack.extend_from_slice(&trailer);
    Ok(pack)
}

fn deflate(input: &[u8], output: &mut Vec<u8>) -> Result<(), PackError> {
    let mut deflater = Compress::new(Compression::default(), true);
    loop {
        output.reserve(input.len() / 2 + 64);
        let consumed = usize::try_from(deflater.total_in()).map_err(|_| PackError::Compress)?;
        let status = deflater
            .compress_vec(
                input.get(consumed..).unwrap_or(&[]),
                output,
                FlushCompress::Finish,
            )
            .map_err(|_| PackError::Compress)?;
        if status == Status::StreamEnd {
            return Ok(());
        }
    }
}

/// The checksum a pack ends with: the hash of its bytes in the repository's format.
pub(crate) fn checksum(format: ObjectFormat, bytes: &[u8]) -> Vec<u8> {
    match format {
        ObjectFormat::Sha1 => {
            let mut hasher = sha1_checked::Sha1::new();
            sha1_checked::Digest::update(&mut hasher, bytes);
            hasher.try_finalize().hash().to_vec()
        }
        ObjectFormat::Sha256 => Sha256::digest(bytes).to_vec(),
    }
}

fn be_u32(bytes: &[u8]) -> u32 {
    bytes
        .iter()
        .fold(0_u32, |value, byte| value << 8 | u32::from(*byte))
}
