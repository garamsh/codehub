//! A CBOR reader (RFC 8949) for the shapes WebAuthn hands a relying party: integers, byte and text
//! strings, arrays, maps keyed by integers or texts, and `true`, `false` and `null`. It refuses
//! every other item, an indefinite length, a container deeper or longer than its caps, a key a map
//! repeats and bytes left after the item.

use std::fmt;

/// The deepest an item nests: an attestation object's statement or an extension's value inside
/// its map counts 2.
pub const MAX_DEPTH: usize = 4;

/// The most entries an array or a map holds.
pub const MAX_ENTRIES: usize = 64;

/// The most bytes the reader takes in one input.
pub const MAX_INPUT: usize = 16 * 1024;

/// A CBOR data item, borrowing its strings from the input.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Value<'a> {
    /// An unsigned or a negative integer (major types 0 and 1).
    Integer(i128),
    /// A byte string (major type 2).
    Bytes(&'a [u8]),
    /// A text string (major type 3).
    Text(&'a str),
    /// An array (major type 4).
    Array(Vec<Value<'a>>),
    /// A map, its entries in the order the input gives them (major type 5).
    Map(Vec<(Value<'a>, Value<'a>)>),
    /// `true` or `false` (major type 7, simple values 20 and 21).
    Bool(bool),
    /// `null` (major type 7, simple value 22).
    Null,
}

impl<'a> Value<'a> {
    /// The value under `key` where `self` is a map holding it.
    #[must_use]
    pub fn get(&self, key: &Value<'_>) -> Option<&Value<'a>> {
        match self {
            Self::Map(entries) => entries
                .iter()
                .find(|(entry, _)| entry == key)
                .map(|(_, value)| value),
            Self::Integer(_)
            | Self::Bytes(_)
            | Self::Text(_)
            | Self::Array(_)
            | Self::Bool(_)
            | Self::Null => None,
        }
    }
}

/// Why an input is not one item of the shapes the reader takes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CborError {
    /// The input is longer than [`MAX_INPUT`].
    TooLarge,
    /// The input ends inside an item.
    Truncated,
    /// An item has an indefinite length (additional information 31).
    IndefiniteLength,
    /// An item is a tag, a float, a simple value other than `true`, `false` and `null`, or uses a
    /// reserved additional information (28 to 30).
    Unsupported,
    /// A map's key is neither an integer nor a text.
    UnsupportedKey,
    /// Containers nest deeper than [`MAX_DEPTH`].
    TooDeep,
    /// A container holds more than [`MAX_ENTRIES`] entries.
    TooManyEntries,
    /// A map holds one key twice.
    DuplicateKey,
    /// A text string is not UTF-8.
    InvalidText,
    /// Bytes follow the item.
    TrailingBytes,
}

impl fmt::Display for CborError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TooLarge => "the CBOR input is too large",
            Self::Truncated => "the CBOR input ends inside an item",
            Self::IndefiniteLength => "a CBOR item has an indefinite length",
            Self::Unsupported => "a CBOR item is of a kind not read here",
            Self::UnsupportedKey => "a CBOR map key is neither an integer nor a text",
            Self::TooDeep => "CBOR containers nest too deep",
            Self::TooManyEntries => "a CBOR container holds too many entries",
            Self::DuplicateKey => "a CBOR map holds a key twice",
            Self::InvalidText => "a CBOR text string is not UTF-8",
            Self::TrailingBytes => "bytes follow the CBOR item",
        })
    }
}

impl std::error::Error for CborError {}

/// The one item `input` holds, with nothing after it.
///
/// # Errors
///
/// A [`CborError`] where `input` is not exactly one item of the shapes read here.
pub fn read(input: &[u8]) -> Result<Value<'_>, CborError> {
    let (value, rest) = read_prefix(input)?;
    if rest.is_empty() {
        Ok(value)
    } else {
        Err(CborError::TrailingBytes)
    }
}

/// The item `input` starts with, and the bytes after it.
///
/// # Errors
///
/// A [`CborError`] where `input` does not start with one item of the shapes read here.
pub fn read_prefix(input: &[u8]) -> Result<(Value<'_>, &[u8]), CborError> {
    if input.len() > MAX_INPUT {
        return Err(CborError::TooLarge);
    }
    let mut reader = Reader { input };
    let value = reader.item(0)?;
    Ok((value, reader.input))
}

struct Reader<'a> {
    input: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8], CborError> {
        let (taken, rest) = self
            .input
            .split_at_checked(count)
            .ok_or(CborError::Truncated)?;
        self.input = rest;
        Ok(taken)
    }

    fn byte(&mut self) -> Result<u8, CborError> {
        let [byte] = self.take(1)? else {
            return Err(CborError::Truncated);
        };
        Ok(*byte)
    }

    /// The argument of an item whose initial byte has the additional information `info`.
    fn argument(&mut self, info: u8) -> Result<u64, CborError> {
        let width = match info {
            0..=23 => return Ok(u64::from(info)),
            24 => 1,
            25 => 2,
            26 => 4,
            27 => 8,
            31 => return Err(CborError::IndefiniteLength),
            _ => return Err(CborError::Unsupported),
        };
        Ok(self
            .take(width)?
            .iter()
            .fold(0, |value, byte| (value << 8) | u64::from(*byte)))
    }

    /// A length, which the bytes left must be able to hold: a string's bytes, or one byte at least
    /// for each entry of a container.
    fn length(&mut self, info: u8) -> Result<usize, CborError> {
        let length = usize::try_from(self.argument(info)?).map_err(|_| CborError::Truncated)?;
        if length > self.input.len() {
            return Err(CborError::Truncated);
        }
        Ok(length)
    }

    fn entries(&mut self, info: u8, depth: usize) -> Result<usize, CborError> {
        if depth >= MAX_DEPTH {
            return Err(CborError::TooDeep);
        }
        let count = self.length(info)?;
        if count > MAX_ENTRIES {
            return Err(CborError::TooManyEntries);
        }
        Ok(count)
    }

    fn item(&mut self, depth: usize) -> Result<Value<'a>, CborError> {
        let initial = self.byte()?;
        let info = initial & 0x1f;
        match initial >> 5 {
            0 => Ok(Value::Integer(i128::from(self.argument(info)?))),
            1 => Ok(Value::Integer(-1 - i128::from(self.argument(info)?))),
            2 => {
                let length = self.length(info)?;
                Ok(Value::Bytes(self.take(length)?))
            }
            3 => {
                let length = self.length(info)?;
                let text =
                    std::str::from_utf8(self.take(length)?).map_err(|_| CborError::InvalidText)?;
                Ok(Value::Text(text))
            }
            4 => {
                let count = self.entries(info, depth)?;
                let mut items = Vec::with_capacity(count);
                for _ in 0..count {
                    items.push(self.item(depth + 1)?);
                }
                Ok(Value::Array(items))
            }
            5 => {
                let count = self.entries(info, depth)?;
                let mut entries: Vec<(Value<'a>, Value<'a>)> = Vec::with_capacity(count);
                for _ in 0..count {
                    let key = self.item(depth + 1)?;
                    if !matches!(key, Value::Integer(_) | Value::Text(_)) {
                        return Err(CborError::UnsupportedKey);
                    }
                    if entries.iter().any(|(kept, _)| *kept == key) {
                        return Err(CborError::DuplicateKey);
                    }
                    let value = self.item(depth + 1)?;
                    entries.push((key, value));
                }
                Ok(Value::Map(entries))
            }
            7 => match info {
                20 => Ok(Value::Bool(false)),
                21 => Ok(Value::Bool(true)),
                22 => Ok(Value::Null),
                31 => Err(CborError::IndefiniteLength),
                _ => Err(CborError::Unsupported),
            },
            _ => Err(CborError::Unsupported),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_items_of_rfc_8949_appendix_a_it_takes() {
        assert_eq!(read(&[0x00]), Ok(Value::Integer(0)));
        assert_eq!(read(&[0x17]), Ok(Value::Integer(23)));
        assert_eq!(read(&[0x18, 0x18]), Ok(Value::Integer(24)));
        assert_eq!(read(&[0x19, 0x03, 0xe8]), Ok(Value::Integer(1000)));
        assert_eq!(
            read(&[0x1b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]),
            Ok(Value::Integer(18_446_744_073_709_551_615))
        );
        assert_eq!(
            read(&[0x3b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]),
            Ok(Value::Integer(-18_446_744_073_709_551_616))
        );
        assert_eq!(read(&[0x20]), Ok(Value::Integer(-1)));
        assert_eq!(read(&[0x39, 0x01, 0x00]), Ok(Value::Integer(-257)));
        assert_eq!(read(&[0xf4]), Ok(Value::Bool(false)));
        assert_eq!(read(&[0xf5]), Ok(Value::Bool(true)));
        assert_eq!(read(&[0xf6]), Ok(Value::Null));
        assert_eq!(read(&[0x40]), Ok(Value::Bytes(&[])));
        assert_eq!(
            read(&[0x44, 0x01, 0x02, 0x03, 0x04]),
            Ok(Value::Bytes(&[1, 2, 3, 4]))
        );
        assert_eq!(read(&[0x62, 0x22, 0x5c]), Ok(Value::Text("\"\\")));
        assert_eq!(read(&[0x63, 0xe6, 0xb0, 0xb4]), Ok(Value::Text("\u{6c34}")));
        assert_eq!(
            read(&[0x83, 0x01, 0x82, 0x02, 0x03, 0x82, 0x04, 0x05]),
            Ok(Value::Array(vec![
                Value::Integer(1),
                Value::Array(vec![Value::Integer(2), Value::Integer(3)]),
                Value::Array(vec![Value::Integer(4), Value::Integer(5)]),
            ]))
        );
        assert_eq!(
            read(&[0xa2, 0x61, 0x61, 0x01, 0x61, 0x62, 0x82, 0x02, 0x03]),
            Ok(Value::Map(vec![
                (Value::Text("a"), Value::Integer(1)),
                (
                    Value::Text("b"),
                    Value::Array(vec![Value::Integer(2), Value::Integer(3)])
                ),
            ]))
        );
    }

    #[test]
    fn refuses_indefinite_lengths_the_same_items_take_with_definite_ones() {
        // RFC 8949 appendix A: the byte string h'0102030405' and the array [1, 2], each indefinite.
        assert_eq!(
            read(&[0x5f, 0x42, 0x01, 0x02, 0x43, 0x03, 0x04, 0x05, 0xff]),
            Err(CborError::IndefiniteLength)
        );
        assert_eq!(
            read(&[0x9f, 0x01, 0x02, 0xff]),
            Err(CborError::IndefiniteLength)
        );
        assert_eq!(read(&[0xbf, 0xff]), Err(CborError::IndefiniteLength));
        assert_eq!(read(&[0x7f, 0xff]), Err(CborError::IndefiniteLength));
        assert!(read(&[0x82, 0x01, 0x02]).is_ok());
    }

    #[test]
    fn refuses_a_repeated_key_and_takes_the_same_map_with_distinct_keys() {
        assert_eq!(
            read(&[0xa2, 0x01, 0x02, 0x01, 0x03]),
            Err(CborError::DuplicateKey)
        );
        assert_eq!(
            read(&[0xa2, 0x61, 0x61, 0x01, 0x61, 0x61, 0x02]),
            Err(CborError::DuplicateKey)
        );
        assert!(read(&[0xa2, 0x01, 0x02, 0x02, 0x03]).is_ok());
        // An integer key and a text key of the same look are distinct.
        assert!(read(&[0xa2, 0x01, 0x02, 0x61, 0x31, 0x03]).is_ok());
    }

    #[test]
    fn refuses_bytes_after_the_item_and_takes_them_where_a_prefix_is_asked_for() {
        assert_eq!(read(&[0x01, 0x02]), Err(CborError::TrailingBytes));
        assert_eq!(
            read_prefix(&[0x01, 0x02]),
            Ok((Value::Integer(1), [0x02].as_slice()))
        );
    }

    #[test]
    fn refuses_nesting_past_the_cap_and_takes_nesting_at_it() {
        let at_cap = [0x81, 0x81, 0x81, 0x81, 0x00];
        assert!(read(&at_cap).is_ok());
        let past_cap = [0x81, 0x81, 0x81, 0x81, 0x81, 0x00];
        assert_eq!(read(&past_cap), Err(CborError::TooDeep));
        let maps_past_cap = [
            0xa1, 0x01, 0xa1, 0x01, 0xa1, 0x01, 0xa1, 0x01, 0xa1, 0x01, 0x00,
        ];
        assert_eq!(read(&maps_past_cap), Err(CborError::TooDeep));
    }

    #[test]
    fn refuses_a_container_longer_than_the_cap_and_takes_one_at_it() {
        let mut at_cap = vec![0x98, 64];
        at_cap.extend([0x00; 64]);
        assert!(read(&at_cap).is_ok());
        let mut past_cap = vec![0x98, 65];
        past_cap.extend([0x00; 65]);
        assert_eq!(read(&past_cap), Err(CborError::TooManyEntries));
    }

    #[test]
    fn refuses_lengths_the_input_cannot_hold_before_reading_them() {
        // A byte string and an array each claiming 2^64 - 1 items, and a map of 2^32 entries.
        assert_eq!(
            read(&[0x5b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]),
            Err(CborError::Truncated)
        );
        assert_eq!(
            read(&[0x9b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]),
            Err(CborError::Truncated)
        );
        assert_eq!(
            read(&[0xba, 0xff, 0xff, 0xff, 0xff]),
            Err(CborError::Truncated)
        );
        assert_eq!(read(&[0x43, 0x01, 0x02]), Err(CborError::Truncated));
        assert_eq!(read(&[0x19, 0x01]), Err(CborError::Truncated));
        assert_eq!(read(&[]), Err(CborError::Truncated));
        assert!(read(&[0x43, 0x01, 0x02, 0x03]).is_ok());
    }

    #[test]
    fn refuses_an_input_larger_than_the_cap_and_takes_one_at_it() {
        let mut at_cap = vec![0x59, 0x3f, 0xfd];
        at_cap.resize(MAX_INPUT, 0);
        assert!(read(&at_cap).is_ok());
        let mut past_cap = vec![0x59, 0x3f, 0xfe];
        past_cap.resize(MAX_INPUT + 1, 0);
        assert_eq!(read(&past_cap), Err(CborError::TooLarge));
    }

    #[test]
    fn refuses_tags_floats_other_simple_values_and_reserved_information() {
        // RFC 8949 appendix A: 1(1363896240), 1.0 as a half float, undefined, simple(16).
        assert_eq!(
            read(&[0xc1, 0x1a, 0x51, 0x4b, 0x67, 0xb0]),
            Err(CborError::Unsupported)
        );
        assert_eq!(read(&[0xf9, 0x3c, 0x00]), Err(CborError::Unsupported));
        assert_eq!(read(&[0xf7]), Err(CborError::Unsupported));
        assert_eq!(read(&[0xf0]), Err(CborError::Unsupported));
        assert_eq!(read(&[0x1c]), Err(CborError::Unsupported));
        assert_eq!(read(&[0x5e]), Err(CborError::Unsupported));
    }

    #[test]
    fn refuses_a_key_that_is_neither_an_integer_nor_a_text() {
        assert_eq!(
            read(&[0xa1, 0x41, 0x01, 0x02]),
            Err(CborError::UnsupportedKey)
        );
        assert_eq!(read(&[0xa1, 0xf5, 0x02]), Err(CborError::UnsupportedKey));
        assert!(read(&[0xa1, 0x61, 0x01, 0x02]).is_ok());
    }

    #[test]
    fn refuses_a_text_that_is_not_utf_8() {
        assert_eq!(read(&[0x62, 0xc3, 0x28]), Err(CborError::InvalidText));
        assert_eq!(read(&[0x62, 0xc3, 0xa9]), Ok(Value::Text("\u{e9}")));
    }
}
