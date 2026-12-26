//! The user code of a device authorization: what a person types on another device to approve it
//! (RFC 8628, sections 3.2 and 6.1).

use std::fmt;
use std::str::FromStr;

/// The characters a user code is made of: the consonants RFC 8628 section 6.1 suggests, which
/// spell no word and are hard to mistake for one another.
const ALPHABET: [u8; 20] = *b"BCDFGHJKLMNPQRSTVWXZ";

/// How many characters a user code has: 20^8, about 2^34.6, codes.
pub const USER_CODE_LENGTH: usize = 8;

/// How many random bytes a user code is drawn from: two a character, so that the remainder of
/// dividing by the alphabet's 20 favours no character by more than 1 in 3,276.
pub const USER_CODE_RANDOM_BYTES: usize = 2 * USER_CODE_LENGTH;

/// A user code: eight characters of [`ALPHABET`], shown as two groups of four.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct UserCode([u8; USER_CODE_LENGTH]);

/// Why a text is not a user code.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct InvalidUserCode;

impl fmt::Display for InvalidUserCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a user code is eight of the letters BCDFGHJKLMNPQRSTVWXZ")
    }
}

impl std::error::Error for InvalidUserCode {}

impl UserCode {
    /// The user code of `random`, which the caller draws at random.
    #[must_use]
    pub fn from_random(random: [u8; USER_CODE_RANDOM_BYTES]) -> Self {
        let mut code = [ALPHABET[0]; USER_CODE_LENGTH];
        let (pairs, _) = random.as_chunks::<2>();
        for (slot, pair) in code.iter_mut().zip(pairs) {
            let drawn = usize::from(u16::from_be_bytes(*pair));
            if let Some(character) = ALPHABET.get(drawn % ALPHABET.len()) {
                *slot = *character;
            }
        }
        Self(code)
    }

    /// The code as the store keeps it: its eight characters, without the hyphen.
    #[must_use]
    pub fn as_stored(&self) -> String {
        self.0.iter().map(|byte| char::from(*byte)).collect()
    }
}

impl fmt::Display for UserCode {
    /// The code as a person reads it: two groups of four characters joined by a hyphen.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let stored = self.as_stored();
        let (first, second) = stored.split_at(USER_CODE_LENGTH / 2);
        write!(f, "{first}-{second}")
    }
}

impl FromStr for UserCode {
    type Err = InvalidUserCode;

    /// The code a person typed: case, hyphens and spaces do not count (RFC 8628, section 6.1).
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut code = [0_u8; USER_CODE_LENGTH];
        let mut length = 0_usize;
        for byte in text.bytes().filter(|byte| !matches!(byte, b'-' | b' ')) {
            let byte = byte.to_ascii_uppercase();
            if !ALPHABET.contains(&byte) {
                return Err(InvalidUserCode);
            }
            *code.get_mut(length).ok_or(InvalidUserCode)? = byte;
            length += 1;
        }
        if length != USER_CODE_LENGTH {
            return Err(InvalidUserCode);
        }
        Ok(Self(code))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drawn_code_is_eight_letters_of_the_alphabet_shown_in_two_groups() {
        let code = UserCode::from_random([0, 0, 0, 1, 0, 2, 0, 19, 0, 20, 0, 21, 255, 255, 1, 0]);

        assert_eq!(code.as_stored(), "BCDZBCTV");
        assert_eq!(code.to_string(), "BCDZ-BCTV");
    }

    #[test]
    fn a_typed_code_ignores_case_hyphens_and_spaces() {
        let code: UserCode = "bcdz-bcpp".parse().unwrap();

        assert_eq!(code, "BCDZ BCPP".parse().unwrap());
        assert_eq!(code.as_stored(), "BCDZBCPP");
    }

    #[test]
    fn refuses_a_code_of_another_length_or_with_a_vowel() {
        assert!("BCDZBCPP".parse::<UserCode>().is_ok());

        assert_eq!("BCDZBCP".parse::<UserCode>(), Err(InvalidUserCode));
        assert_eq!("BCDZBCPPB".parse::<UserCode>(), Err(InvalidUserCode));
        assert_eq!("BCDZBCPA".parse::<UserCode>(), Err(InvalidUserCode));
    }
}
