# ADR 0076: A landing owes its checks through an outbox written in the swap's transaction

> Status: accepted; the owed-checks entry superseded by ADR-0114 and ADR-0118
> Date: 2026-12-05

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0035 queues a landing's checks after the compare-and-swap on `main`, through a separate port. A server that stops between the two leaves a landing with no checks, so `last-green` cannot move past it until a later landing passes, and a broken change on it is never reverted. ADR 0035 counts that as an open question and as a sign it was wrong if observed. ADR 0044 met the same shape for repository changes and settled it with an outbox written in the change's transaction. The point is settled here for the long-term final form (issue #336), before it is observed, because a lost queuing is silent by nature.

Alternatives not taken:

- **Accept the loss.** A landing that is never checked is never reverted: a broken change can stay on `main` with nothing pointing at it.
- **Find the gap at server start** by comparing `main` after `last-green` with the queued jobs. It runs only when a server starts, in whichever process starts, and has to tell a landing whose checks are slow from one that has none.
- **Queue the checks in the swap's transaction.** Queuing reads `.codehub/checks.toml` from the tree, computes keys and consults the result cache (ADR 0049); holding the swap's transaction open for that lengthens the window in which landings conflict.

## Decision

- **The entry.** The swap of `main` that lands a changeset whose checks are queued writes, in the same transaction, an owed-checks entry: the repository and the changeset. The changeset log port's swap of `main` takes it as part of the swap, naming no PostgreSQL feature (ADR 0013).
- **Queuing is idempotent.** Queuing a changeset's checks creates no job a previous queuing created: a job is unique by changeset and check name, and a second queuing adds only the jobs missing.
- **Delivery.** After the swap the landing queues the checks as now and deletes the entry. The `worker` role (ADR 0052) queues the checks of every entry older than `CODEHUB_OWED_CHECKS_GRACE_SECONDS` (60 by default), under a lease as ADR 0044's relay claims, and deletes each once queued. Delivery is at least once, and idempotent queuing makes it effectively once.
- A migration writes no entries: landings already left without checks stay as they are.

## Consequences

- Every changeset that lands on `main` has its checks queued, whether or not the process that landed it survives.
- A landing pays one more row in the swap's transaction.
- A worker queues an entry whose landing is still queuing it, when that takes longer than the grace, and idempotent queuing absorbs the duplicate.
- A deployment without a `worker` role recovers nothing; `all` includes it.

## Signs the decision was wrong

- The extra row measurably lengthens the swap under load (`docs/guide/scale-baseline.md`).
- Owed entries accumulate because queuing fails for good on some changeset, and nothing reports it.
