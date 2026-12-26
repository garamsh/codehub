//! Bodies, kept apart from the skeleton of a record so that they can be removed (ADR 0115), and
//! the body `used`: the permissions a statement or a move used.

use std::cmp::Ordering;
use std::collections::BTreeSet;

use super::canonical::{Object, Value};
use super::digest::{BodyDigest, sha256};
use super::field::{Count, Id, Text, Time};
use super::who::Actor;

/// A body: its bytes and the 32 random bytes kept with it, so that a removed body cannot be
/// guessed from its digest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Body {
    salt: [u8; 32],
    bytes: Vec<u8>,
}

impl Body {
    /// The body `bytes`, with `salt` drawn at random by whoever makes it.
    #[must_use]
    pub const fn new(salt: [u8; 32], bytes: Vec<u8>) -> Self {
        Self { salt, bytes }
    }

    /// The random bytes kept with it.
    #[must_use]
    pub const fn salt(&self) -> [u8; 32] {
        self.salt
    }

    /// Its bytes.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Its digest: the SHA-256 of `codehub body v1`, a zero byte, the random bytes and the body.
    #[must_use]
    pub fn digest(&self) -> BodyDigest {
        BodyDigest::from_bytes(sha256(&[b"codehub body v1\0", &self.salt, &self.bytes]))
    }
}

/// Whether `bodies` are exactly those `named` names by digest, each once.
#[must_use]
pub fn named_exactly(named: &[Option<BodyDigest>], bodies: &[Body]) -> bool {
    let mut named: Vec<BodyDigest> = named.iter().flatten().copied().collect();
    let mut given: Vec<BodyDigest> = bodies.iter().map(Body::digest).collect();
    named.sort_unstable();
    given.sort_unstable();
    named == given
}

/// Who a grant is to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Holder {
    /// A principal.
    Principal(Id),
    /// A team, by its name.
    Team(Text),
}

/// One of codehub's own grants that a statement or a move used. Grants are in order of the
/// principal, the team, the action and the prefix, a grant to a team, which names no principal,
/// before one to a principal (ADR 0121).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grant {
    /// Who holds it.
    pub holder: Holder,
    /// The action it grants.
    pub action: Text,
    /// The prefix of the paths it covers.
    pub prefix: Text,
}

impl Grant {
    fn key(&self) -> (Option<Id>, Option<&Text>, &Text, &Text) {
        let (principal, team) = match &self.holder {
            Holder::Principal(principal) => (Some(*principal), None),
            Holder::Team(team) => (None, Some(team)),
        };
        (principal, team, &self.action, &self.prefix)
    }
}

impl Ord for Grant {
    fn cmp(&self, other: &Self) -> Ordering {
        self.key().cmp(&other.key())
    }
}

impl PartialOrd for Grant {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// What a question to an outside was about, in order of its type's bytes, then its id's.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Resource {
    /// Its type.
    pub kind: Text,
    /// Its id.
    pub id: Text,
}

/// A question asked of an outside, with its whole context and the answer. Questions are in order
/// of the principal, the actor, the action, the resource, the path, when it was asked and the
/// answer, where none is before any (ADR 0121).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    /// The principal asked about.
    pub principal: Id,
    /// The bot that acted, where one did.
    pub actor: Option<Actor>,
    /// The action asked about.
    pub action: Text,
    /// The resource asked about.
    pub resource: Option<Resource>,
    /// The path asked about.
    pub path: Option<Text>,
    /// The answer.
    pub allowed: bool,
    /// When it was asked.
    pub asked_at: Time,
}

impl Question {
    /// What it asked about, the first part of its order.
    fn context(&self) -> (Id, Option<&Actor>, &Text, Option<&Resource>, Option<&Text>) {
        (
            self.principal,
            self.actor.as_ref(),
            &self.action,
            self.resource.as_ref(),
            self.path.as_ref(),
        )
    }
}

impl Ord for Question {
    fn cmp(&self, other: &Self) -> Ordering {
        self.context()
            .cmp(&other.context())
            .then_with(|| (self.asked_at, self.allowed).cmp(&(other.asked_at, other.allowed)))
    }
}

impl PartialOrd for Question {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Where the permissions came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Permissions {
    /// codehub's own grants: the copy's number and each grant.
    Grants {
        /// The number of the copy of permissions.
        copy: Count,
        /// The grants used.
        grants: BTreeSet<Grant>,
    },
    /// An outside: each question asked.
    Questions(BTreeSet<Question>),
}

/// The permissions a statement or a move used, kept as a body of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Used {
    /// The paths they were used for, each as it came, in the order of its bytes.
    pub paths: BTreeSet<Text>,
    /// The permissions.
    pub permissions: Permissions,
}

impl Used {
    /// The body's bytes: the object in the bytes of RFC 8785.
    #[must_use]
    pub fn bytes(&self) -> Vec<u8> {
        let mut object = Object::new();
        Text::set_list_in(&self.paths, &mut object, "paths");
        match &self.permissions {
            Permissions::Grants { copy, grants } => {
                object.set("copy", copy.value());
                object.set_list("grants", grants.iter().map(grant).collect());
            }
            Permissions::Questions(questions) => {
                object.set_list("questions", questions.iter().map(question).collect());
            }
        }
        Value::Object(object).canonical()
    }
}

fn grant(grant: &Grant) -> Value {
    let mut object = Object::new();
    match &grant.holder {
        Holder::Principal(principal) => object.set("principal", principal.value()),
        Holder::Team(team) => team.set_in(&mut object, "team"),
    }
    grant.action.set_in(&mut object, "action");
    grant.prefix.set_in(&mut object, "prefix");
    Value::Object(object)
}

fn question(question: &Question) -> Value {
    let mut object = Object::new();
    object.set("principal", question.principal.value());
    object.set_some("actor", question.actor.as_ref().map(Actor::value));
    question.action.set_in(&mut object, "action");
    if let Some(resource) = &question.resource {
        let mut inner = Object::new();
        resource.kind.set_in(&mut inner, "type");
        resource.id.set_in(&mut inner, "id");
        object.set("resource", Value::Object(inner));
    }
    if let Some(path) = &question.path {
        path.set_in(&mut object, "path");
    }
    object.set("allowed", Value::Bool(question.allowed));
    object.set("asked_at", question.asked_at.value());
    Value::Object(object)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The body `used` of ADR 0115's test vector.
    pub(crate) fn vector_used() -> Used {
        let principal: Id = "01890a5d-ac96-774b-bcce-b302099a8057".parse().unwrap();
        Used {
            paths: BTreeSet::from([Text::from("docs/link"), Text::from("src/run")]),
            permissions: Permissions::Grants {
                copy: Count::new(9).unwrap(),
                grants: BTreeSet::from([
                    Grant {
                        holder: Holder::Principal(principal),
                        action: Text::from("write"),
                        prefix: Text::from("docs"),
                    },
                    Grant {
                        holder: Holder::Principal(principal),
                        action: Text::from("write"),
                        prefix: Text::from("src"),
                    },
                ]),
            },
        }
    }

    #[test]
    fn gives_the_body_test_vector_of_adr_0115() {
        let body = Body::new([0x11; 32], b"Looks right.".to_vec());
        assert_eq!(
            body.digest().to_string(),
            "body-v1:0321201a704ff74418b54c0c0a8ae4d7ab460f18b4afe69be30649282732b6ba"
        );
    }

    #[test]
    fn gives_the_permissions_used_of_adr_0115_and_their_body() {
        let bytes = vector_used().bytes();
        assert_eq!(
            String::from_utf8(bytes.clone()).unwrap(),
            "{\"copy\":9,\"grants\":[{\"action\":\"write\",\"prefix\":\"docs\",\"principal\":\"01890a5d-ac96-774b-bcce-b302099a8057\"},{\"action\":\"write\",\"prefix\":\"src\",\"principal\":\"01890a5d-ac96-774b-bcce-b302099a8057\"}],\"paths\":[\"docs/link\",\"src/run\"]}"
        );
        assert_eq!(
            Body::new([0x22; 32], bytes).digest().to_string(),
            "body-v1:2899e2e760228f3b37d0275448f9735df59c9f0a08a86de14b72fad297a9fd66"
        );
    }

    #[test]
    fn a_path_that_is_not_utf8_has_every_paths_bytes_beside_the_list() {
        let mut used = vector_used();
        used.paths.remove(&Text::from("src/run"));
        used.paths.insert(Text::new(b"src/\xffrun".to_vec()));
        assert_eq!(
            String::from_utf8(used.bytes()).unwrap(),
            "{\"copy\":9,\"grants\":[{\"action\":\"write\",\"prefix\":\"docs\",\"principal\":\"01890a5d-ac96-774b-bcce-b302099a8057\"},{\"action\":\"write\",\"prefix\":\"src\",\"principal\":\"01890a5d-ac96-774b-bcce-b302099a8057\"}],\"paths\":[\"docs/link\",\"src/\u{fffd}run\"],\"paths_base64\":[\"ZG9jcy9saW5r\",\"c3JjL/9ydW4=\"]}"
        );
    }

    #[test]
    fn another_salt_gives_another_digest_of_the_same_body() {
        let bytes = b"Looks right.".to_vec();
        assert_ne!(
            Body::new([0x11; 32], bytes.clone()).digest(),
            Body::new([0x12; 32], bytes).digest()
        );
    }

    #[test]
    fn grants_are_in_order_a_team_before_a_principal_whatever_order_they_came_in() {
        let principal: Id = "01890a5d-ac96-774b-bcce-b302099a8057".parse().unwrap();
        let grant = |holder: Holder, action: &str, prefix: &str| Grant {
            holder,
            action: Text::from(action),
            prefix: Text::from(prefix),
        };
        let used = Used {
            paths: BTreeSet::from([Text::from("src/run"), Text::from("docs/link")]),
            permissions: Permissions::Grants {
                copy: Count::new(9).unwrap(),
                grants: BTreeSet::from([
                    grant(Holder::Principal(principal), "write", "src"),
                    grant(Holder::Team(Text::from("core")), "write", "docs"),
                    grant(Holder::Principal(principal), "read", "src"),
                    grant(Holder::Team(Text::from("core")), "read", "docs"),
                    grant(Holder::Team(Text::from("app")), "write", "src"),
                    grant(Holder::Principal(principal), "write", "src"),
                ]),
            },
        };
        assert_eq!(
            String::from_utf8(used.bytes()).unwrap(),
            concat!(
                "{\"copy\":9,\"grants\":[",
                "{\"action\":\"write\",\"prefix\":\"src\",\"team\":\"app\"},",
                "{\"action\":\"read\",\"prefix\":\"docs\",\"team\":\"core\"},",
                "{\"action\":\"write\",\"prefix\":\"docs\",\"team\":\"core\"},",
                "{\"action\":\"read\",\"prefix\":\"src\",\"principal\":\"01890a5d-ac96-774b-bcce-b302099a8057\"},",
                "{\"action\":\"write\",\"prefix\":\"src\",\"principal\":\"01890a5d-ac96-774b-bcce-b302099a8057\"}",
                "],\"paths\":[\"docs/link\",\"src/run\"]}"
            )
        );
    }

    #[test]
    fn questions_are_in_order_of_what_they_asked_none_before_any() {
        let principal: Id = "01890a5d-ac96-774b-bcce-b302099a8057".parse().unwrap();
        let at = |micros: i64| Time::from_unix_micros(1_767_323_045_000_000 + micros).unwrap();
        let asked = Question {
            principal,
            actor: None,
            action: Text::from("write"),
            resource: None,
            path: None,
            allowed: true,
            asked_at: at(0),
        };
        let questions = [
            Question {
                actor: Some(Actor {
                    issuer: Text::from("https://bots.example.invalid"),
                    subject: Text::from("bot"),
                }),
                ..asked.clone()
            },
            Question {
                path: Some(Text::from("src")),
                ..asked.clone()
            },
            Question {
                resource: Some(Resource {
                    kind: Text::from("repository"),
                    id: Text::from("7"),
                }),
                ..asked.clone()
            },
            Question {
                allowed: false,
                asked_at: at(1),
                ..asked.clone()
            },
            asked.clone(),
            Question {
                allowed: false,
                ..asked.clone()
            },
            asked,
        ];
        let used = Used {
            paths: BTreeSet::new(),
            permissions: Permissions::Questions(questions.into_iter().collect()),
        };
        assert_eq!(
            String::from_utf8(used.bytes()).unwrap(),
            concat!(
                "{\"questions\":[",
                "{\"action\":\"write\",\"allowed\":false,\"asked_at\":\"2026-01-02T03:04:05.000000Z\",\"principal\":\"01890a5d-ac96-774b-bcce-b302099a8057\"},",
                "{\"action\":\"write\",\"allowed\":true,\"asked_at\":\"2026-01-02T03:04:05.000000Z\",\"principal\":\"01890a5d-ac96-774b-bcce-b302099a8057\"},",
                "{\"action\":\"write\",\"allowed\":false,\"asked_at\":\"2026-01-02T03:04:05.000001Z\",\"principal\":\"01890a5d-ac96-774b-bcce-b302099a8057\"},",
                "{\"action\":\"write\",\"allowed\":true,\"asked_at\":\"2026-01-02T03:04:05.000000Z\",\"path\":\"src\",\"principal\":\"01890a5d-ac96-774b-bcce-b302099a8057\"},",
                "{\"action\":\"write\",\"allowed\":true,\"asked_at\":\"2026-01-02T03:04:05.000000Z\",\"principal\":\"01890a5d-ac96-774b-bcce-b302099a8057\",\"resource\":{\"id\":\"7\",\"type\":\"repository\"}},",
                "{\"action\":\"write\",\"actor\":{\"issuer\":\"https://bots.example.invalid\",\"subject\":\"bot\"},\"allowed\":true,\"asked_at\":\"2026-01-02T03:04:05.000000Z\",\"principal\":\"01890a5d-ac96-774b-bcce-b302099a8057\"}",
                "]}"
            )
        );
    }
}
