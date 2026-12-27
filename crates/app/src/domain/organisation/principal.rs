//! Who is calling: a principal named by an opaque id, the identities linked to it, and the caller
//! the application established it for (ADR 0091).

use std::fmt;
use std::str::FromStr;

use super::actor::{Act, Actor, Author};

/// The opaque id codehub names a principal by: a UUIDv7 (RFC 9562, section 5.7). It carries no
/// meaning a client may read, and stored references name a principal by it (ADR 0091).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct PrincipalId([u8; 16]);

/// How many random bytes a new [`PrincipalId`] is drawn from: the 74 random bits of a UUIDv7
/// and the 6 bits its version and variant overwrite.
pub const PRINCIPAL_ID_RANDOM_BYTES: usize = 10;

/// The largest millisecond a UUIDv7 holds: its timestamp field is 48 bits wide.
const MAX_MILLIS: u64 = (1 << 48) - 1;

impl PrincipalId {
    /// The UUIDv7 of the Unix time `unix_millis`, in milliseconds since 1970-01-01T00:00:00Z,
    /// and of `random`, which the caller draws at random. A time past the 48 bits of the field
    /// keeps its low 48 bits.
    #[must_use]
    pub fn new_v7(unix_millis: u64, random: [u8; PRINCIPAL_ID_RANDOM_BYTES]) -> Self {
        let [_, _, a, b, c, d, e, f] = (unix_millis & MAX_MILLIS).to_be_bytes();
        let [r0, r1, r2, r3, r4, r5, r6, r7, r8, r9] = random;
        Self([
            a,
            b,
            c,
            d,
            e,
            f,
            0x70 + r0 % 0x10,
            r1,
            0x80 + r2 % 0x40,
            r3,
            r4,
            r5,
            r6,
            r7,
            r8,
            r9,
        ])
    }
}

/// Why a text is not a principal id.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InvalidPrincipalId {
    /// The text is not a UUID in its 36-character hyphenated form.
    Form,
    /// The UUID is not a version 7 UUID of the RFC 9562 variant.
    Version,
}

impl fmt::Display for InvalidPrincipalId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Form => f.write_str("a principal id is a UUID in its hyphenated form"),
            Self::Version => f.write_str("a principal id is a version 7 UUID"),
        }
    }
}

impl std::error::Error for InvalidPrincipalId {}

/// Where the hyphens of a UUID's hyphenated form stand.
const HYPHENS: [usize; 4] = [8, 13, 18, 23];

impl FromStr for PrincipalId {
    type Err = InvalidPrincipalId;

    /// The id the hyphenated UUID `text` names, its hexadecimal digits in either case.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.len() != 36 {
            return Err(InvalidPrincipalId::Form);
        }
        let mut digits = String::with_capacity(32);
        for (position, character) in text.chars().enumerate() {
            if HYPHENS.contains(&position) {
                if character != '-' {
                    return Err(InvalidPrincipalId::Form);
                }
            } else if character.is_ascii_hexdigit() {
                digits.push(character);
            } else {
                return Err(InvalidPrincipalId::Form);
            }
        }
        let bytes = u128::from_str_radix(&digits, 16)
            .map_err(|_| InvalidPrincipalId::Form)?
            .to_be_bytes();
        let [_, _, _, _, _, _, six, _, eight, ..] = bytes;
        if six >> 4 != 7 || eight >> 6 != 0b10 {
            return Err(InvalidPrincipalId::Version);
        }
        Ok(Self(bytes))
    }
}

/// The lowercase hyphenated form, `xxxxxxxx-xxxx-7xxx-xxxx-xxxxxxxxxxxx`.
impl fmt::Display for PrincipalId {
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

/// Why issuer and subject are not an identity.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InvalidIdentity {
    /// The issuer is empty or holds whitespace.
    Issuer,
    /// The subject is empty.
    Subject,
    /// An actor's subject holds a control character, a line break among them: it is written into
    /// the author text of the changesets the actor lands (ADR 0101).
    ActorSubject,
}

impl fmt::Display for InvalidIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Issuer => f.write_str("an issuer is not empty and holds no whitespace"),
            Self::Subject => f.write_str("a subject is not empty"),
            Self::ActorSubject => f.write_str("an actor's subject holds no control character"),
        }
    }
}

impl std::error::Error for InvalidIdentity {}

/// An identity a principal signs in with: the subject an issuer vouches for (ADR 0021). It is
/// linked to at most one principal (ADR 0091).
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Identity {
    issuer: String,
    subject: String,
}

impl Identity {
    /// The identity `subject` of `issuer`.
    ///
    /// # Errors
    ///
    /// [`InvalidIdentity::Issuer`] where `issuer` is empty or holds whitespace, and
    /// [`InvalidIdentity::Subject`] where `subject` is empty.
    pub fn new(issuer: &str, subject: &str) -> Result<Self, InvalidIdentity> {
        if issuer.is_empty() || issuer.chars().any(char::is_whitespace) {
            return Err(InvalidIdentity::Issuer);
        }
        if subject.is_empty() {
            return Err(InvalidIdentity::Subject);
        }
        Ok(Self {
            issuer: issuer.to_owned(),
            subject: subject.to_owned(),
        })
    }

    /// Who vouches for the subject.
    #[must_use]
    pub fn issuer(&self) -> &str {
        &self.issuer
    }

    /// The subject within its issuer.
    #[must_use]
    pub fn subject(&self) -> &str {
        &self.subject
    }
}

/// The issuer, a space, then the subject: stable, and one text per identity because an issuer
/// holds no whitespace.
impl fmt::Display for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.issuer, self.subject)
    }
}

/// A principal as a decision is asked for it: its id, and the identity it is known by, which for
/// a caller is the one its credential was verified as. The default decision adapter decides by
/// the id; the AuthZEN adapter sends the identity, as it did before principals had ids.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Principal {
    id: PrincipalId,
    identity: Identity,
}

impl Principal {
    /// The principal `id`, known by `identity`.
    #[must_use]
    pub const fn new(id: PrincipalId, identity: Identity) -> Self {
        Self { id, identity }
    }

    /// The principal's id.
    #[must_use]
    pub const fn id(&self) -> PrincipalId {
        self.id
    }

    /// The identity the principal is known by.
    #[must_use]
    pub const fn identity(&self) -> &Identity {
        &self.identity
    }
}

/// A principal the application has established from a presented credential, and the party acting
/// for it where the credential names one (ADR 0101). Only the application constructs one, so a
/// driving operation that takes it acts for a verified identity.
#[derive(Clone, Debug)]
pub struct Caller {
    principal: Principal,
    act: Option<Act>,
}

impl Caller {
    pub(crate) const fn new(principal: Principal, act: Option<Act>) -> Self {
        Self { principal, act }
    }

    /// Who is calling: the principal every decision is asked for.
    #[must_use]
    pub const fn principal(&self) -> &Principal {
        &self.principal
    }

    /// What the credential says of the party acting for the principal; `None` where it names none.
    #[must_use]
    pub const fn act(&self) -> Option<&Act> {
        self.act.as_ref()
    }

    /// The party acting for the principal, a bot for a bot's token; `None` where none acts.
    #[must_use]
    pub fn actor(&self) -> Option<&Actor> {
        self.act.as_ref().map(Act::actor)
    }

    /// The author text of a changeset the caller lands: the principal's identity, and the bot
    /// where one acts (ADR 0101).
    #[must_use]
    pub fn author(&self) -> Author<'_> {
        Author {
            identity: self.principal.identity(),
            actor: self.actor(),
        }
    }
}

impl Caller {
    /// The caller a credential with `act` identifies as `principal`, `act` naming the party acting
    /// for it and what it is delegated, as authentication makes one once the credential's checks
    /// pass (ADR 0102).
    #[must_use]
    pub const fn acting(principal: Principal, act: Act) -> Self {
        Self::new(principal, Some(act))
    }
}

/// Who changed a permission: the principal, and the party that acted for it (ADR 0117).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ChangedBy {
    /// The principal who answers for the change.
    pub principal: PrincipalId,
    /// The party that made it for that principal, a bot for a bot's token; `None` where the
    /// principal made it itself (ADR 0101).
    pub actor: Option<Actor>,
    /// Whether the change was allowed because the principal is an administrator of the
    /// organisation by codehub's own members. It is false where an outside allowed it, and for the
    /// first administrator, who the organisation's creator is made.
    pub as_administrator: bool,
}

impl ChangedBy {
    /// The same party, allowed by something other than codehub's own members.
    #[must_use]
    pub fn allowed_elsewhere(self) -> Self {
        Self {
            as_administrator: false,
            ..self
        }
    }
}

/// `caller` as an administrator of the organisation it changes.
impl From<&Caller> for ChangedBy {
    fn from(caller: &Caller) -> Self {
        Self {
            principal: caller.principal().id(),
            actor: caller.actor().cloned(),
            as_administrator: true,
        }
    }
}

/// The caller a credential without `act` identifies as `principal`: no party acts for it.
impl From<Principal> for Caller {
    fn from(principal: Principal) -> Self {
        Self::new(principal, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONES: [u8; PRINCIPAL_ID_RANDOM_BYTES] = [0xff; PRINCIPAL_ID_RANDOM_BYTES];
    const ZEROS: [u8; PRINCIPAL_ID_RANDOM_BYTES] = [0; PRINCIPAL_ID_RANDOM_BYTES];

    #[test]
    fn issues_a_version_7_uuid_holding_the_millisecond_it_was_issued_at() {
        let id = PrincipalId::new_v7(0x0123_4567_89ab, ONES);
        // The first 48 bits are the millisecond, big-endian.
        assert_eq!(id.to_string(), "01234567-89ab-7fff-bfff-ffffffffffff");
        assert_eq!(
            PrincipalId::new_v7(0, ZEROS).to_string(),
            "00000000-0000-7000-8000-000000000000"
        );
    }

    #[test]
    fn keeps_the_random_bits_beside_the_version_and_the_variant() {
        let id = PrincipalId::new_v7(1, [0xab, 0xcd, 0xff, 0x12, 0, 0, 0, 0, 0, 0x34]);
        assert_eq!(id.to_string(), "00000000-0001-7bcd-bf12-000000000034");
    }

    #[test]
    fn orders_ids_by_the_millisecond_they_were_issued_at() {
        let earlier = PrincipalId::new_v7(1_766_000_000_000, ONES);
        let later = PrincipalId::new_v7(1_766_000_000_001, ZEROS);
        assert!(earlier < later);
    }

    #[test]
    fn reads_back_the_text_it_writes_in_either_case() {
        let id = PrincipalId::new_v7(1_766_000_000_000, [7; PRINCIPAL_ID_RANDOM_BYTES]);
        let text = id.to_string();
        assert_eq!(text.parse::<PrincipalId>(), Ok(id));
        assert_eq!(text.to_uppercase().parse::<PrincipalId>(), Ok(id));
    }

    #[test]
    fn refuses_a_uuid_of_another_version_or_variant_and_text_that_is_no_uuid() {
        assert!(
            "01234567-89ab-7def-8123-456789abcdef"
                .parse::<PrincipalId>()
                .is_ok()
        );
        assert_eq!(
            "01234567-89ab-4def-8123-456789abcdef".parse::<PrincipalId>(),
            Err(InvalidPrincipalId::Version)
        );
        assert_eq!(
            "01234567-89ab-7def-c123-456789abcdef".parse::<PrincipalId>(),
            Err(InvalidPrincipalId::Version)
        );
        assert_eq!(
            "0123456789ab7def8123456789abcdef".parse::<PrincipalId>(),
            Err(InvalidPrincipalId::Form)
        );
        assert_eq!(
            "01234567-89ab-7def-8123-456789abcdeg".parse::<PrincipalId>(),
            Err(InvalidPrincipalId::Form)
        );
        assert_eq!(
            "01234567+89ab-7def-8123-456789abcdef".parse::<PrincipalId>(),
            Err(InvalidPrincipalId::Form)
        );
    }

    #[test]
    fn refuses_an_empty_or_spaced_issuer_and_an_empty_subject() {
        assert!(Identity::new("https://id", "ada").is_ok());
        assert_eq!(Identity::new("", "ada"), Err(InvalidIdentity::Issuer));
        assert_eq!(Identity::new("a b", "ada"), Err(InvalidIdentity::Issuer));
        assert_eq!(
            Identity::new("https://id", ""),
            Err(InvalidIdentity::Subject)
        );
    }

    #[test]
    fn renders_distinct_identities_as_distinct_text() {
        let one = Identity::new("https://id", "a b").unwrap();
        let two = Identity::new("https://id", "a").unwrap();
        assert_eq!(one.to_string(), "https://id a b");
        assert_ne!(one.to_string(), two.to_string());
    }
}
