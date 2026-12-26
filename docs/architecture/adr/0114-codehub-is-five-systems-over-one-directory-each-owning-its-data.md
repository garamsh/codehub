# ADR 0114: codehub is five systems over one directory, each owning its data, and starts as one program on one database

> Status: accepted; the name `directory` and the schema name `directory` superseded by ADR-0120
> Date: 2026-12-23

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

codehub is built as one application over one PostgreSQL schema (ADR 0014, ADR 0022). Its parts will not grow together. Issue #499 sets the target at 30,000 landings and 25,000,000 checkouts a day, and ten times that. Those two figures are what Anthropic reports of its own repository (https://www.anthropic.com/engineering/redesigning-source-control).

The load that follows, **calculated and not measured**, with a peak taken as ten times the mean. The bandwidth row is a mean, as it says:

| Load | At the target, peak | At ten times it, peak |
|---|---|---|
| Landings | 3.5 a second | 35 a second |
| Checkouts | 2,894 a second | 28,935 a second |
| **Mean** bytes a regional cache serves, when 99 % is found on the machine (25 GB a checkout) | 72 GB/s | 723 GB/s |
| Saves of unfinished work | 2,430 a second | 24,300 a second |
| Records of who said what | 271 a second | 2,708 a second |
| Machines running every check on every landing, four cores each | 1,000 to 4,800 | 10,000 to 48,000 |

So checkouts, unfinished work and checks each grow by an amount the order of `main` never reaches, and by different resources: bandwidth, small writes, machines. If they share tables and transactions they can only be scaled, and can only fail, together.

What crosses today: foreign keys run from `jobs` and `revert_reservations` to `changesets`, and from drafts, runs, caches and derived rows to `repositories` and `principals`; the move of `main` writes the checks it owes in its own transaction (ADR 0076).

Alternatives not taken:

- **Leave one application and scale the database.** ADR 0040 allows it, but every part then waits for the largest one.
- **Deploy five services now.** Five deployments, five failure modes and calls over a network, for load that no installation has.
- **Three parts: directory, repository record, workspaces.** Checks and the index would sit with the order of `main`, though neither is needed to land and both cost far more than landing.
- **Boundaries by review alone.** The foreign keys above came in one at a time, each reasonable.

## Decision

### The systems

| System | Owns | Does not hold |
|---|---|---|
| **Ledger** | where each ref points and every move of it, changes and their versions, statements, work sessions, the rules in force, its copy of permissions (ADR 0115, 0116, 0117) | file content, logs, per-test results |
| **Store** | the bytes and the index of files, folders, commits and tags, uploads, what is held and what is collected (ADR 0112, 0113), and later the caches in front of it | which commit is current |
| **Workspaces** | unfinished work: drafts, their changes, versions and preconditions (ADR 0048, 0103) | anything another person can see before it is sealed |
| **Checks** | plans, jobs, runs, runners, logs, per-test results, the result cache, build caches (ADR 0118) | whether a landing is allowed |
| **Index** | search, history, blame and what depends on what, all computed ahead (ADR 0119) | anything that cannot be rebuilt |

- **The directory is none of the five. It is a small part they all use.** It owns organisations, repositories' names, ids and settings, principals and their identities, teams, members, grants, bots' narrowings, the installation's own id, the allowance of the rate limit, when each repository is next backed up, and later an organisation's own rules.
  - It is apart from the ledger because it spans repositories, and the ledger is to be divided by repository.
  - It changes seldom and is read on every request, so the others read a copy (ADR 0117), never its tables on the way to a landing.
- **The registry and the login module stay beside the five** (ADR 0097, ADR 0108). They use the directory and the object store, and none of the five calls them.

### Who may call whom

A call is made through a port the caller declares. A pair not listed does not call.

| Caller | May call | For |
|---|---|---|
| Ledger | Store | confirming that a commit and all it needs is stored |
| Store | none | it is given what is held, below |
| Workspaces | Store, Ledger | content; the base, and sealing |
| Checks | Ledger, Store, Workspaces | the moves of `main`, giving a conclusion, asking for a revert; content; a run's files and its write-back |
| Index | Ledger, Store | the moves of refs; content |
| Directory | none | it is read, and gives out its copy |

- **Every system may read the directory's copy.**
- **The API and `ch` call every system**, and compose an answer from several. So do the background jobs of the `worker` role that span systems: collection, purge, backup.

### What crosses, and how

The two crossings meant to exist are **sealing** and **receiving the copy of permissions**. There are others. Each is listed here, and one not listed is a defect.

| Crossing | How it stays apart |
|---|---|
| Sealing: workspace to store to ledger | The store confirms and holds first, then the ledger records a version by name before the hold ends (ADR 0113). A stop between them leaves stored objects that nothing names, which are collected |
| Permissions: directory to every system | Numbered copies with a time limit (ADR 0117) |
| A landing's checks | The move is the record of the checks it owes, as ADR 0113 asks. Checks read the moves from the last position they handled, and no other row is written for them |
| A check's conclusion | A statement to the ledger, repeated safely by its attempt id |
| A revert | Checks ask the ledger for a landing like any other caller |
| Closing a workspace that landed | Workspaces close it when told, or when they read the move, **and only where it is still at the version that landed**, as today. Work saved after that stays open, on a base that has landed |
| A run's write-back | A call to workspaces at the version the run started from, as today (ADR 0051) |
| Collection | A job of the `worker` asks each system which names it holds, workspaces first, then checks, then the ledger (ADR 0113), and hands them to the store, which marks, waits and removes (ADR 0083). The store asks no one. A system that does not answer stops the collection, not the others |
| Deleting a repository | The directory hides it; each system then closes the repository to writes, removes its data and looks once more after an hour, as the store does (ADR 0113), since no foreign key refuses a row written late; the name is freed last (ADR 0072) |
| Export, backup and import | A reader of the ledger at one position and of the store. An import writes the store, then the ledger |
| Events for the outside | Written by the ledger or the directory in the transaction of the change they tell (ADR 0044, ADR 0099) |

### Keeping the boundary on one database

- **One PostgreSQL schema per system**: `ledger`, `store`, `workspaces`, `checks`, `index`, `directory`, beside `registry` and `login`. All organisations share them, with a repository's id on each row, as ADR 0022 says.
- **No foreign key, join or transaction crosses a schema.** An id from another system is a plain value. What a foreign key removed by cascade is removed by the crossing above.
- **A statement names its schema.** Nothing relies on a session's search path, which a transaction pooler does not keep (ADR 0054).
- **The backup schedule keeps its row when its repository is purged**, as today, and no longer joins the repositories: the backup job asks the directory which exist.
- **ADR 0113 sets this for the store and the ledger.** Here it holds for all.
- **A new table goes into its system's schema from now on.** The existing ones move in the one migration that replaces the storage format, which already breaks with the server before it.

### Keeping the boundary in the code

- **The ledger is a crate of its own, `ledger`**: its domain, its use cases and its ports. It names no other system's crate, so the compiler shows that a landing needs only what the ledger's ports ask for.
- **The others are modules of `app`**, one per system at the level ADR 0014's rings are divided by today. A module becomes a crate when its system is moved out, or when its code is rewritten.
- **A test in the repository fails** where a module of one system names another's except through a port it may call, and where SQL in one system's adapter names another's schema. It carries a violation of each kind that it must catch.

### What works when something stops

| Stopped | Still works | Does not |
|---|---|---|
| Ledger | reading a commit already known by name while its grant holds; editing; running checks, which keep their conclusions until it is back; search, as of its last position | landing, sealing, approving, learning where `main` is |
| Store | refs, the record of who did what, history and blame already computed | landing, sealing, new reads of content not in a cache, starting a check, and the first search, which reads the files (ADR 0119) |
| Workspaces | landing what is sealed, reading, checks | editing, sealing |
| Checks | landing, wherever the rules ask for no check before it; everything else | new conclusions; a landing whose rule needs one waits; `last-green` stays |
| Index | landing; everything by name | search, history and blame that are not computed yet. Affected checks are chosen more widely (ADR 0118) |
| Directory | landing, which the ledger judges on its own copy | reading and editing at once, since codehub's own grants are read from it each time (ADR 0117); changing members and grants |
| An outside decision point | what the same caller asked for on the same paths within the last 60 seconds (ADR 0117) | everything else at once, a landing on other paths included |

- **With one database, PostgreSQL stopping stops all but cached content.** The table says what the boundaries give when a system's own part fails, and what separation gives later. Tests fail one system's adapters at a time and assert its row.

### When a system is moved out, and in what order

A system moves when its own signal is measured and the cheaper step before it is taken. The order below is what the calculated load suggests; a measurement changes it.

| Order | System | Signal | First step |
|---|---|---|---|
| 1 | Store, for reading | Serving content is the larger part of a checkout's time, or the object store's bandwidth is above 70 % of its limit for 15 minutes | A cache in each region, then on each machine |
| 2 | Checks | Its schema makes the most writes on the primary when ADR 0040's condition 1 holds | A database of its own |
| 3 | Workspaces | The same | The same, then divided by workspace |
| 4 | Index | Building it lags by more than its limit (ADR 0119), or slows the primary | The same |
| 5 | Ledger | It alone still meets ADR 0040's condition 1 | Repositories divided over databases |

- **ADR 0040's conditions gain one**: a distributed SQL store is proposed only after the systems above have databases of their own and repositories are divided.

**What this supersedes**, statement by statement. What is not listed stands.

| ADR | Superseded | Stands |
|---|---|---|
| 0022 | "in one schema shared by all organisations", now one schema per system; ADR 0113 has done so for the store | Shared by all organisations, the repository identifier on every row, forward-only migrations |
| 0040 | nothing; "The cheaper steps are taken" gains the step above | All of it |
| 0052 | nothing: "the roles talk to each other only through PostgreSQL and the object store" holds until a system is moved out | All of it |
| 0076 | "writes, in the same transaction, an owed-checks entry", and the entry's delivery and grace | Queuing is idempotent; every landing's checks are planned whoever stops |

### Not yet verified

| Promise | What verifies it |
|---|---|
| Each row of the table of what works | Tests that fail one system's adapters and run the API's main paths |
| A landing that confirms in the store and then moves in the ledger is as fast as one transaction, which is what was measured (ADR 0115) | The landing test of the gate stage, with 1 ms to the database |
| The load figures | They are a calculation. The scale stage measures the parts one machine can |

## Consequences

- A landing can be shown, by the compiler and by a test, to need the ledger and the store only.
- What a foreign key guaranteed is now guaranteed by a crossing that can lag. A row can name a repository that is being deleted, and each system has to treat it as absent.
- Reports that joined across parts are composed in the API.
- Moving a system out is moving a schema and changing an adapter, not untangling transactions.
- There is one more crate, and the module names under `app` change from concerns to systems.

## Signs the decision was wrong

- A new feature needs a crossing that is not in the table more than once or twice.
- Two systems are always changed together.
- Landing is slower because it confirms in one place and moves in another, by more than one round trip to the database.
- Rows left behind by a missing cascade are found in operation.
- The first system that has to move out is not one of the first two listed.
