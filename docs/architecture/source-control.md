# Source control

How versions of a repository's content are stored, changed, landed and queried.

## Current decisions

- **The server holds the truth.** Clients (`ch`, runners) keep at most a bounded cache of objects: `ch` one per user by SHA-256, from which a view is copied (ADR 0084; `interfaces.md`). Everything that creates a commit, rebases, lands or reverts runs on the server (ADR 0003).
- **Source is Git objects** (ADR 0112): files, folders, commits and annotated tags are kept byte for byte as Git has them and never modified. A commit is what codehub called a changeset, and is the unit of work.
- **An object has one name, its Git name**, written in full with its format: `git-sha1:<40 hex>` or `git-sha256:<64 hex>` (ADR 0112). `sha256:<hex>` is the form of a content digest and names no source object.
- **A repository has one format**, set at its creation and never changed: `git-sha1` unless the creator asks for `git-sha256`, and the source's for an import. SHA-1 is computed with collision detection, a detected collision is refused, and a name stays bound to the first bytes stored under it (ADR 0112).
- **Each stored object has the SHA-256 of its bytes recorded:** the store checks it on upload, clients on download, and caches are keyed by it (ADR 0112).
- **A folder, a commit and a tag have a digest**, `digest-v1:<64 hex>`, computed from the bottom up from those SHA-256s, so that a record or a signature of a version does not rest on SHA-1 (ADR 0112, which holds the rule and a test vector). A commit's is shown with its name.
- **A repository has one log of commits** (ADR 0004).
- **A commit codehub makes is a function of its inputs** (ADR 0112): the folder, the parents (`main` as read, or the draft's base for a proposal), the author (whose work it is) and the committer (who asked for it), each named by the author text of ADR 0101 with an address that is no e-mail address, the request's time in seconds at `+0000`, and the message. The same inputs give the same commit. A revert is codehub's own, and is known by its record and not by its author.
- **What is received is ruled apart from what is laid out** (ADR 0112):
  - an import keeps every object Git can parse, submodules, odd modes and links breaking the rule below included, and is not swept until it has finished (ADR 0113);
  - a caller's change is refused where it records `.git` or a name a filesystem reads as it, a name not in UTF-8 or above 255 bytes, a path above 4,095, a submodule, a link breaking the rule, or anything else `git fsck` calls an error, such as a `.gitmodules` that is a link;
  - the API lists what a path can name, a submodule with the commit it pins;
  - `ch` and the job agent hold back and report an entry that is unsafe to write, lay out the rest, and never take an entry held back for a deletion. A submodule is an empty directory.
- **A caller learns of an object only through a path it may read or a ref it may see** (ADR 0112): a commit's name is shown to every reader of the repository, a folder's name to no one through the API, and no route takes a file's or a folder's name. The leak paths and how each is closed are the ADR's table.
- **A commit's change, history and blame are derived data**, computed on the server from the commits and folders. A commit's change is the difference between its folder and its first parent's, computed when asked and never stored (ADR 0112). Derived data is rebuildable and is not a source of truth.
- **One derivation mechanism.** Every derived type is computed recursively from its values for the parents, and each type is flagged eager or deferred (ADR 0011). The types and their flags:
  - **File versions** — one per changed file, known by the commit that introduced it and its path, pointing at the previous versions of the same path; a commit's list of them shares every unchanged folder with the one before (ADR 0112, ADR 0113).
  - **Skip lists** — eager, the store's, written with the commit (ADR 0113): its depth along first parents and one jump pointer to a first-parent ancestor, chosen from its first parent's by Myers' rule, so that the ancestor at any depth, and so whether one commit is later on `main` than another, is found in logarithmic steps (ADR 0081). A commit recorded without one has it derived when first asked about.
  - **Blame** — deferred, per file-version node of a text file: each line names the version that introduced it, carried from the first previous version whose Histogram diff matches the line, and otherwise the node itself; a query computes and stores what it needs, and binary and chunked files have none (ADR 0081).
- **A path's history walks every previous node:** from the path's version in a commit back through every entry of each node's previous list, each node once, newest first in an order where a version precedes every version it reaches, ties broken by the newer commit timestamp and then the smaller commit name, each version carrying its commit's landing message. `--first-parent` keeps the walk along first previous nodes only (ADR 0081).
- **A repository has named refs** (ADR 0012, ADR 0074, ADR 0105, ADR 0112), and no others:
  - `main` — what agents base their work on, and what landing advances;
  - `last-green` — what CI and deployment base on;
  - `last-green/<folder>` — for each folder other than the root that declares checks, the newest commit on `main` where every blocking check of the folder, and every check those need wherever declared, passed; it moves forward only, is created at the first such commit, is removed when `last-green` reaches a tree that declares no check in the folder, and is read with `read` on the folder;
  - `release/<name>` — created, moved forward and deleted by compare-and-swap under the `release` action, granted for the whole repository only; it may name a folder at creation, and its target is always on `main`'s first-parent chain at or before that folder's `last-green`, or `last-green` where it names none; one that names a folder is listed to those who read the folder, and one that names none, like `main` and `last-green`, to every reader of the repository; a new one's name must pass `git check-ref-format` as `refs/tags/<name>` and be no folder of another release's name, nor lie under one, while a name stored before that rule is still listed, moved and deleted (ADR 0112).
  - `proposal/<name>` — a change put forward for review without landing it: a commit of its proposer's draft, the draft's changes on the draft's base, appended to the log without moving `main`; created, moved and deleted by compare-and-swap under the `propose` action, granted for the whole repository only, its proposer reading every path the draft changes; a new one's name must pass `git check-ref-format` as a release's does; listed to every reader of the repository. The review itself is kept outside codehub, in garam (issue #447 item 13).
  - `rules` — the repository's rules, a line of its own, moved by an admin (ADR 0116).
  - `branch/<name>` and `tag/<name>` — the other branches and the tags of an imported repository, under any name Git accepts, made only by the import, never moved, deleted under `release` and listed to every reader; a tag ref points at the annotated tag object where the source had one, and one that leads to a file or a folder is shown only to who may read the whole repository (ADR 0112).
- **PostgreSQL holds the organisation system's data, the commit log, refs, drafts, derived data and grants** in one schema per system (ADR 0114), each shared by all organisations, with a repository identifier on every row below those of the organisation system. The minimum major version is 18, the server takes a connection URL, migrations are forward-only SQL files in `crates/adapter-postgres` applied by the `migrate` role, or at start by `all` (ADR 0052), and connections are pooled in process, 40 per server process by default, with the sum over processes kept below PostgreSQL's `max_connections` (ADR 0022, ADR 0037). The server finds the writable primary among the hosts of a URL and follows it after a failover, retries the statements a transient error interrupted where a retry is safe, bounds the wait for a connection and the running time of a statement, serves the reads of immutable data from a read replica where one is set, and runs behind a transaction-mode pooler (ADR 0054).
- **A draft is identified by repository, principal and draft name** (ADR 0022).
- **The store and the ledger are two boundaries of data** (ADR 0113, issue #499): the store is the objects and their index rows, in a schema of its own; the ledger is the refs and how they moved. No transaction spans both. A landing writes its folders and commit to the store in one batch, and then moves `main` in the ledger by name, recording the move with the commit's digest. That record is what says which checks are owed.
- **Writing or renewing an object holds it** from collection for the grace, and the ledger refuses a move an hour after the write (ADR 0113). A landing that lost the compare-and-swap leaves its objects, which collection removes.
- **The versions of files and blame are an index** written after a landing, or by a query that finds them missing, and decide no landing (ADR 0113).
- **An object's name is apart from where its bytes are** (ADR 0113). An index row in PostgreSQL holds each object's name, type, size and SHA-256. Commits, folders and tags have their bytes in the row; file content is in the object store, one object each, uncompressed, at `objects/<repository id>/<sha256 hex>` (ADR 0088). Nothing is shared between repositories. The ADR names what would call for bundling small objects.
- **Uploads are single-part with `x-amz-checksum-sha256` signed**, so the store verifies the bytes. The server refuses a grant above a configured maximum no larger than S3's single-PUT limit, and presigned URLs expire after a configured time, 15 minutes by default (ADR 0023).
- **An upload goes to a key of its own**, `incoming/<repository id>/<id>`, and is then accepted (ADR 0113): the server reads it, checks it, names it, puts it at its content's key whether or not it is there already, and records in PostgreSQL that this caller holds it for this draft or job. A request for grants takes at most 1,000 contents, and an accept at most 1,000 contents and 256 MiB. A client never states a Git name for new content.
- **A change names only content its caller holds**, by an accepted upload or by a readable path that holds it; anything else is answered as missing, whether or not it is stored (ADR 0113).
- **The bucket is shared by format, each under a top-level namespace fixed in the code** (ADR 0088): `objects/` for source objects, `incoming/` for uploads not yet accepted (ADR 0113), `bundles/` for bundle layouts (`tenancy.md`), `oci/` for zot's images, `npm/` for npm tarballs (`registry.md`) and `installation/` for the mark naming the installation that owns the bucket (`tenancy.md`). A new format takes a new namespace.
- **A file above 8 MiB is stored as chunks** (ADR 0082, ADR 0113): FastCDC boundaries of the `fastcdc` crate's `v2020` module, normalisation level 1, minimum 512 KiB, average 2 MiB, maximum 8 MiB, listed in the file's index row. They are storage and not identity: its name is the whole file's Git name, which the `worker` role computes by reading every chunk before the file can be recorded. Its client uploads the chunks and registers their list at `uploads/files`, and asks after it by its id until it is accepted, missing, which it uploads and registers again for, or refused; a `worker` names one file at a time, and another takes a file over once the first's claim of 60 seconds ends (ADR 0126). A file is bounded by `CODEHUB_MAX_FILE_SIZE` (64 GiB by default). The landing merge and the diff treat it as binary.
- **Objects reachable from a ref are kept forever, and others are collected** (ADR 0083): kept while reached by a ref through any parent, a version of an open change (ADR 0113, issue #499), an open workspace, a cache ref used within the output retention, or a check's or run's outputs within `CODEHUB_OUTPUT_RETENTION_DAYS` (30 by default); the `worker` role marks what is unreachable and older than the grace (7 days by default), and deletes it in a later sweep if it is still unreachable; a request that references a marked object removes the mark before it looks at the bytes (ADR 0113), and one that meets a claimed mark is answered as missing the object. The collection is on by default, and sweeps only an object store marked as this installation's (issue #468, `tenancy.md`).
- **There are no work branches.** Pending work is a server-side draft outside the log (ADR 0012).
- **A draft is the caller's workspace** (ADR 0048):
  - its base is fixed at `main` when it is opened, and is absent where `main` is unset, and it carries a description that a landing without a message takes as its message;
  - it closes when it lands, and one workspace serves one task, so following `main` within a task is not provided;
  - its changes are recorded path by path or as one snapshot of several paths applied together, and a restore removes a path's change;
  - a stage or a snapshot may carry preconditions, `if`, each tagged by its `type`, all checked against the version the change is recorded at, so that nothing is recorded where one fails; the first type, `path`, holds where the draft holds the path as the given kind and content, or holds nothing there, and a server refuses a type it does not know (ADR 0103);
  - the server answers what it changes against its base, as statuses and as a line diff;
  - it has a version, 0 when it opens and one more each time its changes are recorded (a snapshot, a `put`, a restore or a write-back), and setting the description does not change it; each opening is an instance, which landing closes, so reopening the name starts a new instance at version 0 (ADR 0051);
  - it also closes when its principal discards it at the version it expects, and when the `worker` role finds it not recorded into for `CODEHUB_WORKSPACE_IDLE_DAYS` (30 by default, `0` for never) with no run of it under way; the three closings are one state (ADR 0075).
- **A run executes one command against the caller's workspace on a runner** (ADR 0051):
  - it is a job on the check path that is not blocking, reverts nothing, enters no result cache and does not move `last-green`;
  - its files are the workspace's tree at the version current when it starts, limited to an optional prefix; starting it asks, in one decision, `run` on the repository, `read` on every path sent and on `.codehub/run.toml`, and, where a cache ref would be seeded from `main`'s, `read` on the repository's whole contents, a denial of which starts the ref empty (ADR 0123);
  - its settings are `caches`, `labels` and `timeout` (default 600 s) in `.codehub/run.toml` at the root of the workspace's tree, each with a default where the file or the field is absent, and a file that does not parse refuses the run;
  - when the command ended with an exit code, whatever the code, its changes are written back as one snapshot: the sent paths it modified or deleted and the existing paths it was asked to `--add`, never paths under a cache path or anything but a regular file, only if the run's instance is open, the workspace's version is still the run's and the caller may `write` every changed path, a bot that started the run within the scope its token named then, which the run keeps (ADR 0102; migration `0046_run_scopes.sql`); otherwise nothing is written back and the run records why; a run with no changes conflicts with nothing, and one that timed out, was cancelled or failed in the executor writes nothing back;
  - only the principal that started it sees it, and any other caller is answered 404;
  - it records its exit code, its standard output and standard error as two objects, each whole up to 64 MiB, the runner's object counts, and an output tree of the files under its `outputs` and cache paths, which `ch fetch` reads.
- **A commit's files are listed with a download grant each**, under an optional path prefix; read is asked for every listed path in one decision, and the listing omits every path the caller may not read (ADR 0048, ADR 0064).
- **Moving a ref is a compare-and-swap on that ref alone**, comparing the ref's current commit identifier, and is separate from creating the commit (ADR 0012).
- **Landing is performed on the server**, in this order:
  - rebase the commit onto the current `main`;
  - advance `main` by compare-and-swap, so a landing that lost a race to another landing is not applied;
  - on a lost swap, read `main` again, rebase the same delta and swap again, up to a bound set by the server (32 by default), with the draft read once and the move judged in each attempt (ADR 0115); when the bound is spent the landing is answered as moved (ADR 0036);
  - remove the draft by compare-and-swap at the version the landing read, which closes its instance; a draft recorded into since stays open with that record for the next landing, and the landing is answered as landed;
  - checks follow `main` by position and plan what the landing affects, queuing being idempotent by commit and check name (ADR 0076, ADR 0114, ADR 0118);
  - a landing confirmed as the cause of a failed blocking check is reverted (ADR 0118).
- **Post-land checks are configured in the repository** (ADR 0035, ADR 0049). Any folder's `.codehub/checks.toml` in the landed tree states its format version at the top, `version = 1`, which is required, and any other value is refused naming the version the server reads (ADR 0089); it then lists checks, each with a name, a command, labels, `blocking` (default true) and a timeout (default 600 s), and optionally:
  - `inputs`: path patterns, relative to the folder, or to the root when they start with `//`. Without them, the check's input is its folder.
  - `needs`: checks that must pass first.
  - `outputs`: paths the check produces, handed to the checks that need it.
  - `caches`: paths kept between runs as cache refs (`execution.md`).

  A root check keeps its bare name; another is named `<folder>:<name>`. A file that does not parse, a `needs` naming no check, and a cycle of `needs` each count as one failed blocking check named for the file.
- **GitHub Actions workflows are carried over by a separate tool, `actions-to-checks`** (ADR 0104), not by `ch` or the server. It prints a root `.codehub/checks.toml` from a folder's `.github/workflows/`: a job of a workflow run on `push` or `pull_request` becomes a check, its `run` steps one command, with `needs`, `timeout-minutes`, `continue-on-error`, path filters, `runs-on` labels, literal matrices, `actions/cache` and the artefact actions mapped; a job holding anything else, and the jobs that need it, is written commented out with its reasons, and the report lists them. A name cut for length or for a collision ends in `-` and the first 8 hex digits of the SHA-256 of `<file>/<job>[/<matrix values>]`, so the same workflows always print the same file. The tool takes a folder (the current one by default) and `--json`; the report names every `runs-on` label the carried checks need, since a label such as `ubuntu-latest` is GitHub's and runs nowhere until a person registers a runner offering it or changes it to one of their runners' labels.
- **A check runs only when its key has not passed** (ADR 0049), except in the daily run of everything, where it reads the clock or the network, and where it failed at that key and has not since passed three times in a row for each failure (ADR 0118). The key is the check's definition, the path, mode and SHA-256 of each file its `inputs` match, and the keys and output trees of the checks it needs. A key that passed is recorded as passed from the cache, with that run's output tree; a failed or timed-out key is answered as failed and is run again after one hour, after four, daily, or when asked at most three times a day (ADR 0118); a cancelled run is not cached. The result cache is per repository.
- **Checks run in `needs` order** (ADR 0049). A check is queued once every check it needs has passed. When one fails, times out or is cancelled, the check is recorded as skipped: not passed, and reverting nothing.
- **`last-green` moves forward only**, by compare-and-swap, to a commit on `main` whose blocking checks have all passed; a commit with no blocking checks passes on landing (ADR 0035).
- **A blocking check that fails or times out reverts the landing confirmed as its cause** (ADR 0118): it is run again, a suspect is found among the landings since it last passed, and confirmed where `main`, in turns, fails twice as it is and passes three times without the suspect. Where it still fails, the search goes on after the suspect. The revert is a new commit on `main`, made by the landing merge, authored by the server and naming the commit; the check is in the revert's record (ADR 0112). It waits for no approval unless a rule asks for one (ADR 0116). A commit is reverted at most once, an automatic revert is not itself reverted, a revert that conflicts lands nothing and is recorded with the check result, and a revert that fails after it was reserved lands nothing and is recorded with the check result and the reason, and is not tried again. Cancelled and non-blocking checks revert nothing (ADR 0035).
- **The rebase at landing merges as follows** (ADR 0012):
  - a commit whose paths do not overlap the changes made since its base is re-parented onto `main` with no merge;
  - overlapping text files are merged by a line-level 3-way merge;
  - overlapping binary files are merged at path level;
  - a true conflict rejects the landing and returns the conflicting paths for the author's agent to resolve.
- **Details of the landing merge** (ADR 0017):
  - lines are diffed with the Histogram algorithm of the `gix-imara-diff` crate (the maintained fork of `imara-diff`; ADR 0017, Errata); the 3-way merge over those diffs is the domain ring's own;
  - a file version is binary when a NUL byte occurs in its first 8000 bytes or it is not valid UTF-8, and text otherwise; a path is merged by lines only when its base and both sides are text;
  - lines are compared byte for byte, so whitespace-only and line-ending differences are differences;
  - renames are not detected: a rename is a deletion and an addition;
  - true conflicts are a deletion against a modification, an addition on both sides with different content, both sides changing overlapping base line ranges or inserting at the same base position differently, and both sides changing a binary path to different content;
  - identical changes on both sides, a deletion on both sides, and changes to disjoint line ranges of one text file, adjacent ones included, are clean.
- **The file kind and a file against a directory** (ADR 0019, ADR 0107):
  - a path's kind, file, executable file or symbolic link, is merged 3-way apart from its content: a kind changed on one side is taken, and both sides setting it to different kinds is a conflict; where the content conflicts too, the content conflict is reported;
  - a merge that makes a path a symbolic link keeps the target of a link among the path's versions, and otherwise reports the path as a conflict;
  - a delta that leaves a path holding a file while another path lies under it is rejected where the delta is applied to a tree, and the landing reports it as a conflict on the path holding the file; the per-path merge does not detect it.
- **Landings of one repository pass a gate in each server process**, one at a time and in arrival order, after authorisation and the draft read; the gate is held for the landing's attempts at the swap. There is no lock across processes, and an automatic revert does not pass the gate (ADR 0039).
- **There is no push.** A client uploads objects; the server creates the commit.
- **A symbolic link that a caller records stays inside the repository** (ADR 0107): it is a relative path in normal form, zero or more `..` parts then zero or more names, which does not climb above the root from the link's directory and is at most 4095 bytes; the server refuses a change recording any other. `ch` and the job agent hold back an imported link breaking the rule (ADR 0112) and write no file through a link, so following links from inside the tree never leaves it.
- **Git is imported from and exported to, read-only** (ADR 0098, ADR 0112). A GitHub repository is imported into a new repository, asked as creating it, every object keeping its bytes and name; its default branch becomes `main`, no imported commit owes checks, and `last-green` is unset until something lands. A repository is served to Git clients over smart HTTP, clone and fetch only, to a caller with `read` on the whole repository: `main` as `refs/heads/main`, `branch/` as `refs/heads/`, `tag/` and `release/` as `refs/tags/`, and only what those refs reach. No served name is a folder of another, and a release's name must pass `git check-ref-format`.
- **A check is shown to who may read the file that declares it, and its output to who may read its scope** (ADR 0112): the fixed leading part of every input pattern of it and of the checks it needs. A landing that adds or changes a check asks `read` on its scope, and a cache ref belongs to one check and one scope. The paths of a revert that conflicted are only those the caller may read.
- **PostgreSQL holds the metadata, the commit log as a table, and the refs**, each behind a port (ADR 0013).
- **Blobs are in the S3-compatible object store** (ADR 0013).
- **The ports leave room for a distributed SQL store later:** they name no PostgreSQL feature (ADR 0013).
- **The move to a distributed SQL store is proposed only when the PostgreSQL primary is measured as the bottleneck**, after the largest machine, an external pooler and log partitioning, and reproduced with the load harness `loadtest/` (ADR 0040).

### The ledger (ADR 0115, ADR 0116, ADR 0121)

- **A change is one piece of work with a number** that stays through rework, carrying and reverts. A larger number is not later.
- **A version of a change is a commit**, by its name and digest, with the digest of what it changes (`edits-v1`), how it was made, what it came from and who made it. Sealing turns a workspace's content into one. Only the change's owner, or someone the owner names, adds one.
- **A statement is anything said about recorded work**: about what, its kind, its content, who, how and when they were verified, and when. It is taken back by another that names it, and never changed. Its body can be removed and leaves a digest.
- **A work session** names who asked for the work, who may steer it, the model and tool, and what the server handed out, each with who vouches for it.
- **A move is a change of where a ref points**, with its position, what arrived and left, who asked and who carried it out, what it was judged by, the permissions it used, and the digest of the move before it. A refusal is not recorded.
- **Every record has a digest over fixed bytes** (`record-v1`), a form, and the term of the database that wrote it, which rises when another takes over.
- **Its words come from fixed lists, and its lists are sorted with each element once** (ADR 0121), so one meaning has one digest: a word not in its list, a conclusion on a statement that is neither an approval nor a check, or an approval or a check without one, is refused when written and kept when read, and a list of texts with an element that is not UTF-8 has every element's bytes beside it.
- **The moves of one ref are in order, and so is what is added to one change**, by its generation. Nothing else is.
- **A landing is three round trips to the database where the folders are in memory** (ADR 0113, ADR 0115): read what to judge by in one snapshot; confirm the objects in the store; move the ref with its evidence, taking locks that whoever takes a permission or a rule away queues for, and only then reading again what it was judged by.
- **A version whose base holds a landing undone since is refused where the two touch a path in common**; where they do not it lands, and the answer names what did not come with it.
- **The answers are** moved, missing, conflict, changed, expired, busy and unknown. `expired` is a move more than an hour after its objects were written, which is refused (ADR 0113). An attempt id, unique for each principal and remembered where something was done, makes asking again safe.
- **The ledger judges every move by the rules in force**, on top of the permission to write. A rule names a ref, an area and requirements, `check` and `approve` at first; every rule that matches applies. What is missing is answered with why.
- **An author of the same edits is no reviewer of them**, whatever change they are in. What was said of a version counts for a carried one only where the edits are the same and no merge was made.
- **Only a person's approval counts at first**, and a check that failed at a key passes there again after three passes in a row for each failure (ADR 0118).
- **A request to land one exact version** asks `write` when it is made, within a bot's scope, and lets a part carry it out as the requester's own landing, judged by what the requester may do at that moment. A newer version ends it.
- **An automatic revert is a new commit on `main`**, made under a right of the checks system's own that does only that.
- **Ways of working are named and versioned.** A repository with no `rules` is `trunk/1`: land with `write`, check after, revert a confirmed failure. `review/1` is the other of the first build.
- **Rules are tried before they are in force**, rules nobody could change again are refused, and the operator has a recorded key that puts `rules` back, or to none, and moves nothing else.

### Object encoding

Format version 1 of the encoding of ADR 0016. Output trees and cache trees, which are not source, keep its tree and its chunk list. The changeset and the file-version node are how the code on `main` stores source until ADR 0112 is built, and leave this section with it. A value has exactly one encoding; a decoder rejects input that is not it.

Field types:

| Type | Bytes |
|---|---|
| `u8` | one unsigned byte |
| `u32` | four bytes, unsigned, big-endian |
| `u64` | eight bytes, unsigned, big-endian (ADR 0082) |
| `i64` | eight bytes, two's complement, big-endian |
| `bytes` | a `u32` length, then that many bytes |
| `text` | `bytes` holding valid UTF-8 |
| `list<T>` | a `u32` count, then that many `T` |
| `address` | a `u8` algorithm (`0x01` = SHA-256), then the digest as `bytes` (32 for SHA-256) |
| `component` | `bytes`, non-empty, holding no `/` (`0x2F`) and no NUL (`0x00`), and neither `.` nor `..` |
| `path` | a `list<component>` with at least one component, from the repository root down |

Ordering: components compare by unsigned bytes, a proper prefix first; paths compare component by component, a proper prefix first.

Every encoded object opens with a header of two `u8`: the format version (`0x01`), then the object kind (`0x01` changeset, `0x02` tree, `0x03` file-version node, `0x04` chunk list).

Entry kinds, one `u8`:

| Code | Kind | Followed by | Allowed in |
|---|---|---|---|
| `0x00` | deletion | nothing | changeset change |
| `0x01` | file | the blob's `address` | changeset change, tree entry, file-version node |
| `0x02` | executable file | the blob's `address` | changeset change, tree entry, file-version node |
| `0x03` | directory | the subtree's `address` | tree entry |
| `0x04` | chunked file | the chunk list's `address` | changeset change, tree entry, file-version node (ADR 0082) |
| `0x05` | chunked executable file | the chunk list's `address` | changeset change, tree entry, file-version node (ADR 0082) |
| `0x06` | symbolic link | the `address` of the blob holding its target | changeset change, tree entry, file-version node (ADR 0107) |

The executable bit is the only file mode. A symbolic link is never chunked, and its target keeps the rule of §Current decisions.

Changeset, fields in order:

1. Header, kind `0x01`.
2. Parents: `list<address>` of changeset identifiers. The first is the parent the delta is against; the list is empty for a repository's first changeset.
3. Author: `text`.
4. Timestamp: `i64`, seconds since 1970-01-01T00:00:00Z.
5. Message: `text`.
6. Changes: `list` of change, sorted by path, no path twice. A change is a `path`, an entry kind (`0x00`, `0x01`, `0x02`, `0x04`, `0x05` or `0x06`), and what that kind is followed by.

Tree, fields in order:

1. Header, kind `0x02`.
2. Entries: `list` of entry, sorted by name, no name twice. An entry is a name (`component`), an entry kind (`0x01` to `0x06`), and what that kind is followed by.

Only a root tree has no entries; a directory left with none is removed from its parent.

File-version node, fields in order:

1. Header, kind `0x03`.
2. Changeset: the `address` of the changeset that introduced this version.
3. Path: `path`.
4. Content: an entry kind (`0x01`, `0x02`, `0x04`, `0x05` or `0x06`) and what that kind is followed by.
5. Previous: `list<address>` of the file-version nodes of the same path in the parent changesets, in parent order; empty where no parent has the path.

A deletion creates no file-version node.

Chunk list, fields in order (ADR 0082):

1. Header, kind `0x04`.
2. Size: `u64`, the file's size in bytes, above 8 388 608.
3. Chunks: `list` of chunk, in file order. A chunk is a `u32` length and the chunk blob's `address`. The lengths add up to the size; each is at most 8 MiB, and each but the last at least 512 KiB.

Addresses:

- An encoded object's address is the SHA-256 of all its encoded bytes, header included.
- A blob's address is the SHA-256 of the file content as given; a blob has no header. A chunk is a blob.
- A chunked file's content address is its chunk list's address.
- A symbolic link's content address is the address of the blob holding its target.
- A changeset's identifier is its address.

### Mapping onto the hexagon

The ports below follow from the decisions, named for the conversation and in the application's terms (`docs/architecture/structure.md`). Whether each is earned by two adapters is settled when it is written.

- **Object store** — put and get immutable content by its SHA-256, answer an object's size without its bytes, remove every object of a repository (ADR 0072), and issue presigned URLs through which clients upload and download object bytes directly to and from the store, so the bytes do not pass through the server API (ADR 0015). Served by an S3-compatible adapter; the same technology also holds filesystem images, delivered the same way (`docs/architecture/execution.md`, ADR 0008).
- **Commit log** — append a commit, read the log, read the first-parent chain from a head back to a base in one call, bounded by a depth the caller gives, read a ref, list the folders' `last-green` refs, and move or remove a ref by compare-and-swap on that ref alone; the swap of `main` that lands a commit writes its owed-checks entry with it (ADR 0076). A swap whose connection failed after its statement was sent is settled: the backend that runs the statement, found by a tag of the attempt in the statement, is ended, and the swap is won exactly where its commit is `main` or on `main`'s first-parent chain. Served by a PostgreSQL adapter, the log as a table (ADR 0013, ADR 0022).
- **Git objects** — read and write the index row of an object by name, with the bytes of a commit, folder or tag, and what a stored file is kept as. Served by PostgreSQL (ADR 0113).
- **Derived data** — read and write file versions, blame and skip lists (depth and jump) for a repository. Served by PostgreSQL (ADR 0022); the reads of a folder, a file version, the versions of a file, a blame and a commit by its name may be served by a read replica, which a miss or a failure sends to the primary (ADR 0054).
- **Draft store** — put and get drafts with their description, version and time of last record, held outside the log until they land, record changes, remove a draft, only where the instance and version are the ones expected, and list those idle past a time (ADR 0012, ADR 0048, ADR 0051, ADR 0075). Served by PostgreSQL (ADR 0022).
- **Check dispatch** — ask for the post-land checks to run and receive their results. Served by the check planning and job queue ports (`docs/architecture/runner.md`).
- **Check definitions** — read the checks a commit declares from the bytes of each folder's `.codehub/checks.toml`. Served by a TOML adapter, and an in-memory adapter for tests (ADR 0035, ADR 0049).
- Driving adapters are the server API behind `ch` (`docs/architecture/interfaces.md`). They reach the application through four driving ports: **source control** (open, read, describe, snapshot, restore and diff a workspace, stage a change into a draft (served as opening the draft if absent and recording one edit), grant and accept uploads, register large files and ask after them, land or discard a draft, read a file, read a path's blame, read, create, move and delete release refs, create, move and delete proposal refs, list a commit's files, read a path's history with each version's landing message, and start, read and wait for a workspace's runs and list a run's output tree), **repositories** (create organisations and repositories), **members** (add and remove members, teams and their grants, and make a repository public or private) and **authentication** (verify the credential presented with a request).

## Built

- **The object encoding** of a changeset, a tree and a file-version node, entry kinds `0x00` to `0x06`: `crates/app/src/domain/store/encoding.rs`.
- **Laying out** (ADR 0112): the rules of each row of ADR 0112's table, the link target rule and the filesystem's say on folded names in `crates/layout-rule`, which `ch` (`crates/ch/src/view.rs`) and the job agent (`crates/job-agent/src/local.rs`) alone use; an entry held back is reported and never sent as deleted.
- **Symbolic links** (ADR 0107): the target rule in `crates/layout-rule/src/link.rs`, shared by the server, `ch`, the job agent and `git-object`'s rules for recording; the server's check of a recorded link in `crates/app/src/use_case/store/stored_file.rs`; the merge's rule in `crates/app/src/domain/ledger/merge/file.rs`; the kind `symlink` in migration `0034_symlinks.sql`; a view's links in `crates/ch/src/view.rs` and a job's in `crates/job-agent/src/local.rs`.
- **Git objects as a pure library** (ADR 0112), `crates/git-object`, which nothing calls yet: names in a repository's format, SHA-1 with collision detection (`sha1-checked`), files, folders, commits and annotated tags read and written byte for byte, editing a folder that keeps the entries it does not edit, the digest `digest-v1`, checked against the ADR's test vector, and the rules for what a caller may record (`record.rs`), checked against `git fsck` where Git checks the same entry. The content of a `.gitmodules` a caller records or changes is read as Git reads a config file and checked as Git 2.56.1's `fsck` checks it, a URL Git 2.43.0 refuses refused too (`gitmodules.rs`); one Git cannot read is refused, naming the line it could not read. What an imported repository already holds is kept as it is.
- **Git's pack format and the server's side of `git-upload-pack`** over smart HTTP, protocol versions 0 and 2 (ADR 0098, ADR 0112), `crates/adapter-git` over `crates/git-object`, which nothing calls yet: reading a pack, deltas and thin packs included, writing one, and answering `info/refs` and `git-upload-pack` for given refs, a `want` taken only for what they reach and a `have` acknowledged only where they reach it.
- **Chunked files** above 8 MiB (ADR 0082): the boundaries and the chunk-list object in `crates/chunking`, shared by the server, `ch` and the job agent; the server's checks of a stored file, chunked or whole, against `CODEHUB_MAX_FILE_SIZE` in `crates/app/src/use_case/store/stored_file.rs`; chunking and assembly in `ch` (`crates/ch/src/content.rs`); the kinds `chunked` and `chunked_executable` in migration `0031_chunked_files.sql`.
- **Derived data**: Merkle trees, file-version nodes, skip lists (`crates/app/src/domain/index/ancestry.rs`, migration `0019_changeset_skips.sql`), history through every previous version (`crates/app/src/use_case/index/history.rs`) and blame (`crates/app/src/domain/index/blame.rs`, migration `0027_blames.sql`).
- **The refs `main`, `last-green` and `last-green/<folder>`**, read at `/v1/orgs/{org}/repos/{repo}/refs/{name}` and `…/refs/last-green/{*path}` (`crates/adapter-http/src/lib.rs`).
- **Release refs** `release/<name>`, listed with the other refs at `/v1/orgs/{org}/repos/{repo}/refs` and created, moved and deleted at `…/refs/release/{*name}` under the `release` action (`crates/app/src/domain/ledger/release.rs`, `crates/app/src/use_case/ledger/release_refs.rs`, `crates/adapter-http/src/releases.rs`, migration `0030_release_refs.sql`); a creation refuses a nesting name under its repository's advisory lock (`crates/adapter-postgres/src/ledger/release_refs.rs`).
- **Proposal refs** `proposal/<name>` (ADR 0105), kept in the `refs` table beside `main` and `last-green`, listed with the other refs and created, moved and deleted at `…/refs/proposal/{*name}` under the `propose` action (`crates/app/src/domain/ledger/proposal.rs`, `crates/app/src/use_case/ledger/proposal_refs.rs`, `crates/adapter-http/src/proposals.rs`).
- **Landing**: the rebase and the landing merge (`crates/app/src/domain/ledger/merge/`, the Histogram diff in `crates/app/src/domain/workspaces/diff.rs`), the retry of a lost swap, 32 by default (`crates/app/src/use_case/ledger/landing_attempts.rs`), the gate per process (`crates/app/src/use_case/ledger/landing_gates.rs`), and the owed-checks outbox (`crates/app/src/use_case/checks/owed_checks_relay.rs`, migration `0026_owed_checks.sql`).
- **Post-land checks**: `.codehub/checks.toml` read with `version = 1` required (`crates/adapter-toml`), `inputs`, `needs`, `outputs`, `caches` and the result cache, whose key holds each input's path, mode and content address (the content address until §Object encoding gives way to Git objects and their SHA-256), `last-green` and the automatic revert (`crates/app/src/use_case/checks/post_land_checks.rs`, `crates/app/src/use_case/checks/last_green.rs`).
- **Workspaces**: drafts, snapshots, restore and diff (`crates/app/src/use_case/workspaces/workspace.rs`), runs and their write-back (`crates/app/src/use_case/checks/runs.rs`, `crates/app/src/use_case/checks/run_jobs.rs`), discard (`crates/app/src/use_case/workspaces/close.rs`) and the idle closing (`crates/app/src/use_case/workspaces/expiry.rs`).
- **Preconditions on a stage and a snapshot** (ADR 0103): the `path` type (`Precondition` in `crates/app/src/domain/workspaces/draft.rs`), checked on each attempt of the record's compare-and-swap (`record_if` in `crates/app/src/use_case/workspaces/workspace.rs`), `if` on the request bodies and 409 naming every failed path (`crates/adapter-http/src/source_control.rs`, `crates/adapter-http/src/workspace.rs`).
- **Storage**: PostgreSQL behind `crates/adapter-postgres` with its forward-only migrations under `crates/adapter-postgres/migrations/`, primary discovery, retries and the read replica (ADR 0054); objects in S3 under `objects/<repository id>/<sha256 hex>` (`crates/adapter-s3/src/object_store.rs`).
- **The `actions-to-checks` converter** (ADR 0104): the mapping in `crates/adapter-github-actions` (`src/job.rs` per job and step, `src/matrix.rs` for literal matrices, `src/name.rs` for check names), the writer `write_checks` in `crates/adapter-toml/src/write.rs`, whose output reads back to the same definitions, and the binary package `crates/actions-to-checks`, shipped at `/usr/local/bin/actions-to-checks` in the `codehub/ch` image (`deploy/ch.Dockerfile`).
- **The ledger's records** (ADR 0115, ADR 0121), which nothing calls yet: changes, versions, statements, work sessions, moves with every field of evidence, removals and takeovers, their bytes in RFC 8785 and the digests `record-v1`, `edits-v1` and `body-v1`, their words from fixed lists and their lists sorted, the moves of a ref chained by digest, statements in force from the statements alone, and the keys of its advisory locks (`crates/ledger/src/domain/`); the port that keeps them, with generations, the edits rows, the term against the database's timeline and attempt ids (`crates/ledger/src/port/driven/ledger.rs`), in PostgreSQL in the schema `ledger` (`crates/adapter-postgres/src/ledger/mod.rs`, migration `0045_ledger.sql`) and in memory (`crates/adapter-memory/src/ledger.rs`).
- **Object collection** (ADR 0083): the `worker`'s two-pass sweep of each repository's objects (`crates/app/src/use_case/store/collection.rs`), the marks a reference removes or is refused by (`crates/app/src/use_case/store/stored_file.rs`, `crates/app/src/use_case/store/kept_objects.rs`), kept in `collection_marks` and scheduled in `repository_collections` (migration `0039_collection.sql`); what any changeset, open workspace, cache ref, job or run references is kept, proposal refs included (ADR 0105), and what a draft or a job holds by an accepted upload (ADR 0113).
- **Uploads to a key of their own and who holds them** (ADR 0113, issue #502): the grant of `incoming/<repository id>/<id>` and the acceptance that reads, checks and puts the bytes whether or not they are stored, then holds them (`crates/app/src/use_case/store/upload.rs`, `crates/adapter-s3/src/object_store.rs`), the rows in `upload_grants` and `content_holds` (`crates/adapter-postgres/src/store/content_holds.rs`, migration `0049_content_holds.sql`), and the `worker`'s sweep that removes an upload a day after its URL expired and a hold a day after its draft closed or its job ended. A grant of content the holder holds already, or a job was sent, answers it held and takes the hold anew, so that a job may report a cache file after another job moved the cache ref; one larger than an acceptance takes is refused; an acceptance writes its holds a hundred uploads or 32 MiB at a time. What a job was sent is read from its trees and chunk lists, without asking the store of any other object, and a runner's report, which names no file, reads none of it.
- **The routes and clients of uploads** (ADR 0113, issue #502): the user API's `POST /v1/orgs/{org}/repos/{repo}/uploads` and `…/uploads/accept`, which name the caller's draft in the body, and the job API's `/v1/job/{id}/uploads` and `…/uploads/accept` (`crates/adapter-http/src/source_control.rs`, `crates/adapter-http/src/job_api.rs`); another's upload and an unknown one are answered alike as missing; acceptances are limited by a token bucket per principal and repository, and per job, counted once the job token is checked, `--accept-rate-per-second` and `--accept-rate-burst`, kept in each process's memory (`crates/adapter-http/src/overload.rs`). `ch` asks for grants, uploads and accepts in batches of at most 1,000 contents and 64 MiB, which a slow link sends within the grants' 15 minutes, before it records (`crates/ch/src/content.rs`); the job agent likewise in batches of at most 200 contents and 32 MiB, which the server accepts within its request limit, and makes an acceptance or a report up to five times however long each took, waiting up to two minutes for each, longer than that limit (`crates/job-agent/src/api.rs`); an older `ch`'s request is refused with a detail that says to upgrade it.
- **Large files registered and named by the `worker`** (ADR 0113 "Large files", ADR 0126, issue #512): the user API's `POST /v1/orgs/{org}/repos/{repo}/uploads/files` and `GET …/uploads/files/{id}`, and the job API's `/v1/job/{id}/uploads/files` and `…/uploads/files/{file}`, whose bodies are read after the caller is checked, up to what a file of `CODEHUB_MAX_FILE_SIZE` lists, `--file-registration-concurrency` at once (`crates/adapter-http/src/source_control.rs`, `crates/adapter-http/src/job_api.rs`, `crates/adapter-http/src/overload.rs`); the registration, which answers the chunks its holder neither holds, uploaded under a grant that still stands, nor reads at the path, holds the rest anew and keeps those uploads from the sweep while it is pending, accepts the uploads that arrived where it answers some missing, takes a named file's list's hold anew or names it anew where the list is no longer held, and registers anew one refused for its stated size at another (`crates/app/src/use_case/store/large_files.rs`); the rows in `chunked_files` and `upload_grants.kept_for` (`crates/adapter-postgres/src/store/content_holds.rs`, migration `0050_chunked_files.sql`), removed with the holds of an ended holder; the `worker`'s naming, one file at a time, which reads the chunks in order, refuses one whose bytes are not what the list says, puts each, writes the list and computes the whole file's SHA-256, under a claim another `worker` takes over once it ends (`crates/codehub/src/lib.rs`); a file above 8 MiB recorded as source, by a stage, a snapshot or a run's changes, only once it is named for its caller or read at its path (`crates/app/src/use_case/store/stored_file.rs`); `ch` and the job agent register a large file, upload and accept the chunks answered missing a batch at a time, and wait until it is named before they record it (`crates/ch/src/content.rs`, `crates/job-agent/src/api.rs`). The Git name of a large file waits for the repository's format in the server (below).
- **Recording only what the caller holds** (ADR 0113, issue #502): a stage, a snapshot or a job's report names content its caller holds by an accepted upload, the content and chunks the draft or its base holds at that path where the caller may read it, or what a job was sent; anything else is answered as missing, whether or not it is stored (`crates/app/src/use_case/store/stored_file.rs`, `crates/app/src/use_case/workspaces/workspace.rs`).

## Decided, not built

- **Source as Git objects** (ADR 0112, ADR 0113): the names, the digests and a repository's format in the server, the API and `ch`, the commits codehub makes, the store's schema and the ledger after it, naming what is uploaded (a large file's whole SHA-256 is built, its Git name is not), the rules for receiving and recording, checks that follow the moves of `main` in place of the owed-checks entry, the refs `branch/` and `tag/`, and the word commit in the API and `ch`. Until then the code stores the encoding of §Object encoding and says changeset.
- **The removal of a lost swap's commit and folders** by collection (ADR 0083, ADR 0113).
- **Git import from GitHub and the read-only export** over smart HTTP (ADR 0098, ADR 0112): the import, the export's route, which refs it serves from a repository and who may call it. The pack format and the protocol are built.
- **The ledger in use** (ADR 0115): a landing, a seal, a check's conclusion and a proposal written as its records, the locks of an organisation's permissions and a repository's rules and the reads after them, the answers, the feed of new statements, the operator's command that raises the term, and the record in a bundle. The code keeps `main`'s commits and refs alone, and authorises a landing once.
- **Rules**: the ref `rules`, requirements, areas, requests, `trunk/1` and `review/1`, the trial and the key (ADR 0116). The code has one way of working.
- **Checks by position, the daily full run, and a revert after a confirmed cause** (ADR 0118). The code writes an owed-checks entry with the swap and reverts at the first failure.
- **The index apart from the landing**, its position, and search over content (ADR 0113, ADR 0119). The code computes file versions in the landing.
- **A schema per system** (ADR 0114). The code has `public`, and the ledger's records in `ledger`.

## Rationale

- Server-centred source control, content-addressed objects and derived data follow the model in Anthropic's account of its own system (https://www.anthropic.com/engineering/redesigning-source-control); the decision and its rejected alternatives are in ADR 0003.
- SHA-256 as what the store checks and the single derivation mechanism are ADR 0011: an S3 presigned upload can carry the checksum, and the store then rejects content that does not match. BLAKE3 was not taken.
- Named refs, the absence of work branches and the landing merge are ADR 0012: line-level merge because rejecting non-overlapping edits to one file would cause retry storms among hundreds of agents; re-parenting because it keeps landing cost proportional to the change; `last-green` because a broken `main` contaminates work based on it until the revert. Work branches, path-level merge of text, a merge changeset for every landing, CI basing on `main` and server-side conflict resolution were not taken.
- The merge details are ADR 0017: Histogram because, as a patience variant, it misaligns lines less often than Myers, which in a 3-way merge means fewer spurious conflicts; text by content because it needs no configuration; no rename detection because a wrong pairing merges edits into the wrong file. Myers diff, rename detection in M1, whitespace-insensitive merge and a per-path text attribute were not taken.
- The file kind and a file against a directory are ADR 0019: the kind apart from content, so a kind change on one side and a content change on the other both survive; a file against a directory at tree application, because the two paths never meet in the per-path merge and the tree cannot hold both. The kind as part of the content, one side's kind always winning, a per-path rule for a file against a directory and resolving it by preferring one side were not taken.
- The project-defined encoding of output and cache trees is ADR 0016: one encoding per value, because an address is a hash of bytes. Deterministic CBOR was not taken.
- PostgreSQL for the metadata, the log and the refs, and the object store for blobs, are ADR 0013. SQLite behind a single writer, a distributed SQL database now, and log segments in the object store were not taken.
- Why a draft is a workspace snapshotted by `ch` rather than staged file by file, and why the diff is the server's: ADR 0048. A lazy filesystem view, a syncing daemon, landing part of a workspace and a client-side diff were not taken.
- Preconditions as a list of typed objects checked in the draft's compare-and-swap, over the draft's version, an `If-Match` ETag and a re-read in `ch`: ADR 0103.
- Why a listing omits the paths its caller may not read rather than refusing the whole listing: ADR 0064.
- Why a command runs against the workspace on a runner, why its changes are written back only to an unchanged workspace, and why `run` is apart from `write`: ADR 0051. A remote shell, streamed output, writing back every new file and merging a write-back were not taken.
- Where derived data and drafts live, how PostgreSQL is run, and what a lost landing leaves: ADR 0022. A shared schema was taken over a schema per organisation, and the object store for derived data was not taken.
- The retry of a lost swap inside the server, measured against the client's retry: ADR 0036. The default pool size and the bound on the sum of pools: ADR 0037. Failover, retries, timeouts, the read replica and the pooler: ADR 0054. The fair gate per process, over a lock across replicas and over a limit on waiting landings: ADR 0039. All three rest on `docs/guide/scale-baseline.md`.
- The trigger for distributed SQL, over moving now, a trigger by agent count and leaving it open: ADR 0040.
- The object key, checksum verification, no compression and single-part uploads are ADR 0023: per-repository keys because export and deletion are per repository; the `objects/` namespace before them is ADR 0088, so that the other formats in the bucket are listed and removed by a prefix of their own; compression and multipart upload not taken because each forgoes the store's check of the bytes against the address. Facts checked on 2026-11-11 are cited there.
- Checks in the repository, `last-green` on blocking checks only, and automatic revert as a new changeset: ADR 0035, with the alternatives not taken.
- Proposal refs as commits of the proposer's draft on its base, moved under their own action and reviewed outside codehub, over work branches that land, `write` including `propose` and review data in codehub: ADR 0105.
- The required format version of `.codehub/checks.toml`, over an optional one and over a version in the file's name: ADR 0089.
- Checks per folder with `inputs`, `needs`, `outputs` and `caches`, and the result cache, over Bazel-style targets, an external CI service, inferred dependencies, a `with` relation, default inputs per language and copy-on-write volumes: ADR 0049.
- Release refs that move forward through checked changesets on `main` only, under their own action, and a `last-green` per folder beside the repository's, over release branches and a per-folder ref counting only the folder's own checks: ADR 0074.
- Converting workflows with a separate tool, commenting out each job it cannot carry exactly, over a `ch` verb, conversion on the server, writing every job and leaving jobs out with a report only: ADR 0104.
- Workspaces that close by discarding or after an idle time, over keeping them until they land and over a fixed lifetime: ADR 0075.
- An outbox for owed checks in the swap's transaction, over accepting the loss and over a scan at server start: ADR 0076.
- One eager jump pointer per changeset after Myers (1983), history through every previous version, and blame per file version through the landing merge's diff: ADR 0081.
- FastCDC chunking above 8 MiB, over fixed-size chunks, multipart upload and chunking every file: ADR 0082.
- A large file's own route and its question apart, over registering it again to ask or accepting its list as content, and resuming by registering again, over grants answering held for what was uploaded: ADR 0126.
- A recorded link's target in normal form that stays inside the repository, over any target and any target that stays inside from its own directory: ADR 0107.
- History kept forever and everything else collected by a two-pass sweep serialised with references, over never deleting and over reference counts: ADR 0083.
- A per-user object cache for `ch` from which views are copied, over no cache, a cache per repository and hard links: ADR 0084.
- Tenancy that scopes the log to a repository is ADR 0004.
- Bundle-based export is ADR 0005.
- Import from GitHub and a read-only Git export, over export only and a two-way bridge: ADR 0098.
- Git objects as they are, because a mapping gave back 4.46 % of the names of 419,771 commits, over an encoding of codehub's own with the Git bytes beside it, refusing odd content at import, SHA-256 names for every repository and resting on the Git name alone for what is signed: ADR 0112.
- An index apart from the bytes and one stored object each, because a client must be able to download exactly the files it may read and the store must check them, over Git packs, bundles, everything in one store and names stated by the client: ADR 0113.
- The store confirmed before the ledger and no transaction over both, so that either can move to a server of its own: ADR 0113.
- Changes, statements and moves, over Git trailers and notes, one ordered record and a table per feature: ADR 0115.
- Words from fixed lists and sorted lists, over each slice spelling its own words and lists in the order their writer gave: ADR 0121.
- Requirements as data judged in the ledger, over switches, expressions, parts that move refs and rules in `main`'s own tree: ADR 0116.
- A confirmed cause before a revert, over reverting at the first failure, a queue before landing and guessing what is affected: ADR 0118.
- An index that says how far it has read, over computing all in the landing and over an answer that is silently late: ADR 0119.

## Open questions

Each is undecided; the recommendation is not a decision.

- **Removing content from history**, such as a leaked secret, which collection never touches (ADR 0083). No option has been examined.
- **The Git interchange's public surface** (ADR 0098, raised on issue #434): the export's route, how a Git client authenticates, and how an import is asked and reaches a private GitHub repository. The refs and the object format are decided (ADR 0112). Recommendation: the export at `/v1/git/<org>/<repo>.git` on the `api` role, authenticated by HTTP Basic with a codehub token as the password as the registry token endpoint is (ADR 0053); an import asked by an API call that carries a GitHub token used for that import and not kept.
