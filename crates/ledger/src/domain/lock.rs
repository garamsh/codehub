//! The keys of the advisory locks a write to the ledger takes (ADR 0115, "Step 4 in its order").
//!
//! A key is two 32-bit integers, the kind and the number, which PostgreSQL keeps apart from the
//! keys of one 64-bit integer that codehub's other locks use.

use super::digest::sha256;

/// The key of one advisory lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LockKey {
    /// The kind: 1 for the term, 2 for an organisation's permissions, 3 for a repository's rules.
    pub kind: i32,
    /// The number within the kind.
    pub number: i32,
}

impl LockKey {
    /// The installation's term, which every write takes shared and a takeover exclusive.
    pub const TERM: Self = Self { kind: 1, number: 0 };

    /// The permissions of the organisation named `name`: the first 4 bytes of the SHA-256 of the
    /// name, read as a signed big-endian integer.
    #[must_use]
    pub fn permissions(name: &str) -> Self {
        let [a, b, c, d, ..] = sha256(&[name.as_bytes()]);
        Self {
            kind: 2,
            number: i32::from_be_bytes([a, b, c, d]),
        }
    }

    /// The rules of the repository with the 64-bit id `id`: its low 32 bits, read as a signed
    /// integer.
    #[must_use]
    pub const fn rules(id: i64) -> Self {
        let [.., a, b, c, d] = id.to_be_bytes();
        Self {
            kind: 3,
            number: i32::from_be_bytes([a, b, c, d]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_organisation_and_a_repository_never_share_a_key() {
        assert_eq!(LockKey::rules(7), LockKey { kind: 3, number: 7 });
        assert_eq!(
            LockKey::rules(0x0000_0001_ffff_fffe),
            LockKey {
                kind: 3,
                number: -2
            }
        );
        let acme = LockKey::permissions("acme");
        assert_eq!(acme.kind, 2);
        assert_ne!(acme, LockKey::rules(i64::from(acme.number)));
        assert_ne!(LockKey::TERM, LockKey::rules(0));
        // The SHA-256 of "acme" begins 0x822b33ad (sha256sum).
        assert_eq!(acme.number, i32::from_be_bytes([0x82, 0x2b, 0x33, 0xad]));
    }
}
