# ADR 0092: A login module in codehub's install issues tokens to the core over OIDC, and outside OIDC providers are joined too

> Status: accepted; a bot's owner used only for responsibility and switching off, and a bot holding more than its owner, superseded by ADR-0100
> Date: 2026-12-20

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0065 keeps every identity provider out of codehub's artefacts, so a single-machine deployment runs one beside codehub. Its own signs name operators who ask for a bundled provider because running one is what stops them. codehub is to be usable on its own and open source, and a company is to join its own login and authorisation through standards (issue #437, decision of 2026-12-16):

| Installed at | Login | Authorisation |
|---|---|---|
| The owner's public server | garam accounts | garam's authorisation (AuthZEN) |
| A separate open-source install | codehub's default login | codehub's own authorisation |
| Another company | its own login server or the default login | its own authorisation or codehub's own |

Issue #446 ("정해진 것", 로그인) decides the form: a login module in the same install, which gives the core tokens over OIDC, with outside OIDC joined as well. Issue #437 records, for the default login, a bot with one owner and the owner used only for responsibility and for switching the bot off, and proposes the first scope of the login: admin invitation, passkeys and recovery codes.

Alternatives not taken:

- **Keeping ADR 0065's rule.** A separate install stays unusable without first choosing and running an identity provider.
- **Login inside the core**, with the core reading accounts and sessions. The core would hold a user directory, which ADR 0006 keeps out, and an outside provider would be a second path through the core rather than a configuration.
- **Bundling an existing identity provider in the chart** as a separate product. It is another system with its own users and upgrades beside codehub, which is what ADR 0065 rejected bundling for.

## Decision

- **codehub's install contains a login module**, built as the `login` crate (issue #446, bundle E). It meets the core only over OIDC: it is an OpenID Connect provider with discovery and a JWKS, and issues access tokens bound to codehub's one audience (ADR 0028). The core verifies them as it verifies any issuer's (ADR 0029) and calls no code of the login module.
- **A deployment runs it or not.** Where an outside identity provider, garam included, serves the deployment, the login module is not run, and the core does not change between the two.
- **Outside OIDC providers are joined too** (issue #446). Whether the core trusts an outside provider's tokens beside the login module's, or the login module federates outside providers and stays the one issuer the core trusts, is not decided here: it is an open question in `access.md`, raised on issue #437.
- **What the login module offers first** is what issue #437 proposes: an admin invites a person, a person signs in with a passkey, and recovery codes replace a lost passkey.
- **A bot has one owner**, a person or an organisation, recorded in the login module (issue #437). The owner is used for two things only: to show who answers for the bot, and to switch it off, since a suspended owner's bots can no longer sign in. The owner is never asked in an authorisation decision, and a bot may hold more than its owner. A new principal, a bot included, holds nothing until granted. Where garam is the provider, garam keeps bots and owners and codehub builds none of this.
- **Its state is kept in the deployment's PostgreSQL behind a port of its own** (issue #446, "정해진 것", 확장), apart from the core's tables, so the two meet only over OIDC.
- **A signed-in person is a linked identity** (ADR 0091): the login module's issuer and the person's subject there, so moving to an outside provider later keeps the principal once the new identity is linked.
- **What this supersedes:** ADR 0065's "no codehub artefact contains or starts an identity provider", and its consequence that a single-machine deployment runs one beside codehub. The rest of ADR 0065 stands: the conditions an outside provider and a decision point must meet, the token rules from the RFCs, and JWT or introspection as one choice for the deployment.

## Consequences

- A separate install signs people in with nothing beside it but PostgreSQL and the object store.
- codehub now secures and upgrades an identity provider of its own, the cost ADR 0065 avoided.
- The core's verification is unchanged: the login module is one more issuer that meets ADR 0065's conditions, and replacing it with an outside provider is configuration.
- Switching a bot off when its owner is suspended happens at sign-in, so a token issued before the suspension works until it expires, or at once with introspection (ADR 0029).
- The owner's public server runs no login module: garam's accounts sign in there.

## Signs the decision was wrong

- Security fixes and upgrades of the login module become a large share of codehub's work.
- Deployments that run the login module still put an outside provider in front of it for everyone.
- The core needs something from the login module that OIDC does not carry, such as whether a bot's owner is suspended at the moment of a decision.
