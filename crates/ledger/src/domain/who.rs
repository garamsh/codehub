//! Who: the same in every record (ADR 0115, "Who, and work sessions").

use std::collections::BTreeSet;

use super::canonical::{Object, Value};
use super::field::{Id, List, Spelled, Text, Time, Unlisted};

/// The principal of what codehub does by itself: a revert it makes, and a move it records for what
/// moved a ref without one. It is the same in every installation and no principal of any: nothing
/// issues it, and the database refuses a principal with it (ADR 0128).
pub const CODEHUB: Id = Id::CODEHUB;

/// The principal of the checks system, which states what a check concluded (ADR 0129). Like
/// [`CODEHUB`] it is the same everywhere and no principal of any installation, and it is another
/// one, since a requirement is met only by the statements of those it names (ADR 0118).
pub const CHECKS: Id = Id::CHECKS;

/// The bot that acted, by the issuer and subject of its token (ADR 0101). Actors are in order of
/// the issuer's bytes, then the subject's.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Actor {
    /// Its issuer.
    pub issuer: Text,
    /// Its subject.
    pub subject: Text,
}

impl Actor {
    /// The actor as a value.
    #[must_use]
    pub fn value(&self) -> Value {
        let mut object = Object::new();
        self.issuer.set_in(&mut object, "issuer");
        self.subject.set_in(&mut object, "subject");
        Value::Object(object)
    }
}

/// How the ledger's server verified who it was. Another method's ADR adds its word
/// (ADR 0121).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// A bearer token.
    Bearer,
}

impl List for Method {
    const FIELD: &'static str = "method";
    const ALL: &'static [Self] = &[Self::Bearer];

    fn as_str(self) -> &'static str {
        match self {
            Self::Bearer => "bearer",
        }
    }
}

/// How and when the ledger's server verified who it was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proof {
    /// The method.
    pub method: Spelled<Method>,
    /// The issuer of the token.
    pub issuer: Text,
    /// When the ledger's server verified it.
    pub verified_at: Time,
    /// When the person last signed in, where the token says so.
    pub signed_in_at: Option<Time>,
    /// Whether that sign-in was made for this statement.
    pub for_this: bool,
}

impl Proof {
    fn value(&self) -> Value {
        let mut object = Object::new();
        object.set("method", self.method.value());
        self.issuer.set_in(&mut object, "issuer");
        object.set("verified_at", self.verified_at.value());
        object.set_some("signed_in_at", self.signed_in_at.map(Time::value));
        object.set("for_this", Value::Bool(self.for_this));
        Value::Object(object)
    }
}

/// Who a record is by: the principal who answers for it, the bot that acted, the work session,
/// how they were verified, and the scope of a bot's token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Who {
    /// The principal who answers for it.
    pub principal: Id,
    /// The bot that acted, where one did.
    pub actor: Option<Actor>,
    /// The work session, where there is one; its absence is recorded by its absence.
    pub session: Option<Id>,
    /// How and when they were verified.
    pub proof: Option<Proof>,
    /// For a bot, the scope of its token (ADR 0117), each as it came, in the order of its bytes.
    pub scope: BTreeSet<Text>,
}

impl Who {
    /// A principal alone, with nothing else known.
    #[must_use]
    pub const fn principal(principal: Id) -> Self {
        Self {
            principal,
            actor: None,
            session: None,
            proof: None,
            scope: BTreeSet::new(),
        }
    }

    /// Whether every word is one of its list.
    ///
    /// # Errors
    ///
    /// [`Unlisted`] for the proof's method where it is not.
    pub fn spelled(&self) -> Result<(), Unlisted> {
        if let Some(proof) = &self.proof {
            proof.method.known()?;
        }
        Ok(())
    }

    /// Who as a value.
    #[must_use]
    pub fn value(&self) -> Value {
        let mut object = Object::new();
        object.set("principal", self.principal.value());
        object.set_some("actor", self.actor.as_ref().map(Actor::value));
        object.set_some("session", self.session.as_ref().map(Id::value));
        object.set_some("proof", self.proof.as_ref().map(Proof::value));
        Text::set_list_in(&self.scope, &mut object, "scope");
        Value::Object(object)
    }
}
