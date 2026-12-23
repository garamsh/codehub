# ADR 0115: The ledger records changes, statements and moves, and promises an order for each ref alone

> Status: accepted; the name `directory` superseded by ADR-0120
> Date: 2026-12-23

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

What codehub keeps about a landing today is the commit, the place `main` points at, and rows of jobs. Why it was allowed, what had been checked, who asked and which bot did the work are partly in the commit's text (ADR 0101), partly in jobs that are removed, and partly nowhere. A piece of work has no name of its own: landing it again after a revert, or carrying it onto a newer `main`, makes an unrelated commit.

Two things press on the shape.

- **Some facts cannot be added later.** Which model wrote a line, which grant let a move through and what the server had shown a bot are known at that moment only.
- **A landing makes 28 to 32 round trips to the database.** Measured on one machine with PostgreSQL 18.6, `fsync` on, four cores, a repository of 1,000,000 files, 20 files a landing and 64 landings at once, imitating today's order: 72 landings a second. Doing the same work in one transaction and three round trips behind a gate gave 224 (198 to 252). With 1 ms added to the database and 35 landings arriving a second, today's order did 16 a second and fell behind; three round trips kept up, with a 99th percentile of 25 ms and a ceiling of 113 a second. Neither figure includes the statements and rules decided here.

Alternatives not taken:

- **Keep it in Git: trailers, notes or refs.** A commit's text is fixed when it is made, and most of what is said about a commit is said later. Notes hang on a name that changes when work is carried forward.
- **One ordered record per repository.** Every approval and every check would wait for every landing, and dividing the record later would break whoever relied on the order.
- **Rows for each feature**: approvals, checks, reverts, each with a table of its own. A rule could not ask about a kind that did not exist when it was written.
- **One serializable transaction for the whole landing.** It would stay open while folders are merged and objects are confirmed elsewhere.
- **A binary form of our own for the digests of records.** A field added later would need a new form. RFC 8785 gives fixed bytes to named fields.
- **A public, append-only log of hashes.** Nothing reads one yet. The digests below are what one would be built from.

## Decision

### Changes and versions

- **A change is one piece of work, with a number** that stays through every rework: unique in its repository, never reused. Numbers may have gaps, and a larger number does not mean later. A change may be opened before it has a version.
- **A version is a commit put forward for a change.** Sealing a workspace makes one: the store confirms the objects first, then the ledger records it. A workspace seals into one change; the ledger does not assume that.
- **Only the change's owner, or someone the owner names, adds a version.** Otherwise anyone could undo an approval by adding one.
- **A version made by the server while landing is a version of the same change.**
- **A revert is a change of its own**, with one version that takes the edits of a landing back out. The change it undoes is open again.
- **A change is open until it lands, its owner gives it up, or it is idle as long as a workspace may be** (ADR 0075).
- **The store keeps what the versions of an open change reach** (ADR 0113). Those that did not land go after the grace (ADR 0083) once the change is closed. Their names and digests stay.

### The digest of the edits

What a version changes against its first parent has a digest of its own, `edits-v1:<64 hex>`. The ledger computes it when the version is recorded, from the changed paths the store gives. It is the SHA-256 of these bytes:

1. the 16 ASCII bytes `codehub edits v1` and a zero byte;
2. for each changed path, in the order of its bytes: the path, a zero byte, the entry before, the entry after.

- **An entry** is its mode as the folder stores it, a zero byte, and 32 bytes: the SHA-256 of a file's or a link's bytes; for a submodule, of the name it is pinned by, written with its format in ASCII, as `git-sha1:<40 hex>`. An entry that is not there is one zero byte.
- Folders are not listed. Of two equal names the last counts (ADR 0112). A version that changes nothing has no such digest.
- **Two versions have the same edits where this digest is equal**, and that is so exactly where one is the other carried to a base on which every file it touches was the same. A merge inside a file gives another digest.
- **It is no fence against copying.** One changed space gives another digest. It ties an approval to edits and finds the authors of the same edits.
- **Each such digest has one row in a repository**: the first version that had it, taken by a unique key and not by time, and a count raised by every version that has it. A rule about who was first needs the row, and no rule reads it yet.

**Test vector.** `a.txt` with the bytes `hello\n` goes from `100644` to `100755`; `docs/link` is made as `120000` to `a.txt`; `src/run`, `100755` with `hello\n`, is deleted; `vendor/lib` is made as a submodule, `160000`, pinned by 20 bytes of `0x11`: `edits-v1:aaab4a7dcd483f18370c6a2ef54b5f4a2aae6957c0d2135c9b0fca383944369d`.

### Statements

- **A statement is anything said about recorded work.** What it is about, its kind and its content are the speaker's claim; who and when are what the server saw.

| Part | Holds |
|---|---|
| About | a version, by its commit's name and digest; a change; or an earlier statement. Edits by their digest are not a target in the first build |
| Kind | `check`, `approve`, `request` (land exactly this version on this ref), `withdraw`, `revert`, `share` (who else may add versions), `close`, `relate` (split from, joined from, another attempt at). The list grows. An unknown kind is kept and fills nothing |
| Content | a conclusion, and a body in the kind's own form |
| Who, when | below |

- **A statement is never changed.** It is taken back by a `withdraw` that names it, by whoever made it or an administrator. A later result of the same check on the same version names the one it replaces. So "in force" never depends on comparing times.
- **A repeat without an attempt id is a new statement.** It is never dropped silently.
- **Skeleton and body are apart.** The skeleton is kept as long as the repository. The body can be removed, for a secret or a person's data, and leaves its digest and a record of who removed it.
- **A check gives its conclusion and digests only**: its report's, its definition's, its key and its tool image. Logs and per-test results stay with checks.
- **A check's name is shown only to who may read the file that declares it** (ADR 0112): in its statements, in what a landing is missing, and in the reason of a revert. Others are told that a check they may not see is meant.

### Who, and work sessions

- **Who** is the same in every record:
  - the principal who answers for it, and the bot that acted, by issuer and subject (ADR 0101);
  - the work session;
  - **how and when they were verified**: the method, the issuer, when the ledger's server verified it, when the person last signed in where the token says so, and whether that sign-in was made for this statement;
  - for a bot, the scope of its token (ADR 0117).
- **The permissions a statement or a move used are kept with it in one form**, a body of its own, `used`: the paths; under codehub's own grants, the copy's number and each grant; under an outside, each question with its whole context, the answer, and when it was asked. The ledger cannot look up an old number later, and an outside has none.
- **An `approve` or a `request` is judged for `write` on the changed paths when it is made**, and its `used` says for which of them it was allowed. An approval counts for the areas where that is all of them (ADR 0116)
- **There is a place for the speaker's own signature and for an outside timestamp.** Nothing fills them yet.
- **A work session is one agent's or tool's stretch of work**: who asked for it, who may steer it, the session it was started from, the model and its version, the tool and its version, the versions of source handed out to it. Each field says who vouches for it: the server saw it, the machine running the agent stated it, or the agent said it of itself.
- **A session is optional, and its absence is recorded.** No rule takes a field an agent stated itself as proof.

### Moves

- **Every change of where a ref points is a move**: `main`, a release, `last-green`, a proposal, the rules. Making and deleting a ref are moves too, and its positions go on where they stopped when it is made again.
- **A move records:**
  - its position on that ref, counted without gaps from 1; where the ref pointed before and after, by name and digest; the digest of the move before it;
  - the changes that arrive; those that leave, where a ref goes back; the landing it undoes, where it is a revert;
  - who asked for it and what carried it out;
  - **what it was judged by**: the rules by their position, the version of the judge's meaning, the statement that filled each requirement, the generation of each change and the count of each edits row it read, and the position of any other ref it read;
  - **the permissions it used**, in the form above, for who asked and for each person whose approval filled a requirement.
- **`main` only goes forward.** A revert is a new commit on top, so it takes nothing away in the sense of ADR 0116.
- **The move is the record of the checks it owes** (ADR 0113).
- **An import records one move**, to the source's newest commit.
- **A refusal is not in the record.** Nothing moved, and agents repeat refused calls. It goes to the server's log with who asked and what was missing.

### Generation and term

- **A change has a generation**, a counter raised by each version and statement added to it. Each of them records the generation it made. So "in force at generation 7" is answered from the record.
- **A term is the generation of the database**, under another name so the two are not confused. Every record has it. It rises when another server takes over or a database is restored, and the takeover is a record too.
  - PostgreSQL raises a timeline of its own at each promotion and each recovery from an archive. The ledger reads it from `pg_walfile_name(pg_current_wal_lsn())` and compares it before it writes. `pg_control_checkpoint()` is not used: in review it still gave the old one six seconds after a promotion.
  - Loading a dump, or starting a copy of the disk as it is, raises no timeline. The operator then raises the term by a command.
  - Seconds of record can be lost in a takeover, and a change number or a position can then be given twice. The two differ in term, and a reader finds the last move it shares by its digest.

### The form of a record

- **A record is a JSON object of named fields, and its digest is `record-v1:<64 hex>`**: the SHA-256 of the 17 ASCII bytes `codehub record v1`, a zero byte, and the object in the bytes of RFC 8785 (https://www.rfc-editor.org/rfc/rfc8785).
- **What a field holds:**

| Type | Form | Fields |
|---|---|---|
| Count | an integer from 0, below 2^53 | `form`, `repository`, `term`, `change`, `generation`, `version`, `position`, `judge`, `copy`, `count` |
| Id | text, a UUIDv7 in lower case with hyphens (ADR 0091) | `id`, `principal`, `session`, `parent`, `owner`, and wherever a statement, a session or a principal is named |
| Name | text, with its format before it | `name`, `digest`, `edits`, `body`, `used`, `previous`: `git-sha1:`, `digest-v1:`, `edits-v1:`, `body-v1:`, `record-v1:` |
| Time | text, UTC, six decimals and `Z` | `at`, `verified_at`, `signed_in_at`, `asked_at` |
| Word | text from a fixed list | `record`, `kind`, `how`, `method`, `reason`, `cause`, `vouched_by`, `conclusion` |
| Text | text, as it came | `ref`, `path`, `prefix`, `action`, `issuer`, `subject`, `team`, `tool`, `tool_version`, `model`, `model_version`, `requirement`, a check's name |
| Yes or no | `true` or `false` | `for_this`, `allowed` |
| Bytes | text, base64 | `signature`, `timestamp` |

- **Fields that name something else:**
  - by id: `replaces`, `asked_by`, and `steered_by` as a list;
  - by digest: `of`, the body that was removed;
  - `before` and `after` of a move: `name` and `digest`. `before` of a takeover is a count, the term it follows;
  - `first`, `from`, and each of `arrived` and `left`: `change` and `version`;
  - `undoes`: `ref` and `position`;
  - `about`: `version`, `name` and `digest` for a version, `change` for a change, `id` for a statement;
  - each of `sources`: `name` and `digest`. Each of `filled`: `requirement`, and `statements` by their digests.
- **Lists of texts:** `scope`, `paths`. **Lists of objects:** `generations`, `edits_read`, `refs`, `grants`, `questions`, with the fields given below.
- **Objects:** `actor` is `issuer` and `subject`; `resource` is `type` and `id`, both text; `carried_by` is as `who`; `content` is `conclusion` and the kind's own fields, set in these types when the kind is built.
- **In a session every field but `id` is an object** of `value`, in the type above, and `vouched_by`. Elsewhere `tool` and `tool_version` are plain text.
- Text that is not UTF-8 is in a `_base64` field as in ADR 0112. A field with no value is left out, so a field added later changes no digest already made. `form` names the form.
- **A body's digest** is `body-v1:<64 hex>`: the SHA-256 of `codehub body v1`, a zero byte, 32 random bytes kept with the body, and the body. So a removed body cannot be guessed from it.

| Record | Fields, beside `record`, `form`, `repository`, `term`, `at` and `who` |
|---|---|
| `change` | `change`, `owner` |
| `version` | `change`, `generation`, `version`, `name`, `digest`, `edits`, `first`, `made` (`how`, `tool`, `tool_version`), `from` |
| `statement` | `id`, `change`, `generation`, `about`, `kind`, `content`, `replaces`, `body`, `used`, `signature`, `timestamp` |
| `session` | `id`, `asked_by`, `steered_by`, `parent`, `model`, `model_version`, `tool`, `tool_version`, `sources`, each as `value` and `vouched_by` |
| `move` | `ref`, `position`, `before`, `after`, `previous`, `arrived`, `left`, `undoes`, `carried_by`, `rules` (`position`), `judge`, `filled`, `generations` (`change`, `generation`), `edits_read` (`edits`, `count`), `refs` (`ref`, `position`), `used` |
| `removal` | `of`, `reason`: `secret`, `personal`, `legal` or `other` |
| `takeover` | `before`, `cause` |
| Inside `who` | `principal`, `actor`, `session`, `proof` (`method`, `issuer`, `verified_at`, `signed_in_at`, `for_this`), `scope` |
| Inside the body `used` | `paths`, and `copy` with `grants` (`principal` or `team`, `action`, `prefix`), or `questions` (`principal`, `actor`, `action`, `resource`, `path`, `allowed`, `asked_at`) |

- `how` is one of: sealed from a workspace, carried without a merge, carried with a merge, settled by hand, imported, revert.
- **The digests make a change to the record visible** to anyone holding a later one, so they can be put outside at any time. They do not stop whoever controls the database.

**Test vector.** The body `Looks right.` with 32 bytes of `0x11`; the permissions used, in the bytes of RFC 8785, with 32 bytes of `0x22`; and an approval of commit `second` of ADR 0112 that holds both:

```
body-v1:0321201a704ff74418b54c0c0a8ae4d7ab460f18b4afe69be30649282732b6ba

{"copy":9,"grants":[{"action":"write","prefix":"docs","principal":"01890a5d-ac96-774b-bcce-b302099a8057"},{"action":"write","prefix":"src","principal":"01890a5d-ac96-774b-bcce-b302099a8057"}],"paths":["docs/link","src/run"]}
body-v1:2899e2e760228f3b37d0275448f9735df59c9f0a08a86de14b72fad297a9fd66

{"about":{"digest":"digest-v1:e051c8c5489d63e7082b19f8f534c40da254d0516da0405bb49aa6f1f48223eb","name":"git-sha1:522f3f1af43f0f7bf104241c5b063b4db046ba94","version":1},"at":"2026-01-02T03:04:05.000007Z","body":"body-v1:0321201a704ff74418b54c0c0a8ae4d7ab460f18b4afe69be30649282732b6ba","change":12,"content":{"conclusion":"yes"},"form":1,"generation":3,"id":"01890a5d-ac96-774b-bcce-b302099a8058","kind":"approve","record":"statement","repository":7,"term":1,"used":"body-v1:2899e2e760228f3b37d0275448f9735df59c9f0a08a86de14b72fad297a9fd66","who":{"principal":"01890a5d-ac96-774b-bcce-b302099a8057","proof":{"for_this":false,"issuer":"https://id.example.invalid","method":"bearer","verified_at":"2026-01-02T03:04:05.000006Z"}}}

record-v1:e6831a740e275de86564e3683179320f43dc69b6113a6d50de420817b49d310c
```

### The order promised

- **The moves of one ref are in order by position, and what is added to one change is in order by generation. Nothing else is.** No reader may rely on an order between two refs or two changes.
- **A reader follows a ref from the position it last handled.** Whoever needs new statements gets a feed that delivers each at least once, in no order, naming the change and its generation. It is built with its first reader.

### A landing

1. Read, in one round trip **and one snapshot**: the ref, the change, its versions and statements, the edits row, the rules, and the permissions that apply.
2. Compute the new folders and the commit from the folders in memory, reading from the store those that are not, and judge.
3. The store confirms the new objects in one batch and holds them, for an hour as the ledger counts it (ADR 0113).
4. In one transaction and one round trip, before that time: **take the locks, then read again what the judgment rested on**, and where each is as it was, write the version, the move and the ref.

**Step 4 in its order**, sent as one call:

1. three advisory locks that end with the transaction, always in this order: the installation's term, the organisation's permissions, the repository's rules. All three are shared. A move of `rules` takes the first two shared and only the last exclusive, from the start;
2. the attempt id, by its unique key;
3. read: the term, the rules' position, the permissions used, the position of any other ref, which no rule of the first build reads. An outside's answer is read for being the newest and within its limit;
4. each change by its number, then each edits row by its digest, then the ref, each taken for writing;
5. write.

- **The key of a lock is two 32-bit integers, the kind and the number**, so an organisation and a repository never share one: `pg_advisory_xact_lock(kind, number)`. Kinds are 1 for the term, with number 0; 2 for permissions; 3 for rules. The advisory locks codehub has today use the form with one 64-bit integer, which PostgreSQL keeps apart from this one.
  - A repository's id has 64 bits and an organisation is known by its name, so neither fits as it is. The number is the low 32 bits of the id, and the first 4 bytes of the SHA-256 of the name, both read as a signed integer. The server computes them.
  - Two that come out equal wait for each other for a few milliseconds, and nothing else: what is read under the lock is found by the whole id or name.
- **Whoever takes something away takes the term's lock shared, then its own exclusive, and then writes.** Under the permissions' lock: taking away a grant, a membership or a team, narrowing a bot, deleting a repository, and making one no longer public. Under the term's own, exclusive: a takeover. A change to several organisations at once takes their locks in the order of their numbers.
- **These locks queue** in PostgreSQL, so a landing that comes after one waiting stands behind it. Shared row locks do not queue: each new landing goes ahead of the one waiting.
- **The locks come first, in a statement of their own, under READ COMMITTED.** A statement sees what was committed when it began. Read in the same statement as the lock, or under REPEATABLE READ, the copy is the one from before the wait, and a grant taken away is missed. Step 1 is one snapshot for the opposite reason: in review, a withdrawal between two of its reads was missed under READ COMMITTED.
- **The attempt id comes after the locks**, or two repeats of one attempt and one taking away could wait for each other in a ring.
- **Withdrawing an approval needs no lock of this kind.** It writes the change's row, which a landing takes for writing too, since it adds a version. So does another author the edits row.
- **Every other write to the ledger takes the first two locks the same way**, so an approval is judged by the grants of its own moment.
- **It costs no round trip**: the locks are the first statement of the call.
- **Measured**, PostgreSQL 18.6, taking a grant away five times while transactions of 2 ms that use it run without a pause:

| At once | Shared row locks | These locks |
|---|---|---|
| 1 | 2 to 8 ms | 1 to 3 ms |
| 4 | 11 to 75 ms; in review 1 s to over 10 s | 2 ms |
| 32 | 71 ms to 16 s; in review over 10 s each time | 2 to 5 ms |

- **Authors are safe because of the edits row.** Another change with the same edits adds an author without raising this change's generation. It raises the count.
- **A hold that has ended refuses the move.** The server goes back to step 3 once by itself, and answers `expired` where that does not help.
- **Anything different at step 4 means judging again.** The objects of the attempt are collected later (ADR 0113).
- **Three round trips where the folders are in memory**, counted by a test. A folder that is not costs what ADR 0113 says: with two servers, one that the other's landing made is not. The gate per process stands (ADR 0039).
- **Batching is not decided.** Measured as above, one transaction for several landings gave 614 a second. The record allows it: each landing is still its own move.

### Work whose base holds something reverted

- **A version is refused where its base holds a landing that was undone since and is not back, and the two touch a path in common.** Merging would silently leave the undone part out. The answer is `conflict`, with those of the paths the caller may read and the landing that was undone. It is judged by what the base holds and not by the change's number, so a new change from an old workspace is caught too.
- **Where no path is in common it lands**, and the answer names the undone landings its base holds, since their edits do not come with it.
- **A version that has landed does not land again.** After a revert the change needs a new version, so an old request cannot bring the work back.

### Answers

| Answer | Meaning | The caller |
|---|---|---|
| moved | done, with the position, and what did not arrive: edits already on `main`, and landings undone since the base | continues |
| missing | a requirement is not met, each named with why (ADR 0116) | meets it |
| conflict | paths that do not merge, or whose base was undone | resolves them |
| changed | the ref, the change, the rules or the permissions moved meanwhile, past the server's retries | asks again |
| expired | the store's hold had ended (ADR 0113). Nothing moved | asks again, which writes the objects again; content the store no longer has is named, and is uploaded again |
| busy | nothing was judged: too many at once, or an outside's answer is too old and cannot be had; when to retry | waits |
| unknown | the outcome was lost, as when a connection breaks | asks again with the same attempt id |

- **An attempt id is unique for each principal, and is written in the transaction of what it did.** A repeat waits for one still running and then gets its outcome. The same id with other content is refused.
- **Only what was done is remembered.** After any other answer the same id is judged afresh.
- **What `moved` survives**, a disk, a server or a region, follows from how PostgreSQL is replicated. An installation states it.

### What today's records become

| Today | In the ledger |
|---|---|
| A landing retried after a lost swap | another carried version of the same change |
| Landing again what was reverted | a new version of the same change |
| A check's result on a commit | a `check` statement; the job stays with checks |
| A proposal | a change with a sealed version. `proposal/<name>` stays as a name for it (ADR 0105) |
| An automatic revert | a `revert` statement naming the move it undoes and why, and a change codehub made; the owner of the undone change is told |
| The bot in a commit's author text | stays in the text (ADR 0101, ADR 0112), and in who |
| An owed-checks entry | nothing: checks follow `main` by position (ADR 0114) |
| The actor of a draft, a run and a deletion | unchanged: they belong to workspaces, checks and the directory |

- **The record is in the bundle** (ADR 0113's `v2`), with bodies.
- **Codehub's commits stay plain Git commits.** A change's number is not written into one.

**What this supersedes**, statement by statement. What is not listed stands.

| ADR | Superseded | Stands |
|---|---|---|
| 0012 | nothing: moving a ref is still a compare-and-swap on that ref alone, and is again apart from creating the commit | All of it |
| 0036 | "Authorisation and the draft read happen once, before the first attempt", for authorisation: it is judged in each attempt | The retry in the server, its bound; the draft is read once |
| 0071 | "It holds no derived data, draft, run, job, check result", for the conclusion of a check, which is now in the record | The rest |
| 0083 | "What is kept", which gains the versions of an open change, as ADR 0113 has built in | The rest: the grace, the marks, the two passes |
| 0101 | nothing: the text stands and the ledger adds fields beside it | All of it |
| 0105 | "authored by the proposer, appended to the log without moving `main`", as the whole of a proposal: it is now a change with a version | The name, the action, who may move it |

### Not yet verified

A prototype of about 1,070 lines ran changes, versions, statements, rules and moves in four ways of working: 15 runs with the server killed 1,063 times, and 1,728 attempts to break a rule, none of which passed. What follows was added after it.

| Promise | What verifies it |
|---|---|
| The record is enough to judge a move again later | A test that replays every move of a run from the record alone and gets the same answer |
| Nothing that a landing rested on changes unseen | A test for each row of step 4 that changes it after step 1 and during step 4: a withdrawal, a grant taken away, another author of the same edits, new rules, a new term. One that keeps 32 landings running and takes a grant away in under a second. One that repeats an attempt while a grant is taken away |
| "In force" needs no order of arrival | A property test that delivers the same statements in every order and gets one answer |
| A takeover is noticed before the first write | A test that promotes a standby. On one server, PostgreSQL 18.6, an ordinary restart kept the timeline and a recovery raised it, readable by a role with no privileges |
| Another program computes the same digests | The vectors above, made by a short script, checked by the code |
| Work session fields are available from the agents in use | The first integration that fills them |
| Three round trips, with statements, rules and locks in them and with the store apart, keep up with 35 landings a second | The landing test of the gate stage: 1,000,000 files, 1 ms to the database, two servers. Step 4 as written here, with its locks, attempt id, term and edits row, was one call of 2.5 ms, 99th percentile 5.1 ms, over 1,000 landings one after another, `fsync` on, a million rows in each large table. It ran alone and read no approver's grant |
| The record grows by 810,000 to 2,340,000 rows a day at the target | A calculation. The scale stage loads one day of it and measures landing beside it |

## Consequences

- Why anything is on `main` can be answered years later without the job that checked it.
- Work keeps its number through rework, carrying and reverts.
- A landing writes more rows than today, in far fewer round trips.
- An approval of one change never waits for a landing of another.
- A reader that wants "everything that happened, in order" does not get it. It gets each ref and each change in order.
- Taking a grant away waits for the landings already in step 4: 2 to 5 ms in the test above. A landing that comes later waits behind it.
- Whoever audits refusals has to keep the server's log.
- The skeleton of a statement cannot be removed. What goes in it has to be harmless: names and digests, no free text. A check's name is there, and is shown by ADR 0112's rule.

## Signs the decision was wrong

- A feature needs the order of two changes or two refs, and works around its absence with times.
- A field of who, of evidence or of a session is found missing after data has been kept.
- Statements of one change are frequent enough that landings are judged again and again because of its generation.
- Personal data or a secret is found in a skeleton.
- An ordinary landing is measured at more than three round trips, or the ledger's transaction is the larger part of its time.
- Nobody fills in work sessions.
