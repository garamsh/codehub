# ADR 0115: The ledger records changes, statements and moves, and promises an order for each ref alone

> Status: accepted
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
- **A public, append-only log of hashes.** Nothing reads one yet. The digests below are what one would be built from.

## Decision

### Changes and versions

- **A change is one piece of work, with a number** that stays through every rework: unique in its repository, never reused. Numbers may have gaps, and a larger number does not mean later.
- **A version is a commit put forward for a change.** It records:
  - its place among the change's versions, the commit's name and the commit's digest (`digest-v1`, ADR 0112);
  - the digest of what it changes, which stays equal when the same edits are carried to another base;
  - how it was made: sealed from a workspace, carried by the server without a merge, carried with a merge, settled by hand, imported, or made as a revert, with the tool and its version;
  - the version it came from, where there is one;
  - who made it, as below.
- **Sealing** turns a workspace's current content into a version. The store confirms the objects first. The first sealing opens the change. A workspace stays open until it lands or is discarded (ADR 0048, ADR 0075), and seals into one change; the ledger does not assume that.
- **Only the change's owner, or someone the owner names, adds a version to it.** Otherwise anyone could undo an approval by adding one.
- **A version made by the server while landing is a version of the same change.**
- **A change is open until it lands, its owner gives it up, or it is idle as long as a workspace may be** (ADR 0075). A revert opens it again.
- **The store keeps what the versions of an open change reach.** Those that did not land are let go after the grace (ADR 0083) once the change is closed. Their names and digests stay in the record.

### Statements

- **A statement is anything said about recorded work.** It has five parts:

| Part | Holds |
|---|---|
| About | one of: a version, by its commit's name and digest; what a version changes, by that digest; a change; an earlier statement |
| Kind | `check`, `approve`, `request` (land exactly this version on this ref), `withdraw`, `revert`; the list grows, and an unknown kind is kept and fills nothing |
| Content | a conclusion, and a body in the kind's own form |
| Who | the principal who answers for it; the bot that acted, by issuer and subject (ADR 0101); the work session; how the token was proved; the number of the permission copy it was allowed under |
| When | the ledger's time of receipt |

- **A statement is never changed.** It is taken back by a `withdraw` that names it, and only by whoever made it or an administrator. A later result of the same check on the same version names the one it replaces. So "in force" never depends on comparing times.
- **A repeat is not dropped silently.** One with the same attempt id gets the first answer; one without is a new statement.
- **Skeleton and body are apart.** The skeleton is everything but the body, with the body's digest, and is kept as long as the repository. The body can be removed, for a secret or a person's data, and leaves its digest. The digest is taken over the body and a random value kept with the body, so a removed body cannot be guessed from it.
- **A check gives its conclusion and digests only**: its report's, its definition's, its key and its tool image. Logs and per-test results stay with checks.

### Work sessions

- **A work session is one agent's or tool's stretch of work.** Statements and versions name it. It records who asked for it, who else may steer it, the session it was started from, the model and its version, the tool and its version, and the versions of source the server handed out to it.
- **Each field says who vouches for it**: the server saw it, the machine running the agent stated it, or the agent said it of itself.
- **It is optional, and its absence is recorded as absence.** No rule treats a field an agent stated itself as proof.

### Moves

- **Every change of where a ref points is a move**: `main`, a release, `last-green`, a proposal, the rules. A move records:
  - its position on that ref, counted without gaps from 1, and where the ref pointed before and after, by name and digest;
  - the changes that arrive with it, and those that leave;
  - who asked for it and what carried it out, each as in a statement;
  - **the evidence**: the statement that filled each requirement, by its digest;
  - the version of the rules, the number of the permission copy, and the generation of each change it read;
  - the digest of the move before it on the same ref, and its own digest over all of this.
- **The move is the record of the checks it owes** (ADR 0113, ADR 0114).
- **An import records one move**, to the source's newest commit. What came before it is in the commits.
- **The digests make a change to the record visible** to anyone holding a later digest. They do not stop whoever controls the database.
- **Every record names the version of its form.** Its digest is taken over one fixed byte form of the recorded fields.

### The order promised

- **The moves of one ref are in order. Nothing else is.** There is no order between two refs, two changes, or two statements, and no reader may rely on one.
- **A change has a generation**, a counter raised by each version or statement added to it. It says only whether something was added since it was read.
- **A reader follows a ref from the position it last handled.** Whoever needs to learn of new statements gets a feed that delivers each at least once, in no order, naming the change and its generation; the reader then reads the change. The feed is built with its first reader.

### A landing

1. Read, in one round trip: the ref, the change, its statements in force, the rules, the permission copy's number and age, and the grants that apply.
2. Compute the new folders and the commit from the folders in memory, reading from the store those that are not, and judge the rules.
3. The store confirms the new objects in one batch and holds them, for an hour as the ledger counts it (ADR 0113).
4. In one transaction and one round trip, before that time: check that the ref, the generation of each change, the rules and the permission copy are the ones judged; then write the version, the move with its evidence, and the ref.

- **A hold that has ended at step 4 refuses the move.** The server goes back to step 3 once by itself, and answers `expired` where that does not help.
- **Anything different at step 4 means judging again.** Nothing of the attempt is recorded, and its objects are collected later (ADR 0113).
- **Three round trips where the folders are in memory**, counted by a test. A folder that is not costs what ADR 0113 says. The gate per process stands (ADR 0039).
- **Batching is not decided.** Measured as above, one transaction for several landings gave 614 a second. The record allows it: each landing is still its own move.

### Answers

| Answer | Meaning | The caller |
|---|---|---|
| moved | done, with the position | continues |
| missing | a requirement is not met, each named with why (ADR 0116) | meets it |
| conflict | paths that do not merge | resolves them |
| changed | the ref, the change or the rules moved meanwhile, past the server's retries | asks again |
| expired | the store's hold had ended: more than an hour passed between writing the objects and the move (ADR 0113). Nothing moved | asks again, which writes them again; content the store no longer has is named, and is uploaded again |
| busy | nothing was judged: too many at once, or the permission copy is too old; when to retry | waits |
| unknown | the outcome was lost, as when a connection breaks | asks again with the same attempt id |

- **A caller may give an attempt id.** The same id and content gets the first outcome; the same id with other content is refused.

### What today's records become

| Today | In the ledger |
|---|---|
| A landing retried after a lost swap | another carried version of the same change |
| Landing again what was reverted | a new version of the same change. It must be sealed on a base at or after the revert; an older base is refused, since merging it would silently leave out the reverted part |
| A check's result on a commit | a `check` statement; the job stays with checks |
| A proposal | a change with a sealed version. `proposal/<name>` stays as a name for it (ADR 0105) |
| An automatic revert | a `revert` statement naming the move it undoes, and a version codehub made; the reverted change is open again and its owner is told |
| The bot in a commit's author text | stays in the text (ADR 0101, ADR 0112), and in who |
| An owed-checks entry | nothing: checks follow `main` by position (ADR 0114) |
| The actor of a draft, a run and a deletion | unchanged: they belong to workspaces, checks and the directory |

- **The record is in the bundle** (ADR 0113's `v2`): changes, versions, statements, sessions and moves, with bodies.
- **Codehub's commits stay plain Git commits.** A change's number is not written into one.

**What this supersedes**, statement by statement. What is not listed stands.

| ADR | Superseded | Stands |
|---|---|---|
| 0012 | nothing: moving a ref is still a compare-and-swap on that ref alone, and is again apart from creating the commit | All of it |
| 0036 | "Authorisation and the draft read happen once, before the first attempt", for authorisation: it is judged in each attempt | The retry in the server, its bound; the draft is read once |
| 0071 | "It holds no derived data, draft, run, job, check result", for the conclusion of a check, which is now in the record | The rest |
| 0101 | nothing: the text stands and the ledger adds fields beside it | All of it |
| 0105 | "authored by the proposer, appended to the log without moving `main`", as the whole of a proposal: it is now a change with a version | The name, the action, who may move it |

### Not yet verified

A prototype of about 1,070 lines ran changes, versions, statements, rules and moves in four ways of working: 15 runs with the server killed 1,063 times, and 1,728 attempts to break a rule, none of which passed. What follows was added after it.

| Promise | What verifies it |
|---|---|
| The evidence with each move is enough to judge it again later | A test that replays every move of a run from the record alone and gets the same answer |
| The generation catches a statement that arrives while a landing is judged | A test that adds a withdrawal between steps 1 and 4, for each kind |
| Withdrawing by name, and naming what a result replaces, need no order | A property test that delivers the same statements in every order and gets one answer |
| Work session fields are available from the agents in use | The first integration that fills them |
| Three round trips, with statements and rules in them and with the store apart, keep up with 35 landings a second | The landing test of the gate stage: 1,000,000 files, 1 ms to the database |
| The record grows by 810,000 to 2,340,000 rows a day at the target | A calculation. The scale stage loads one day of it and measures landing beside it |

## Consequences

- Why anything is on `main` can be answered years later without the job that checked it.
- Work keeps its number through rework, carrying and reverts.
- A landing writes more rows than today, in far fewer round trips.
- An approval of one change never waits for a landing of another.
- A reader that wants "everything that happened, in order" does not get it. It gets each ref in order.
- The skeleton of a statement cannot be removed. What goes in it has to be harmless: names and digests, no free text.

## Signs the decision was wrong

- A feature needs the order of two changes or two refs, and works around its absence with times.
- A field of who, of evidence or of a session is found missing after data has been kept.
- Statements of one change are frequent enough that landings are judged again and again because of its generation.
- Personal data or a secret is found in a skeleton.
- An ordinary landing is measured at more than three round trips, or the ledger's transaction is the larger part of its time.
- Nobody fills in work sessions.
