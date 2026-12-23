# ADR 0101: codehub records and shows the bot that acted for a principal, read from the token's `act`, and the bot is no principal of its own

> Status: accepted; "the first release uses none" for clusters superseded by ADR-0108
> Date: 2026-12-21

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

Under ADR 0100 a bot's token names its owner in `sub` and the bot in `act`. ADR 0087 decides a token for its `sub` and neither reads nor keeps `act`, and ADR 0091 resolves the identity a token was verified as to its principal's id and stores that id where a caller is recorded. So codehub already accepts a bot's token and decides it as the owner's, and everything the bot does is recorded as the owner's with nothing to tell the owner's own calls from a bot's.

The bot identity standard the organisation adopted (garamsh/codehub#447 item 21 (comment 7900938716)) names three levels for an app: 0 does not know bots and sees the owner; 1 records the bot, keeping `act` in its audit and stored records and showing "the owner's bot"; 2 decides with it. Every app of ours must reach level 1. This ADR is codehub's level 1; ADR 0102 is its level 2.

RFC 8693 §4.1 makes the outermost `act` the current actor and the nested ones earlier actors, which are informational only and not for access decisions. The standard keeps the chain for audit only.

Alternatives not taken:

- **The bot as a principal of its own**, its GRN a linked identity (ADR 0091). One identity would then stand for two principals, the bot's and, through `sub`, the owner's; and a bot linked to its owner's principal would be the owner, which is level 0.
- **The bot's id in every stored row where a principal is**, grants and runner registrations included. A grant is the owner's and a registration names the runner, not the caller who made it; neither records an act.
- **The whole chain in every stored row.** The chain is for audit, and the rows answer who acted, which is the outermost actor.
- **The actor kept only beside the changeset, outside its author text.** The Git export (ADR 0098) and blame read the author, so the bot would not be shown there.

## Decision

- **The actor of a call is the token's outermost `act`**: its `sub`, and its `iss` or, where absent, the token's `iss`. It is read from a verified JWT's claims or an introspection response (ADR 0029), never from anything the caller sends beside the token. A token without `act` has no actor. A token whose `act` is not an object with a string `sub`, whose `sub` there holds a control character (it becomes author text, and a Git commit's author on export), whose `iss` there is not a string, or whose `act` is nested deeper than the verifier reads, is refused as invalid (401).
- **The actor is no principal.** The call's principal is the one the token's identity is linked to (ADR 0091), the owner's; the actor is a property of the call, kept as its issuer and subject text, never linked, given an id or stored in the principal directory. Rate limits stay the principal's, so a bot shares its owner's.
- **The chain is recorded data.** The nested `act` entries below the outermost, each as issuer and subject, outermost first, are kept with the actor in the audit record of the call and used for nothing else.
- **Stored records that name who acted keep the actor beside the principal's id**: a draft, as who opened it; a run, as who started it; a repository's or an organisation's deletion, as who deleted it. A grant, a membership, a runner registration and a rate limit bucket keep no actor.
- **A changeset landed by a bot names the bot in its author text**: the owner's identity text followed by ` (bot <actor subject>)`. The text is part of the changeset's address, so the record cannot be changed afterwards, and blame and the Git export (ADR 0098) show it as the author.
- **Every audit record of a call**, a log line or a span, on every route that identifies its caller, carries the actor and the chain where the call has them, and the device the token came from, its `client_id` (ADR 0100), where the token has an actor. The device is recorded for audit only and kept in no stored row.
- **codehub shows the bot**: `GET /v1/principal` answers `actor` with its `issuer` and `subject` beside the principal's id where the token has one; the API answers a draft's, a run's and a deletion's actor beside its principal; `ch` shows the caller as the owner's bot where `actor` is answered.
- **The device slot is extensible** (organisation standard): a device is named by its own GRN, `grn:<scope>/iam/device/<opaque>`, with a non-exportable key; device kinds are open; attestation is pluggable (none, TPM, SPIFFE, cloud instance identity), and the first release uses none; device attributes may later reach policy.
- **Decisions are not changed here.** Every decision is still asked for the principal alone; ADR 0102 adds the actor.
- **What this supersedes:** ADR 0087's "`act` is neither read nor kept", and its consequence that what codehub records of a call names the bot. ADR 0087's decision for the token's principal, `act` not required and not sent, and bearer tokens stand until ADR 0102.

## Consequences

- An owner and a reviewer can tell which of a principal's drafts, runs, deletions and changesets a bot made, and which bot.
- A token with a malformed `act`, accepted under ADR 0087, is refused.
- The identity port's answer grows an optional actor and chain; the stores for drafts, runs and deletions grow actor columns.
- A changeset a bot lands has a different author text, and so a different address, from the same change landed by its owner.
- A bot's GRN reaches codehub's records only as text, and no record needs rewriting, because a bot's id never changes (ADR 0100).
- An issuer that puts something other than the acting party in `act` has that recorded as a bot; garam-bot's token, whose `act.sub` names the place a bot acts for (ADR 0087), is recorded wrongly until garam issues the shape of ADR 0100.

## Signs the decision was wrong

- Operators need to find every call of one bot across principals and the actor text is not enough, so a bot table is asked for.
- An investigation needs the chain from a stored record rather than the audit log.
- Owners ask for a bot's changeset to carry their own author text alone, because the bot in the author text is noise in history and blame.
