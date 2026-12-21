# ADR 0065: Every deployment runs its identity provider and decision point outside codehub, which states what each must offer and takes its token rules from RFCs

> Status: accepted; "no codehub artefact contains or starts an identity provider" superseded by ADR-0092
> Date: 2026-12-05

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0006 keeps identity and policy outside the core and names OAuth 2.1 among the standards it speaks. It left three things to `docs/architecture/access.md`, and ADR 0029 a fourth:

- which decision point stands behind the AuthZEN adapter (ADR 0030) in a deployment;
- which identity provider a single-machine deployment runs, since the core offers no login of its own;
- which OAuth 2.1 draft is the reference, while OAuth 2.1 is an Internet-Draft and not an RFC (draft-ietf-oauth-v2-1-17 on 2026-11-11, `access.md`);
- whether introspection is chosen per action rather than for the whole deployment (ADR 0029).

What deployments run today:

- Development and the tests run Dex for the device grant, Keycloak for introspection and token exchange, and Cerbos as the decision point (`compose.yaml`, `dev/cerbos/policies/`); the chart's fault runs use Dex (`deploy/helm/tests/dex.yaml`). None of them is part of the chart's own templates.
- The deployment under garamsh/aurora#749 joins garam through the `grn` profile (ADR 0043). garam#2085 makes codehub a platform app installed in every garam organisation, whose record lists introspection of `codehub` tokens. A bot reaches codehub with a garam token exchanged for codehub's audience (garam ADR-0189 decision 2, garam `dev` at `22bed766cf59dabca076cc3956900c5b679332ad`): garam's tokens are opaque and answer introspection, and a narrower JWT bound to codehub's audience is offered by a further exchange.

Alternatives not taken:

- **Bundling a provider or a decision point for the single machine.** It is the identity and policy built into the core that ADR 0006 rejected, moved into the chart; it would be the project's to secure and upgrade, for a stage that any existing provider serves.
- **Naming one required decision point engine.** The AuthZEN adapter exists so that any engine speaking AuthZEN serves (ADR 0030); naming one would make the adapter a product integration.
- **Pinning an OAuth 2.1 draft number.** Each revision may change a rule, and the core would follow a moving document for rules that the RFCs it consolidates already state.
- **Introspection per action.** It doubles the paths the core tests and secures (ADR 0029), and garam, the one deployment that needs immediate revocation, offers introspection for every token codehub receives.

## Decision

- No codehub artefact (the server, the chart, the images) contains or starts an identity provider or a decision point, in any deployment, a single machine included. The operator runs them beside codehub.
- An identity provider serves codehub when it issues access tokens bound to codehub's one audience (ADR 0028) and offers one of:
  - OpenID Connect discovery and a JWKS, for offline JWT verification;
  - RFC 7662 introspection, to which codehub authenticates with client credentials (ADR 0029).

  For `ch login` it also offers the OAuth 2.0 Device Authorization Grant (RFC 8628, ADR 0021). Dex and Keycloak are the providers the project tests against, which makes them examples and not requirements.
- A decision point serves codehub's external mode when it answers OpenID AuthZEN Authorization API 1.0 Access Evaluation over HTTP, behind OAuth client credentials (ADR 0030, ADR 0042), in one of the two profiles (ADR 0043), and:
  - decides a path as ADR 0021's grants do, matching a prefix by whole components, where its policies grant by path;
  - answers each evaluation of an Access Evaluations request on its own, wherever the operator turns the batch on (ADR 0041).

  Cerbos, with the policies in `dev/cerbos/policies/`, is the plain profile's reference decision point; garam is the `grn` profile's. A deployment that needs no outside layer uses the PostgreSQL default and runs no decision point.
- codehub's rules for an access token are taken from the RFCs: RFC 6749 and RFC 6750 for bearer tokens, RFC 7519 for JWTs, RFC 7662 for introspection, RFC 8693 for exchange, RFC 8628 for the device grant, and RFC 7523 for client assertions. OAuth 2.1 is not a reference. A draft is cited, by its number, only for a rule that exists in that draft and in no RFC; there is none today. This supersedes ADR 0006's "OAuth 2.1" as a standard the core speaks.
- JWT or introspection stays one choice for the whole deployment (ADR 0029). A deployment that needs a revoked token refused at once selects introspection for every request.

## Consequences

- A single-machine deployment runs an identity provider beside codehub, PostgreSQL and the object store. The deployment guide names what a provider must offer, and the tested providers as examples.
- A new decision point engine needs no change in codehub when it meets the conditions above and speaks the plain profile; one that names things otherwise needs a profile written in codehub (ADR 0043).
- The standards table in `access.md` keeps OAuth 2.1 only as a document watched, not as one relied on.
- With introspection, every request costs a call to the issuer (ADR 0029), garam's included.

## Signs the decision was wrong

- Operators of single-machine deployments ask for a bundled provider because running one is what stops them.
- A rule codehub must enforce appears in OAuth 2.1 and in no RFC.
- A deployment needs offline JWT verification for most actions and introspection for a few, which is ADR 0029's own sign.
