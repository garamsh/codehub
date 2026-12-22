# ADR 0100: A bot acts within its owner's authority, on a short token the login module issues by exchange with the owner as `sub` and the bot as `act`

> Status: accepted; a cluster proving each exchange by its SPIFFE workload identity alone, "the first release uses none" for clusters, and "or to a person" for a bot running on a cluster superseded by ADR-0108
> Date: 2026-12-21

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0092 puts a login module in codehub's install and gives a bot one owner, used only to show who answers for the bot and to switch it off: the owner is never asked in a decision, and a bot may hold more than its owner (issue #437, decision of 2026-12-16). It does not say what a bot's token looks like.

The organisation adopted a bot identity standard, decided in garamsh/codehub#447 item 21 (comment 7900938716), that replaces that rule with delegation, the meaning RFC 8693 gives a token whose `sub` is the party on whose behalf it acts and whose `act` is the party acting:

- Three roles: the owner, a person or an organisation (or a team), is the token's `sub`; the device, a desktop daemon or a cluster, authenticates once and obtains tokens for bots; the bot is the token's `act`. An organisation's bot has the organisation as owner.
- A bot works only within its owner's authority. A bot that needs more is given an organisation as its owner. The owner is still shown for accountability and can switch the bot off.
- A bot's token has the owner as `sub` and the bot as `act`, one audience, a lifetime of at most 10 minutes, a scope narrowed from the owner's, and a `cnf` binding it to the bot's key, by DPoP (RFC 9449) or mutual TLS (RFC 8705). A nested `act` records earlier actors and is never used to decide.
- A bot's id is a garam GRN, `grn:<scope>/iam/bot/<opaque unique value>`: it never changes, is never reused, and stays the same when the owner changes.
- The owner authenticates once per device. A desktop daemon holds a refresh token bound to its own key; a cluster authenticates once when it is registered and then proves with its SPIFFE workload identity that bot X runs on a cluster the organisation registered. Either exchanges (RFC 8693) for short bot tokens, so no person handles a bot's token. The device a token came from is recorded in the token for audit only, never in `sub`. Three switches stop a bot: the owner suspended, the device disconnected, the one bot switched off.

ADR 0092's bot bullet contradicts the first two: a bot holding more than its owner is the case delegation rules out, and "never asked in a decision" is false wherever a system that reads only `sub` decides for the owner.

Alternatives not taken:

- **A bot as a principal of its own** (`sub` the bot, the owner as a claim for display). It keeps ADR 0092's rule, but every system that does not know bots sees a stranger and must be granted the bot separately, which the standard set out to avoid.
- **Both token forms**, delegated and the bot's own. Two token shapes, two paths in every app, and a bot able to pick the form that grants more.
- **Editing ADR 0092 in place.** ADRs are append-only (`docs/architecture/README.md` §Rules, rule 2).

## Decision

- **A bot acts within its owner's authority.** What a bot may do is what its owner may do, narrowed by what the owner delegated to it. A bot that needs more than a person holds is given an organisation as its owner. A bot has one owner, a person, an organisation or a team; an organisation's bot has the organisation as owner. A cluster is never an owner: it is a device.
- **The login module issues a bot's token only by RFC 8693 exchange** at a device's request, of the owner's token from a desktop daemon or on a cluster's SPIFFE proof, never by sign-in of the bot: `sub` is the owner's subject, the same value the owner signs in with; `act.sub` is the bot's id and `act.iss` the login module's issuer; `aud` is codehub's one audience (ADR 0028) and nothing else; `exp` is at most 10 minutes after `iat`; `scope` is within the owner's authority, the owner's token where one was exchanged, and the bot's delegation; `cnf` names the bot's key, `jkt` for DPoP or `x5t#S256` for mutual TLS; `client_id` (RFC 8693 §4.3) names the device the exchange came from, for audit only. It issues no refresh token with a bot's token.
- **The device slot is extensible** (organisation standard, `specs/bot-identity/` in garamsh/garam, tag `specs/bot-identity/v0.1.0`: https://github.com/garamsh/garam/tree/specs/bot-identity/v0.1.0/specs/bot-identity): a device is named by its own GRN, `grn:<scope>/iam/device/<opaque>`, with a non-exportable key; device kinds are open; attestation is pluggable (none, TPM, SPIFFE, cloud instance identity), and the first release uses none; device attributes may later reach policy.
- **An exchange by a bot for a further bot** keeps the earlier actor nested inside the new `act`, and its scope stays within the token it exchanged.
- **A bot's id** in the login module is `grn:<scope>/iam/bot/<value>`, the value a UUIDv7 carrying nothing of the owner, kept when the owner changes and never reused. What `<scope>` holds for a person's, an organisation's or a team's bot is decided by the change that builds the module.
- **A device is a client of the login module** with an id of its own, `grn:<scope>/iam/device/<UUIDv7>`, which is the `client_id` of the tokens it obtains and never their `sub`. A desktop daemon is registered when its owner signs in on it, once, and holds a refresh token bound to the daemon's key. A cluster is registered once by an organisation and authenticates each exchange by its SPIFFE workload identity (ADR 0093), proving that bot X runs on a cluster that organisation registered; it holds no refresh token. Either exchanges for bot tokens.
- **The login module refuses an exchange** when the owner, a person or an organisation, is suspended, when the device, a desktop or a cluster, is disconnected, or when the bot is switched off or not the owner's. These are the three switches, and the login module holds them all; codehub's core holds no bot list.
- **Where garam is the provider**, garam issues bot tokens of the same shape and holds bots, owners and switches; codehub builds none of it.
- **What this supersedes:** ADR 0092's bullet "A bot has one owner": the owner used for two things only, never asked in a decision, a bot able to hold more than its owner, and the consequence that a bot is switched off at sign-in. The rest of ADR 0092 stands, its login module, its first scope and its port included.

## Consequences

- A bot can do nothing its owner cannot, wherever the owner's grants are what decide; removing a person's grants removes their bots' too.
- A bot that needs more than any person holds needs an organisation as owner, and someone shown to answer for it there.
- A bot running on a cluster belongs to an organisation, or to a person, and the cluster is only where its tokens come from; disconnecting the cluster stops its bots without suspending their owners.
- A system that reads only `sub` decides a bot's call as its owner's, within the token's audience and lifetime; the scope and the key binding protect only where they are checked, which codehub does under ADR 0102.
- A switch takes effect at the next exchange, so a token issued before it works for at most 10 minutes, or stops at once where introspection is used (ADR 0029).
- The login module gains an exchange endpoint, per-device clients, refresh tokens bound to a key and cluster registrations proved by SPIFFE, beyond ADR 0092's first scope.

## Signs the decision was wrong

- Many bots need more than their owner holds and cannot be moved to an organisation as owner, so a bot's own token is asked for again.
- Owners switch off whole devices to stop one bot because the per-bot switch is not reached in time.
- Systems that do not check scope or key binding are where a bot's misuse is found, often enough that 10 minutes of the owner's authority is the cost that matters.
