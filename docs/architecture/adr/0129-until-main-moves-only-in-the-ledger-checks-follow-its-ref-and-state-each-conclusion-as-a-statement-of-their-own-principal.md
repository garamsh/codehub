# ADR 0129: Until `main` moves only in the ledger, checks follow its ref, and state each conclusion as a statement of their own principal

> Status: accepted
> Date: 2026-12-27

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0118 has checks follow `main` by position in the ledger's moves and give the ledger a conclusion and digests under a principal of their own. Building it (issue #509) meets what it leaves open:

- **Not every move of `main` is in the ledger.** A server of the previous version, and an import, move the ref and record nothing until a later landing records the gap (ADR 0128).
- **A repository has many moves already**, and some still owe checks.
- **What a check's statement says**, and what a job with no answer concluded, are not said.
- **A conclusion can be sent twice**: the server can stop between adding a statement and remembering that it did.

Alternatives not taken:

- **Following the ledger's moves now.** A move nobody recorded would have no checks until the next landing.
- **A new position at today's `main` everywhere.** A landing that owes its checks would lose them.
- **The conclusion's output as the statement's body.** The record would grow with every run, and hold what the checks system may delete.
- **A statement written in the job's transaction.** It would join the ledger's data to that of checks, which ADR 0114 forbids.

## Decision

### Following `main`

- **The position is the last changeset on `main` whose checks are queued**, one for each repository, kept by the checks system, with the position of the ledger's move it arrived with where one records it. It moves only after the checks of that changeset are queued.
- **What `main` gained since is found by first parents from where the ref is**, and planned oldest first. This holds until `main` moves only in the ledger; then the moves are followed.
- **One follower holds a repository at a time**, under a claim of 60 seconds. A changeset that cannot be planned is tried again when the claim lapses, and those after it wait.
- **A position that is not on `main` is logged, and `main` alone is planned.**
- **The first position**: a repository that owes no checks starts at its `main`. One that owes some starts before the oldest changeset on `main` it owes.
- **A landing still writes its owed-checks entry for one version**, for a server of the previous version to claim. Queuing is idempotent, so both planning a changeset queue it once. `--owed-checks-grace-seconds` is accepted and does nothing for that version.

### Saying that the checks are not queued yet

A landing is answered before its checks are queued, so an empty or partial list of checks is not a passed one.

- **`GET changesets/{id}/checks` answers `planned`**: `false` while the changeset is on `main` and its checks are still to be queued, and `true` otherwise, though none were queued. A changeset that is not on `main` waits for nothing, so it is `true`.
- **It is read before the list**, so an answer that says `true` lists every check.
- **Every reader of the repository is told the same**, and nothing of the checks it may not read.
- **`ch checks --wait` waits until the changeset is planned and every check has ended**, and exits 4 at the timeout either way. A server that does not say `planned` is read as `true`.
- **A `ch` from before this reads an empty list as passed.** Upgrade `ch` with the server.

### The statement

A job that ends with a conclusion is one `check` statement on the version its changeset landed as, by `00000000-0000-7000-8000-000000000001`. That id is the same in every installation and is no principal: the database refuses one with it.

| Field | What it holds |
|---|---|
| `conclusion` | `passed`, `failed`, `timed_out`, `cancelled` or `could_not_run` |
| `check` | The check's name; left out where the definitions could not be read |
| `path` | The folder that declares it; left out at the root |
| `definition` | `definition-v1:` and 64 hex digits: the key of the definition with no files and no needed results, so without its caches; left out with `check` |
| `key` | `key-v1:` and the job's key; left out where it has none |
| `report` | `report-v1:` and the SHA-256 of the output the checks system keeps, its last 64 KiB; left out where there is none |

- **A field that is left out is absent**, so records made before keep their digests. There is no body, no `used` and no tool image, which checks do not know.
- **A later conclusion of the same check and path on the same version names the earlier one in `replaces`.**
- **The statement's id is made from the job**, so stating it again is refused as taken, and counts as done. `at` is when it was stated.
- **A changeset `main` reached without a record has no version**, and nothing is stated of it.
- **A job that was there when this was built is not stated.** A skipped job concluded nothing.

### What a job concluded

| The job | `conclusion` |
|---|---|
| Passed, or its result was reused | `passed` |
| Failed, its command exited with another code than 0 | `failed` |
| Failed with no exit code, or with 0; or its definitions could not be read | `could_not_run` |
| Timed out | `timed_out` |
| Cancelled | `cancelled` |

A command a signal ended while the job's agent lived is reported with 128 and the signal, and so `failed`.

### Definitions that cannot be read

A follower that was stopped finds a broken check file in every changeset that landed on it, and those broke nothing.

- **Each folder at fault has one failed job** of its own, about that folder, and so a statement with its `path`; who may read the folder's check file is shown it.
- **Such a job says of itself that it is one**: it failed and has no key, which a check that was queued has. A name cannot say it, since a check may be given any name, and no column is added for it.
- **A changeset is reverted only for a folder its first parent could read or did not have.** One that landed on a fault is not reverted for it; one that breaks another folder is reverted for that one.
- **Such a changeset runs no check of its own.** The revert's changeset holds what it changed and is planned as any landing's, so its checks run there; where the revert lands nothing, none runs until a landing on `main` can be read again.
- **The revert's changeset is not itself reverted**, as no automatic revert is (ADR 0035). Where a landing that was stacked on the fault broke a check, the check shows as failed there and nothing reverts it until ADR 0118's confirmed cause is built (issue #510).

**What this supersedes:** nothing. ADR 0076's entry, superseded by ADR 0114 and ADR 0118, is still written for the one version said above.

## Consequences

- A landing waits for nothing of checks; its checks are queued when the follower reaches it.
- Whoever waits for a changeset's checks waits for `planned` too, which stays `false` while no `worker` runs.
- One changeset that cannot be planned holds back the later ones of its repository.
- Four cases are said as more than is known, until ADR 0118's confirming runs stand between a failure and a revert:
  - a command that exits with another code than 0 because of its environment is `failed`;
  - a runner that vanished, its deadline passed before the sweep, is `timed_out`;
  - a runner that sends no exit code gives `could_not_run` for a command that failed;
  - a job whose agent was killed with its command is `could_not_run`.
- A job whose environment never starts has no conclusion.

## Signs the decision was wrong

- A changeset on `main` with checks declared gets no job.
- A position is found off `main`.
- Two statements of one job are in the record.
