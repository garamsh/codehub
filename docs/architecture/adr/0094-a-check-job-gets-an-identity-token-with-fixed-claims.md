# ADR 0094: The server issues a check job an identity token with fixed claims, signed through the signer of ADR 0068

> Status: accepted; the form of `sub` superseded by ADR-0122
> Date: 2026-12-20

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0006 has the core issue no tokens; ADR 0053 narrowed that for registry tokens. A job's environment holds one credential, its job token, which reaches only its own job's routes of the job API and names no subject (ADR 0077). A check that deploys or publishes to an outside cloud needs that cloud to know which job is calling. Issue #447 (item 8) prefers exchanging a token from codehub at the cloud over storing the cloud's secret in codehub, and issue #447 (item 7) fixes that token's claims in an ADR. Its signing reuses the signer of ADR 0068, which signs with a key file or an OpenBao Transit key and publishes the public keys.

Alternatives not taken:

- **Handing a job a stored cloud credential only.** Every repository that deploys would hold a long-lived secret in codehub; job secrets remain for what cannot be exchanged (issue #447, item 8).
- **The job token as the identity.** It names no subject, so an outside party could not tell one repository's job from another's, and it is accepted only by the job API (ADR 0077).
- **A second signing component.** ADR 0068's signer already signs, checks each signature and publishes keys.

## Decision

- **The server issues a check job an identity token**, a JWT signed through ADR 0068's signer.
- **Its claims** (issue #447, item 7):
  - `iss`: the server's URL;
  - `aud`: a configured value;
  - `sub`: `repo:<org>/<repo>:ref:<ref>:check:<name>`;
  - `org`, `repo`, `ref` and `check`: the job's organisation, repository, ref and check name, as in `sub`;
  - `job_id`: the job's id, and `attempt`: which claim of the job this is;
  - `trusted`: true where the job's changeset has landed on `main` or the ref is a release ref (ADR 0074), and false otherwise;
  - `iat` and `exp` as RFC 7519 defines them, the lifetime a server setting.
- **A job's agent obtains it from the job API with its job token**, the one way a job meets the server (issue #446, the bundle D principle). The executor driver does not mount it.
- **codehub accepts it nowhere.** It is for parties outside codehub; the core stays a resource server for every token it accepts (ADR 0006), and the job API accepts only the job token (ADR 0077).
- **A run's job** (ADR 0051), which names no check, is not given this token by this decision.
- **Which signing key it uses, and where its public keys and an OpenID discovery document are published** for a cloud to exchange it, are not decided here: an open question in `access.md`, raised on issue #447.
- **What this supersedes:** ADR 0006's "the core issues no tokens" is narrowed again, to registry tokens (ADR 0053) and these.

## Consequences

- An outside cloud can trust jobs by a pattern over `sub` or by the claims, such as only `trusted` jobs of one repository's release refs, and grant them its own short-lived credentials.
- Whoever trusts the token trusts the server's signing key: a leaked key lets anyone mint a job's identity for every cloud that trusts it.
- A job that is not `trusted` still gets a token; an outside party that grants on it without checking `trusted` gives an unlanded changeset what a landed one gets.
- The claims are a published format: a change of meaning is a new decision, since outside policies are written against them.

## Signs the decision was wrong

- Outside clouds cannot express their trust over `sub` and the claims, and need a claim that is not here, such as the folder of a check.
- Check jobs that publish still need stored secrets for most destinations, so the exchange serves few.
- A requeued job's two attempts are confused by an outside party that keys on `job_id` alone.
