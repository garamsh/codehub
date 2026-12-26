# ADR 0122: The job identity token is signed by a key of its own, published at `/.well-known/job-jwks.json` and named by the server's discovery document

> Status: accepted
> Date: 2026-12-26

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0094 fixed a check job's identity token and left open which key signs it and where its public keys and an OpenID discovery document are published. Issue #447 (item 22) chose a key of its own whose public keys join `/.well-known/jwks.json`. That set is the one garam reads under the contract ADR 0068 records: every key RS256, at most two at once (garamsh/garam#2061). The newest two versions of a job key beside the AuthZEN key's two would make four, which garam may refuse where codehub authenticates to it by `private-key-jwt`.

The lead settled it on issue #381 (decision of 2026-12-23, option (a)). Alternatives not taken:

- **The job keys in `/.well-known/jwks.json`, with garam's contract widened first.** It changes another repository for a set garam has no use for.
- **The repository's identifier as a claim only, with ADR 0094's `sub`.** A cloud that conditions on `sub` alone would still grant a repository made again under a purged one's name what it granted that one.
- **Signing with the AuthZEN key.** An installation whose AuthZEN client is not `private-key-jwt` has no such key, and a leak of one key would then serve both purposes.
- **No discovery, each cloud given the keys by hand.** A cloud's OIDC federation reads discovery at the token's `iss` and follows `jwks_uri`.

## Decision

- **A key of its own signs job identity tokens**, apart from the AuthZEN client's and the registry's: a file key (PEM PKCS#8, RSA or P-256) or an OpenBao Transit key, `codehub-job` by default, through ADR 0068's signer. As there, the newest two versions are published, a new version signs only once it has been published for the keys' cache life, and each key is named by its RFC 7638 thumbprint.
- **Job identity tokens are off unless an issuer is configured** (`CODEHUB_JOB_TOKEN_ISSUER`), with an audience and the key beside it. Off, the three routes below answer 404.
- **The issuer is the server's URL**, an `http` or `https` origin with nothing after it. The server refuses to start where it is the issuer of the tokens it accepts, the login module's under ADR 0092 among them: the two would share one discovery document, and the server would accept a job's token as a caller.
- **`GET /.well-known/job-jwks.json`** serves the job key's versions as a JWK Set, and **`GET /.well-known/openid-configuration`** serves the issuer's discovery document: `issuer`, `jwks_uri` naming the first, `response_types_supported` `["id_token"]`, `subject_types_supported` `["public"]`, the algorithms of the keys published now and the claims a token carries. Both are unauthenticated, outside `/v1`, served by the roles that serve the user API (`api`, `all`), and carry `Cache-Control: public, max-age=300`. `/.well-known/jwks.json` keeps garam's keys alone.
- **The public routes take exactly these two paths beside ADR 0068's**, and only in an installation that signs job identity tokens (ADR 0060).
- **A check's job obtains its token at `GET /v1/job/{id}/identity-token`** with its job token, as `{"token": "<JWT>"}` under `Cache-Control: no-store`. A run's job is refused (403).
- **The token is a JWT of type `JWT`** with ADR 0094's claims and `repository_id`, where:
  - `sub` is `repo:<org>/<repo>@<repository_id>:ref:<ref>:check:<check>`, such as `repo:acme/web@42:ref:main:check:app:deploy`, in place of ADR 0094's form. A purge frees a repository's name, and an organisation's (ADR 0072), so a repository made again under it would otherwise have the purged one's `sub` and receive what a cloud granted that one; a name holds no `@`, and no repository is given another's identifier;
  - `repository_id` is the repository's identifier, a JSON number as `job_id` is; `org` and `repo` stay its names;
  - `ref` is `main` and `trusted` is true, since every check's job runs a changeset landed on `main`;
  - `check` is the check's reference, `<folder>:<name>`, or its name at the root, as the job's `CODEHUB_CHECK` gives it. A folder's name may hold `:`, so a cloud compares the whole `sub` and leaves no part of it to a `*`;
  - `job_id` and `attempt` are JSON numbers, `attempt` counting the claims of the job from 1;
  - `exp` is `iat` plus a lifetime of 60 to 3600 seconds, 300 by default.
- **A check in a folder whose name is not UTF-8 is given no token** (403): its `check` would show each byte that is not as U+FFFD, the same as a check's in another folder.
- **The server refuses to start where the job token key is the AuthZEN client's or the registry's**: a key file holding the same key as either's, or the AuthZEN client's Transit key.
- **This replaces issue #447 item 22's public keys in `/.well-known/jwks.json`**, and settles `access.md`'s open question on the job identity token's key.

## Consequences

- A cloud trusts codehub's jobs by its issuer and reads the job keys through discovery; garam's key set and contract are unchanged.
- The installation runs a third signing key, and a Transit deployment a third Transit key with its own policy.
- A deployment whose clients and clouds reach the server at different URLs names one of them as the issuer; a cloud reaching it elsewhere cannot follow discovery.
- A claim the previous version makes during a rollout does not count, so a job claimed then repeats the attempt before it; a job held by such a claim is issued `attempt` 1.
- A cloud's condition written against a repository names its identifier, which the API that creates a repository answers.
- A job's command gets the token only once its agent fetches it and hands it over, which this decision does not settle.

## Signs the decision was wrong

- A cloud refuses the discovery document for a member it needs, such as `authorization_endpoint`.
- One installation needs tokens for several audiences, as clouds of different kinds each expect their own.
- An outside party needs `ref` and `trusted` to differ between check jobs, once a check runs a changeset that has not landed.
