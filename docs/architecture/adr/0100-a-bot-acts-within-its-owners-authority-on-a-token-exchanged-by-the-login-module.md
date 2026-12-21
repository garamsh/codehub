# ADR 0100: A bot acts within its owner's authority, on a short token the login module issues by exchange with the owner as `sub` and the bot as `act`

> Status: accepted
> Date: 2026-12-21

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0092 puts a login module in codehub's install and gives a bot one owner, used only to show who answers for the bot and to switch it off: the owner is never asked in a decision, and a bot may hold more than its owner (issue #437, decision of 2026-12-16). It does not say what a bot's token looks like.

The organisation adopted a bot identity standard on 2026-12-21 that replaces that rule with delegation, the meaning RFC 8693 gives a token whose `sub` is the party on whose behalf it acts and whose `act` is the party acting:

- A bot works only within its owner's authority. A bot that needs more is given an organisation or a cluster as its owner. The owner is still shown for accountability and can switch the bot off.
- A bot's token has the owner as `sub` and the bot as `act`, one audience, a lifetime of at most 10 minutes, a scope narrowed from the owner's, and a `cnf` binding it to the bot's key, by DPoP (RFC 9449) or mutual TLS (RFC 8705). A nested `act` records earlier actors and is never used to decide.
- A bot's id is a garam GRN, `grn:<scope>/iam/bot/<opaque unique value>`: it never changes, is never reused, and stays the same when the owner changes.
- The owner authenticates once. A daemon on each device holds a refresh token bound to its own key and exchanges it (RFC 8693) for short bot tokens, so no person handles a bot's token. Three switches stop a bot: the owner suspended, the device disconnected, the one bot switched off.

ADR 0092's bot bullet contradicts the first two: a bot holding more than its owner is the case delegation rules out, and "never asked in a decision" is false wherever a system that reads only `sub` decides for the owner.

Alternatives not taken:

- **A bot as a principal of its own** (`sub` the bot, the owner as a claim for display). It keeps ADR 0092's rule, but every system that does not know bots sees a stranger and must be granted the bot separately, which the standard set out to avoid.
- **Both token forms**, delegated and the bot's own. Two token shapes, two paths in every app, and a bot able to pick the form that grants more.
- **Editing ADR 0092 in place.** ADRs are append-only (`docs/architecture/README.md` §Rules, rule 2).

## Decision

- **A bot acts within its owner's authority.** What a bot may do is what its owner may do, narrowed by what the owner delegated to it. A bot that needs more than a person holds is given an organisation, or a cluster known to the login module by a linked SPIFFE ID (ADR 0093), as its owner. A bot has one owner, a person, an organisation or a cluster.
- **The login module issues a bot's token only by RFC 8693 exchange** of its owner's token, never by sign-in of the bot: `sub` is the owner's subject, the same value the owner signs in with; `act.sub` is the bot's id and `act.iss` the login module's issuer; `aud` is codehub's one audience (ADR 0028) and nothing else; `exp` is at most 10 minutes after `iat`; `scope` is within both the owner's token and the bot's delegation; `cnf` names the bot's key, `jkt` for DPoP or `x5t#S256` for mutual TLS. It issues no refresh token with a bot's token.
- **An exchange by a bot for a further bot** keeps the earlier actor nested inside the new `act`, and its scope stays within the token it exchanged.
- **A bot's id** in the login module is `grn:<scope>/iam/bot/<value>`, the value a UUIDv7 carrying nothing of the owner, kept when the owner changes and never reused. What `<scope>` holds for a person's, an organisation's or a cluster's bot is decided by the change that builds the module.
- **The owner signs in once per device.** The login module registers each device's daemon as a client of its own and gives it a refresh token bound to the daemon's key; the daemon exchanges for bot tokens.
- **The login module refuses an exchange** when the owner is suspended, when the device's client is disconnected, or when the bot is switched off or not the owner's. These are the three switches, and the login module holds them all; codehub's core holds no bot list.
- **Where garam is the provider**, garam issues bot tokens of the same shape and holds bots, owners and switches; codehub builds none of it.
- **What this supersedes:** ADR 0092's bullet "A bot has one owner": the owner used for two things only, never asked in a decision, a bot able to hold more than its owner, an owner only a person or an organisation, and the consequence that a bot is switched off at sign-in. The rest of ADR 0092 stands, its login module, its first scope and its port included.

## Consequences

- A bot can do nothing its owner cannot, wherever the owner's grants are what decide; removing a person's grants removes their bots' too.
- A bot that needs more than any person holds needs an organisation or a cluster as owner, and someone shown to answer for it there.
- A system that reads only `sub` decides a bot's call as its owner's, within the token's audience and lifetime; the scope and the key binding protect only where they are checked, which codehub does under ADR 0102.
- A switch takes effect at the next exchange, so a token issued before it works for at most 10 minutes, or stops at once where introspection is used (ADR 0029).
- The login module gains an exchange endpoint, per-device clients and refresh tokens bound to a key, beyond ADR 0092's first scope.

## Signs the decision was wrong

- Many bots need more than their owner holds and cannot be moved to an organisation or a cluster as owner, so a bot's own token is asked for again.
- Owners switch off whole devices to stop one bot because the per-bot switch is not reached in time.
- Systems that do not check scope or key binding are where a bot's misuse is found, often enough that 10 minutes of the owner's authority is the cost that matters.
