# ADR 0112: Source is stored as Git objects under their Git names, and what is received is ruled apart from what is laid out

> Status: accepted
> Date: 2026-12-23

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0011 and ADR 0016 store source in an encoding of codehub's own, and ADR 0098 maps each changeset to a Git commit. Issue #497 decides to drop both: files, folders, commits and tags are kept as the Git objects they are, under one name, the Git name. This ADR says what follows for names, for the commits codehub makes, for odd content, for refs, for derived data and for who may see what. ADR 0113 says where the bytes are kept.

What forced it, measured on eleven public repositories (requests, ohmyzsh, wezterm, vite, jj, curl, bitcoin, openssl, git, babel, qemu; 419,771 commits):

- **The mapping of ADR 0098 loses the names.** 4.46 % of the commits come back with their own name. Six of the eleven repositories keep none, and the best keeps 26.7 %.
- **Keeping only the commits' bytes is not enough.** It brings back 35.8 %. The rest needs the folders' bytes, submodules, odd links and odd modes too.
- **The causes, by share of commits:** time zone 84 %, committer time 67 %, submodule 47 %, committer 41 %, signature 15 %, a link breaking ADR 0107's rule 11 %. A commit can have several.
- **Odd content is common.** Five of the eleven hold links breaking the rule; two hold folder entries with modes Git no longer writes (`040000` three times in ohmyzsh, `100664` 98 times in git).

Two facts about Git, read in git/git at release v2.52.0:

- `Documentation/BreakingChanges.adoc` plans `sha256` as the default format of new repositories in Git 3.0, once the forges and libraries support it, and has no plan to deprecate `sha1`.
- `Documentation/transfer-data-leaks.adoc` says fetch is not built to hide part of a repository from someone who may read the rest, and advises a separate repository for private data. `Documentation/gitprotocol-v2.adoc` says a client's `want` "can be anything".

Alternatives not taken:

- **codehub's encoding with the Git bytes kept beside it.** Two forms of one commit that must agree, and two names for everything.
- **Refusing at import what breaks a rule.** The original names cannot be kept that way, and most of the measured repositories would be refused or rewritten.
- **SHA-256 names for every repository.** An imported SHA-1 repository would be renamed whole, signatures included.
- **Resting on the Git name alone** for what is signed or recorded about a version. In a SHA-1 repository a signature would be as weak as SHA-1.
- **Hiding part of a repository from a Git client.** A folder object lists the names of everything in it, and changing it changes every name above it.

## Decision

### Terms

- A **commit** is what codehub called a changeset. The API, `ch` and the documents say commit from now on.
- **Receiving** is an import from Git or from a bundle. **Recording** is a caller's or a run's change. **Reading** is the API's answers. **Laying out** is `ch` and the job agent writing files to a disk.

### Names

- **A source object has one name, its Git name:** the hash of its Git header and its bytes. Files, folders, commits and annotated tags are named so. No other identifier of them is shown or stored as an identity.
- **A name is written with its format:** `git-sha1:<40 hex>` or `git-sha256:<64 hex>`, in full, in the API's bodies and paths, in `ch`'s output and in a view's state. `sha256:<hex>` stays the form of a content digest, so the two are never confused. The API refuses a name without its prefix. `ch` accepts a full bare name and adds the repository's prefix.
- **A repository has one format**, `git-sha1` or `git-sha256`, set when it is created and never changed. The API answers it as `object_format`. The database keeps it on the repository's row and keeps names as raw bytes. A name of the other format is refused as malformed. To change format is to make a new repository.
- **A new repository is `git-sha1` unless its creator asks for `git-sha256`**; an imported one keeps its source's format.
- **SHA-1 is computed with collision detection.** Bytes that show a known collision attack are refused, whoever sends them.
- **A name is bound to the first bytes stored under it.** Other bytes with the same name, told apart by their SHA-256 (ADR 0113), are refused and reported to the operator.

### Integrity digests

**The SHA-256 of the bytes.** Each stored object has the SHA-256 of its bytes, without the Git header, recorded when it is stored (ADR 0113), written `sha256:<64 hex>`. The store checks it on upload, the server when it first names the bytes, `ch` and the job agent on download, and a bundle import. A cache shared between repositories is keyed by it, never by a Git name: a SHA-1 name from one repository must not decide what another reads.

**The digest of what an object holds.** A folder, a commit and a tag also have a digest computed from the bottom up, so that one value stands for a whole version and its history without resting on SHA-1. The record of what moved `main` and why names a commit by both its name and its digest (issue #499), and a signature that leaves the repository signs the digest.

- **It is written `digest-v1:<64 hex>`**, so it is not taken for a Git SHA-256 name or for the SHA-256 of bytes. Another rule would be `digest-v2`.
- **It is the SHA-256 of these bytes, one after another:**
  1. the 17 ASCII bytes `codehub digest v1` and a zero byte;
  2. `tree`, `commit` or `tag` in ASCII, and a zero byte;
  3. the SHA-256 of the object's bytes, 32 bytes;
  4. for each object it names, in the order its bytes name them, one ASCII letter and 32 bytes, from the table below.

| Named object | Letter | The 32 bytes |
|---|---|---|
| A file or a link | `b` | the SHA-256 of its bytes |
| A folder | `t` | its digest |
| A commit | `c` | its digest |
| A tag | `g` | its digest |
| A submodule | `s` | zeros |

- **What an object names:** a folder, each of its entries; a commit, its folder and then its parents; a tag, its one object. A signature or a `mergetag` header names nothing here: it is covered as bytes.
- **Nothing is sorted, joined or corrected.** Entries count in the order they are stored, one that appears twice counts twice, and the kind is the one Git reads from the mode: a folder, a file or a link for the modes whose file type is one of those, and a submodule for every other, `644`, `60000` and `0` included. The exact mode, the order and the names are covered by the third item. An empty folder has no fourth item.
- **A submodule's content is not covered**, only the name it is pinned by, which is in the folder's bytes. Where that name is SHA-1, this part rests on SHA-1.
- **The rule is the same in a `git-sha256` repository.** The folders' bytes differ there, so the same files have another digest than in a `git-sha1` one.
- **A file has no such digest.** The SHA-256 of its bytes is already that, and is what stands beside the name of a ref that points at a file.
- **It is kept in the object's index row** (ADR 0113), computed when the row is written: what the object names is stored before it, so each step needs one level only.
- **Who checks it:** the server computes it and takes it from no one. A bundle carries it for each ref, and an import compares. Anyone with a full clone can compute it from the clone alone.
- **Who sees it:** whoever sees the name.

**Test vector**, in a `git-sha1` repository. `\0` is a zero byte, `\n` a newline, and `<x>` the 20 bytes of a name.

| Object | Bytes |
|---|---|
| `hello` | `hello\n` |
| `target` | `a.txt` |
| `src` | `100755 run\0<hello>` |
| `root` | `100644 a.txt\0<hello>` `100664 a.txt\0<target>` `120000 link\0<target>` `160000 module\0` and 20 bytes of `0x11`, `644 odd\0` and 20 bytes of `0x22`, `040000 src\0<src>`, with nothing between them |
| `first` | `tree <root in hex>\nauthor W\ncommitter W\n\none\n`, where `W` is `A <a@example.invalid> 1700000000 +0900` |
| `second` | `tree <root in hex>\nparent <first in hex>\nauthor W\ncommitter W\n\ntwo\n` |
| `v1` | `object <second in hex>\ntype commit\ntag v1\ntagger W\n\nv1\n` |

| Object | Git name | SHA-256 of the bytes | Digest |
|---|---|---|---|
| `hello` | `ce013625030ba8dba906f756967f9e9ca394464a` | `5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03` | none |
| `target` | `8d14cbf983b3fad683171c9418998d9f68340823` | `18b7cb099a9ea3f50ba899b5ba81e0d377a5f3b16f8f6eeb8b3e58cd4692b993` | none |
| `src` | `3440006aacc5bfcdb685a6cc558b1548abf45028` | `af88713ecdf06c4d08128d136df462c86c3521fa50d62555fdc43341473ce0e6` | `d85bea46309a7e3d8a9e4c5dc64567080f50113badad3f1655331eba31a78b10` |
| `root` | `25ab75a16d2988b4faed108752922e1383184fab` | `40c5d9f9d1cd427bd84805af1436f629bed8cda6043c7f4fcb2fda63f3cf0f44` | `61dc370c2ec53f4c37e56caafa7511ee9a48287a9909ffff4412d7869199254b` |
| `first` | `4cc33c1390a183c17c19aa98ffeff39565bf3477` | `13bc260f542a6d34b8055e4dd052f39c45e02607f943373b65d12191a2796a69` | `e273445f8bc8dfc5cb66a62e42436d2a9b6d19905c55163473beafeadd3a335c` |
| `second` | `522f3f1af43f0f7bf104241c5b063b4db046ba94` | `7e92a97865830142fedab7bf5df35464a3b004e8a53011956f2bbcd18018d6cc` | `e051c8c5489d63e7082b19f8f534c40da254d0516da0405bb49aa6f1f48223eb` |
| `v1` | `0cae5126e1aa581bd2bd26dcb18e7619ecc50584` | `d08dffd7de4ef79286ec0782195279f1a3a9832e9480096948dd3cb350f1cf7d` | `7d7e82e31a240a464bb61a4b692606b7c6b2e9dd5698882a516bfeb1cce77f02` |

**What it costs**, on one thread of an AMD Ryzen 5 9600X, over babel at commit `82e6e99b5d33e4e058474c8eb1e61a7c356661c3` and vite at commit `f4e87e14454a1733894771e13fb319fea7047aa3`; "per landing" is the mean of the last 3,000 first-parent commits:

| | vite | babel |
|---|---|---|
| New folders per landing, and their bytes | 7.40, 4,777 | 23.46, 15,325 |
| Naming them (SHA-1 with collision detection) | 8.0 µs | 24.3 µs |
| The SHA-256 of their bytes | 2.2 µs | 7.1 µs |
| Their digests and the commit's, at most | 6.9 µs | 43.3 µs |
| Values looked up for those digests, mean and 99th percentile | 120, 543 | 316, 1,654 |
| Digests of every folder and commit in a clone | 75,807 in 0.10 s | 248,415 in 0.35 s |

- "At most", because the folders timed for a landing included some that it did not change.
- **An import** computes parents before children. The hashing is the figure above; it needs the values of 933,993 named objects for vite and 2,966,160 for babel, which an import holds in memory or looks up in batches.
- **A landing** looks up what the folders it rewrites name: 300 values among 1,000,000 rows took 0.4 to 0.5 ms in PostgreSQL 18.6 once cached, and 2.7 ms the first time.

### Commits codehub makes

| Field | Landing | Proposal | Revert |
|---|---|---|---|
| Parents | `main` as read for the attempt; none for the first commit | the draft's base | `main` as read for the attempt |
| Author | the principal whose work it is | the proposer | codehub |
| Committer | the principal who asked for the commit | the proposer | codehub |
| Times | when the request was accepted | when the request was accepted | when the revert was reserved |

- **Name in the author and committer:** the author text of ADR 0101, the identity and then ` (bot <actor subject>)` where a bot acted. This is the one place in a commit where the bot is written. `%`, `<`, `>` and control characters are percent-encoded.
- **Address:** `<principal id>@principal.codehub.invalid`, and `codehub <codehub@codehub.invalid>` for codehub itself. It identifies without publishing anyone's e-mail address.
- **Time:** whole seconds, always `+0000`. codehub does not move a clock forward to follow a parent.
- **Message:** the bytes given, in UTF-8, with a final newline added where there is none. A message holding a NUL is refused.
- **Nothing else:** no signature and no extra header.
- **A commit's name follows from its folder, parents, people, times and message.** Trying again with the same inputs gives the same commit. After a lost swap the parent is new and so is the name; the time and the people stay. A client that repeats a landing that succeeded finds its draft closed, as today.
- **A revert's message names the reverted commit and no check:** a check's name holds its folder's, and the message is shown to more people than may read that folder. The check is in the revert's record.
- **Whether a commit is codehub's revert is read from the revert's record**, never from the author or the message: an imported commit can carry any text.

### Receiving, recording, reading and laying out

- **Receiving keeps every object Git can parse, byte for byte.** It refuses only: bytes that do not parse as their type; a name that does not match; a detected collision; an object that is named and missing; an entry whose mode says another type than its object has, submodules aside; and a folder, commit or tag above 32 MiB.
- **Recording is strict.** A caller's change adds nothing that `git fsck` calls an error, so a clone with `fetch.fsckObjects` on takes the commits codehub makes. The errors are those of Git 2.56.1. What a landing's merge writes is checked too, and is a conflict on its path where it fails. A folder that a change would take above 32 MiB is refused.
- **Laying out holds back.** An entry that is not safe to write is skipped and reported, and the rest is laid out. An entry held back is not a deletion: a snapshot or a run never reports it as removed.

| Entry | Received | Recorded by a caller | Read through the API | Laid out by `ch` and the job agent |
|---|---|---|---|---|
| `.git`, and names a filesystem reads as `.git` | kept | refused | listed | held back |
| `.`, `..`, an empty name, a name holding `/` | kept | refused | not listed: no path names it | held back |
| A name twice in one folder | kept | made single | the last is answered | the last is laid out |
| Entries out of Git's order | kept | order kept | listed | laid out |
| Names equal but for case or Unicode form | kept | accepted | listed | the first is written; one the filesystem takes for the same is held back |
| A name not in UTF-8 | kept | refused | listed | written where the filesystem takes it, else held back |
| A name above 255 bytes, a path above 4,095 | kept | refused | listed | held back |
| A mode Git no longer writes | kept | cannot be asked for | the kind Git reads it as, a submodule for `644` | laid out as that kind |
| A link breaking ADR 0107's target rule | kept | refused | listed as a link | held back |
| `.gitmodules` as a link or a folder, or with a submodule name, URL, path or update setting Git disallows | kept | refused | listed | as any entry of its kind |
| `.gitattributes` as a folder, or with a line of more than 2,048 bytes | kept | refused | listed | laid out |
| `.gitmodules` or `.gitattributes` above 8 MiB | kept | refused | listed | laid out |
| A submodule | kept | refused; it can be deleted | kind `submodule`, with the commit it pins | an empty directory, and a notice |
| An empty folder | kept | not made: a folder left empty is removed | not listed | not laid out |

- **Editing a folder keeps the bytes of the entries not edited**, odd modes and order included. A change or a deletion of a name applies to every entry of that name: the last takes the change and the others go. A new entry goes before the first entry that Git's order puts after it.
- **The last of two equal names** is what `git clone` writes (Git 2.56.1). `git rev-parse <commit>:<path>` answers the first, so the two differ there as they do in Git.
- **`ch` and the job agent take these rules from one crate**, the one that holds the link rule today.
- **A job is not failed by an entry held back.** Its log names each one.
- **A path below a submodule is not recorded**: it is a file against a directory (ADR 0019).
- **A revert or a merge may keep a link breaking the rule where history holds it.** It writes no new target.

### Who may see what

A Git folder holds the names and hashes of everything in it, so the rule is: **a caller learns of an object only through a path it may read or a ref it may see.**

| What | Who sees it |
|---|---|
| A commit's name and digest | whoever may read the repository, through refs, listings and landings |
| A commit's author, time and message | with a version of a path the caller may read, as today |
| A tag's name, digest and the commit it leads to | whoever may read the repository |
| A tag's tagger and message; a tag that leads to a file or a folder, at all | whoever may read the whole repository: no path decides it |
| A file's name, size and SHA-256 | with a path the caller may read |
| A folder's name and digest | no one through the API, but for such a tag |
| Raw bytes of a commit, folder or tag | Git clients only, which need `read` on the whole repository |

What is left open by showing a commit's name and digest: they cover the folder, so someone who knows everything else in the repository can test a guess about the rest against them. A changeset's address allowed the same.

**The scope of a check** is what it could ever read: the fixed leading part of each of its input patterns, and of those of every check it needs, directly or not. A check without `inputs` has its folder. A caller may read a check's scope where it may `read` each of those prefixes. The scope is taken from the patterns and not from the files they matched, so what an earlier commit held is covered too.

| Leak path | How it is closed |
|---|---|
| Asking for an object by its name | No route takes one. A commit's name selects a version, and the path is decided before anything is looked up |
| Giving a folder's or a file's name where a commit is asked | Answered as an unknown commit |
| Naming content one does not hold, to learn that it exists or to read it back | Content is accepted only from a caller that uploaded it, or by naming a path it may read that holds it; otherwise it is missing, whether or not it is stored (ADR 0113). This holds for jobs too |
| Upload answers, how long an upload takes, and the time on a download | An upload is taken in the same way whether or not the content is stored, and another's upload does not change its answer. What the time on a download still tells is in ADR 0113 |
| Listings, `find`, `status`, `diff` | Unreadable paths are left out with no trace (ADR 0064) |
| Error text | Names only paths in the request, or paths the caller may read |
| Case clashes with a hidden sibling | Not reported by the server; it does not compare them |
| Timing | A single path is decided before it is looked up. A listing takes longer when it leaves more out: accepted, it shows an amount and no name |
| `ch`'s cache | Per user, and read only with a digest the server answered (ADR 0084) |
| A runner's object cache | Not a boundary: jobs on one host runner share it and are not isolated from each other. Where that matters the driver is kubernetes, whose cache is each job's own |
| The names of checks and their folders, in a commit's checks and in `checks plan` | A check is listed to who may read the file that declares it, and left out otherwise. The needed checks, inputs and changed paths named with it are only those the caller may read. An unreadable check file is named to who may read it |
| The paths of a revert that conflicted | Only those the caller may read |
| A check's output tail and output tree | Answered only to a caller who may read the check's scope. Its state is shown with the check |
| A check's build cache | A cache ref belongs to one check and one scope: its key is the repository, the check's name, its scope and the cache path. Another check never starts from it, and a check whose `inputs` or needs change starts from an empty one, so what a cache holds comes from the scope that guards the output |
| A check defined to print what its author may not read | A landing that changes a check file asks `read` on the scope of each check it adds or changes |
| Fetch over Git | `read` on the whole repository. A `want` is served for what a served ref points at, whatever its type, what a tag leads to, and every commit reachable from those; nothing else, and no partial-clone filter. Drafts, proposals and landings that lost their swap are never served |

- **A run's cache** still starts from `main`'s for a caller with `read` on the whole repository (ADR 0051): from the root checks' refs of that path, the one recorded at the latest commit, then by the smaller name.

A decision point that would deny any path of a repository has to deny `read` on the whole of it, since a clone shows every path.

### Derived data

- **A commit's change is the difference between its folder and its first parent's**, computed when asked. No delta is stored. A commit with no parent adds everything it holds.
- **Folders are compared by name**, so equal ones are skipped without being read.
- **Landing's overlap check** compares the draft's paths with the difference between its base and `main`. The merge rules of ADRs 0012, 0017, 0019 and 0107 stand.
- **A merge commit**, which only an import brings, is shown as its difference from its first parent. A file's history still walks every parent, and `last-green`, "later on `main`" and `--first-parent` follow the first (ADR 0081).
- **A version of a file is known by the commit that introduced it and its path.** The encoded file-version node goes. Blame is as ADR 0081 says.
- **A check's key uses each input's path, mode and SHA-256**, and for a submodule the commit it pins. The mode is new: a file made executable now runs its checks again. Results cached under earlier keys are not used.
- **None of it decides a landing where it can be late** (ADR 0113).
- **An imported commit owes no checks**, and `last-green` is unset until something lands.

### Refs

- **The source's default branch becomes `main`.**
- **`branch/<name>` and `tag/<name>` are two new kinds of ref**, made only by an import and never moved. They hold the source's other branches and its tags. They are deleted under `release`, and read by whoever may read the repository.
- **Their names are any Git accepts**, not only those of a release.
- **A release's name, and so a proposal's, must also pass `git check-ref-format`** as `refs/tags/<name>`: no `..`, no part that starts with `.` or ends in `.lock`, no `.` at the end.
- **No served name is a folder of another.** Creating `release/v1/hotfix` beside a release or an imported tag `v1`, or the other way round, is refused, in the ledger's transaction: a client could not hold both.
- **A tag ref points at what it pointed at in the source**: an annotated tag object, or a commit, folder or file directly.
- **Not imported:** any ref outside branches and tags, such as pull requests and notes.
- **Served to Git clients:** `main` as `refs/heads/main` and as `HEAD`, `branch/<name>` as `refs/heads/<name>`, and `tag/<name>` and `release/<name>` as `refs/tags/<name>`. A release whose name an imported tag has is refused. An imported branch called `main`, or under `main/`, that was not the default is kept and not served.
- **Not served:** `last-green`, its folders' refs and proposal refs. A proposal ref still points at a commit on the draft's base (ADR 0105).

### API

- **Routes and fields that say changeset say commit**, and `CODEHUB_CHANGESET` in a job becomes `CODEHUB_COMMIT`.
- **A commit is answered with** its Git name and its digest.
- **A file is answered with** its Git name, its size, its SHA-256, and a download: one grant, or the list of its chunks. The `chunked` flag and the chunk list's address go.
- **Kinds are** `regular`, `executable`, `symlink` and `submodule`.
- **Text that Git does not promise to be UTF-8**, a path, a ref's name, a message, an author's or tagger's name and address, is a string with each wrong byte shown as U+FFFD, and beside it a field of the same name ending in `_base64` with the exact bytes, present only where they differ. A commit's `encoding` header is answered and not applied. In a route such a path or name is given percent-encoded, byte for byte.
- **Both documents in `api-spec` change in place** and keep their versions and paths: no release has promised them yet.

**Not decided here:** splitting the code into a core, rules and parts; copying permissions; change numbers and statements; a repository's own record of events; receiving a push from Git; a protocol for objects and a cache layer.

**What this supersedes**, statement by statement. What is not listed stands, with changeset read as commit.

| ADR | Superseded | Stands |
|---|---|---|
| 0003 | "Git tooling does not work against a workspace", for reading a repository | No push; commits and landing are the server's |
| 0011 | "Objects are addressed by SHA-256", as the identity of source; "A changeset is a delta against its first parent" and "The delta log is the source of truth"; "Merkle directory trees are derived data"; "a file-version node points at the previous version node", as an object with an address | SHA-256 as what the store checks; one derivation mechanism, each type eager or deferred; blame and ancestry |
| 0016 | The encoding, the address and the changeset identifier, for source | The tree encoding, for output trees and cache trees, which are not source (ADR 0113) |
| 0019 | "a tree holds no name twice", for a folder that was received | Both decisions; a caller's change makes no name twice |
| 0035 | "A principal who may read the repository may read a changeset's check results", for a check's name and its output; "its message names the reverted changeset and the failed check", now the commit alone | The results' state, `last-green`, and the revert |
| 0048 | The "content address" in a snapshot and a listing, now SHA-256 to record and Git name with SHA-256 to read; the kinds, which gain `submodule` to read | The rest |
| 0049 | "the path and content address of each file its `inputs` match", now path, mode and SHA-256; "A cache ref maps (repository, folder, cache path)", now by check and scope; the name `CODEHUB_CHANGESET` | The rest |
| 0051 | "starts from the root folder's cache ref of the same path", now from the root checks' refs | The rest |
| 0074 | "and no others", for the two kinds of imported ref; a release name an imported tag has, one Git refuses, and one that is a folder of another | The rest |
| 0081 | "then the smaller changeset address", now the smaller commit name | The rest |
| 0098 | "each commit a changeset"; "Each imported changeset keeps its commit's original hash as metadata"; the mapping of a tree entry; "Each changeset maps to one commit by a deterministic function"; "The commits and Git objects of the export are derived data" | Import as creating a repository; read-only export over smart HTTP, `read` on the whole repository; no push |
| 0101 | "The text is part of the changeset's address", now of the commit's name, in the author's name field | The rest |
| 0103 | The `content` of a `path` precondition, now the file's Git name, of the kinds a caller can record | The rest |
| 0105 | "as one changeset", now a commit | The rest |
| 0107 | "Entry kind `0x06`", for source; readers that "refuse one whose target breaks the rule", now held back; its consequence that such a repository "cannot be imported as it is" | The target rule for what is recorded; the merge rule; never writing through a link |

Data in the old format is not moved, because codehub is not released yet.

## Consequences

- A clone of an imported repository has the names it had, and its signatures verify.
- Any Git tool reads codehub's history, and a mirror can follow it.
- A codehub commit is a plain Git commit. What Git has no place for, such as a second, stable identifier of a piece of work, is not in it.
- A repository can hold content that no view shows whole. `ch` and a job say what they held back.
- Someone with `read` on part of a repository cannot clone it, and works through `ch`.
- A caller uploads content again that the repository already holds, unless it names a readable path that has it.
- A check's author needs `read` on what the check reads, and some readers of a repository no longer see every check, or its output. A commit can be reverted for a check its author may not see; its state then says only that it was reverted.
- Checks of one folder no longer share a build cache, and changing `inputs` or `needs` empties it.
- SHA-1 repositories rest on collision detection and on the first bytes winning. A new attack that detection misses can only add an object, not replace one, and does not change a digest.
- A version can be signed and recorded by a value that does not rest on SHA-1, submodules aside.
- An imported author's e-mail address is shown to whoever reads a path it changed, as in any Git repository.

## Signs the decision was wrong

- An imported repository's clone has a different name for any object, or `git fsck` reports on it what it did not report on the source.
- Two sets of bytes are found under one name, or a collision is reported outside a test.
- Callers with partial `read` are the usual case and ask to clone, so that a hidden path in one repository costs them Git.
- A clone with `fetch.fsckObjects` on fails at a commit codehub made.
- Entries held back break builds often enough that users ask for them to be laid out.
- New repositories mostly ask for `git-sha256`, or the forges and clients codehub works with refuse `git-sha1`.
- Two implementations of the digest disagree on an object the test vector does not cover.
- The difference from the first parent, computed when asked, shows up in the time of a landing or of `log`.
- Someone learns of a path or content they may not read.
