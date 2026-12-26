//! The opaque ids the login module assigns: UUIDv7s (RFC 9562, section 5.7), which carry no
//! meaning a client may read (ADR 0108).

use std::fmt;
use std::str::FromStr;

/// How many random bytes a new id is drawn from: the 74 random bits of a UUIDv7 and the 6 bits its
/// version and variant overwrite.
pub const ID_RANDOM_BYTES: usize = 10;

/// The largest millisecond a UUIDv7 holds: its timestamp field is 48 bits wide.
const MAX_MILLIS: u64 = (1 << 48) - 1;

/// Where the hyphens of a UUID's hyphenated form stand.
const HYPHENS: [usize; 4] = [8, 13, 18, 23];

/// The bytes of a UUIDv7.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
struct Uuid7([u8; 16]);

impl Uuid7 {
    fn new(unix_millis: u64, random: [u8; ID_RANDOM_BYTES]) -> Self {
        let [_, _, a, b, c, d, e, f] = (unix_millis & MAX_MILLIS).to_be_bytes();
        let [r0, r1, r2, r3, r4, r5, r6, r7, r8, r9] = random;
        Self([
            a,
            b,
            c,
            d,
            e,
            f,
            0x70 | (r0 & 0x0f),
            r1,
            0x80 | (r2 & 0x3f),
            r3,
            r4,
            r5,
            r6,
            r7,
            r8,
            r9,
        ])
    }

    fn parse(text: &str) -> Result<Self, InvalidId> {
        if text.len() != 36 {
            return Err(InvalidId::Form);
        }
        let mut bytes = [0_u8; 16];
        let mut nibble = 0_usize;
        for (position, character) in text.bytes().enumerate() {
            if HYPHENS.contains(&position) {
                if character != b'-' {
                    return Err(InvalidId::Form);
                }
                continue;
            }
            let value = match character {
                b'0'..=b'9' => character - b'0',
                b'a'..=b'f' => character - b'a' + 10,
                b'A'..=b'F' => character - b'A' + 10,
                _ => return Err(InvalidId::Form),
            };
            let byte = bytes.get_mut(nibble / 2).ok_or(InvalidId::Form)?;
            *byte = (*byte << 4) | value;
            nibble += 1;
        }
        let [_, _, _, _, _, _, version, _, variant, _, _, _, _, _, _, _] = bytes;
        if version >> 4 != 7 || variant >> 6 != 0b10 {
            return Err(InvalidId::Version);
        }
        Ok(Self(bytes))
    }
}

impl fmt::Display for Uuid7 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, byte) in self.0.iter().enumerate() {
            if matches!(index, 4 | 6 | 8 | 10) {
                f.write_str("-")?;
            }
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

/// Why a text is not an id.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InvalidId {
    /// The text is not a UUID in its 36-character hyphenated form.
    Form,
    /// The UUID is not a version 7 UUID of the RFC 9562 variant.
    Version,
}

impl fmt::Display for InvalidId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Form => f.write_str("an id is a UUID in its hyphenated form"),
            Self::Version => f.write_str("an id is a version 7 UUID"),
        }
    }
}

impl std::error::Error for InvalidId {}

/// The subject a token names, `sub`: the opaque id of a person, an organisation or a team, which
/// the login module assigns once (ADR 0108, "Subjects and ids").
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Subject(Uuid7);

impl Subject {
    /// The subject of the Unix time `unix_millis`, in milliseconds, and of `random`, which the
    /// caller draws at random. A time past the 48 bits of the field keeps its low 48 bits.
    #[must_use]
    pub fn new_v7(unix_millis: u64, random: [u8; ID_RANDOM_BYTES]) -> Self {
        Self(Uuid7::new(unix_millis, random))
    }

    /// The subject's 16 bytes, which a person's passkeys hold as their user handle.
    #[must_use]
    pub fn to_bytes(&self) -> [u8; 16] {
        self.0.0
    }
}

impl fmt::Display for Subject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl FromStr for Subject {
    type Err = InvalidId;

    /// The subject the hyphenated UUIDv7 `text` names, its hexadecimal digits in either case.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Uuid7::parse(text).map(Self)
    }
}

/// A grant's id: what a person approved for a client, under which every token for it is issued.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct GrantId(Uuid7);

impl GrantId {
    /// The grant id of the Unix time `unix_millis`, in milliseconds, and of `random`, which the
    /// caller draws at random.
    #[must_use]
    pub fn new_v7(unix_millis: u64, random: [u8; ID_RANDOM_BYTES]) -> Self {
        Self(Uuid7::new(unix_millis, random))
    }
}

impl fmt::Display for GrantId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl FromStr for GrantId {
    type Err = InvalidId;

    /// The grant id the hyphenated UUIDv7 `text` names.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Uuid7::parse(text).map(Self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_subject_is_a_version_7_uuid_holding_its_millisecond() {
        let subject = Subject::new_v7(0x0193_c0ff_ee00, [0xff; ID_RANDOM_BYTES]);

        assert_eq!(subject.to_string(), "0193c0ff-ee00-7fff-bfff-ffffffffffff");
    }

    #[test]
    fn an_id_reads_back_from_its_text_in_either_case() {
        let subject = Subject::new_v7(1_766_000_000_000, [7; ID_RANDOM_BYTES]);
        let text = subject.to_string();

        assert_eq!(text.parse::<Subject>(), Ok(subject));
        assert_eq!(text.to_uppercase().parse::<Subject>(), Ok(subject));
    }

    #[test]
    fn refuses_text_that_is_no_uuid_and_a_uuid_of_another_version() {
        let version_7 = "0193c0ff-ee00-7fff-bfff-ffffffffffff";
        assert!(version_7.parse::<GrantId>().is_ok());

        assert_eq!(
            "0193c0ff-ee00-4fff-bfff-ffffffffffff".parse::<GrantId>(),
            Err(InvalidId::Version)
        );
        assert_eq!(
            "0193c0ff-ee00-7fff-7fff-ffffffffffff".parse::<GrantId>(),
            Err(InvalidId::Version)
        );
        assert_eq!(
            "0193c0ffee007fffbfffffffffffffff".parse::<GrantId>(),
            Err(InvalidId::Form)
        );
        assert_eq!(
            "0193c0ff-ee00-7fff-bfff-fffffffffffg".parse::<GrantId>(),
            Err(InvalidId::Form)
        );
    }
}
