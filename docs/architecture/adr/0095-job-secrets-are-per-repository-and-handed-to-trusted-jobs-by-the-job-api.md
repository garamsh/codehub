# ADR 0095: Job secrets belong to a repository and are handed only to trusted jobs, by the job API, never by a driver

> Status: accepted
> Date: 2026-12-20

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

A job's environment holds only its job token (ADR 0077), so a check that publishes an image or a package, or deploys, cannot run on an isolating driver. `execution.md` held this as an open question with two options: per-pool secrets that the driver mounts, or per-repository secrets that the job API hands to trusted jobs only. The executor is to know nothing of codehub: the runner and the executor meet only through the driver port, and a job's agent meets the server only over the job API with its job token (issue #446, the bundle D principle). Issue #447 (item 8) decides the question, and prefers exchanging the job identity token (ADR 0094) where the destination is an outside cloud.

Alternatives not taken:

- **Per-pool secrets mounted by the driver.** The driver, and every backend it drives, would hold codehub's secrets, and every repository a pool admits would see them.
- **Secrets for every job.** A job that has not landed runs code nobody has checked on `main`, and could send the secret anywhere its egress reaches.
- **No secrets, exchange only.** Destinations that accept no outside identity, a package registry's publish token for one, would stay out of reach.

## Decision

- **A job secret belongs to one repository.**
- **The job API hands a repository's secrets only to a trusted job**: one whose changeset has landed on `main` or whose ref is a release ref, as the `trusted` claim of ADR 0094 is set. Any other job is refused them.
- **No executor driver mounts a secret.** The job's agent asks for them with its job token and passes them to the command, so the executor and its backend never hold a codehub secret.
- **An outside cloud is reached by exchanging the job identity token** (ADR 0094) where it offers that, in preference to a stored secret.
- **Not decided here, and raised on issue #447 as open questions in `access.md`:** how secrets are kept at rest, and which action sets, replaces and removes a repository's secrets.
- This settles `execution.md`'s open question on secrets given to a job, and supersedes no ADR.

## Consequences

- A check that publishes can run on an isolating driver, once it has landed.
- A job on a changeset that has not landed cannot use a secret, so no check that needs one runs before landing.
- The server stores secrets for the first time, and the job API gains a route that returns them; both are on the path of an attacker who holds a trusted job's token.
- A driver or backend compromise does not expose secrets it was never given, but the job's own environment holds them while it runs.

## Signs the decision was wrong

- Repositories need a secret in checks before landing, such as for integration tests against a paid service, often enough that a lesser kind of secret is asked for.
- Several repositories of an organisation keep copies of the same secret and rotate them by hand, so organisation-level secrets are needed.
- Exchange is rarely possible, and stored secrets become the usual path.
