# ADR 0062: `ch find` lists the paths of `main`, and `ch edit` replaces exact text in a draft's file

> Status: accepted
> Date: 2026-12-05

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

`ch` is the interface agents and bots use, since codehub builds no MCP server (ADR 0026). A caller without a view could read a file whose path it already knew (`read`), but could not learn which paths exist, and could change a file only by sending a whole new copy (`put`). The verb list was left open, `find` and `edit` named in it (ADR 0025, issue #333).

Alternatives not taken:

- **A server-side search operation.** The listing of a changeset's files (ADR 0048) already carries every path, so matching them needs no new port or route. Searching content would need both.
- **`edit` opening an editor.** An agent cannot answer an interactive program.
- **`edit` taking a patch or line numbers.** A patch has to be generated with exact context, and line numbers move with every edit. Exact text that must occur once either names one place or fails.
- **A server-side edit operation.** It would make the replacement atomic. Nothing else needs it while one workspace serves one task (ADR 0048).

## Decision

- **`ch find [<pattern>] [--prefix <path>]`** lists the files of `main`'s head, one repository path per line in path order. The pattern is in the gitignore syntax `.codehub/ignore` already uses, matched against the path and the directories above it; a negation, a comment or an empty pattern is a usage error. `--json` answers `{"changeset", "files": [{"path", "kind", "content"}]}`. No match is success with nothing printed; an unset `main` is not found (exit 5), as for `read`.
- **`ch edit <path> --old <text> --new <text> [--all] [--draft <name>]`** opens the draft, takes the file as the draft holds it (its change, otherwise the base's), replaces the text and stages the result with the file's kind. The text must occur exactly once, or at least once with `--all`; otherwise nothing is staged and the exit code is 1. A file the draft does not hold is exit 5. A file that is not UTF-8 is refused. `--json` answers `{"path", "replacements", "content"}`, and text output prints nothing, as `put`.
- **`edit` is refused inside a view** with exit 2, as `put` is (ADR 0048). `find` is not: like `read`, it answers about `main` and snapshots nothing.

## Consequences

- An agent changes a file it has not materialised with `find`, `read`, `edit` and `land`.
- `find` receives the whole listing under the prefix and filters it in `ch`, and is refused where the caller may not read every file under the prefix.
- `edit` is a read, a replacement and a stage. A change another command records to the same path between them is silently overwritten. No route lets a stage carry a precondition: staging takes a kind and a content address, a snapshot takes its changes, and the server records either at whatever version the draft then holds. Re-reading in `ch` before the stage would narrow the window without closing it. A conditional stage is a new server operation, filed as issue #369.
- An `edit` that is refused may still have opened the draft, which fixes its base.

## Signs the decision was wrong

- Listing a large repository to find a few paths dominates an agent's time.
- Agents need to search file content without opening a view.
- Edits are lost because two callers share a draft.
- Agents fall back to `read` and `put` because exact text cannot express their change.
