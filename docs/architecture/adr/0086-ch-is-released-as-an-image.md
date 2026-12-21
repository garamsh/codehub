# ADR 0086: `ch` is released as an image that other images copy by digest

> Status: accepted
> Date: 2026-12-05

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

garam-bot runs `ch` in a bot's workspace (garam-bot ADR 0054, garam-bot#1423) and built it from source at a pinned tag, since a release published the server, the runner and the chart only. Another project depends on where `ch` is and what path it has, which makes this an interface (issue #420).

Choices considered and not taken:

- **A binary attached to the GitHub release, or crates.io.** Both publish `ch` outside ECR, and codehub's artefacts stay private.
- **A distroless or Debian base with a dynamically linked `ch`.** The copied binary would depend on the C library of the image it lands in.
- **Static linking against glibc.** A statically linked glibc still loads its name-service libraries at run time, so name resolution would depend on the consuming image.

## Decision

- **A release publishes `codehub/ch:<version>`** by the job and role that push the server and runner images, tagged as they are, and writes its digest to the GitHub release.
- **The image is `scratch` holding `ch` at `/usr/local/bin/ch`**, statically linked against musl, built with the release profile, for linux/amd64 as the other images are.
- **A consumer pins it by digest** with `COPY --from`.

## Consequences

- `ch` runs in any linux/amd64 image, whatever its C library; the consuming image supplies the CA certificates `ch` verifies TLS against.
- The released `ch` is built against musl, which the workspace's tests do not run against.
- The path in the image is part of the interface: moving it breaks a consumer's build.

## Signs the decision was wrong

- A consumer needs linux/arm64, or `ch` behaves differently under musl than under the tests.

## Errata

- 2026-12-21: "The image is `scratch` holding `ch` at `/usr/local/bin/ch`" no longer lists all it holds. ADR 0104 ships `actions-to-checks` beside `ch`, built and linked the same way, at `/usr/local/bin/actions-to-checks`; the image's entry point and `ch`'s path are unchanged, so a consumer that copies `ch` is unaffected. The decision stands.
