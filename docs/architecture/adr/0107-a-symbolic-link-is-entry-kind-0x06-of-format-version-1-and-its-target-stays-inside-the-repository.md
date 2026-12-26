# ADR 0107: A symbolic link is entry kind 0x06 of format version 1, and its target stays inside the repository

> Status: accepted; entry kind `0x06` for source, and readers refusing a link that breaks the rule, superseded by ADR-0112
> Date: 2026-12-21

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0098 maps a Git tree entry of mode 120000 to a codehub symbolic link, and a symbolic link back to that mode on export, but format version 1 of the object encoding (ADR 0016) holds a file or an executable file and nothing else; `source-control.md` raised the gap as an open question on issue #434. The board of the first release (issue #446, bundle P) records the lead's decision to add a symbolic-link entry kind to the changeset format before operating data exists. ADR 0016 named symbolic links among what a new format version would add; ADR 0082 later added the chunked kinds `0x04` and `0x05` to format version 1 instead, a value no stored object used.

A link is followed by whatever reads the tree: `ch` laying out a view, the job agent laying out a job's files, and every build tool run there. A target that is absolute, or that climbs above the repository root, reads or writes outside the tree. A rule that only checks each target from its own directory is not enough: a link `s` with target `.` at the root, and a link `a` with target `s/..`, each stay inside, but `a` resolves to the root's parent.

Alternatives not taken:

- **Format version 2.** Every tree, changeset and file-version node would be encoded again under a new version byte, or a value would get one encoding under each version, so readers would carry two versions from the first release on, for a kind no stored object yet needs.
- **The target inline in the entry**, in place of a blob address. Git and ADR 0098 keep a link's target as a blob, so the export maps the same bytes, and a link would be the one entry whose content is not an address.
- **Any target, left to the readers.** A repository could hold a link that no reader may lay out, and a build tool following links would decide what the tree can reach.
- **Any relative target that stays inside from its own directory.** It takes `./b` and `a/../b`, which Git repositories hold, but a chain of such links leaves the tree, as above.

## Decision

- **Encoding.** Entry kind `0x06` is a symbolic link, followed by the `address` of a blob holding its target, allowed in a changeset change, a tree entry and a file-version node, in format version 1. A link is never chunked: a chunked link has no encoding.
- **Target.** A target is a relative path in normal form: zero or more `..` parts, then zero or more names, at least one part in all, separated by single `/`. A name is non-empty, holds no NUL, and is neither `.` nor `..`. The `..` parts may not climb above the repository root from the link's directory, and the target is at most 4095 bytes.
- **Where it is checked.** The server refuses a change that records a link breaking the rule, and a link named as chunked. The rule is the `link-target` crate, shared by the server, `ch` and the job agent.
- **Merge.** A landing's merge that makes a path a link keeps the target of a link among the path's versions, and otherwise reports the path as a conflict: a file's content merged into a link would skip the check. Otherwise a link merges under ADR 0017 and ADR 0019 as a file does.
- **Readers.** `ch` and the job agent lay a link out as a link, refuse one whose target breaks the rule, and write no file through a link standing where a directory should be. `ch` records a link in a view as a link whose content is its target. A run writes back no link (ADR 0051); a link a run left as it was sent is no change.
- **Interfaces.** The API's file kind takes the value `symlink`, and the job API's file carries `symlink`, false where absent.

## Consequences

- No object stored under format version 1 changes its bytes or its address; a decoder from before this decision refuses an object holding `0x06`.
- With the target in normal form, following links from inside the tree never leaves it: a `..` climbs only from a real directory, by no more than its depth, and a name only descends, through a link that keeps the same rule.
- A Git repository holding a link with an absolute target, or one not in normal form such as `./b`, cannot be imported as it is; issue #434's open question on Git content the format cannot hold covers it.
- A path's kind can now conflict where the base holds the path, as ADR 0019 foresaw.
- A link is laid out only where the readers support it: a job agent from before this decision writes a link's target as a file's bytes.

## Signs the decision was wrong

- Imports from GitHub routinely meet links with absolute targets or targets out of normal form, and repositories must be cleaned up before they move.
- Build tools need links that leave the repository, such as to a system path in a job's environment, and users ask for them.
- A second reader of the format, such as the export, needs a format version to tell whether a tree may hold links.
