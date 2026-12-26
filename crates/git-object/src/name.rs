//! Object names and a repository's format (ADR 0112, §Names).

use std::fmt;
use std::str::FromStr;

use sha1_checked::CollisionResult;
use sha2::{Digest, Sha256};

use crate::ObjectKind;

/// The hash a repository names its objects by, set when it is created and never changed.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum ObjectFormat {
    /// SHA-1, computed with collision detection: `git-sha1`.
    Sha1,
    /// SHA-256: `git-sha256`.
    Sha256,
}

impl ObjectFormat {
    /// The format as the API writes it: `git-sha1` or `git-sha256`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sha1 => "git-sha1",
            Self::Sha256 => "git-sha256",
        }
    }

    /// How many bytes a name of this format has: 20 or 32.
    #[must_use]
    pub fn name_len(self) -> usize {
        match self {
            Self::Sha1 => 20,
            Self::Sha256 => 32,
        }
    }
}

impl fmt::Display for ObjectFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ObjectFormat {
    type Err = NameError;

    fn from_str(text: &str) -> Result<Self, NameError> {
        match text {
            "git-sha1" => Ok(Self::Sha1),
            "git-sha256" => Ok(Self::Sha256),
            _ => Err(NameError::UnknownFormat),
        }
    }
}

/// The Git name of an object: the hash of its Git header and its bytes.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub enum ObjectName {
    /// A name of a `git-sha1` repository.
    Sha1([u8; 20]),
    /// A name of a `git-sha256` repository.
    Sha256([u8; 32]),
}

impl ObjectName {
    /// The name held in `bytes`, which are exactly as long as a name of `format`.
    ///
    /// # Errors
    ///
    /// [`NameError::Length`] where `bytes` are another length.
    pub fn from_bytes(format: ObjectFormat, bytes: &[u8]) -> Result<Self, NameError> {
        match format {
            ObjectFormat::Sha1 => bytes.try_into().map(Self::Sha1),
            ObjectFormat::Sha256 => bytes.try_into().map(Self::Sha256),
        }
        .map_err(|_| NameError::Length)
    }

    /// The name written in hexadecimal as a name of `format`, without its prefix. Git reads either
    /// case, so this does too.
    ///
    /// # Errors
    ///
    /// [`NameError::Length`] or [`NameError::Hex`] where `hex` is not such a name.
    pub fn from_hex(format: ObjectFormat, hex: &[u8]) -> Result<Self, NameError> {
        if hex.len() != format.name_len() * 2 {
            return Err(NameError::Length);
        }
        let mut bytes = [0_u8; 32];
        for (byte, [high, low]) in bytes.iter_mut().zip(hex.as_chunks::<2>().0) {
            let (Some(high), Some(low)) = (hex_value(*high), hex_value(*low)) else {
                return Err(NameError::Hex);
            };
            *byte = (high << 4) | low;
        }
        Self::from_bytes(format, bytes.get(..format.name_len()).unwrap_or(&[]))
    }

    /// The format the name belongs to.
    #[must_use]
    pub fn format(&self) -> ObjectFormat {
        match self {
            Self::Sha1(_) => ObjectFormat::Sha1,
            Self::Sha256(_) => ObjectFormat::Sha256,
        }
    }

    /// The name's bytes, as a folder entry holds them.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Sha1(bytes) => bytes,
            Self::Sha256(bytes) => bytes,
        }
    }

    /// The name in lowercase hexadecimal, without its prefix, as a commit or a tag writes it.
    #[must_use]
    pub fn to_hex(&self) -> String {
        hex(self.as_bytes())
    }
}

/// `git-sha1:<40 hex>` or `git-sha256:<64 hex>`.
impl fmt::Display for ObjectName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.format(), self.to_hex())
    }
}

/// Reads a name written with its format. A name without its prefix is refused.
impl FromStr for ObjectName {
    type Err = NameError;

    fn from_str(text: &str) -> Result<Self, NameError> {
        let (format, hex) = text.split_once(':').ok_or(NameError::UnknownFormat)?;
        let format = format.parse::<ObjectFormat>()?;
        if hex.bytes().any(|byte| byte.is_ascii_uppercase()) {
            return Err(NameError::Hex);
        }
        Self::from_hex(format, hex.as_bytes())
    }
}

/// Why a name or a format could not be read.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NameError {
    /// The prefix is neither `git-sha1` nor `git-sha256`, or is missing.
    UnknownFormat,
    /// The name is not as long as a name of its format.
    Length,
    /// The name holds a character that is not a hexadecimal digit, or, written with its prefix, an
    /// uppercase one.
    Hex,
}

impl fmt::Display for NameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnknownFormat => "a name's format is neither git-sha1 nor git-sha256",
            Self::Length => "a name is not as long as a name of its format",
            Self::Hex => "a name holds a character that is not a lowercase hexadecimal digit",
        })
    }
}

impl std::error::Error for NameError {}

/// The bytes were made by a known collision attack on SHA-1, and are refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CollisionDetected;

impl fmt::Display for CollisionDetected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the bytes show a known collision attack on SHA-1")
    }
}

impl std::error::Error for CollisionDetected {}

/// The name of an object of `kind` holding `bytes`, in `format`: the hash of the header
/// `<kind> <length>\0` and then the bytes.
///
/// # Errors
///
/// [`CollisionDetected`] where `format` is SHA-1 and the hashed bytes show a known collision
/// attack.
pub fn name_object(
    format: ObjectFormat,
    kind: ObjectKind,
    bytes: &[u8],
) -> Result<ObjectName, CollisionDetected> {
    let header = format!("{} {}\0", kind.git_word(), bytes.len());
    match format {
        ObjectFormat::Sha1 => sha1_checked(&[header.as_bytes(), bytes]).map(ObjectName::Sha1),
        ObjectFormat::Sha256 => {
            let mut hasher = Sha256::new();
            hasher.update(header.as_bytes());
            hasher.update(bytes);
            Ok(ObjectName::Sha256(hasher.finalize().into()))
        }
    }
}

/// The SHA-1 of `parts` one after another, refused where collision detection finds an attack.
fn sha1_checked(parts: &[&[u8]]) -> Result<[u8; 20], CollisionDetected> {
    let mut hasher = sha1_checked::Sha1::new();
    for part in parts {
        sha1_checked::Digest::update(&mut hasher, part);
    }
    match hasher.try_finalize() {
        CollisionResult::Ok(hash) => Ok(hash.into()),
        CollisionResult::Mitigated(_) | CollisionResult::Collision(_) => Err(CollisionDetected),
    }
}

fn hex_value(digit: u8) -> Option<u8> {
    match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        b'A'..=b'F' => Some(digit - b'A' + 10),
        _ => None,
    }
}

/// `bytes` in lowercase hexadecimal.
pub(crate) fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        for nibble in [byte >> 4, byte & 0x0f] {
            text.push(char::from(
                DIGITS.get(usize::from(nibble)).copied().unwrap_or(b'0'),
            ));
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first 320 bytes of `shattered-1.pdf` and `shattered-2.pdf`, the first public SHA-1
    /// collision (shattered.io, 2017), as the `sha1-checked` crate ships them in its test data.
    /// Their prefix of three blocks is shared, the two blocks after it collide, and so the 320
    /// bytes of each have one SHA-1.
    const SHATTERED_1: &str = concat!(
        "255044462d312e330a25e2e3cfd30a0a0a312030206f626a0a3c3c2f57696474682032203020522f48656967",
        "68742033203020522f547970652034203020522f537562747970652035203020522f46696c74657220362030",
        "20522f436f6c6f7253706163652037203020522f4c656e6774682038203020522f42697473506572436f6d70",
        "6f6e656e7420383e3e0a73747265616d0affd8fffe00245348412d3120697320646561642121212121852fec",
        "092339759c39b1a1c63c4c97e1fffe017346dc9166b67e118f029ab621b2560ff9ca67cca8c7f85ba84c7903",
        "0c2b3de218f86db3a90901d5df45c14f26fedfb3dc38e96ac22fe7bd728f0e45bce046d23c570feb141398bb",
        "552ef5a0a82be331fea48037b8b5d71f0e332edf93ac3500eb4ddc0decc1a864790c782c76215660dd309791",
        "d06bd0af3f98cda4bc4629b1",
    );
    const SHATTERED_2: &str = concat!(
        "255044462d312e330a25e2e3cfd30a0a0a312030206f626a0a3c3c2f57696474682032203020522f48656967",
        "68742033203020522f547970652034203020522f537562747970652035203020522f46696c74657220362030",
        "20522f436f6c6f7253706163652037203020522f4c656e6774682038203020522f42697473506572436f6d70",
        "6f6e656e7420383e3e0a73747265616d0affd8fffe00245348412d3120697320646561642121212121852fec",
        "092339759c39b1a1c63c4c97e1fffe017f46dc93a6b67e013b029aaa1db2560b45ca67d688c7f84b8c4c791f",
        "e02b3df614f86db1690901c56b45c1530afedfb76038e972722fe7ad728f0e4904e046c230570fe9d41398ab",
        "e12ef5bc942be33542a4802d98b5d70f2a332ec37fac3514e74ddc0f2cc1a874cd0c78305a21566461309789",
        "606bd0bf3f98cda8044629a1",
    );

    fn bytes(hex: &str) -> Vec<u8> {
        (0..hex.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn refuses_both_halves_of_the_shattered_collision() {
        let (first, second) = (bytes(SHATTERED_1), bytes(SHATTERED_2));
        assert_eq!((first.len(), second.len()), (320, 320));
        assert_ne!(first, second);
        // Control: without detection the two have one SHA-1, so they are a real collision.
        let plain = |data: &[u8]| {
            let mut hasher = sha1_checked::Sha1::builder()
                .detect_collision(false)
                .build();
            sha1_checked::Digest::update(&mut hasher, data);
            *hasher.try_finalize().hash()
        };
        assert_eq!(plain(&first), plain(&second));
        assert_eq!(sha1_checked(&[&first]), Err(CollisionDetected));
        assert_eq!(sha1_checked(&[&second]), Err(CollisionDetected));
        // Control: the same bytes split in two parts are refused, and bytes that share the
        // prefix but not the colliding blocks are named.
        assert_eq!(
            sha1_checked(&[&first[..100], &first[100..]]),
            Err(CollisionDetected)
        );
        assert!(sha1_checked(&[&first[..192]]).is_ok());
    }

    #[test]
    fn names_an_object_from_its_header_and_bytes() {
        // `printf 'hello\n' | git hash-object --stdin`, and with `--object-format=sha256`.
        assert_eq!(
            name_object(ObjectFormat::Sha1, ObjectKind::File, b"hello\n")
                .unwrap()
                .to_string(),
            "git-sha1:ce013625030ba8dba906f756967f9e9ca394464a"
        );
        assert_eq!(
            name_object(ObjectFormat::Sha256, ObjectKind::File, b"hello\n")
                .unwrap()
                .to_string(),
            "git-sha256:2cf8d83d9ee29543b34a87727421fdecb7e3f3a183d337639025de576db9ebb4"
        );
    }

    #[test]
    fn reads_a_name_only_with_its_prefix() {
        let text = "git-sha1:ce013625030ba8dba906f756967f9e9ca394464a";
        let name = text.parse::<ObjectName>().unwrap();
        assert_eq!(name.to_string(), text);
        assert_eq!(name.format(), ObjectFormat::Sha1);
        assert_eq!(
            "ce013625030ba8dba906f756967f9e9ca394464a".parse::<ObjectName>(),
            Err(NameError::UnknownFormat)
        );
        assert_eq!(
            "git-sha256:ce013625030ba8dba906f756967f9e9ca394464a".parse::<ObjectName>(),
            Err(NameError::Length)
        );
        assert_eq!(
            "git-sha1:CE013625030BA8DBA906F756967F9E9CA394464A".parse::<ObjectName>(),
            Err(NameError::Hex)
        );
        assert_eq!(
            ObjectName::from_hex(
                ObjectFormat::Sha1,
                b"CE013625030BA8DBA906F756967F9E9CA394464A"
            ),
            Ok(name)
        );
    }
}
