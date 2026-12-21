# ADR 0102: codehub decides a bot's call within its owner's grants, sends the bot to the decision point as `context.actor`, and checks the audience, lifetime, scope and key binding of its token

> Status: accepted
> Date: 2026-12-21

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0100 puts a bot within its owner's authority on a token with the owner as `sub`, the bot as `act`, one audience, a lifetime of at most 10 minutes, a narrowed scope and a `cnf` binding it to the bot's key. ADR 0101 records the bot as the call's actor and still decides for the principal alone. ADR 0087 sends no `act` to the decision point and accepts a token without `cnf` as a bearer token; ADR 0029 leaves token lifetimes to the issuer.

Under those, a bot's token is worth its owner's whole authority in codehub for as long as it lives, to whoever holds it: the scope and the key binding narrow only where they are checked. The bot identity standard the organisation adopted (garamsh/codehub#447 item 21 (comment 7900938716)) names this level 2, an app that decides with the actor and enforces `cnf`, `aud` and scope, and sets it as the goal for our apps.

AuthZEN 1.0 has no place for an actor. The standard places it in `context.actor`, keeping the subject the owner so that a policy that knows nothing of bots answers as before. RFC 8693 §4.1 keeps the nested actors out of access decisions.

ADR 0087 rejected sending `act` to the decision point because a port would carry a token's claim. ADR 0101 makes the actor the application's own term, a property of the call, so the port carries an application value and no claim.

Alternatives not taken:

- **The bot as the AuthZEN subject.** A policy that knows nothing of bots would see a stranger, and the owner's authority would no longer bound the bot.
- **The actor in `subject.properties`.** The actor is a circumstance of this call, not a property of the owner.
- **A bot list in codehub** to switch bots off or to know them. The login module or garam switches a bot off at exchange (ADR 0100), and a list here would be a second place to keep in step.
- **The checks for every token**, a person's included. A person's token from an outside provider may be a bearer token with a longer life and no scope that names codehub's actions; refusing it would refuse people the standard does not concern.

## Decision

- **A token with `act` is checked before it is used**, in both verification modes (ADR 0029), and refused as invalid (401) where any check fails:
  - `aud` is codehub's one audience (ADR 0028) and nothing else;
  - `iat` is present and `exp` is at most 600 seconds after it;
  - `scope` is present;
  - `cnf` is present and proved: `jkt` by a DPoP proof (RFC 9449) on the request, for its method and URL and with the token's hash, issued within 60 seconds and with a `jti` this process has not accepted within that window; or `x5t#S256` by the thumbprint of the client certificate the connection presented (RFC 8705).
- **A token without `act` is checked and decided as before** (ADR 0087), a bearer token accepted (RFC 6750), except that a `cnf` it carries is proved as above.
- **The scope narrows the actions.** A scope value names an action by its name in the `grn` profile (`codehub:repo.read`, `codehub:repo.write` and the rest, ADR 0043), whichever profile is configured. An action the scope of an act-bearing token does not name is denied (403) without asking the decision port.
- **Every decision is asked for the call's principal**, the one its token's identity is linked to (ADR 0091), the owner's for a bot; the actor travels beside it as context.
- **The AuthZEN adapter sends the actor as `context.actor`**, `{"type": "bot", "id": <actor subject>, "properties": {"iss": <actor issuer>}}`, in both profiles and in every evaluation of a batch. The subject stays the principal. The nested chain is never sent.
- **The default authorisation adapter decides a bot within its owner's grants**: a bot is allowed what its principal's grants allow, and, where the principal has set a narrowing for that actor in the organisation, only what the narrowing allows too. A narrowing is a set of grants of the same shape (repository, path prefix, access), kept by the actor's issuer and subject; with none, the owner's grants are the bot's. Only the principal sets or removes its own narrowings; its route and verb are the building change's.
- **codehub holds no bot list and no switch.** A bot switched off, its device disconnected or its owner suspended gets no new token at exchange (ADR 0100); a token issued before lives at most 10 minutes, or stops at once where introspection is configured.
- **Tokens codehub issues from a bot's call carry it on**: a registry token (ADR 0053) lives no longer than the bot's token has left and its grant follows the same scope, and a draft, a run or a landing records the actor (ADR 0101).
- **A route whose client cannot send a DPoP proof** (the registry token endpoint taking Basic, Git smart HTTP, the npm registry) takes a bot's token only when it is bound by mutual TLS.
- **`ch` sends a DPoP proof** with a key it is given when its token is bound to one; where that key is configured is the building change's.
- **What this supersedes:** the rest of ADR 0087: its principal as the token's issuer and `sub` (already ADR 0091's id), `act` not sent, and a token without `cnf` accepted as a bearer token, for a token with `act`. It narrows ADR 0029's "token lifetimes stay the issuer's" for a token with `act`. ADR 0043's profile, its "no subject or resource properties", and ADR 0091's subject id stand.

## Consequences

- A bot can do in codehub only what its owner may and its token's scope names, and a leaked bot token is useless without the bot's key.
- A decision point's policy can tell a bot's call from its owner's and narrow it, and a policy that ignores `context.actor` answers as it did.
- An issuer that sends codehub act-bearing tokens must issue the shape of ADR 0100; a token without `cnf`, scope or a short lifetime is refused, garam-bot's present workspace token included.
- Each request with a DPoP-bound token costs a proof verification, and each process remembers proofs for 60 seconds; a proof replayed to another replica within that time is not caught there, which the key binding and the token's lifetime bound.
- A bot cannot pull images, fetch over Git or use npm through a client that speaks only bearer tokens, unless its token is bound by mutual TLS.
- The default adapter and the member API gain narrowings; the AuthZEN adapter's requests gain `context.actor`.

## Signs the decision was wrong

- Decision points need the chain to decide, and a nested actor is asked for in policies despite RFC 8693.
- Bots are mostly refused at the registry, Git or npm routes and mutual TLS is not available to them, so bearer tokens for those routes are asked for.
- Narrowings in the default adapter go unused because the scope from the exchange already narrows enough, or are asked to grow into a bot list.
- DPoP replays across replicas are seen in practice, so the window has to be shared.

## Open questions

- `context.actor` carries no device yet. Device conditions in policy are a later step, per the organisation's bot identity standard (`specs/bot-identity/` in garamsh/garam, tag `specs/bot-identity/v0.1.0`: https://github.com/garamsh/garam/tree/specs/bot-identity/v0.1.0/specs/bot-identity).
