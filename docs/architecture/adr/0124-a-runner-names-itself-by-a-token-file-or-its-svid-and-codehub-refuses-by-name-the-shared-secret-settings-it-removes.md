# ADR 0124: A runner names itself by a token file or its SVID, and codehub refuses by name the shared-secret settings it removes

> Status: accepted
> Date: 2026-12-26

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0068 decided that codehub holds no shared secret: the AuthZEN client's `client-secret` mode goes, and so does the runner's `--client-secret-env`. For a runner without a token its connector writes, it decided a second way: a P-256 key made on the runner's host at first start, registered once with the issuer by RFC 7591 dynamic client registration under a one-time initial access token, with which the runner authenticates by `private_key_jwt`.

ADR 0093 has since given runners an X.509-SVID presented to `runner-api`'s SPIFFE mTLS listener in place of a bearer token, built in issue #436. The lead decided on issue #327 (step 2, 2026-12-26) that the host key registered by RFC 7591 is not built, and that the SVID takes its place.

The removal also meets a case no convention names: what a deployment that still gives a removed setting meets. A removed option is refused by the parser; a removed variable would be passed over in silence, and the deployment would run without what it meant to configure. Discussions #10 §2 rules out aliases in the pre-release product.

## Decision

- **A runner names itself to the server in one of two ways**: a token read from `--token-file` before each request (a token its connector writes), or its X.509-SVID over SPIFFE mTLS (ADR 0093). It keeps no client secret and makes no key of its own. The host key registered by RFC 7591 is not built.
- **The chart's runner names itself by its SVID alone** (`runner.spiffe`, which needs `runnerApi.mtls`). A token file is a runner outside the chart's, since the chart writes no token.
- **Each removed setting is refused by name at start**, as an option or as a variable, with what takes its place:
  - `codehub`: `--authzen-client-secret` (`CODEHUB_AUTHZEN_CLIENT_SECRET`); the value `client-secret` of `--authzen-client-authentication`, whose only value and default is `private-key-jwt`.
  - `codehub-runner`: `--token-endpoint`, `--client-id` and `--client-secret-env`, and their variables.
  - The chart: `runner.tokenEndpoint`, `runner.clientId` and `runner.clientSecretSecret`.
- **`CODEHUB_INTROSPECTION_CLIENT_SECRET` stays**: introspection's client is outside this decision.

**What this supersedes:** in ADR 0068, the runner's second way, "a key it makes on its host … registered once with the issuer by RFC 7591 dynamic client registration", and the sign "An issuer the runner meets offers neither a token its connector writes nor RFC 7591 registration". Nothing else in it.

## Consequences

- A runner configured with client credentials stops at start naming the setting; its deployment moves to a token file or an SVID first.
- A chart release with `runner.enabled` and no SVID stops rendering; it sets `runner.spiffe` and `runnerApi.mtls`.
- `--authzen-client-authentication` keeps its name with one value, so a deployment that sets it to `private-key-jwt`, as garam's does, goes on starting.
- The AuthZEN client asks one token per organisation under both profiles (ADR 0042), since no mode is left with one token for every organisation.

## Signs the decision was wrong

- A runner has to run where no SPIFFE issuer reaches and no connector writes it a token.
- A deployment's removed variable is set by a platform that cannot unset it before the upgrade.
