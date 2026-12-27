//! Names written with their format before them (ADR 0112, ADR 0115): a commit's name, and the
//! digests of folders, edits, bodies and records.

use std::fmt;
use std::str::FromStr;

use sha2::{Digest, Sha256};

use super::canonical::Value;
use super::field::{FieldError, nibble};

/// The SHA-256 of `parts`, one after another.
pub(crate) fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part);
    }
    hasher.finalize().into()
}

/// `N` bytes from the lower-case hex `text`.
fn hex<const N: usize>(text: &str) -> Result<[u8; N], FieldError> {
    let bytes = text.as_bytes();
    if bytes.len() != N * 2 {
        return Err(FieldError::NotAName);
    }
    let mut out = [0; N];
    let (pairs, _) = bytes.as_chunks::<2>();
    for (slot, &[high, low]) in out.iter_mut().zip(pairs) {
        let (Some(high), Some(low)) = (nibble(high), nibble(low)) else {
            return Err(FieldError::NotAName);
        };
        *slot = (high << 4) | low;
    }
    Ok(out)
}

fn write_hex(bytes: &[u8], formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    bytes
        .iter()
        .try_for_each(|byte| write!(formatter, "{byte:02x}"))
}

/// A commit's name, in the format of its repository (ADR 0112).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CommitName {
    /// `git-sha1:<40 hex>`.
    Sha1([u8; 20]),
    /// `git-sha256:<64 hex>`.
    Sha256([u8; 32]),
    /// `sha256:<64 hex>`, the address a commit has in the store of today, kept in the ledger alone
    /// and shown nowhere. F8 (issue #497) gives every commit its Git name and removes this.
    Stored([u8; 32]),
}

impl CommitName {
    /// The name as a value.
    #[must_use]
    pub fn value(&self) -> Value {
        Value::Text(self.to_string())
    }
}

impl FromStr for CommitName {
    type Err = FieldError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if let Some(rest) = text.strip_prefix("git-sha1:") {
            hex(rest).map(Self::Sha1)
        } else if let Some(rest) = text.strip_prefix("git-sha256:") {
            hex(rest).map(Self::Sha256)
        } else if let Some(rest) = text.strip_prefix("sha256:") {
            hex(rest).map(Self::Stored)
        } else {
            Err(FieldError::NotAName)
        }
    }
}

impl fmt::Display for CommitName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sha1(bytes) => {
                formatter.write_str("git-sha1:")?;
                write_hex(bytes, formatter)
            }
            Self::Sha256(bytes) => {
                formatter.write_str("git-sha256:")?;
                write_hex(bytes, formatter)
            }
            Self::Stored(bytes) => {
                formatter.write_str("sha256:")?;
                write_hex(bytes, formatter)
            }
        }
    }
}

macro_rules! digest {
    ($(#[$doc:meta])* $name:ident, $prefix:literal) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name([u8; 32]);

        impl $name {
            /// The digest of these 32 bytes.
            #[must_use]
            pub const fn from_bytes(bytes: [u8; 32]) -> Self {
                Self(bytes)
            }

            /// The 32 bytes.
            #[must_use]
            pub const fn bytes(&self) -> [u8; 32] {
                self.0
            }

            /// The digest as a value.
            #[must_use]
            pub fn value(&self) -> Value {
                Value::Text(self.to_string())
            }
        }

        impl FromStr for $name {
            type Err = FieldError;

            fn from_str(text: &str) -> Result<Self, Self::Err> {
                text.strip_prefix(concat!($prefix, ":"))
                    .ok_or(FieldError::NotAName)
                    .and_then(hex)
                    .map(Self)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(concat!($prefix, ":"))?;
                write_hex(&self.0, formatter)
            }
        }
    };
}

/// The digest of a commit's folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ContentDigest {
    /// `digest-v1:<64 hex>` (ADR 0112).
    V1([u8; 32]),
    /// `sha256:<64 hex>`, the address the folder has in the store of today, as
    /// [`CommitName::Stored`]; F8 (issue #497) removes this.
    Stored([u8; 32]),
}

impl ContentDigest {
    /// The digest as a value.
    #[must_use]
    pub fn value(&self) -> Value {
        Value::Text(self.to_string())
    }
}

impl FromStr for ContentDigest {
    type Err = FieldError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if let Some(rest) = text.strip_prefix("digest-v1:") {
            hex(rest).map(Self::V1)
        } else if let Some(rest) = text.strip_prefix("sha256:") {
            hex(rest).map(Self::Stored)
        } else {
            Err(FieldError::NotAName)
        }
    }
}

impl fmt::Display for ContentDigest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (format, bytes) = match self {
            Self::V1(bytes) => ("digest-v1:", bytes),
            Self::Stored(bytes) => ("sha256:", bytes),
        };
        formatter.write_str(format)?;
        write_hex(bytes, formatter)
    }
}

digest!(
    /// The digest of what a version changes against its first parent, `edits-v1:<64 hex>`.
    EditsDigest,
    "edits-v1"
);
digest!(
    /// The digest of a body, `body-v1:<64 hex>`.
    BodyDigest,
    "body-v1"
);
digest!(
    /// The digest of a record, `record-v1:<64 hex>`.
    RecordDigest,
    "record-v1"
);

impl RecordDigest {
    /// The digest of the record `value`: the SHA-256 of `codehub record v1`, a zero byte, and the
    /// value in the bytes of RFC 8785.
    #[must_use]
    pub fn of(value: &Value) -> Self {
        Self(sha256(&[b"codehub record v1\0", &value.canonical()]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_keeps_its_format() {
        let sha1 = "git-sha1:522f3f1af43f0f7bf104241c5b063b4db046ba94";
        let sha256 = format!("git-sha256:{}", "ab".repeat(32));
        assert_eq!(sha1.parse::<CommitName>().unwrap().to_string(), sha1);
        assert_eq!(sha256.parse::<CommitName>().unwrap().to_string(), sha256);
        let edits = format!("edits-v1:{}", "0f".repeat(32));
        assert_eq!(edits.parse::<EditsDigest>().unwrap().to_string(), edits);
        for refused in [
            "522f3f1af43f0f7bf104241c5b063b4db046ba94",
            "git-sha1:522F3F1AF43F0F7BF104241C5B063B4DB046BA94",
            "git-sha256:522f3f1af43f0f7bf104241c5b063b4db046ba94",
        ] {
            assert_eq!(
                refused.parse::<CommitName>(),
                Err(FieldError::NotAName),
                "{refused}"
            );
        }
        assert_eq!(
            format!("body-v1:{}", "0f".repeat(32)).parse::<EditsDigest>(),
            Err(FieldError::NotAName)
        );
    }
}
