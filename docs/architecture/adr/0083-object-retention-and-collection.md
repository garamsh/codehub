# ADR 0083: Objects reachable from history are kept forever, and others are collected after a grace period by a two-pass sweep

> Status: accepted; how rows are marked superseded by ADR-0113; what is kept extended by ADR-0115 with the versions of an open change
> Date: 2026-12-05

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

Objects are never deleted today. Some are never referenced by history: uploads whose snapshot never came, the changes of workspaces that closed without landing (ADR 0075), changesets left by a lost swap (ADR 0022), run logs and output trees (ADR 0051), check output trees and cache trees (ADR 0049). They grow with agent activity, not with the code. Retention was left open in `source-control.md`, with a recommendation to collect after a grace period, and is settled here for the long-term final form (issue #336).

An object is written by a client through a presigned URL before the request that references it (ADR 0015), so an object with no reference may be one whose reference is on its way. The store's own lifecycle rules delete by age or prefix, not by reference.

Alternatives not taken:

- **Never delete.** Storage grows with every abandoned workspace and every check output, without bound.
- **Reference counts kept on every write.** Every snapshot, landing and job result would update counts in the same transaction, and a count gone wrong deletes live data with nothing to recompute it from.
- **One pass that deletes what is unreachable and older than the grace.** An object found unreachable can be referenced again before it is deleted, by a client that saw it in the store and skipped its upload.
- **Collecting history.** Changesets reachable from a ref, and what they reach, are the record; an export bundle (ADR 0005) is no substitute for it inside the system.

## Decision

**What is kept**
- Forever: every changeset reachable from a ref through any parent, its trees and file-version nodes, and every blob, chunk list and chunk they reach (ADR 0082).
- While the workspace instance is open: what its changes reach.
- While the cache ref exists: its tree and what it reaches. A cache ref neither advanced nor read for `CODEHUB_OUTPUT_RETENTION_DAYS` is removed.
- For `CODEHUB_OUTPUT_RETENTION_DAYS` after the job or run ended, 30 by default: a check job's output tree and a run's logs and output tree, and what they reach. A result-cache entry whose output tree is past retention is removed, so the check runs again; the job's record and result stay.
- Only objects under the keys `<repository id>/<sha256 hex>` (ADR 0023) are collected. The image registry's storage is its own (ADR 0053).

**The sweep**
- The `worker` role (ADR 0052) collects each repository in turn, every `CODEHUB_COLLECTION_INTERVAL_HOURS`, 24 by default.
- Pass one computes the live set from the roots above and marks every object, changeset and derived row of the repository that is not in it and was written more than `CODEHUB_COLLECTION_GRACE_DAYS` ago, 7 by default and at least 2.
- Pass two, in a later sweep at least the grace after the mark, computes the live set again, claims the marks still not in it, deletes the objects and rows, then the marks.
- **Marks and references are serialised in PostgreSQL.** A request that references an object, a changeset or a derived row (a snapshot, a write-back, a landing, a job or run result) checks for its mark in its own transaction: an unclaimed mark is removed, so the deletion does not happen; a claimed one fails the request as if the object were missing, and the client uploads it again. A claim is taken in a transaction that also finds the mark unclaimed, so one of the two wins.

## Consequences

- The record is never touched by collection: what is on any ref stays.
- Storage for the activity of agents is bounded by the idle time of workspaces, the output retention and the grace.
- A request referencing an object pays a read of the marks in its transaction.
- An output fetched after its retention is gone, and `ch fetch` answers it as missing.
- A sweep reads every key of the repository and every root, so its cost grows with the repository; it runs in the background and holds no lock on landing.
- Removing a file from history, such as a leaked secret, is not provided by this decision.

## Signs the decision was wrong

- A sweep of a large repository takes longer than the interval.
- Requests fail as missing an object because of a claimed mark often enough to be seen outside tests.
- Storage still grows with activity, because some kind of object reaches none of the roots and none of the rules.
- A live object is deleted.
