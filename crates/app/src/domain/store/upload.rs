//! Uploads and holds (ADR 0113): the id of one upload's own key, the id of a large file's
//! registration, and who holds the content a caller uploaded.

use std::fmt;
use std::str::FromStr;

use crate::domain::checks::job::JobId;
use crate::domain::workspaces::draft::DraftId;

/// The random id of one upload grant, which names its own key under `incoming/` (ADR 0113). Two
/// grants never share one.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct UploadId([u8; 16]);

impl UploadId {
    /// The id made of `bytes`.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    /// The id's 16 bytes.
    #[must_use]
    pub const fn bytes(&self) -> &[u8; 16] {
        &self.0
    }
}

impl fmt::Display for UploadId {
    /// 32 lowercase hex digits.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

/// Why text is not an upload id or a registered file's id.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UploadIdError {
    /// The text is not 32 digits; carries its length in bytes.
    Length(usize),
    /// The text holds a byte other than `0`-`9` and `a`-`f`; carries it.
    InvalidDigit(u8),
}

impl fmt::Display for UploadIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Length(length) => write!(f, "an id has 32 hex digits, not {length}"),
            Self::InvalidDigit(byte) => {
                write!(f, "an id holds lowercase hex digits, not byte {byte:#04x}")
            }
        }
    }
}

impl std::error::Error for UploadIdError {}

impl FromStr for UploadId {
    type Err = UploadIdError;

    /// Parses what [`Display`](fmt::Display) writes.
    ///
    /// # Errors
    ///
    /// [`UploadIdError::Length`] where the text is not 32 bytes long, and
    /// [`UploadIdError::InvalidDigit`] where a byte is not `0`-`9` or `a`-`f`.
    fn from_str(text: &str) -> Result<Self, UploadIdError> {
        sixteen_bytes(text).map(Self)
    }
}

/// The 16 bytes that 32 lowercase hex digits write.
fn sixteen_bytes(text: &str) -> Result<[u8; 16], UploadIdError> {
    if text.len() != 32 {
        return Err(UploadIdError::Length(text.len()));
    }
    let digit = |byte: u8| match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        _ => Err(UploadIdError::InvalidDigit(byte)),
    };
    let mut bytes = [0_u8; 16];
    let (pairs, _) = text.as_bytes().as_chunks::<2>();
    for (byte, [high, low]) in bytes.iter_mut().zip(pairs) {
        *byte = digit(*high)? << 4 | digit(*low)?;
    }
    Ok(bytes)
}

/// The random id of a holder's registration of a file above 8 MiB (ADR 0113 "Large files"), which
/// it asks after the file by. It is written and read as an [`UploadId`] is.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct RegisteredFileId([u8; 16]);

impl RegisteredFileId {
    /// The id made of `bytes`.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    /// The id's 16 bytes.
    #[must_use]
    pub const fn bytes(&self) -> &[u8; 16] {
        &self.0
    }
}

impl fmt::Display for RegisteredFileId {
    /// 32 lowercase hex digits.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl FromStr for RegisteredFileId {
    type Err = UploadIdError;

    /// Parses what [`Display`](fmt::Display) writes.
    ///
    /// # Errors
    ///
    /// As for an [`UploadId`].
    fn from_str(text: &str) -> Result<Self, UploadIdError> {
        sixteen_bytes(text).map(Self)
    }
}

/// Who holds content it uploaded and the server accepted: a caller's draft, or a job (ADR 0113).
/// A holder may name in a change only what it holds, or what a path it may read holds.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum HeldBy {
    /// A principal's draft, by its name, whether or not the draft is open yet.
    Draft(DraftId),
    /// A check's job or a run, which share one numbering.
    Job(JobId),
}

impl fmt::Display for HeldBy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Draft(draft) => write!(f, "draft {draft}"),
            Self::Job(job) => write!(f, "job {job}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_and_reads_an_id_as_32_lowercase_hex_digits() {
        let id = UploadId::from_bytes([
            0x00, 0x01, 0x0a, 0xff, 0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x80, 0x90, 0xa0,
            0xb0, 0xc0,
        ]);
        let text = id.to_string();
        assert_eq!(text, "00010aff102030405060708090a0b0c0");
        assert_eq!(text.parse::<UploadId>(), Ok(id));
    }

    #[test]
    fn refuses_an_id_of_another_length_or_with_other_digits() {
        assert_eq!(
            "00010aff".parse::<UploadId>(),
            Err(UploadIdError::Length(8))
        );
        assert_eq!(
            "00010AFF102030405060708090a0b0c0".parse::<UploadId>(),
            Err(UploadIdError::InvalidDigit(b'A'))
        );
        // The control: the same id in lowercase is taken.
        assert!(
            "00010aff102030405060708090a0b0c0"
                .parse::<UploadId>()
                .is_ok()
        );
    }
}
