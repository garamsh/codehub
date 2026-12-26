# ADR 0123: A run seeds its cache only for a reader of the whole repository's contents, and otherwise starts it empty

> Status: accepted
> Date: 2026-12-26

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0051 seeds a workspace's cache ref from `main`'s for a caller with `read` on the whole repository, and refuses a run that would seed one to any other caller. The code asked that `read` file by file, of the files `main` holds now. A cache that `main`'s root checks built while a folder was there outlives the folder: once a landing deletes it, and before the next pass moves the ref, a caller who may not read that folder read every file left, so its run started from the cache built from it (issue #501, review of PR #555, item 2).

The decision port could not ask for the whole repository. A path cannot be empty, and `read` on the repository is allowed to any member who holds a grant in it. The lead decided on issue #501 on 2026-12-26, option (a) of three:

- **(a)** A resource for the whole repository's contents, allowed only for a grant on the empty prefix, to an admin and on a public repository; an outside decision point is not asked it yet. Chosen.
- **(b)** The port as it is, with seeding only for an organisation's admin or on a public repository. A member who reads the whole repository would build from nothing too.
- **(c)** The port as it is, with each cache ref keeping the paths of every tree it was built from, all asked at seeding. It stores more, and is a new kind of state.

## Decision

- **The decision port has a resource for a repository's whole contents** (`Resource::Contents`): every path of the repository, whether or not a file is there now. Only `read` is asked of it.
  - The built-in decision allows it under a `read` or `write` grant on the empty prefix, own or a team's, to an admin of the organisation, and on a public repository. Grants that cover every file but not the empty prefix do not allow it.
  - The AuthZEN adapters, the plain profile and the `grn` profile, deny it without asking, until its form is agreed with garam (issue #530).
  - A caller a bot acts for is denied it unless its token's scope names `codehub:repo.read`, as for every `read` (ADR 0102).
- **A run's cache is seeded from `main`'s only where that resource is allowed.** Where it is denied, the cache starts empty and the run goes on; a run is no longer refused for it.

**What this supersedes:** in ADR 0051, "A caller without `read` on the whole repository is refused a run that would seed a ref from `main`'s", and "or not at all where `run.toml` names caches" among its consequences. Nothing else in it.

## Consequences

- A member who may read only part of a repository runs with empty caches where it was refused, and builds from nothing.
- A cache built from a folder no longer seeds a run of one who may not read it, after the folder is deleted.
- Under an outside decision point no run is seeded: each workspace builds its caches from nothing until the form is agreed.
- An admin, and a member granted the empty prefix, are seeded as before; a member granted every folder one by one is not.

## Signs the decision was wrong

- Runs under an outside decision point take long enough that the empty cache is what users complain of, before the form is agreed with garam.
- Members granted every folder one by one, and not the empty prefix, are common, and their runs build from nothing.
