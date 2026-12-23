# ADR 0113: Git objects are indexed in PostgreSQL by name, and file content is kept in the object store, one object each, by its SHA-256

> Status: accepted
> Date: 2026-12-23

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0112 names source objects by their Git names. Until now an object's name was also where it was stored and what the store checked (ADR 0011, ADR 0023). A Git name cannot be either: an S3 store checks a SHA-256 of the bytes it receives and knows nothing of Git's header, and the name of a file above 8 MiB was its chunk list's (ADR 0082). So this ADR separates an object's name from where its bytes are, and picks the first layout.

What the layout has to meet:

- a client uploads and downloads file content directly at the store, each upload checked there (ADR 0015, ADR 0023);
- a caller that may read one file gets no byte of another;
- deleting a repository is removing a prefix (ADR 0072), and collection never removes what something refers to (ADR 0083).

Measured:

- **Most objects are small:** 97.6 % of vite's objects and 99.0 % of babel's are at most 64 KiB, at the commits ADR 0112 names. With one object each, a checkout is a request a file, 3,069 and 30,820. In seven other repositories, bundling the small ones took a checkout from 758 to 3,673 requests down to 8 to 111.
- **Folders and commits are small and few beside content:** vite's history holds 65,560 folders and 10,083 commits in 43 MB, and 40,492 files in 1,068 MB; babel's 228,691 folders and 19,018 commits in 146 MB, and 154,282 files in 1,757 MB. The largest folder object is 45,161 bytes. PostgreSQL 18.6 took 65,541 rows of 576 bytes in 0.8 s and 48 MB, index included.
- **Naming a file costs reading it:** 1 GiB takes 1.5 s of one core for SHA-1 with collision detection and 0.4 s for SHA-256 (AMD Ryzen 5 9600X).
- **RustFS 1.0.1**, the store the tests use, on the same machine with its data in memory, 32 connections: 5,293 uploads and 8,002 downloads of 8 KiB a second. It refuses a presigned upload whose bytes do not match the signed `x-amz-checksum-sha256` and leaves the earlier object as it was; it refuses one that omits or changes a signed `x-amz-meta-` header; it answers that header on `HEAD`, and a later upload replaces it.

Alternatives not taken for the first layout:

- **Git packs.** A pack stores an object as a difference from another, which the caller may not be allowed to read, so a client could not download from one directly. Removing one object rewrites the pack. The store could check only the pack.
- **Bundles of codehub's own** for small objects. They cut requests by the numbers above, but add a step that seals a bundle, a rewrite when part of it is collected, and a second way to read. They can come later without changing a name.
- **Everything in the object store**, folders too. A landing and a listing would make a request for each folder they walk.
- **Everything in PostgreSQL.** File content is 92 to 96 % of the bytes measured, and it would pass through the server.
- **The client states the Git name.** A wrong name would enter history and be served to every clone. Checking it costs the same read as computing it.

## Decision

### Layout

- **An index row for each object of a repository**, in PostgreSQL: its Git name, type, size, SHA-256, and where its bytes are. The name says what an object is and the row says where; a later layout changes rows and no name.
- **Commits, folders and annotated tags have their bytes in the row**, exactly as Git hashes them, without the header.
- **File content is in the object store, one object each, at `objects/<repository id>/<sha256 hex>`**, the key of ADR 0088, uncompressed. A link's target is file content.
- **A file above 8 MiB is kept as chunks**, each an object under the same kind of key, and its row holds the list of them. Boundaries are ADR 0082's. They are a matter of storage now, not of identity: they can change without renaming anything.
- **One copy within a repository, none shared between repositories.**
- **Output trees, cache trees and run streams are not source.** They keep their SHA-256 addresses, the tree encoding of ADR 0016 and the chunk-list object of ADR 0082, under the same prefix.

### Writing

- **A landing writes in one transaction** its new folders, its commit, the commit's skip pointer, the move of `main` and the owed checks. A landing that loses the swap writes nothing.
- **A version's list of files is kept as folders are**: a folder of it that did not change is shared with the version before. Until now each commit kept a row for every file it held, which for babel's 19,018 commits of up to 30,820 files would be hundreds of millions.
- **An import writes content first, then rows, then checks that every named object is there, and then shows the repository** (ADR 0071's hiding).

### Upload, and who holds what

1. The client states each content's SHA-256 and size and gets a grant. The grant carries an upload id, signed as metadata of the upload.
2. The store checks the bytes against the SHA-256.
3. The client records a path with that SHA-256. The server checks that the stored object carries an upload id given to this caller for this draft or job, reads the bytes, computes the Git name, writes the row, and answers the name.

- **Content is accepted from whoever uploaded it, or by naming a path of the draft or its base that the caller may read and that holds it.** Otherwise it is missing, and the answer does not depend on whether it is stored. A file moved, or a chunk kept from the version before, is named that way and not uploaded again. A job may also name what it was sent.
- **Two callers uploading the same content** replace each other's upload id. The one that lost is told it is missing and uploads again.
- **A client never states a Git name for new content.**

### Large files

- **Up to 8 MiB** the server reads and names the content within the request that records it.
- **Above 8 MiB** the client uploads chunks and registers their list. The `worker` role reads them all in order, checks the size and computes the whole file's Git name and SHA-256. The client asks until it is named, then records it. A worker that stops is replaced by one that starts over.
- **Resuming** is asking for grants again: the chunks this caller already uploaded are answered as held.
- **Downloading a part** is downloading the chunks that cover it. Each is checked by its own SHA-256, from the list the server verified. The whole file's name is checked only by reading all of it.
- **A change at the front of a large file** uploads the chunks around it, but the server reads the whole file again: about 2 s of one core per GiB, and the transfer from the store.
- `CODEHUB_MAX_FILE_SIZE` and `CODEHUB_MAX_OBJECT_SIZE` stand.

### Collecting and purging

- **What is kept is ADR 0083's rule**, walked through commits, folders, tags and chunk lists. The new refs of ADR 0112 are roots, and so is a large file being named.
- **Content is marked by its SHA-256**, since a file, a chunk and a run's output can be the same stored object. It is live while any of them is.
- **Rows of commits, folders and tags** are marked and removed in the database alone. Whatever writes a row that is already there removes its mark in the same transaction.
- **A mark is removed before the bytes are looked at.** Naming content removes the mark first, then reads, then writes the row. A claimed mark means missing. So a sweep that runs beside it either loses the mark or has already made the content missing.
- **The bytes go before the row and the mark**, so a crash leaves a mark that still says missing.
- **There is nothing to seal in this layout.** A later one that bundles objects moves a row to its new place only in a transaction that finds no claim on it, and removes the old bytes a grace later.
- **A purge removes the prefix and the rows, as now.** What issue #468 adds, a marker of who owns the bucket, is outside this layout and is not affected.

### Bundles and backup

- **The bundle format is `v2`** in its artifact, config and layer media types. An importer of either version refuses the other as unknown (ADR 0071 point 8).
- **Entries are `blob/<name>`, `tree/<name>`, `commit/<name>` and `tag/<name>`**, holding the object's bytes, in that order. A large file is one entry with its whole content.
- **The config adds the object format, and `refs` holds every ref**: release, proposal and imported ones too, and the folder a release ref names. A proposal's owner is not in it.
- **An import checks every entry against its name**, and computes the SHA-256, the chunks and the derived data itself.
- **The increments, the schedule, the retention and the destinations stand.** The restore order of PostgreSQL and the bucket in `operations.md` stands too: the index is in the first and the content in the second, as the log and the objects were.

### When to move to another layout

Bundles for small objects are proposed when one of these is measured on operating data:

- opening a view or a clone spends more time on requests than on bytes;
- requests are the larger part of the store's cost or load;
- folders and commits are the larger part of PostgreSQL's size, or its backup no longer fits its window.

**What this supersedes**, statement by statement. What is not listed stands.

| ADR | Superseded | Stands |
|---|---|---|
| 0015 | nothing: bytes still move directly between client and store. The server now also reads them, to name them | All of it |
| 0012 | "is separate from creating the changeset", and its consequence that a changeset can be created and then lose the swap, for a landing | A swap compares and moves that ref alone; a proposal's commit moves no `main` |
| 0022 | "A landing that lost the compare-and-swap leaves its changeset and derived rows", now it leaves none | One shared schema, forward-only migrations, the rest |
| 0023 | The SHA-256 in the key as the object's address, for source; it is where the bytes are | Per repository keys, the signed checksum, single-part uploads, no compression |
| 0071 | Points 2 and 3 for entries, media types and refs; "the objects their deltas name" in point 4, now the objects their folders reach | The layout, the snapshot, the increments, integrity, schedule, retention |
| 0082 | For source: a chunk list as an object with an address; entry kinds `0x04` and `0x05`; "A chunked file's content address […] is its chunk list's address"; boundaries as "part of format version 1"; "It does not read chunk bytes" | When a file is chunked, the parameters, the limits, large files as binary; all of it for output trees |
| 0083 | "marks every object, changeset and derived row", in how rows are marked | What is kept, the grace, the two passes, marks against references |
| 0084 | nothing: its address is the SHA-256 | All of it |
| 0105 | A bundle "carries no proposal ref, as it carries no release ref" | The rest |

## Consequences

- A caller downloads exactly the files it may read, each from the store, each checked.
- Recording a change makes the server read what was uploaded. At the measured rate 5,000 small files take under a second beside the store, and longer over a network.
- A full clone reads every file version from the store: at the measured rate babel's 154,282 take about 20 s before any packing.
- PostgreSQL grows with history's folders: about 146 MB of bytes for babel's.
- A small change to a very large file is cheap to upload and dear to name. A 64 GiB file takes about two minutes of a core each time.
- The store holds content uncompressed, as now.
- A lost landing leaves nothing to collect.

## Signs the decision was wrong

- A caller receives bytes of a file it may not read.
- Live content is collected, or a row names content the store does not hold.
- Naming content is the larger part of the time of a snapshot, or the queue of large files waiting for a name keeps growing.
- One of the measurements under §When to move to another layout is met soon after the first repositories move.
- Callers are often told that content is missing which they did upload.
- The store codehub runs on does not keep or check a signed metadata header.
