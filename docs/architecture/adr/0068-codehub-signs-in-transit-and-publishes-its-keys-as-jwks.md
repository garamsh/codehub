# ADR 0068: codehub signs in Transit, publishes its public keys as JWKS, and holds no shared secret

> Status: accepted; "nothing else under `/.well-known/`" narrowed by ADR-0122 for the job identity token's two paths; the runner's host key registered by RFC 7591 superseded by ADR-0124, which gives that place to ADR-0093's SVID
> Date: 2026-12-05

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

codehub signs two kinds of token with keys a person makes, places and renews (#327):

- the `private_key_jwt` assertions of its AuthZEN client (ADR 0042), with the PEM key `CODEHUB_AUTHZEN_KEY_FILE`, whose public half a person registers with garam for each organisation;
- the registry's tokens (ADR 0053), with the ES256 key `CODEHUB_REGISTRY_KEY_FILE`, and a JWKS derived from it by hand for Distribution.

Two modes still rest on a shared secret: the AuthZEN client's `client-secret` authentication (ADR 0030, ADR 0042), and the runner's client credentials read through `--client-secret-env` (ADR 0034).

What the other sides offer, as their leads settled it on 2026-12-05 (#327, comment of that date):

- **aurora** (garamsh/aurora#864) runs OpenBao Transit at the mount `transit`, with the keys `codehub-authzen` (`rsa-2048`) and `codehub-registry` (`ecdsa-p256`), both non-exportable and rotated every 30 days with old versions kept readable. A pod logs in by OpenBao's Kubernetes auth at `auth/kubernetes`, role `codehub-transit`, bound to the ServiceAccount `codehub-api` in the namespace `codehub`, and may only `update` `transit/sign/<key>` and `read` `transit/keys/<key>` for those two keys.
- **garam** (garamsh/garam#2061) reads a service's public keys from a JWKS (RFC 7517) URL over HTTPS: every key has a `kid`, RS256, at most two keys at once. It honours `Cache-Control` up to one hour, re-reads at most once a minute on an unknown `kid`, and keeps the last good keys when a read fails.

Choices considered and not taken:

- **Keep the key files and automate their making.** The key still exists outside a key store, readable by whoever reads the Secret; the goal is that none does.
- **A key in AWS KMS.** The issue allows it. aurora runs Transit for every service of the cluster, and the signer seam below takes a KMS implementation without a change to its callers; none is built while no deployment asks for it.
- **`kid` as the Transit key name and version (`codehub-authzen-3`).** A key deleted and made again under the same name starts again at version 1, so a `kid` garam cached for up to an hour would name a different key. A thumbprint cannot.
- **Sign with the newest Transit version at once.** garam would meet a `kid` it has not read for up to its cache's life, and re-reads at most once a minute; tokens fail in that window.
- **One JWKS for both keys.** garam's contract allows RS256 and at most two keys; the registry's key is ES256 and is no business of garam's.
- **The runner keeps a client secret, held in a Secret aurora writes.** It is still a secret two parties share, which the goal removes.

## Decision

### A signer seam, file key or Transit

- **A signer signs a JWT and publishes its public keys.** It is a seam with two implementations chosen by configuration, held as `Arc<dyn Signer>` (ADR 0050): a **file key** (PEM PKCS#8, RSA or P-256, the mode of today) and **OpenBao Transit**. The AuthZEN client and, in its step, the registry token issuance take a signer rather than a key.
- **The mode is a setting per key**, `file` by default, so the rollout is a configuration change and the file mode stays until every deployment has switched. The Transit address, mount, auth path, role, ServiceAccount token file and CA file are settings shared by every key; each key's name in Transit is a setting of its own. None is a constant.
- **Transit is logged in by Kubernetes auth** with the pod's projected ServiceAccount token, read again at each login. The OpenBao token is held in memory, renewed by logging in again before its lease ends, and never written anywhere.
- **Each signature is checked against the public key before it is used.** A Transit key of another type, or a signature in another scheme (Transit signs RSA with PSS unless told PKCS#1 v1.5), fails at the first signature rather than at garam.
- **Signing picks a version that is already published.** The newest version signs once it is older than the time codehub's JWKS can be stale in garam's cache (codehub's own refresh plus its `max-age`); until then the version before it signs. With one version, it signs.

### The JWKS route

- **`GET /.well-known/jwks.json`** serves the AuthZEN signer's public keys, unauthenticated and outside `/v1`, on the roles that serve the user API (`api`, `all`), where AuthZEN authentication is `private-key-jwt`. Elsewhere the route is not served.
- **It holds at most two keys:** the newest Transit version and the one before it, or the file key alone. Each has `kid`, `kty`, `alg` and `use: sig`.
- **`kid` is the key's RFC 7638 JWK thumbprint** (SHA-256, base64url), in both modes, so a key keeps its `kid` across the switch between modes and two keys never share one. A file key may still be named by `CODEHUB_AUTHZEN_KEY_ID`, so that a `kid` already registered keeps working; Transit keys are always named by thumbprint.
- **`Cache-Control: public, max-age=300`.** It bounds how long garam holds a set that lacks a new version, which is what signing waits for.
- **The public routes name it.** ADR 0060 routes `/v1/` and `/v2/` only, and names "a client needs a public path outside `/v1/` and `/v2/`, such as a well-known document served by the server" as a sign it was wrong. This ADR adds the exact path `/.well-known/jwks.json`, and nothing else under `/.well-known/`, to `api` in the `Ingress` and the `HTTPRoute`; the chart assertion that no route covers `/metrics` stays.
- **The chart creates the ServiceAccount `codehub-api`**, name configurable, and runs the roles that sign (`api`, `runner-api`, `worker`) under it, with its token mounted only where Transit is selected.

### The registry key (built in its own step)

- **The registry's tokens are signed by a signer** as above, with the key `codehub-registry` (ES256).
- **The registry reads its JWKS from codehub,** at an in-cluster path of the `api` role that no public route names, holding the newest two versions of the registry key; no JWKS is derived by hand. How Distribution consumes it, by URL or by a file a sidecar refreshes, is settled on the running registry in that step's pull request.

### No shared secret

- **The AuthZEN client's `client-secret` mode is removed**, and with it `CODEHUB_AUTHZEN_CLIENT_SECRET`. `private-key-jwt` is the only mode.
- **The runner holds no shared secret.** `--client-secret-env` is removed. A runner obtains its token in one of two ways:
  - **a token its connector issues**, read from `--token-file` before each request, as today (a Kubernetes projected token, or one naru writes);
  - **a key it makes on its host**: a P-256 key made at first start under its state directory, never leaving the host, with which it authenticates to the token endpoint by `private_key_jwt`; its public half is registered once with the issuer by RFC 7591 dynamic client registration, authorised by a one-time initial access token, after which the token is of no use.
- **codehub still issues no runner credential** (ADR 0034): both ways end at a token from the issuer, verified as any principal's.

### Fixtures

- **Test fixtures make key material in memory.** `deploy/helm/tests/kind-faults.sh` and `dev/gaon/run.sh` stop calling `openssl`; what they need is made by a test helper or a dev binary and handed over without a key file a person makes.

## Consequences

- A deployment that switches sets the signer mode and the Transit settings, and stops mounting the key file. garam reads the new keys from the JWKS; nothing is registered by hand. A key in a file goes on working until then.
- The JWKS route is the first public path outside `/v1/` and `/v2/`; ADR 0060's other paths stay private.
- Signing a token makes an HTTP call to OpenBao. An assertion is signed once per token per organisation (ADR 0042), so the call is rare; a registry token is signed per request to the token endpoint.
- If OpenBao is down, no new assertion or registry token is signed, and the JWKS route serves the last keys it read.
- A runner configured with a client secret stops starting once the removal lands; its deployment moves to a token file or a host key first.
- Refines ADR 0042 (the key and the `kid` of `private_key_jwt`), ADR 0053 (the registry's key and JWKS), ADR 0058 (the key mount, replaced by a ServiceAccount where Transit is selected) and ADR 0060 (one more public path). Supersedes ADR 0030's and ADR 0042's `client-secret` mode and ADR 0034's client credentials for runners, when each removal lands.

## Signs the decision was wrong

- garam reports an unknown `kid` from codehub after a rotation: the wait before a new version signs is too short.
- A deployment needs the signer outside Kubernetes, where no ServiceAccount token exists to log in with.
- An issuer the runner meets offers neither a token its connector writes nor RFC 7591 registration.
