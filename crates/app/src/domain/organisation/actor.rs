//! The party acting for a principal, read from the token's `act` (ADR 0101). The actor is no
//! principal: it is kept as its issuer's and subject's text, never linked or given an id, and no
//! decision is asked for it.

use std::fmt;

use super::delegation::{Delegation, Scope};
use super::principal::{Identity, InvalidIdentity};

/// The party a token names as acting for its principal: the issuer and subject of the token's
/// outermost `act`, a bot for a bot's token (ADR 0100).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Actor {
    issuer: String,
    subject: String,
}

impl Actor {
    /// The actor `subject` of `issuer`, held to the rules of an [`Identity`] and holding no control
    /// character in its subject, which the author text of a changeset carries (ADR 0101).
    ///
    /// # Errors
    ///
    /// [`InvalidIdentity::Issuer`] where `issuer` is empty or holds whitespace,
    /// [`InvalidIdentity::Subject`] where `subject` is empty, and
    /// [`InvalidIdentity::ActorSubject`] where `subject` holds a control character.
    pub fn new(issuer: &str, subject: &str) -> Result<Self, InvalidIdentity> {
        let checked = Identity::new(issuer, subject)?;
        if subject.chars().any(char::is_control) {
            return Err(InvalidIdentity::ActorSubject);
        }
        Ok(Self {
            issuer: checked.issuer().to_owned(),
            subject: checked.subject().to_owned(),
        })
    }

    /// Who issued the actor's id.
    #[must_use]
    pub fn issuer(&self) -> &str {
        &self.issuer
    }

    /// The actor's id within its issuer, a bot's GRN for a bot (ADR 0100).
    #[must_use]
    pub fn subject(&self) -> &str {
        &self.subject
    }
}

/// The issuer, a space, then the subject, as an [`Identity`] is written.
impl fmt::Display for Actor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.issuer, self.subject)
    }
}

/// One `act` object as a verifier read it from a token: its `iss` where present, and its `sub`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ActEntry<'a> {
    /// The object's `iss`; absent where the actor's issuer is the token's.
    pub issuer: Option<&'a str>,
    /// The object's `sub`.
    pub subject: &'a str,
}

/// What a token says of the party acting for its principal (ADR 0101): the actor, the earlier
/// actors nested below it, the device and the run the token was obtained for, and what it
/// delegates to the actor (ADR 0102). Only the actor is stored with a record or shown; the chain,
/// the device and the run are for the audit record of the call alone.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Act {
    actor: Actor,
    chain: Vec<Actor>,
    device: Option<String>,
    run: Option<String>,
    delegation: Option<Delegation>,
}

impl Act {
    /// The act of a token issued by `token_issuer` whose `act` objects are `entries`, outermost
    /// first, an entry without an issuer taking the token's; `device` is the token's `client_id`
    /// and `run` its `bot_run`, where it carries them. `None` where there is no entry: a token
    /// without `act` has no actor.
    ///
    /// # Errors
    ///
    /// The [`InvalidIdentity`] of the first entry whose issuer or subject breaks the rules of an
    /// [`Identity`].
    pub fn from_entries<'a>(
        token_issuer: &str,
        entries: impl IntoIterator<Item = ActEntry<'a>>,
        device: Option<String>,
        run: Option<String>,
    ) -> Result<Option<Self>, InvalidIdentity> {
        let mut actors = entries
            .into_iter()
            .map(|entry| Actor::new(entry.issuer.unwrap_or(token_issuer), entry.subject));
        let Some(actor) = actors.next().transpose()? else {
            return Ok(None);
        };
        let chain = actors.collect::<Result<Vec<_>, _>>()?;
        Ok(Some(Self {
            actor,
            chain,
            device,
            run,
            delegation: None,
        }))
    }

    /// The act of `actor` as a record keeps it: the actor alone, since its chain, device and run
    /// are not stored (ADR 0101), delegating the `scope` its token named where the record kept
    /// one, and nothing where it did not. The record keeps no lifetime: the token has expired by
    /// the time the record is read, so the delegation is taken to have expired at the epoch and
    /// lends no lifetime to anything issued on it (ADR 0102).
    #[must_use]
    pub fn recorded(actor: Actor, scope: Option<Scope>) -> Self {
        Self {
            actor,
            chain: Vec::new(),
            device: None,
            run: None,
            delegation: scope.map(|scope| Delegation::new(scope, 0)),
        }
    }

    /// The act, delegating `delegation` to the actor: what its token's checked terms allow
    /// (ADR 0102).
    #[must_use]
    pub fn delegated(self, delegation: Delegation) -> Self {
        Self {
            delegation: Some(delegation),
            ..self
        }
    }

    /// What the token delegates to the actor; `None` where nothing is delegated, and then the
    /// actor may take no action.
    #[must_use]
    pub const fn delegation(&self) -> Option<&Delegation> {
        self.delegation.as_ref()
    }

    /// The party acting now: the token's outermost `act`.
    #[must_use]
    pub const fn actor(&self) -> &Actor {
        &self.actor
    }

    /// The earlier actors, nested below the outermost, outermost first. Recorded, never decided by.
    #[must_use]
    pub fn chain(&self) -> &[Actor] {
        &self.chain
    }

    /// The chain as the audit record writes it: each earlier actor as an [`Identity`] is written,
    /// outermost first, separated by `, `; empty where there is none.
    #[must_use]
    pub fn chain_text(&self) -> String {
        self.chain
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// The device the token was obtained for, its `client_id` (ADR 0100). Recorded only.
    #[must_use]
    pub fn device(&self) -> Option<&str> {
        self.device.as_deref()
    }

    /// The workspace or run the token was obtained for, its `bot_run`. Recorded only.
    #[must_use]
    pub fn run(&self) -> Option<&str> {
        self.run.as_deref()
    }
}

/// The author text of a changeset a caller lands (ADR 0101): the principal's identity, followed,
/// where a party acts for it, by ` (bot <actor subject>)`.
#[derive(Clone, Copy, Debug)]
pub struct Author<'a> {
    /// The identity the caller's credential was verified as.
    pub identity: &'a Identity,
    /// The party acting for it, where one does.
    pub actor: Option<&'a Actor>,
}

impl fmt::Display for Author<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.identity)?;
        if let Some(actor) = self.actor {
            write!(f, " (bot {})", actor.subject())?;
        }
        Ok(())
    }
}

/// The actor subject an author text names in the form [`Author`] writes, ` (bot <subject>)` at its
/// end; `None` where the text does not end so.
#[must_use]
pub fn bot_in(author: &str) -> Option<&str> {
    let inner = author.strip_suffix(')')?;
    let at = inner.rfind(" (bot ")?;
    let subject = inner.get(at + " (bot ".len()..)?;
    (!subject.is_empty() && at > 0).then_some(subject)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ISSUER: &str = "https://login.test";

    #[test]
    fn the_bot_an_author_text_names_is_read_back_from_its_end() {
        let identity = Identity::new(ISSUER, "ada").unwrap();
        let actor = Actor::new(ISSUER, "grn:acme/iam/bot/b").unwrap();
        let text = Author {
            identity: &identity,
            actor: Some(&actor),
        }
        .to_string();
        assert_eq!(bot_in(&text), Some("grn:acme/iam/bot/b"));
        // The control: the owner's own author text names no bot.
        let own = Author {
            identity: &identity,
            actor: None,
        }
        .to_string();
        assert_eq!(bot_in(&own), None);
        assert_eq!(bot_in("ada (bot )"), None);
        assert_eq!(bot_in(" (bot b)"), None);
    }

    fn entry<'a>(issuer: Option<&'a str>, subject: &'a str) -> ActEntry<'a> {
        ActEntry { issuer, subject }
    }

    #[test]
    fn the_outermost_entry_is_the_actor_and_the_rest_its_chain_outermost_first() {
        let act = Act::from_entries(
            ISSUER,
            [
                entry(None, "grn:acme/iam/bot/b"),
                entry(Some("https://other.test"), "grn:acme/iam/bot/a"),
                entry(None, "grn:acme/iam/bot/first"),
            ],
            Some("grn:acme/iam/device/d".to_owned()),
            Some("run-1".to_owned()),
        )
        .unwrap()
        .unwrap();

        assert_eq!(
            act.actor(),
            &Actor::new(ISSUER, "grn:acme/iam/bot/b").unwrap()
        );
        assert_eq!(
            act.chain(),
            [
                Actor::new("https://other.test", "grn:acme/iam/bot/a").unwrap(),
                Actor::new(ISSUER, "grn:acme/iam/bot/first").unwrap(),
            ]
        );
        assert_eq!(act.device(), Some("grn:acme/iam/device/d"));
        assert_eq!(act.run(), Some("run-1"));
        assert_eq!(
            act.chain_text(),
            "https://other.test grn:acme/iam/bot/a, https://login.test grn:acme/iam/bot/first"
        );
    }

    #[test]
    fn an_entry_naming_its_issuer_keeps_it_and_one_without_takes_the_tokens() {
        let named = Act::from_entries(ISSUER, [entry(Some("https://bots.test"), "b")], None, None)
            .unwrap()
            .unwrap();
        let unnamed = Act::from_entries(ISSUER, [entry(None, "b")], None, None)
            .unwrap()
            .unwrap();

        assert_eq!(named.actor().issuer(), "https://bots.test");
        assert_eq!(unnamed.actor().issuer(), ISSUER);
        assert!(named.chain().is_empty());
        assert_eq!(named.chain_text(), "");
    }

    #[test]
    fn no_entry_is_no_act() {
        assert_eq!(Act::from_entries(ISSUER, [], None, None), Ok(None));
    }

    #[test]
    fn refuses_an_empty_subject_or_a_spaced_issuer_at_any_depth() {
        assert!(
            Act::from_entries(ISSUER, [entry(None, "b"), entry(None, "a")], None, None).is_ok()
        );
        assert_eq!(
            Act::from_entries(ISSUER, [entry(None, "")], None, None),
            Err(InvalidIdentity::Subject)
        );
        assert_eq!(
            Act::from_entries(ISSUER, [entry(Some("a b"), "b")], None, None),
            Err(InvalidIdentity::Issuer)
        );
        assert_eq!(
            Act::from_entries(ISSUER, [entry(None, "b"), entry(None, "")], None, None),
            Err(InvalidIdentity::Subject)
        );
    }

    #[test]
    fn refuses_a_subject_holding_a_control_character_at_any_depth() {
        for subject in [
            "grn:acme/iam/bot/b\nforged",
            "b\r",
            "b\u{0}",
            "\u{7f}b",
            "b\u{85}",
        ] {
            assert_eq!(
                Act::from_entries(ISSUER, [entry(None, subject)], None, None),
                Err(InvalidIdentity::ActorSubject),
                "{subject:?}"
            );
            assert_eq!(
                Act::from_entries(ISSUER, [entry(None, "b"), entry(None, subject)], None, None),
                Err(InvalidIdentity::ActorSubject),
                "{subject:?}"
            );
        }
        // The control: a subject with spaces and characters beyond ASCII, none of them controls.
        assert!(Act::from_entries(ISSUER, [entry(None, "bot b é")], None, None).is_ok());
    }

    #[test]
    fn an_author_names_the_bot_after_the_identity_and_nothing_without_one() {
        let identity = Identity::new(ISSUER, "ada").unwrap();
        let bot = Actor::new(ISSUER, "grn:acme/iam/bot/b").unwrap();

        assert_eq!(
            Author {
                identity: &identity,
                actor: Some(&bot)
            }
            .to_string(),
            "https://login.test ada (bot grn:acme/iam/bot/b)"
        );
        assert_eq!(
            Author {
                identity: &identity,
                actor: None
            }
            .to_string(),
            "https://login.test ada"
        );
    }
}
