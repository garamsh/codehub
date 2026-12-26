# ADR 0103: A write to a draft may carry preconditions that the server checks in the same record

> Status: accepted; the `content` of a `path` precondition superseded by ADR-0112
> Date: 2026-12-21

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

`ch edit` reads a file of a draft, replaces text and stages the result (ADR 0062). A change another caller records to the same path between the read and the stage is overwritten, because neither the stage (`PUT …/drafts/{draft}/files/{path}`) nor the snapshot (`POST …/drafts/{draft}/snapshot`) can say what it was computed from (issue #369). The draft store already records by compare-and-swap on the draft's instance and version (ADR 0051), and `record_now` re-reads and retries when another record came first, so the only thing missing is a way for the caller to state what must still hold.

The condition `edit` needs is one path's entry. Other writes will need others: a ref's position (a release ref moved only where `main` is where the caller saw it), a check's result at a changeset, an event already seen. One shape that can carry each of them keeps the API from growing a field per case.

Alternatives not taken:

- **The draft's instance and version as the condition.** It is what the store compares already, but any record to any path changes it, so two callers editing different files of one draft would refuse each other.
- **An HTTP `If-Match` header with an ETag.** An ETag names one representation of the target resource. The conditions here are on other paths and, later, on refs and results, and a snapshot touches many paths at once.
- **Re-reading in `ch` just before the stage.** It narrows the window and does not close it (ADR 0062).
- **A new code for a failed precondition.** `ch` already reads a write the server refused because what it rested on moved as a landing it rejected; the same reading covers this case.

## Decision

- **A stage and a snapshot may carry `if`**, a list of preconditions. Every one must hold at the version the change is recorded at; where one does not, nothing is recorded. A request without `if` behaves as before.
- **A precondition is an object tagged by `type`.** This decision defines one type and reserves the field for others:
  - `{"type": "path", "path": <path>, "entry": {"kind": "regular" | "executable", "content": <address>} | null}` holds where the draft holds `path` as that entry, its change where it has one and its base's version otherwise, or holds nothing at `path` where `entry` is `null`.
  - Later types (for instance `ref`, `result` or `event`) are added by the decision that needs them, each with its own fields. A server answers a type it does not know with 400, so a precondition is never ignored by a server that knows `if`.
- **The check and the record are one step.** The server reads the draft, evaluates every precondition against that version and records the change by compare-and-swap on it; when another record came first it re-reads and evaluates again, as `record_now` retries today.
- **A failed precondition is answered 409** as a problem whose `paths` name each path whose precondition failed. A precondition on a path the caller may not read is refused as reading that path is, so it tells nothing the caller could not read.
- **`ch edit` sends the entry it read** as a `path` precondition on the path it stages. Where it fails, `ch` exits 4, the code it gives a write the server rejected because the state it was computed from moved (a rejected landing), and prints the path. Text that is absent or ambiguous stays exit 1, and a file the draft does not hold stays exit 5.
- **The first release builds the `path` type** on the stage and the snapshot, and its use by `ch edit`. No other verb sends preconditions yet.

## Consequences

- An agent that edits without a view cannot overwrite a change it has not seen; it gets exit 4 and reads again.
- A view's snapshot can later carry preconditions for the files it sends, without a new route.
- The driving port's stage and snapshot take the preconditions, and the use case evaluates them on each attempt of its compare-and-swap loop; the draft store's port does not change.
- A server older than this change ignores `if`, because its request bodies accept unknown fields. Servers are upgraded before the `ch` that sends it, and the `ch` image is released with the server (ADR 0086).
- Exit 4 now covers three refusals of `ch`: a rejected landing, checks that did not pass, and a failed precondition. A caller tells them apart by the verb it ran.

## Signs the decision was wrong

- Agents meet exit 4 from `edit` on drafts nobody else writes, which would mean the entry `ch` read is not the one the server compares.
- A precondition type needs a field shared by every type, such as a negation or an alternative, which a list of independent objects cannot express.
- Callers need to learn the current entry from the refusal to retry, and read the file again on every 409 instead.
