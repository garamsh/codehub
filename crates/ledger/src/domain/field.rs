//! The types a record's fields hold (ADR 0115, "What a field holds").

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use super::canonical::{Object, Value};

/// Why a field's value was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldError {
    /// A count of 2^53 or more, or below 0.
    CountOutOfRange,
    /// An id that is not a UUIDv7 in lower case with hyphens.
    NotAnId,
    /// A time that is not UTC with six decimals and `Z`, or not a day of the calendar.
    NotATime,
    /// A word that is not lower-case ASCII letters, digits, `_` and `-`.
    NotAWord,
    /// A name without its format, or with the wrong length of hex after it.
    NotAName,
}

impl fmt::Display for FieldError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::CountOutOfRange => "a count is an integer from 0 below 2^53",
            Self::NotAnId => "an id is a UUIDv7 in lower case with hyphens",
            Self::NotATime => "a time is UTC with six decimals and Z",
            Self::NotAWord => "a word is lower-case ASCII letters, digits, _ and -",
            Self::NotAName => "a name is its format, a colon and its hex",
        })
    }
}

impl std::error::Error for FieldError {}

/// An integer from 0, below 2^53, so that every reader of JSON reads it exactly.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Count(u64);

impl Count {
    /// Zero.
    pub const ZERO: Self = Self(0);
    /// One.
    pub const ONE: Self = Self(1);
    const LIMIT: u64 = 1 << 53;

    /// `value` as a count.
    ///
    /// # Errors
    ///
    /// [`FieldError::CountOutOfRange`] from 2^53.
    pub const fn new(value: u64) -> Result<Self, FieldError> {
        if value < Self::LIMIT {
            Ok(Self(value))
        } else {
            Err(FieldError::CountOutOfRange)
        }
    }

    /// The count.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// The next count.
    ///
    /// # Errors
    ///
    /// [`FieldError::CountOutOfRange`] where it would reach 2^53.
    pub const fn next(self) -> Result<Self, FieldError> {
        Self::new(self.0 + 1)
    }

    /// The count as a value.
    #[must_use]
    pub const fn value(self) -> Value {
        Value::Count(self)
    }
}

impl TryFrom<i64> for Count {
    type Error = FieldError;

    fn try_from(value: i64) -> Result<Self, Self::Error> {
        u64::try_from(value)
            .map_err(|_| FieldError::CountOutOfRange)
            .and_then(Self::new)
    }
}

impl From<Count> for i64 {
    fn from(count: Count) -> Self {
        // Below 2^53, so it fits.
        Self::try_from(count.0).unwrap_or(Self::MAX)
    }
}

impl fmt::Display for Count {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

/// A UUIDv7, written in lower case with hyphens (ADR 0091).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Id([u8; 16]);

impl Id {
    /// `00000000-0000-7000-8000-000000000000`, the first UUIDv7 there is.
    pub(crate) const CODEHUB: Self = Self([0, 0, 0, 0, 0, 0, 0x70, 0, 0x80, 0, 0, 0, 0, 0, 0, 0]);

    /// `00000000-0000-7000-8000-000000000001`, the one after [`Id::CODEHUB`].
    pub(crate) const CHECKS: Self = Self([0, 0, 0, 0, 0, 0, 0x70, 0, 0x80, 0, 0, 0, 0, 0, 0, 1]);

    /// The UUIDv7 of the Unix time `millis`, in milliseconds since 1970-01-01T00:00:00Z, and of
    /// `random`, which the caller draws at random. A time past the 48 bits of the field keeps its
    /// low 48 bits.
    #[must_use]
    pub const fn new_v7(millis: u64, random: [u8; 10]) -> Self {
        let [_, _, a, b, c, d, e, f] = millis.to_be_bytes();
        let [r0, r1, r2, r3, r4, r5, r6, r7, r8, r9] = random;
        let (version, variant) = (0x70 | (r0 & 0x0f), 0x80 | (r2 & 0x3f));
        Self([
            a, b, c, d, e, f, version, r1, variant, r3, r4, r5, r6, r7, r8, r9,
        ])
    }

    /// The id's 16 bytes.
    #[must_use]
    pub const fn bytes(&self) -> [u8; 16] {
        self.0
    }

    /// The id as a value.
    #[must_use]
    pub fn value(&self) -> Value {
        Value::Text(self.to_string())
    }
}

impl FromStr for Id {
    type Err = FieldError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let bytes = text.as_bytes();
        if bytes.len() != 36 {
            return Err(FieldError::NotAnId);
        }
        let mut hex = Vec::with_capacity(32);
        for (index, &byte) in bytes.iter().enumerate() {
            if matches!(index, 8 | 13 | 18 | 23) {
                if byte != b'-' {
                    return Err(FieldError::NotAnId);
                }
            } else {
                hex.push(nibble(byte).ok_or(FieldError::NotAnId)?);
            }
        }
        let mut id = [0; 16];
        let (pairs, _) = hex.as_chunks::<2>();
        for (slot, [high, low]) in id.iter_mut().zip(pairs) {
            *slot = (high << 4) | low;
        }
        // Version 7, and the variant of RFC 9562.
        if id.get(6).is_some_and(|byte| byte >> 4 == 7)
            && id.get(8).is_some_and(|byte| byte >> 6 == 2)
        {
            Ok(Self(id))
        } else {
            Err(FieldError::NotAnId)
        }
    }
}

impl fmt::Display for Id {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, byte) in self.0.iter().enumerate() {
            if matches!(index, 4 | 6 | 8 | 10) {
                formatter.write_str("-")?;
            }
            write!(formatter, "{byte:02x}")?;
        }
        Ok(())
    }
}

/// The value of a lower-case hex digit.
pub(crate) const fn nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

/// A moment in UTC to the microsecond, written `YYYY-MM-DDTHH:MM:SS.ffffffZ`, in the years 1 to
/// 9999.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Time(i64);

const MICROS_PER_DAY: i64 = 86_400_000_000;
/// The day of 0001-01-01 and of 9999-12-31, counted from 1970-01-01.
const FIRST_DAY: i64 = -719_162;
const LAST_DAY: i64 = 2_932_896;

impl Time {
    /// The moment `micros` microseconds after 1970-01-01T00:00:00Z.
    ///
    /// # Errors
    ///
    /// [`FieldError::NotATime`] outside the years 1 to 9999.
    pub const fn from_unix_micros(micros: i64) -> Result<Self, FieldError> {
        let day = micros.div_euclid(MICROS_PER_DAY);
        if day < FIRST_DAY || day > LAST_DAY {
            return Err(FieldError::NotATime);
        }
        Ok(Self(micros))
    }

    /// Microseconds after 1970-01-01T00:00:00Z.
    #[must_use]
    pub const fn unix_micros(self) -> i64 {
        self.0
    }

    /// The time as a value.
    #[must_use]
    pub fn value(self) -> Value {
        Value::Text(self.to_string())
    }
}

/// The day counted from 1970-01-01 of a date of the proleptic Gregorian calendar (H. Hinnant,
/// "chrono-Compatible Low-Level Date Algorithms", `days_from_civil`).
const fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_from_march = (month + 9) % 12;
    let day_of_year = (153 * month_from_march + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The date of a day counted from 1970-01-01 (the same source, `civil_from_days`).
const fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
    let month = if month_from_march < 10 {
        month_from_march + 3
    } else {
        month_from_march - 9
    };
    let year = year_of_era + era * 400 + if month <= 2 { 1 } else { 0 };
    (year, month, day)
}

impl FromStr for Time {
    type Err = FieldError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let bytes = text.as_bytes();
        let shape = b"0000-00-00T00:00:00.000000Z";
        if bytes.len() != shape.len() {
            return Err(FieldError::NotATime);
        }
        for (&byte, &expected) in bytes.iter().zip(shape) {
            let fits = if expected == b'0' {
                byte.is_ascii_digit()
            } else {
                byte == expected
            };
            if !fits {
                return Err(FieldError::NotATime);
            }
        }
        let number = |from: usize, to: usize| -> i64 {
            bytes
                .get(from..to)
                .unwrap_or_default()
                .iter()
                .fold(0, |sum, &digit| sum * 10 + i64::from(digit - b'0'))
        };
        let (year, month, day) = (number(0, 4), number(5, 7), number(8, 10));
        let (hour, minute, second, micros) = (
            number(11, 13),
            number(14, 16),
            number(17, 19),
            number(20, 26),
        );
        if year == 0 || !(1..=12).contains(&month) || hour > 23 || minute > 59 || second > 59 {
            return Err(FieldError::NotATime);
        }
        let days = days_from_civil(year, month, day);
        if day == 0 || civil_from_days(days) != (year, month, day) {
            return Err(FieldError::NotATime);
        }
        Self::from_unix_micros(
            days * MICROS_PER_DAY + ((hour * 60 + minute) * 60 + second) * 1_000_000 + micros,
        )
    }
}

impl fmt::Display for Time {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (year, month, day) = civil_from_days(self.0.div_euclid(MICROS_PER_DAY));
        let of_day = self.0.rem_euclid(MICROS_PER_DAY);
        let (seconds, micros) = (of_day / 1_000_000, of_day % 1_000_000);
        write!(
            formatter,
            "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{micros:06}Z",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60,
        )
    }
}

/// A word: lower-case ASCII letters, digits, `_` and `-`, not empty. A word from a fixed list
/// that this build does not know is kept as one.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Word(String);

impl Word {
    /// The word.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The word as a value.
    #[must_use]
    pub fn value(&self) -> Value {
        Value::Text(self.0.clone())
    }
}

impl FromStr for Word {
    type Err = FieldError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let fits = !text.is_empty()
            && text
                .bytes()
                .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'));
        if fits {
            Ok(Self(text.to_owned()))
        } else {
            Err(FieldError::NotAWord)
        }
    }
}

impl fmt::Display for Word {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// The fixed list of words one field takes (ADR 0121).
pub trait List: Copy + Eq + 'static {
    /// The field, as a record names it.
    const FIELD: &'static str;
    /// Every word of the list.
    const ALL: &'static [Self];

    /// The word, as it is spelled.
    fn as_str(self) -> &'static str;
}

/// A field's word: one of its list, or one this build does not know, kept as it was read so that
/// a record a newer build wrote keeps its digest (ADR 0121).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Spelled<L> {
    /// A word of the list.
    Known(L),
    /// A word this build does not know.
    Unknown(Word),
}

impl<L: List> Spelled<L> {
    /// The word.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Known(word) => word.as_str(),
            Self::Unknown(word) => word.as_str(),
        }
    }

    /// The word as a value.
    #[must_use]
    pub fn value(&self) -> Value {
        Value::Text(self.as_str().to_owned())
    }

    /// The word of the list, which is what a record is written with.
    ///
    /// # Errors
    ///
    /// [`Unlisted`] for a word this build does not know.
    pub fn known(&self) -> Result<L, Unlisted> {
        match self {
            Self::Known(word) => Ok(*word),
            Self::Unknown(word) => Err(Unlisted::new(L::FIELD, word.as_str())),
        }
    }
}

impl<L: List> From<L> for Spelled<L> {
    fn from(word: L) -> Self {
        Self::Known(word)
    }
}

impl<L: List> From<Word> for Spelled<L> {
    fn from(word: Word) -> Self {
        L::ALL
            .iter()
            .copied()
            .find(|known| known.as_str() == word.as_str())
            .map_or(Self::Unknown(word), Self::Known)
    }
}

impl<L: List> FromStr for Spelled<L> {
    type Err = FieldError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        text.parse::<Word>().map(Self::from)
    }
}

impl<L: List> fmt::Display for Spelled<L> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A record refused because a field's word is not one of its list, or not one its kind takes,
/// or because a field its kind must have has no word.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unlisted {
    /// The field.
    pub field: &'static str,
    /// The word, none when the field had none and its kind must have one.
    pub word: Option<String>,
}

impl Unlisted {
    /// `word` refused in `field`.
    #[must_use]
    pub fn new(field: &'static str, word: &str) -> Self {
        Self {
            field,
            word: Some(word.to_owned()),
        }
    }

    /// `field` refused for having no word where its kind must have one.
    #[must_use]
    pub fn missing(field: &'static str) -> Self {
        Self { field, word: None }
    }
}

impl fmt::Display for Unlisted {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.word {
            Some(word) => write!(
                formatter,
                "`{word}` is not a word the field `{}` takes",
                self.field
            ),
            None => write!(
                formatter,
                "the field `{}` has no word and this kind must have one",
                self.field
            ),
        }
    }
}

impl std::error::Error for Unlisted {}

/// Text as it came, which may not be UTF-8: a ref, a path, a prefix, an issuer.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Text(Vec<u8>);

impl Text {
    /// Text of these bytes.
    #[must_use]
    pub const fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    /// The bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// The text with each byte that is not part of UTF-8 shown as U+FFFD, one for each byte
    /// (ADR 0112), and whether any was.
    fn shown(&self) -> (String, bool) {
        let mut shown = String::with_capacity(self.0.len());
        let mut wrong = false;
        for chunk in self.0.utf8_chunks() {
            shown.push_str(chunk.valid());
            for _ in chunk.invalid() {
                shown.push(char::REPLACEMENT_CHARACTER);
                wrong = true;
            }
        }
        (shown, wrong)
    }

    /// Sets `name` in `object` to the text; where it is not UTF-8, to the text with each wrong
    /// byte shown as U+FFFD and `<name>_base64` to its exact bytes (ADR 0112).
    pub fn set_in(&self, object: &mut Object, name: &str) {
        let (shown, wrong) = self.shown();
        if wrong {
            object.set(
                format!("{name}_base64"),
                Value::Text(STANDARD.encode(&self.0)),
            );
        }
        object.set(name, Value::Text(shown));
    }

    /// Sets `name` in `object` to the list of `texts`, each shown as [`Text::set_in`] shows one, in
    /// the order of their bytes and each once; where any is not UTF-8, also `<name>_base64` to the
    /// list of every one's exact bytes, in the same order (ADR 0121). An empty list is no value.
    pub fn set_list_in(texts: &BTreeSet<Self>, object: &mut Object, name: &str) {
        let shown: Vec<(String, bool)> = texts.iter().map(Self::shown).collect();
        if shown.iter().any(|(_, wrong)| *wrong) {
            object.set_list(
                format!("{name}_base64"),
                texts
                    .iter()
                    .map(|text| Value::Text(STANDARD.encode(&text.0)))
                    .collect(),
            );
        }
        object.set_list(
            name,
            shown
                .into_iter()
                .map(|(text, _)| Value::Text(text))
                .collect(),
        );
    }
}

impl From<&str> for Text {
    fn from(text: &str) -> Self {
        Self(text.as_bytes().to_vec())
    }
}

/// Bytes, written in base64: a signature or an outside timestamp.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Bytes(pub Vec<u8>);

impl Bytes {
    /// The bytes as a value.
    #[must_use]
    pub fn value(&self) -> Value {
        Value::Text(STANDARD.encode(&self.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_count_stops_below_two_to_the_fifty_third() {
        assert_eq!(Count::new((1 << 53) - 1).map(Count::get), Ok((1 << 53) - 1));
        assert_eq!(Count::new(1 << 53), Err(FieldError::CountOutOfRange));
        assert_eq!(Count::try_from(-1), Err(FieldError::CountOutOfRange));
    }

    #[test]
    fn an_id_is_a_lower_case_uuidv7() {
        let id: Id = "01890a5d-ac96-774b-bcce-b302099a8057".parse().unwrap();
        assert_eq!(id.to_string(), "01890a5d-ac96-774b-bcce-b302099a8057");
        for refused in [
            "01890A5D-AC96-774B-BCCE-B302099A8057",
            "01890a5d-ac96-474b-bcce-b302099a8057",
            "01890a5d-ac96-774b-ccce-b302099a8057",
            "01890a5dac96774bbcceb302099a8057",
            "01890a5d-ac96-774b-bcce-b302099a805",
        ] {
            assert_eq!(refused.parse::<Id>(), Err(FieldError::NotAnId), "{refused}");
        }
    }

    #[test]
    fn a_time_is_utc_with_six_decimals() {
        for written in [
            "2026-01-02T03:04:05.000007Z",
            "1970-01-01T00:00:00.000000Z",
            "1969-12-31T23:59:59.999999Z",
            "2024-02-29T12:00:00.500000Z",
            "0001-01-01T00:00:00.000000Z",
            "9999-12-31T23:59:59.999999Z",
        ] {
            let time: Time = written.parse().unwrap();
            assert_eq!(time.to_string(), written);
            assert_eq!(Time::from_unix_micros(time.unix_micros()), Ok(time));
        }
        assert_eq!(
            "1970-01-01T00:00:01.000002Z"
                .parse::<Time>()
                .map(Time::unix_micros),
            Ok(1_000_002)
        );
        for refused in [
            "2026-01-02T03:04:05.00007Z",
            "2026-01-02T03:04:05.000007+00:00",
            "2025-02-29T00:00:00.000000Z",
            "2026-13-01T00:00:00.000000Z",
            "2026-01-00T00:00:00.000000Z",
            "2026-01-01T24:00:00.000000Z",
            "0000-01-01T00:00:00.000000Z",
        ] {
            assert_eq!(
                refused.parse::<Time>(),
                Err(FieldError::NotATime),
                "{refused}"
            );
        }
    }

    #[test]
    fn each_byte_that_is_not_utf8_is_shown_as_one_replacement_character() {
        // E2 82 begins a three-byte sequence that `a` cuts short: two wrong bytes, two U+FFFD,
        // where the maximal subparts of Unicode would show one.
        let mut object = Object::new();
        Text::new(b"\xe2\x82a".to_vec()).set_in(&mut object, "ref");
        assert_eq!(
            Value::Object(object).canonical(),
            b"{\"ref\":\"\xef\xbf\xbd\xef\xbf\xbda\",\"ref_base64\":\"4oJh\"}"
        );
    }

    #[test]
    fn a_list_with_text_that_is_not_utf8_has_every_ones_bytes_beside_it() {
        let mut object = Object::new();
        Text::set_list_in(
            &BTreeSet::from([Text::from("repo:read"), Text::new(b"\xffwrite".to_vec())]),
            &mut object,
            "scope",
        );
        Text::set_list_in(
            &BTreeSet::from([Text::from("a"), Text::from("b")]),
            &mut object,
            "paths",
        );
        Text::set_list_in(&BTreeSet::new(), &mut object, "none");
        assert_eq!(
            String::from_utf8(Value::Object(object).canonical()).unwrap(),
            "{\"paths\":[\"a\",\"b\"],\"scope\":[\"repo:read\",\"\u{fffd}write\"],\"scope_base64\":[\"cmVwbzpyZWFk\",\"/3dyaXRl\"]}"
        );
    }

    #[test]
    fn text_that_is_not_utf8_has_its_bytes_beside_it() {
        let mut object = Object::new();
        Text::new(b"src/\xffrun".to_vec()).set_in(&mut object, "path");
        Text::from("docs").set_in(&mut object, "prefix");
        assert_eq!(
            String::from_utf8(Value::Object(object).canonical()).unwrap(),
            "{\"path\":\"src/\u{fffd}run\",\"path_base64\":\"c3JjL/9ydW4=\",\"prefix\":\"docs\"}"
        );
    }

    #[test]
    fn texts_are_listed_in_the_order_of_their_bytes_and_not_of_what_they_show() {
        // U+FFFD shows as EF BF BD, after `z`; the byte FF it stands for is after both, and a
        // text that is a prefix of another is before it.
        let mut object = Object::new();
        Text::set_list_in(
            &BTreeSet::from([
                Text::new(b"\xff".to_vec()),
                Text::from("\u{fffd}"),
                Text::from("ab"),
                Text::from("a"),
                Text::from("Z"),
            ]),
            &mut object,
            "paths",
        );
        assert_eq!(
            String::from_utf8(Value::Object(object).canonical()).unwrap(),
            "{\"paths\":[\"Z\",\"a\",\"ab\",\"\u{fffd}\",\"\u{fffd}\"],\"paths_base64\":[\"Wg==\",\"YQ==\",\"YWI=\",\"77+9\",\"/w==\"]}"
        );
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Colour {
        Red,
        Light,
    }

    impl List for Colour {
        const FIELD: &'static str = "colour";
        const ALL: &'static [Self] = &[Self::Red, Self::Light];

        fn as_str(self) -> &'static str {
            match self {
                Self::Red => "red",
                Self::Light => "light_red",
            }
        }
    }

    #[test]
    fn a_word_of_the_list_is_known_and_another_is_kept_as_it_was_read() {
        assert_eq!(
            "light_red".parse::<Spelled<Colour>>(),
            Ok(Spelled::Known(Colour::Light))
        );
        let unknown: Spelled<Colour> = "blue".parse().unwrap();
        assert_eq!(unknown.to_string(), "blue");
        assert_eq!(unknown.value(), Value::Text("blue".to_owned()));
        assert_eq!(
            unknown.known(),
            Err(Unlisted {
                field: "colour",
                word: Some("blue".to_owned())
            })
        );
        assert_eq!(Spelled::from(Colour::Red).known(), Ok(Colour::Red));
        assert_eq!("Red".parse::<Spelled<Colour>>(), Err(FieldError::NotAWord));
    }

    #[test]
    fn a_word_is_lower_case_ascii() {
        assert_eq!(
            "for_this-2".parse::<Word>().map(|word| word.to_string()),
            Ok("for_this-2".to_owned())
        );
        for refused in ["", "Yes", "two words", "é"] {
            assert_eq!(
                refused.parse::<Word>(),
                Err(FieldError::NotAWord),
                "{refused}"
            );
        }
    }
}
