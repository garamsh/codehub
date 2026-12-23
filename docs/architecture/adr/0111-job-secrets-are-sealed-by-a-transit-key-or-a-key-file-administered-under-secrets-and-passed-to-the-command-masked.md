# ADR 0111: Job secrets are sealed in PostgreSQL by an OpenBao Transit key or a key file, administered under a `secrets` action, and passed to a trusted job's command masked out of its tail

> Status: accepted
> Date: 2026-12-23

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0095 put job secrets on the repository and had the job API hand them only to a trusted job, and left two questions open in `access.md`: how secrets are kept at rest, and which action administers them. The lead decided both on issue #447 (2026-12-22):

- item 23: in PostgreSQL, encrypted by OpenBao Transit; an install without OpenBao chooses a key file by configuration; with neither, only the secrets feature is off, and nothing is stored in clear;
- item 24: a new action `secrets`, granted for the whole repository only and not included in `write`, named `codehub:repo.secrets` in the `grn` profile; a value is written and never read back through the API.

Issue #381 (step 5) asks that a value never appear in logs, result tails or errors. What a name may be, how the agent hands a secret to the command and how a sealed value is bound to its row are technical choices this ADR fixes with the decisions above.

Alternatives not taken:

- **A sealed value bound to nothing.** A row's sealed value copied into another repository's row would open there, so a holder of `secrets` on one repository and write access to the database could move a secret; binding the value to the repository and the name makes it open only where it was sealed.
- **Secrets as files in the job's directory.** A command reads a publish token from a variable in every common tool, and a file in the directory could be uploaded as an output.
- **Leaving the output tail unmasked.** A command that echoes its environment would put the value in the job's stored result, which every reader of the repository sees.

## Decision

- **A sealer seals each value**, chosen by `CODEHUB_SECRETS_SEALER`: `transit`, the OpenBao Transit key `CODEHUB_SECRETS_TRANSIT_KEY` (`codehub-secrets` by default, type `aes256-gcm96`) over the Transit session ADR 0068's signer logs in with; `file`, a 256-bit key whose standard base64 form is in `CODEHUB_SECRETS_KEY_FILE`, used with AES-256-GCM and a random nonce per value; or `none`, the default, under which a secret cannot be set and the job API opens none, and one already kept can still be listed and removed.
- **A sealed value names its form in its first byte** (1 for the key file, 2 for Transit) and opens only for the repository and the name it was sealed for: the key file seals them as AES-GCM associated data, and Transit encrypts them ahead of the value, which opening checks. PostgreSQL keeps one row per repository and name, `job_secrets`, removed with its repository by the purge (ADR 0072).
- **A name is an environment variable's name**: upper-case ASCII letters, digits and `_`, not starting with a digit nor with `CODEHUB_`, at most 128 bytes. **A value is UTF-8 text** of 1 to 65536 bytes with no NUL.
- **The `secrets` action** sets, replaces, removes and lists a repository's secrets, after `read` on the repository, so that a repository the caller may not read stays not found. It is granted for the whole repository only, includes no other action, none includes it, and an organisation admin holds it as it holds the other repository actions. The plain profile names it `secrets` and the `grn` profile `codehub:repo.secrets`.
- **The API** is `GET /v1/orgs/{org}/repos/{repo}/secrets`, answering the names alone, and `PUT` and `DELETE /v1/orgs/{org}/repos/{repo}/secrets/{name}`, the `PUT` taking `{"value": ...}`. A body that does not parse is refused without quoting it; with no sealer configured a `PUT` is 501.
- **The job API's `GET /v1/job/{id}/secrets`** answers a check's job, whose changeset has landed on `main`, its repository's secrets with their values and `Cache-Control: no-store`; a run's job (ADR 0051) is refused with 403. A sealed value that does not open is 503 and names no value.
- **The job agent** asks for them before a check's command, passes each as the environment variable of its name, set before the job's `CODEHUB_*` variables so that it cannot override one, and replaces each value in the output's tail with `***`, keeping as many bytes before the tail as the longest value so that a value the tail's start cuts is masked whole. A server that answers the route 404, as one older than it does, gives no secret. A run's agent asks for none.

## Consequences

- An install with OpenBao needs a Transit key `codehub-secrets` and a role that may `update` its `encrypt` and `decrypt` paths, beside the signing keys of ADR 0068; aurora's role grants only those today, so it is changed before `transit` is selected there.
- An install switching between `file` and `transit` keeps secrets it cannot open: each must be set again.
- Masking hides a value printed whole; a command that prints a value transformed, base64-encoded for one, is not masked.
- Every role that serves sets the same sealer, since `api` seals and `runner-api` opens.

## Signs the decision was wrong

- Administrators need to read a value back to check it, and keep copies elsewhere to do so.
- Commands routinely print transformed values, so masking misses them.
- Rotating the key file without losing secrets is asked for, and the form byte is not enough to tell keys apart.
