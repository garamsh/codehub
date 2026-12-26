//! Recovery codes, which replace a lost passkey (ADR 0108, step 2).

use std::fmt;

use crate::domain::provider::secret::{REDACTED, SecretHash};

/// How many recovery codes a person holds at once.
pub const RECOVERY_CODES: usize = 10;

/// The random bytes of a code: 80 bits, beyond guessing within any limit on attempts.
pub const RECOVERY_CODE_BYTES: usize = 10;

/// Crockford's base32 alphabet: no `I`, `L`, `O` or `U`, so that a code read aloud or copied by hand
/// stays the same.
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// The characters of a code, without its hyphens.
const CODE_CHARS: usize = RECOVERY_CODE_BYTES * 8 / 5;

/// A recovery code as it is shown to a person, once: 16 characters of Crockford's base32 in four
/// groups of four, such as `7K3M-Q9X2-HV4T-0PZR`. Its `Debug` prints [`REDACTED`].
#[derive(Clone, PartialEq, Eq)]
pub struct RecoveryCode(String);

impl fmt::Debug for RecoveryCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("RecoveryCode").field(&REDACTED).finish()
    }
}

impl RecoveryCode {
    /// The code of `random`, which the caller draws at random.
    #[must_use]
    pub fn from_random(random: [u8; RECOVERY_CODE_BYTES]) -> Self {
        let bits = random
            .iter()
            .fold(0_u128, |bits, byte| bits << 8 | u128::from(*byte));
        let mut code = String::with_capacity(CODE_CHARS + CODE_CHARS / 4);
        for index in 0..CODE_CHARS {
            if index > 0 && index % 4 == 0 {
                code.push('-');
            }
            let shift = 5 * (CODE_CHARS - 1 - index);
            let digit = usize::try_from(bits >> shift & 0x1f).unwrap_or(0);
            code.push(char::from(*ALPHABET.get(digit).unwrap_or(&b'0')));
        }
        Self(code)
    }

    /// The code as it is shown.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The hash the store keeps of it.
    #[must_use]
    pub fn hash(&self) -> SecretHash {
        hash_presented(&self.0)
    }
}

/// The hash a code a person typed is looked up by: case, hyphens and white space are ignored, and
/// `O` is read as `0` and `I` and `L` as `1`, as Crockford's base32 reads them.
#[must_use]
pub fn hash_presented(presented: &str) -> SecretHash {
    let normalized: String = presented
        .chars()
        .filter(|character| *character != '-' && !character.is_whitespace())
        .map(|character| match character.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            other => other,
        })
        .collect();
    SecretHash::of(&normalized)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_spells_its_80_bits_in_four_groups() {
        assert_eq!(
            RecoveryCode::from_random([0; RECOVERY_CODE_BYTES]).as_str(),
            "0000-0000-0000-0000"
        );
        assert_eq!(
            RecoveryCode::from_random([0xff; RECOVERY_CODE_BYTES]).as_str(),
            "ZZZZ-ZZZZ-ZZZZ-ZZZZ"
        );
        // These ten bytes read five bits at a time are 0 to 15.
        let counting = [0x00, 0x44, 0x32, 0x14, 0xc7, 0x42, 0x54, 0xb6, 0x35, 0xcf];
        assert_eq!(
            RecoveryCode::from_random(counting).as_str(),
            "0123-4567-89AB-CDEF"
        );
    }

    #[test]
    fn a_typed_code_matches_whatever_its_case_hyphens_and_look_alikes() {
        let code =
            RecoveryCode::from_random([0x00, 0x44, 0x32, 0x14, 0xc7, 0x42, 0x54, 0xb6, 0x35, 0xcf]);
        for typed in [
            "0123-4567-89AB-CDEF",
            "o123 4567 89ab cdef",
            "O1234567-89abcdef",
            "0l23-4567-89AB-CDEF",
        ] {
            assert_eq!(hash_presented(typed), code.hash(), "{typed}");
        }
        assert_ne!(hash_presented("0123-4567-89AB-CDEE"), code.hash());
    }

    #[test]
    fn debug_prints_no_code() {
        let code = RecoveryCode::from_random([7; RECOVERY_CODE_BYTES]);
        assert!(!format!("{code:?}").contains(code.as_str()));
    }
}
