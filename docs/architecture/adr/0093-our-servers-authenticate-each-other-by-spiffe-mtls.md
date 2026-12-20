# ADR 0093: codehub's servers authenticate each other by SPIFFE mTLS in the owner's operation, and other installs choose by configuration

> Status: accepted
> Date: 2026-12-20

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0034 made a runner a principal calling with a bearer token from the configured issuer, with no mutual TLS, because mTLS with a project CA needed a CA to operate and a second kind of identity. codehub calls its decision point with a token obtained by `private_key_jwt` (ADR 0042, ADR 0068). Nothing in codehub speaks SPIFFE (issue #436).

Issue #446 ("정해진 것", 서버 사이 인증) decides that the owner's servers use SPIFFE mTLS and nothing else between them, that another party's install chooses by configuration, and that this supersedes part of ADR 0034. Issue #447 (item 12) names the segments and makes a SPIFFE ID one kind of identity linked to a principal (ADR 0091).

Alternatives not taken:

- **JWT-SVIDs as bearer tokens.** The decision is mTLS; a JWT-SVID would be one more token form for the identity port.
- **A CA run by codehub**, as ADR 0034 rejected. The SVIDs come from the deployment's SPIFFE issuer.
- **SPIFFE mTLS for every install.** An install without a SPIFFE issuer would have no way for its runners and servers to meet.

## Decision

- **The segments** are server and login module (ADR 0092), server and decision point, server and the zot registry front (issue #446, 레지스트리), and runner and server (issue #447, item 12).
- **In the owner's operation each segment uses SPIFFE mTLS alone**: both ends present X.509-SVIDs and check the other's against the trust domain's bundle.
- **Another install chooses per segment by configuration** between SPIFFE mTLS and the method that segment has without it: a runner's bearer token from the issuer (ADR 0034, ADR 0068), and `private_key_jwt` client authentication to the decision point (ADR 0042).
- **A SPIFFE ID is a linked identity** (ADR 0091). A runner that presents an SVID is the principal its SPIFFE ID is linked to, and is registered as a runner like any principal; the runner registry and routing do not change.
- **codehub issues no SVID and runs no SPIFFE server.** The deployment provides each process its SVID and trust bundle, as it provides an issuer for tokens.
- **Where a runner's mTLS is terminated**, at the `runner-api` role itself or at a gateway in front of it, is not decided here: it is an open question in `access.md`, raised on issue #436.
- **What this supersedes:** ADR 0034's "no mTLS" for a runner's identity, and its "calls with a bearer token from the configured issuer" as the only way a runner authenticates. ADR 0034's runner as a registered principal, its transport, routing, leases and its rejection of a CA run by codehub stand. ADR 0042's `private_key_jwt` stands as the decision point segment's configured alternative.

## Consequences

- The owner's servers hold no key file or client secret for one another, and a process's identity rotates with its SVID.
- The owner's operation depends on a SPIFFE issuer for every segment: a process without its SVID cannot reach the others.
- The decision point and the zot front must accept an SVID from codehub; garam's decision point accepting it is garam's to build.
- The identity port gains a second form of credential beside the bearer token: a verified client certificate's SPIFFE ID.
- Every segment keeps a configured alternative, so each is tested in both forms.

## Signs the decision was wrong

- Gateways in the owner's operation terminate TLS in ways that hide the client certificate, and the runner segment needs a forwarded identity the server cannot check.
- Installs other than the owner's all choose SPIFFE too, and the alternatives are kept for nobody.
- The SPIFFE issuer's outages stop codehub more often than an issuer's token outages did.
