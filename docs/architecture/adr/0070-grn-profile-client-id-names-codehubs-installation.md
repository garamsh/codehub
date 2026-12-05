# ADR 0070: In the grn profile the client id defaults to codehub's installation

> Status: accepted
> Date: 2026-12-05

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

With `private_key_jwt` client authentication the client id is a template filled with the organisation, and the operator has to write it (ADR 0042). Its value was `grn:{organisation}/iam/service/codehub`, codehub's principal in garam as ADR 0042 records it.

garam#2085 makes codehub a platform app that every organisation has installed (garam PR #2184 at `e8d1df1dafa41928a4f55d3d79c5ef07c7f0e126`, `docs/architecture/machine-identity.md`, codehub's principal). Its principal is `grn:<org>/iam/installation/codehub`, which is the assertion's `client_id`, `iss` and `sub`, and a garam with that change refuses the service principal. The token endpoint, the `policy` audience and the key (RS256, at most two, under `codehub`) are unchanged. A garam without the change knows only the service principal, so one codehub release has to serve both.

Alternatives not taken:

- **A setting choosing the principal's kind, `service` or `installation`.** The template already names the whole principal; a second setting would say part of it again and could disagree with it.
- **Try the installation, and the service principal where it is refused.** Every refusal would cost a second signed request, and codehub would keep naming a principal garam has removed.

## Decision

Under `--authzen-profile grn` the client id defaults to `grn:{organisation}/iam/installation/codehub`; `CODEHUB_AUTHZEN_CLIENT_ID` still replaces it. The plain profile and client-secret authentication have no default, as before.

## Consequences

- A deployment against garam leaves the setting out.
- A deployment against a garam without garam#2085 sets the service principal explicitly, and removes it when garam moves.
- A deployment that already sets the service principal keeps sending it after garam moves, and garam refuses it: the value has to be removed or changed on the same day.

## Signs the decision was wrong

- garam changes codehub's principal again, and a codehub release is needed to follow it.
- Operators set the client id in most `grn` deployments, so the default serves none of them.
