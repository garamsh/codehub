# ADR 0087: A token is decided for its `sub`, and `act` is ignored

> Status: accepted; partly superseded by ADR-0101 and ADR-0102 for tokens that carry `act`
> Date: 2026-12-05

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

garam-bot ADR 0054 (garam-bot at `0b5df5c4e35586ad345ec11787805e14b79ce36a`) gives a bot's workspace a JWT from garam's issuer for codehub's audience: `sub` is the bot's GRN `grn:<org>/iam/bot/<declaration id>`, `act.sub` (RFC 8693 §4.1) is the GRN of the place the bot acts for, it lives at most an hour, and it carries no `cnf`, so it is not bound to its sender. codehub knows one kind of principal (ADR 0027), and had not said what it does with a token that names an actor.

Alternatives not taken:

- **Send `act` to the decision point**, as context or as a subject property. The port would carry a token's claim, which no port does (ADR 0006), and garam's policy can use the place through its own records.
- **Take `act.sub` as the subject, or require both to be allowed.** The place is not the caller, and either rule is a branch for one kind of principal.
- **Require `act` or `cnf`.** Requiring `act` would refuse every person's token. garam binds these tokens to no key, so requiring `cnf` would refuse every bot.

## Decision

The principal of a token is its issuer and its `sub`, and every decision is asked for that principal. `act` is neither required, read, kept nor sent. A token without `cnf` is accepted as a bearer token (RFC 6750).

## Consequences

- A bot's token is verified and decided like any other, with no code of its own.
- A grant or a policy cannot depend on the claim `act`. One that depends on the place reads it from the decision point's own records.
- Whoever holds the token can use it until it expires; the issuer's short lifetime bounds that.
- What codehub records of a call names the bot, not the place.

## Signs the decision was wrong

- A decision point has to tell two places of one bot apart and cannot from its own records.
- An issuer sends tokens whose `sub` is not the party to decide for.
