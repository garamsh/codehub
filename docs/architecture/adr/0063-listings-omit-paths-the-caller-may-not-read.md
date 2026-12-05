# ADR 0063: A listing omits the paths its caller may not read

> Status: accepted
> Date: 2026-12-05

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

A member holds grants by path prefix (ADR 0021), so a caller may read part of a repository and not the rest. `docs/architecture/access.md` left open whether a directory listing shows the paths its caller may not read.

The one listing built is a changeset's files, under an optional prefix (ADR 0048). It asks `read` for every listed path in one decision (ADR 0038) and refuses the whole listing when any one is denied; ADR 0048 left the directory-listing question itself open, and has a caller with narrower grants open a view under a prefix it may read. `ch find` filters that listing in `ch`, so it is refused wherever the caller may not read every file under its prefix (ADR 0062); the lazy view of issue #333 lists too. garam's bots are given grants as Cedar policies of their organisation (garam ADR-0189 decision 4, garam `dev` at `22bed766cf59dabca076cc3956900c5b679332ad`), so callers whose grants cover part of a repository are the expected case rather than the exception.

A read of one path already asks the decision before it looks for the file (`crates/app/src/use_case/source_control.rs`, `read_file`), so a path the caller may not read answers the same whether it exists or not.

Alternatives not taken:

- **Refuse the whole listing when any path is denied** (today). The refusal tells the caller that something it may not read lies under the prefix, and a caller with narrow grants cannot list the repository's root or `find` across it at all.
- **Show every path and refuse the read.** A path's name is often what is protected (a customer's name, a security advisory), and the refusal then only hides the bytes.
- **Ask one decision per directory instead of per file.** A grant matches a prefix by whole components, so `read` on a directory says nothing about a deny written for a path below it, and an external decision point's policies need not be prefix-shaped at all.

## Decision

- Every listing answers only the paths its caller may read, and omits the rest. Nothing in the answer tells an omitted path exists: no count, no marker, no truncation note. This holds for a changeset's files and for every listing a later verb adds, such as a lazy view's reading of one directory. `ch find`, which filters a changeset's listing (ADR 0062), finds among the readable paths and is no longer refused for an unreadable one.
- A directory appears in a listing only where at least one file below it is readable.
- `read` is asked for every candidate path in one decision call, as today (ADR 0038, ADR 0041). A denial removes that path from the answer and does not fail the request. A failing decision point still fails the request as a server error and allows nothing (ADR 0033).
- A listing in which nothing is readable is an empty listing, answered as one under a prefix that holds no file.
- This supersedes ADR 0048's "a caller holding no `read` grant for any one of them is refused the whole listing". ADR 0048's "a listing never shows a path its caller may not read" stands.

## Consequences

- A caller with narrow grants opens a view at the repository's root and sees exactly the files it may read. `ch` computes a snapshot's deletions against the files the listing answered, so a path the caller never saw is never sent as deleted.
- The cost of a listing grows with the paths under its prefix: one decision call, with one evaluation per path where the AuthZEN adapter sends Access Evaluations, and one call per path where it does not (ADR 0041).
- An operator cannot tell from a listing whether a caller's grants are too narrow; the decision point's own log is where a denial shows.

## Signs the decision was wrong

- Listings of large repositories spend most of their time in decision calls, and a decision point offering search (AuthZEN's resource search) is needed to answer them.
- Callers report missing files as defects because nothing tells them a path was omitted.
