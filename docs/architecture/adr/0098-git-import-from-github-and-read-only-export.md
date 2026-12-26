# ADR 0098: A repository is imported from GitHub and exported read-only to Git, through a deterministic mapping between changesets and commits

> Status: accepted; the mapping between changesets and commits, the original hash as metadata and the export as derived data superseded by ADR-0112
> Date: 2026-12-20

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0003 replaced Git and stated that importing from or exporting to Git is not provided; its signs name "a required tool or integration can speak only Git". The first release's goal is internal operation and moving the organisation's repositories onto codehub (issue #446), which starts from GitHub. Issue #434 proposes a read-only export over Git smart HTTP and asks whether import is built too; the decision on it (2026-12-20) puts both in the first release. Issue #447 (item 10) fixes the mapping: deterministic from changeset to commit, covering the author, the time, the message, the executable bit, symbolic links and chunked files above 8 MiB, with an imported commit's original hash kept as metadata.

Alternatives not taken:

- **Export only.** Moving repositories from GitHub would lose their history, or need a tool outside codehub.
- **A two-way bridge, Git push into codehub.** It is the push ADR 0003 rules out; landing stays the server's.
- **A mapping that depends on when or by whom it is computed.** Commit ids would change across exports, and a mirror could not follow.

## Decision

**Import**
- A repository on GitHub is imported into a new codehub repository, asked as creating that repository. Its history becomes changesets: each commit a changeset with the same parents in order, the commit's tree as the changeset's tree, and a file above 8 MiB stored as chunks as every writer stores it (ADR 0082).
- A Git tree entry maps back by the same rule: mode 120000 to a codehub symbolic link whose target is the blob's content, 100755 to an executable file, and 100644 to a file.
- Each imported changeset keeps its commit's original hash as metadata, so a reference written against GitHub can be found in codehub.

**Export**
- A repository's landed history is served read-only to Git clients over Git smart HTTP: clone and fetch, and no push.
- A Git client reads every path of what it fetches, and a commit cannot leave a path out without changing its id, so the export needs `read` on the whole repository; ADR 0064's listings that omit unreadable paths do not apply to it.
- Each changeset maps to one commit by a deterministic function of the changeset and its parents' commits: the parents' commits in order, the changeset's tree, its author as the commit's author, its message unchanged, its timestamp as the commit's times, a file as a blob of mode 100644, an executable file as mode 100755, a symbolic link as a tree entry of mode 120000 whose blob is the link target, and a chunked file as one blob of the whole file. Exporting the same changeset again gives the same commit id.
- The commits and Git objects of the export are derived data (ADR 0011): computed from the log and rebuildable.

**Not decided here**, and raised on issue #434 as open questions in `source-control.md`:
- what is done with Git content the changeset format cannot hold: submodules, and the parts of a Git identity and time the changeset does not keep (an email, a committer, a time zone);
- the export's and the import's public surface: the route, the refs exposed and their names, how a Git client authenticates, the Git object format, and how an import is asked and reaches a private repository.

**What this supersedes:** ADR 0003's "importing from or exporting to Git is not provided". The rest of ADR 0003 stands: there is no push, and landing is the server's.

## Consequences

- The organisation's repositories move from GitHub with their history, and a reference to a GitHub commit still resolves.
- Git tooling, mirrors and backups read a codehub repository.
- A caller with `read` on part of a repository cannot clone it.
- An imported repository's export does not reproduce GitHub's commit ids where codehub keeps less than the commit held; the original hash is the link back.
- The mapping is a published format: once a commit is served, a change to the mapping changes every id after it.

## Signs the decision was wrong

- Imports from GitHub routinely meet content codehub cannot hold, and the move needs a cleanup of each repository first.
- Mirrors of the export break because commit ids move across exports.
- Users clone the export to work and expect to push, so the read-only export becomes a second way of working beside `ch`.
