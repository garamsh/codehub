# ADR 0074: Release refs point at checked changesets on `main`, and each folder that declares checks has its own `last-green`

> Status: partly superseded; the closed ref namespace opened by ADR-0105 for proposal refs; the closed ref namespace opened, and a release's name narrowed, by ADR-0112; the closed ref namespace opened by ADR-0116 for the ref `rules`
> Date: 2026-12-05

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0012 names release refs beside `main` and `last-green` and decides nothing about them. ADR 0035 moves one `last-green` per repository, and ADR 0049 lets any folder declare checks, so one folder's failing blocking check holds back the deployment of every other folder. Both points were left open in `source-control.md` and are settled here under goal #365's rule: the long-term final form (issue #336).

There are no work branches (ADR 0012): every changeset reaches a ref through `main`. Every check of a landed changeset has a result, by a run or from the result cache (ADR 0049), so whether a folder's checks passed is known for every changeset on `main`.

Alternatives not taken:

- **Release branches**, refs that take changesets which are not on `main`, for a fix to an old release only. They are the work branches ADR 0012 rejected, with a second landing target, a second merge base and checks on a line `main` never held.
- **Release refs that move anywhere**, backwards included. A release name that can go back is a deployment pointer; a deployer that rolls back deploys an earlier release, which stays named.
- **Release refs at any changeset of `main`.** A release that never passed its checks is the broken state `last-green` exists to keep from deployment.
- **Release refs under `write`.** Every agent with a path grant could then publish a release.
- **Per-folder `last-green` replacing the repository's.** Whatever deploys the whole repository still needs every blocking check.
- **Per-folder `last-green` counting only the folder's own checks.** A check that `needs` another folder's check would pass on a dependency that failed.

## Decision

**Ref names**
- A repository's refs are `main`, `last-green`, `last-green/<folder>` and `release/<name>`, and no others.
- `<folder>` is a folder path as in a check's name (ADR 0049). `<name>` is one or more segments separated by `/`, each segment non-empty and made of ASCII letters, digits, `.`, `_` and `-`, at most 100 bytes in all.

**`last-green` per folder**
- Every folder other than the root that declares checks has a ref `last-green/<folder>`. The repository's `last-green` keeps its meaning: every blocking check of the changeset passed (ADR 0035).
- `last-green/<folder>` moves to a changeset on `main` when every blocking check declared in that folder, and every check those need, directly or not, wherever it is declared, has passed, by a run or from the cache.
- It moves forward only, by compare-and-swap, as `last-green` does. It is created at the first changeset that passes, and removed when `last-green` reaches a changeset whose tree declares no check in that folder.
- A principal who may `read` the folder may read its `last-green`.

**Release refs**
- A release ref is created, moved and deleted by a principal holding the new action `release` on the repository. Like `run`, `release` is granted for the whole repository only, no other action includes it, and it includes none. The GRN profile names it `codehub:repo.release` (ADR 0043).
- A release ref may name a folder when it is created, and keeps it.
- Its target is a changeset on `main`'s first-parent chain at or before `last-green/<folder>` where it names a folder, and at or before `last-green` otherwise.
- It is created at such a target and moves only forward to such a target, by compare-and-swap on that ref alone (ADR 0012).
- Deleting it removes the name. A deleted name may be created again.
- A principal who may `read` the repository may read the release refs.
- The API, under `/v1/orgs/{org}/repos/{repo}`: `GET refs` lists the refs the caller may read; `PUT refs/release/{*name}` creates or moves one, carrying the target, the expected current target (absent to create) and, at creation, the folder; `DELETE refs/release/{*name}` deletes one, with the expected target as a query parameter (ADR 0032).
- `ch` gains `release <name> [<changeset>] [--folder <folder>]`, which creates or moves the ref to the changeset, `last-green` or the folder's when none is given, `release --delete <name>` and `refs`.

## Consequences

- A deployment of one folder bases on its `last-green/<folder>`, and a failure elsewhere no longer holds it back, unless a check it needs failed.
- A release is always a changeset whose blocking checks passed. A fix for an old release lands on `main` and the release moves forward to it, carrying everything landed since.
- Moving a ref forward needs to know whether one changeset is later on `main`'s first-parent chain than another, which ADR 0081's skip lists answer.
- In external mode, nobody can release until the organisation's decision point allows `codehub:repo.release`; as with `codehub:repo.run`, whether garam's allows it is garam's to settle (`access.md`).
- The ref namespace is closed: a new kind of ref is a new decision.

## Signs the decision was wrong

- Releases need a fix that `main` cannot take yet, often enough that teams keep a copy of the repository to cut it.
- Deployments stall because `last-green/<folder>` waits on a check in another folder that the folder's checks `need` but its deployment does not.
- Teams delete and recreate a release ref to move it backwards.
- Granting `release` per repository is too coarse, and organisations ask to release one folder without being able to release another.
