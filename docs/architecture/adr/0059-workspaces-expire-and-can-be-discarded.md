# ADR 0059: A workspace closes when it lands, when its principal discards it, or after a period with no record

> Status: accepted
> Date: 2026-12-05

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

A draft is the caller's workspace (ADR 0048) and closes only when it lands. A workspace whose task was abandoned stays open forever, and its changes keep their objects alive, which matters once objects are collected (ADR 0063). Hundreds of agents open workspaces, and an agent that stops leaves its workspace behind. The point was left open in `source-control.md` and is settled here for the long-term final form (issue #336).

Alternatives not taken:

- **Keep every workspace until it lands.** Abandoned workspaces accumulate with the number of agents, and nothing but landing frees them.
- **Discard only.** An agent that stops does not discard; that is the case this decides.
- **A fixed lifetime from opening.** A long task that keeps recording would be closed under it.
- **Expiry that notifies first.** codehub holds no channel to a principal; a principal reads its workspace's state.

## Decision

- A workspace records when its changes were last recorded or its description set, beside its version (ADR 0051). Opening sets it.
- **Discarding.** `DELETE drafts/{draft}` closes the caller's workspace without landing, with the expected version as a query parameter (ADR 0032); a workspace recorded into since is not discarded and is answered as moved. `ch discard` sends it, and in a view marks the view closed, as `land` does (ADR 0048). A run not ended is cancelled first.
- **Expiry.** The `worker` role (ADR 0052) closes every workspace not recorded into for the configured idle time, `CODEHUB_WORKSPACE_IDLE_DAYS`, 30 days by default, by compare-and-swap at the version it read, so a record made meanwhile keeps the workspace open. A workspace with a run not ended does not expire. `0` turns expiry off.
- A closed workspace, landed, discarded or expired, is the same state: its instance ends, and reopening the name starts a new instance at version 0 (ADR 0051). Its changes stop keeping objects alive (ADR 0063).
- `GET drafts/{draft}` answers the time of the last record and when the workspace expires.

## Consequences

- An abandoned workspace's changes are lost after the idle time. A view whose workspace expired is refused at its next command, which names `ch open`, as a landed view is.
- Expiry runs where the outbox relay runs, in the `worker` role, so a deployment without a worker expires nothing.
- The time of the last record is a new column on the workspace, written in the transactions that already raise its version.

## Signs the decision was wrong

- Agents lose work because tasks routinely sit idle longer than the default.
- Workspaces left open within the idle time are still a measurable share of the objects kept alive.
- Operators turn expiry off because a principal cannot tell its work is about to expire.
