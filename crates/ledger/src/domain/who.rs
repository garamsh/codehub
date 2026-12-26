//! Who: the same in every record (ADR 0115, "Who, and work sessions").

use super::canonical::{Object, Value};
use super::field::{Id, Text, Time, Word};

/// The bot that acted, by the issuer and subject of its token (ADR 0101).
#[derive(Clone, Debug, PartialEq, Eq)]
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

/// How and when the ledger's server verified who it was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proof {
    /// The method.
    pub method: Word,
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
    /// For a bot, the scope of its token (ADR 0117).
    pub scope: Vec<String>,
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
            scope: Vec::new(),
        }
    }

    /// Who as a value.
    #[must_use]
    pub fn value(&self) -> Value {
        let mut object = Object::new();
        object.set("principal", self.principal.value());
        object.set_some("actor", self.actor.as_ref().map(Actor::value));
        object.set_some("session", self.session.as_ref().map(Id::value));
        object.set_some("proof", self.proof.as_ref().map(Proof::value));
        object.set_list(
            "scope",
            self.scope
                .iter()
                .map(|scope| Value::Text(scope.clone()))
                .collect(),
        );
        Value::Object(object)
    }
}
