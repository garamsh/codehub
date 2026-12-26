# ADR 0113: Git objects are indexed in PostgreSQL by name, and file content is kept in the object store, one object each, by its SHA-256

> Status: partly superseded; resuming the upload of a large file superseded by ADR-0125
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
- **RustFS 1.0.1**, the store the tests use, on the same machine with its data in memory, 32 connections: 5,293 uploads and 8,002 downloads of 8 KiB a second. It refuses a presigned upload whose bytes do not match the signed `x-amz-checksum-sha256` and leaves the earlier object as it was; putting the same bytes again moves `Last-Modified`.

Alternatives not taken for the first layout:

- **Git packs.** A pack stores an object as a difference from another, which the caller may not be allowed to read, so a client could not download from one directly. Removing one object rewrites the pack. The store could check only the pack.
- **Bundles of codehub's own** for small objects. They cut requests by the numbers above, but add a step that seals a bundle, a rewrite when part of it is collected, and a second way to read. They can come later without changing a name.
- **Everything in the object store**, folders too. A landing and a listing would make a request for each folder they walk.
- **Everything in PostgreSQL.** File content is 92 to 96 % of the bytes measured, and it would pass through the server.
- **The client states the Git name.** A wrong name would enter history and be served to every clone. Checking it costs the same read as computing it.

## Decision

### Layout

- **An index row for each object of a repository**, in PostgreSQL: its Git name, type, size, SHA-256, its digest where it has one (ADR 0112), when it was written, and where its bytes are. The name says what an object is and the row says where; a later layout changes rows and no name.
- **Commits, folders and annotated tags have their bytes in the row**, exactly as Git hashes them, without the header.
- **File content is in the object store, one object each, at `objects/<repository id>/<sha256 hex>`**, the key of ADR 0088, uncompressed. A link's target is file content.
- **A file above 8 MiB is kept as chunks**, each an object under the same kind of key, and its row holds the list of them. Boundaries are ADR 0082's. They are a matter of storage now, not of identity: they can change without renaming anything.
- **One copy within a repository, none shared between repositories.**
- **Output trees, cache trees and run streams are not source.** They keep their SHA-256 addresses, the tree encoding of ADR 0016 and the chunk-list object of ADR 0082, under the same prefix.

### Writing

The **store** is the objects: the index rows and the file content. The **ledger** is the refs and the record of how they moved. They are two boundaries of data from the first day (issue #499), so that either can move to a server of its own. The store's tables are in a PostgreSQL schema of their own. **No transaction and no query spans both**, and neither has a foreign key into the other.

- **The ledger names only what the store has confirmed.** A landing is, in order:
  1. it reads `main` and the folders on the paths it changes;
  2. it writes to the store, in one transaction and one batch, its new folders, its commit, their digests and the commit's skip pointer, and renews every file the commit adds. The store answers the commit's name, its digest and a time the hold ends;
  3. it moves `main` in the ledger's transaction, by compare-and-swap on the name alone. The same transaction records the move, with the commit's name and digest.
- **That is three round trips** where the folders are in the process's cache; folders never change, so the cache is never wrong. A cold one costs one more for each level of folders and one for the values the digests need. A lost swap repeats the three. The number is a goal to be measured, not a result.
- **A landing that loses the swap, or stops after step 2, leaves its objects in the store.** Nothing undoes them: no ref reaches them, and collection removes them.
- **A proposal and a revert** go the same way.

**The hold** keeps collection away between steps 2 and 3:

- **What holds:** the write itself. Writing or renewing an object sets the time it was written and removes its mark, whether it is new or was there. A file's content is renewed by its SHA-256, and a large file's chunks with it. An object whose removal has begun is answered as missing: the server writes a folder or commit anew, and content has to be uploaded again.
- **What need not be held:** what `main` or the draft's base already reaches.
- **How long:** collection cannot remove an object for a grace after it was written, 7 days by default and at least 2 (ADR 0083). The ledger's part is shorter: it refuses to move a ref once the hold's end, one hour after the write, has passed. The gap between an hour and two days is what clocks may differ by.
- **When it is cut off:** a server that dies leaves nothing to release. A landing that comes back after the hour writes to the store again, which renews the hold.

**An import is held by its record, not by the hour:**

- **A repository whose import has not finished is not swept.** Its record, renewed as it progresses, is what keeps its objects, for as long as that takes. It can stop and go on days later, with what it already stored.
- **Its first refs are set under that record:** the ledger's transaction finds the repository still hidden and the import still its holder, in place of the hold's end. It sets them all and shows the repository after every named object is found there.
- **An import that is abandoned** is purged with its repository, after 7 days without progress by default (ADR 0071, `tenancy.md`).

**Whose each derived value is:**

| Value | Belongs to | Written |
|---|---|---|
| Skip pointer and depth | the store: they follow from the commit alone | with the commit |
| Digests | the store | with the object |
| Checks owed | the ledger: the record of the move is itself the record of them, and no other row is written. Checks read the moves of `main` from the position they last handled. Issue #499's ADR builds this and supersedes the entry of ADR 0076, which stands until then | with the move of `main` |
| The versions of files, a commit's list of them, and blame | the index: rebuilt from the store at any time | after the landing, and by a query that finds them missing |

- **The index may be late, so it decides no landing.** The overlap check and the merge read the store's folders.
- **A commit's list of file versions is kept as folders are**: a folder of it that did not change is shared with the version before. Until now each commit kept a row for every file it held, which for babel's 19,018 commits of up to 30,820 files would be hundreds of millions.

### Upload, and who holds what

1. **Grant.** The client states each content's SHA-256 and size. The server writes a grant row, the caller, its draft or job, the SHA-256 and a random id, and answers an upload to `incoming/<repository id>/<id>`, a key of its own. Two callers never share one.
2. **Upload.** The object store checks the bytes against the signed SHA-256.
3. **Accept.** The client asks the server to accept what it uploaded. The server reads the bytes, checks them, computes the Git name, puts them at the content's own key, writes the index row and a **possession** row (caller, draft or job, SHA-256), and removes the incoming object.
4. **Record.** A change names a SHA-256 that the caller possesses. Recording reads no content, other than a link's target and `.gitmodules` and `.gitattributes`.

- **Content may also be named by a path** of the draft or its base that the caller may read and that holds it: a file moved, or a chunk kept from the version before, is not uploaded again. A job may also name what it was sent. Anything else is missing, stored or not.
- **Who holds what is the database's alone.** The possession row lives as long as its draft or job. Another's upload of the same bytes changes nothing for the first. The stored object carries no metadata of ours.
- **The server puts the bytes itself**, not by the store's copy: it has read them, and copying differs between stores.
- **It puts them even where the content is stored already.** Skipping would be cheaper, and would show in two places that the content was there before: in the time the request takes, and in the `Last-Modified` of a later download, which a presigned download cannot leave out. Putting the same bytes at the same key changes nothing else.
- **What is left open:** a reader of some content can see from that time that the same content was accepted again later, and not where or by whom. So someone who recorded a guess can see it recorded by another afterwards. A cache in front of the store that drops the header closes it (issue #499).
- **What it costs:** each new content is put twice and read once by the server, and one object is removed. At the rates measured above, 5,000 small files take about 1.6 s more than the client's own upload.
- **Limits:** one accept takes at most 1,000 contents and 256 MiB in all, and a client sends several. A snapshot then names them all at once, so it stays all or nothing.
- **What is abandoned:** a grant's row outlives its URL by a day. The `worker` then removes the incoming object, there or not, and the row. This removes only ids this database gave out, so it does not wait for collection to be turned on.
- **A client never states a Git name for new content.**

### Large files

- **Up to 8 MiB** a file is accepted within the request.
- **Above 8 MiB** the client uploads chunks and registers their list. The `worker` role reads them in order, checks the size, puts each chunk at its own key and computes the whole file's Git name and SHA-256. The client asks until it is accepted, then records it. A worker that stops is replaced by one that starts over.
- **Resuming** is asking for grants again: a chunk this caller uploaded under a grant that still stands, or already possesses, is answered as held.
- **Downloading a part** is downloading the chunks that cover it. Each is checked by its own SHA-256, from the list the server verified. The whole file's name is checked only by reading all of it.
- **A change at the front of a large file** uploads the chunks around it, but the server reads the whole file again: about 2 s of one core per GiB, and the transfer from the store.
- `CODEHUB_MAX_FILE_SIZE` and `CODEHUB_MAX_OBJECT_SIZE` stand.

### Collecting and purging

- **What is kept is ADR 0083's rule**, walked through commits, folders, tags and chunk lists. The new refs of ADR 0112 are roots, and so is a large file being named. So are the versions of a change that is open (issue #499), since a sealed version is reached by no ref and no draft; what a possession row names; and what an import that has not finished stored. A commit that none of these reaches is not kept, which is how a lost landing goes.
- **A sweep reads the roots from the most fleeting to the most lasting:** drafts and possession, then checks and runs, then the ledger's open changes and then its refs. What a landing moves from one to the next is then seen in one of them.
- **Content is marked by its SHA-256**, since a file, a chunk and a run's output can be the same stored object. It is live while any of them is.
- **Rows of commits, folders and tags** are marked and removed in the database alone. Whatever writes a row that is already there removes its mark in the same transaction.
- **A mark is removed before the bytes are put or relied on.** Accepting removes the mark, then puts, then writes the row. Recording and landing remove it before they name the content. A claimed mark means missing to them; to an accept it means busy, try again, the answer of any store that fails for a moment. So a sweep that runs beside them either loses the mark or has already made the content missing.
- **The bytes go before the row and the mark**, so a crash leaves a mark that still says missing.
- **There is nothing to seal in this layout.** A later one that bundles objects moves a row to its new place only in a transaction that finds no claim on it, and removes the old bytes a grace later.
- **A purge closes the store first.** The store has a row for each repository, and every write to the store finds it open and holds it until it commits. A purge closes it, removes both prefixes and the rows, and then the row. A write that comes late finds no open repository and is refused, so it leaves no row.
- **It looks at both prefixes once more** an hour after closing, for an upload or a put that was under way, and only then frees the name. A repository's id is never used again.
- **What issue #468 adds**, a marker of who owns the bucket, covers `incoming/` too and changes nothing here.

### Bundles and backup

- **The bundle format is `v2`** in its artifact, config and layer media types. An importer of either version refuses the other as unknown (ADR 0071 point 8).
- **Entries are `blob/<name>`, `tree/<name>`, `commit/<name>` and `tag/<name>`**, holding the object's bytes, in that order. A large file is one entry with its whole content.
- **The config adds the object format, and `refs` holds every ref**, by name and digest: release, proposal and imported ones too, and the folder a release ref names. A proposal's owner is not in it.
- **An import checks every entry against its name**, computes the SHA-256, the digests, the chunks and the derived data itself, and compares the digest of each ref.
- **The increments, the schedule, the retention and the destinations stand.** The restore order of PostgreSQL and the bucket in `operations.md` stands too: the index is in the first and the content in the second, as the log and the objects were.

### Restoring

- **No later than the copy of the objects**, as now (`operations.md`).
- **No earlier than the grace, against a bucket that went on.** What the database held then may have been collected since: content is safe for one grace after the last thing that named it went. To go further back, restore the bucket's copy of that time too, or import a bundle.
- **Once the store and the ledger are on two servers:** the ledger is restored to a point no later than the store's, since it names what the store holds; and the store confirms a write only when it is durable as its failover needs it, with synchronous replication where there is a standby. A store that lost a confirmed write would leave `main` naming nothing.

### How far this layout goes

Issue #499 plans for 30,000 landings a day, reckoned as about 2,500,000 new objects, and for ten times that. The store was measured against it with PostgreSQL 18.6 on two cores and 1 GB of memory, 256 MB of it `shared_buffers`, eight writers, each write one landing's 83 objects, half of them with 650 bytes in the row, names random:

| | 1,000,000 rows at the start | 26,500,000 rows at the start |
|---|---|---|
| Index of names | 47 MB, fits in memory | 1,259 MB, does not |
| Landings a second, at most | 921 | 215 |
| Objects a second, at most | 76,000 | 17,800 |

| Load | Objects a second, mean | Rows and bodies a day | Index of names a day |
|---|---|---|---|
| 30,000 landings a day | 29 | 1.4 GB | 0.12 GB |
| 300,000 landings a day | 290 | 14 GB | 1.2 GB |

- **These are for an ordinary folder**, 650 bytes. A folder of 100,000 files is 2.8 MB, and each landing that changes it writes it whole. Measured in review: about 85 ms to look up the digests of what it names, and 63 ms to write it. If every one of 30,000 landings a day changed that folder, it would add 84 GB a day.
- **The rate is not the limit.** Even with the index out of memory, the measured rate is 60 times the mean of the larger load.
- **The size is.** At the larger load the index of names passes 64 GB in about two months, and the table 5 TB in a year. At the smaller it takes ten times as long. These are the measured sizes multiplied; no larger table was measured, and an index grown by random writes is less dense than the one measured, which was built at once.

The next step is proposed when one of these is seen on operating data:

- the index of names is larger than the memory PostgreSQL has for caching: writes had fallen to a quarter where it was a quarter larger;
- new objects stay above 5,000 a second, under a third of what was measured with the index out of memory;
- one folder's rewriting is a large part of what is written: splitting the folder is the user's cure, and storing folders as differences is ours;
- folders and commits are the larger part of PostgreSQL's size, or its backup no longer fits its window;
- opening a view or a clone spends more time on requests than on bytes, or requests are the larger part of the object store's cost.

The steps, in order: the store's schema on a PostgreSQL server of its own; then its rows partitioned; then the bytes of folders, commits and small files bundled in the object store, with rows that say where. None changes a name or a digest.

**What this supersedes**, statement by statement. What is not listed stands.

| ADR | Superseded | Stands |
|---|---|---|
| 0015 | "Object bytes do not pass through the API", for the server's own reading and putting of what was uploaded | Clients upload and download directly at the store |
| 0022 | "in one schema shared by all organisations", for the store's tables, which have a schema of their own, shared likewise; "leaves its changeset and derived rows", for the derived rows that are the index's, now written only after a landing | Forward-only migrations, the repository on every row, a lost landing's commit left to be reused or collected |
| 0023 | The SHA-256 in the key as the object's address, for source; it is where the bytes are | Per repository keys, the signed checksum, single-part uploads, no compression |
| 0071 | Points 2 and 3 for entries, media types and refs; "the objects their deltas name" in point 4, now the objects their folders reach | The layout, the snapshot, the increments, integrity, schedule, retention |
| 0072 | The purge's steps, which gain closing the store, `incoming/` and the second look | The rest |
| 0082 | For source: a chunk list as an object with an address; entry kinds `0x04` and `0x05`; "A chunked file's content address […] is its chunk list's address"; boundaries as "part of format version 1"; "It does not read chunk bytes" | When a file is chunked, the parameters, the limits, large files as binary; all of it for output trees |
| 0083 | "marks every object, changeset and derived row", in how rows are marked | What is kept, the grace, the two passes, marks against references |
| 0088 | The namespaces, which gain `incoming/` | The rest |
| 0105 | A bundle "carries no proposal ref, as it carries no release ref" | The rest |

## Consequences

- The store or the ledger can move to a server of its own without changing how a landing works.
- A caller downloads exactly the files it may read, each from the store, each checked.
- Accepting content makes the server read it and put it again, so the server's own network carries every upload twice.
- A full clone reads every file version from the store: at the measured rate babel's 154,282 take about 20 s before any packing.
- PostgreSQL grows with history's folders: about 146 MB of bytes for babel's.
- A small change to a very large file is cheap to upload and dear to name. A 64 GiB file takes about two minutes of a core each time.
- The store holds content uncompressed, as now.
- Every lost landing leaves its folders and commit in the store for one to two graces and the sweep's interval.
- `log` and `blame` may do work at the first question after a landing.

## Signs the decision was wrong

- A caller receives bytes of a file it may not read.
- Live content is collected, a ref names an object the store does not hold, or a row names content it does not.
- Landings are refused because a hold ended.
- A landing takes more than three round trips in ordinary use.
- Naming content is the larger part of the time of a snapshot, or the queue of large files waiting for a name keeps growing.
- One of the signals under §How far this layout goes is met soon after the first repositories move.
- Accepting uploads is the larger part of the server's network or of the object store's requests.
- Someone uses the time on a download to learn what another recorded.
