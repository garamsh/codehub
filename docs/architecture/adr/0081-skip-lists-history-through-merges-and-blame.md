# ADR 0081: Skip lists are one eager jump pointer per changeset, history walks every previous version, and blame is derived per file version

> Status: accepted; the changeset address as a tie-break superseded by ADR-0112; the skip list computed with the append superseded by ADR-0119
> Date: 2026-12-05

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0011 makes trees, file-version nodes, blame and skip lists derived data, each computed recursively from its parents' values and flagged eager or deferred. It flags trees eager and blame deferred, leaves skip lists unflagged, and specifies neither skip-list spacing nor blame. A path's history follows only the first entry of each file-version node's previous list. These points were left open in `source-control.md` and are settled here for the long-term final form (issue #336).

Ancestry questions the server already asks are all first-parent ones: whether a changeset is on `main`'s first-parent chain (settling a swap in the changeset log port), and whether one changeset is later on `main` than another (`last-green`, cache refs, release refs; ADR 0035, ADR 0049, ADR 0074). Each walks the chain today. Landing makes no merge changeset (ADR 0012), so a changeset with several parents comes only from history brought in from elsewhere, such as an import (ADR 0005).

Eugene W. Myers, "An applicative random-access stack", Information Processing Letters 17(5), 1983, gives each node of a list one jump pointer, chosen from its parent's pointers in constant time, so that the ancestor at any depth is reached in a number of steps logarithmic in the depth.

Alternatives not taken:

- **Skip lists deferred to the first query.** A first query on a long chain recurses through every changeset without one; the eager step is constant time at landing.
- **Pointers at every power of two back.** Logarithmically many pointers per changeset for the same logarithmic query.
- **Skip lists over every parent.** No query the server asks crosses a merge's other parents.
- **History along first previous nodes only, as now.** Imported history loses the versions a merge brought in from its other parents.
- **Blame by the first previous version only.** Lines a merge took from its other parents are blamed on the merge.
- **Blame eager at landing.** Landing would pay a diff for every changed text file, for a query most versions never get.

## Decision

**Skip lists**
- Every changeset in the log has a depth, its number of first-parent ancestors, and one jump pointer to a first-parent ancestor. Both are derived data, computed eagerly when the changeset is appended.
- A changeset with no parent has depth 0 and no jump. Otherwise, with first parent `p`: where `p` has a jump `j`, `j` has a jump `jj`, and `depth(p) - depth(j) = depth(j) - depth(jj)`, the jump is `jj`; otherwise it is `p`.
- The first-parent ancestor of a changeset at a given depth is found by following the jump while it does not pass that depth and the first parent otherwise. `a` is a first-parent ancestor of `b`, or is `b`, when the ancestor of `b` at `depth(a)` is `a`; "later on `main`" is this question.

**History through a merge**
- A path's history from a file-version node walks every entry of every node's previous list, each node once.
- It lists them newest first in an order where a version comes before every version it reaches through previous lists; among versions where that order leaves a choice, the newer changeset timestamp first, then the smaller changeset address.
- `ch log <path> --first-parent` and the API's matching parameter keep the walk along first previous nodes only.

**Blame**
- The blame of a file-version node of a text file (ADR 0017's rule) names, for each of its lines, the file-version node that introduced that line.
- It is computed from the blames of the node's previous versions: the content is diffed against each previous version's content in previous-list order, with the landing merge's Histogram diff (ADR 0017); a line matched in a previous version takes that version's blame for the matched line, from the first previous version that matches it; a line no previous version matches is blamed on the node itself.
- Blame is deferred: a query computes and stores the blame of each version it needs, back to versions already computed or with no previous version. Binary and chunked files (ADR 0082) have none, and a query for one is answered as binary.
- `GET changesets/{id}/blame/{*path}` answers it, with `read` on the path; each line names the changeset, the author and the timestamp. `ch blame <path> [--at <changeset>]` prints it.

## Consequences

- Each changeset costs two derived values at landing, from its first parent's in constant time; whether one changeset is later than another on `main` costs a number of reads logarithmic in the distance.
- The changeset log port's read of the first-parent chain and the swap's settling can use the jump instead of walking.
- History of imported branches shows every version once; on history made by codehub alone, which has no merges, the walk is the same as before.
- The first blame of a long-lived file pays a diff for every version since the last one computed. Repeated queries pay nothing again.

## Signs the decision was wrong

- An ancestry query across parents other than the first is needed, and a second structure has to be added beside the jump pointers.
- First blame queries on long histories are slow enough that clients time out.
- Histories of imported repositories read in an order users find wrong, and they ask for `--first-parent` by default.
