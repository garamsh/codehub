# ADR 0089: `.codehub/checks.toml` states its format version, and only version 1 is read

> Status: accepted
> Date: 2026-12-20

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

The check file of ADR 0035 and ADR 0049 carries no version. Its reader refuses an unknown key or field, so a later format that adds one is refused by an older server with a message about the key, not about the format, and a later format that changes what an existing field means is read silently with the old meaning. Repositories outside codehub are to be converted into the file by a tool (issue #446, 워크플로), so files will be written by more than people. The format is fixed before the first operating data (issue #447, item 4).

Alternatives not taken:

- **An optional version, 1 when absent.** A file written for a later format without the line would still be read with version 1's meanings.
- **The version in the file's name** (`checks.v1.toml`). Every folder would need a rename for each new format, and two files in one folder would have to be ordered.
- **Accepting a newer version and ignoring what is unknown.** It is the silent reading the version exists to prevent.

## Decision

- The file states `version = 1` as a top-level key, before its `[[check]]` tables.
- A file without `version`, or with a value that is not the whole number 1, is not read: it is refused as any invalid check file is, one failed blocking check named for the file (ADR 0049), and the message names the version the server reads, `version = 1`, and the line of the value where there is one.
- `.codehub/run.toml` is not changed.

## Consequences

- A file written before this change is refused until it gains the line; there are none in operation.
- A later format is a new version number, which an older server refuses by name rather than misreading.
- A tool that writes the file, the Actions converter among them, writes `version = 1`.

## Signs the decision was wrong

- Authors routinely leave the line out, and the refusal is the most common failed check on landing.
- A second version is needed for an addition that version 1's readers could have ignored, and the number moves for changes that break nothing.
