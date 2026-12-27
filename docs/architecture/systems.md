# Systems

The parts codehub is divided into: what each owns, what each may ask of another, what still works when one stops, and when one is moved out. The rules inside a part, its rings and its ports, are `structure.md`'s.

## Current decisions

```mermaid
flowchart TB
  callers["API and ch"]
  subgraph codehub["one program and one database at first"]
    workspaces["Workspaces: unfinished work"]
    ledger["Ledger: what is on main, and why"]
    store["Store: files and commits"]
    checks["Checks: what runs and its results"]
    index["Index: search and history"]
    organisation["Organisation: organisations, people, grants"]
  end
  callers --> workspaces & ledger & store & checks & index & organisation
  workspaces -->|seal| ledger
  workspaces -->|content| store
  ledger -->|confirm| store
  checks -->|conclusion, revert| ledger
  checks -->|content| store
  checks -->|write-back| workspaces
  index -->|moves| ledger
  index -->|content| store
  worker["Background jobs: collection, purge, backup"] --> store & ledger & workspaces & checks & organisation
  organisation -.->|copy of permissions| ledger & store & workspaces & checks & index
```

### The five systems and the organisation system (ADR 0114, ADR 0120)

- **Ledger**: where each ref points and every move of it, changes and versions, statements, the rules in force, the newest copy of permissions. No file content passes through it.
- **Store**: the bytes and the index of Git objects, uploads, collection, and later caches in front.
- **Workspaces**: unfinished work of people and bots.
- **Checks**: plans, jobs, runs, runners, logs and results, the result cache and build caches.
- **Index**: search, history, blame and what depends on what, computed ahead.
- **Organisation**: organisations, repositories' names and settings, principals, teams and grants. It is none of the five: all of them use it, through a copy.
- The registry and the login module stand beside them (`registry.md`, `access.md`).

### Boundaries (ADR 0114)

- An arrow in the figure is a permitted call, through a port the caller declares. A pair without one does not call.
- Each system has a PostgreSQL schema of its own. No foreign key, join or transaction crosses one.
- The ledger is a crate of its own. The others are modules of `app` until they are moved out. A test fails on a reference or on SQL that crosses.
- What crosses is listed in ADR 0114, with how each crossing survives a stop. The main ones are sealing and receiving the copy of permissions.
- **A landing needs the ledger and the store, and nothing else.** The store confirms every object, then the ledger moves `main` by name.

### What works when one stops (ADR 0114)

| Stopped | Landing | Reading a named version | Editing | Checks | Search and history |
|---|---|---|---|---|---|
| Ledger | no | yes, while its grant holds | yes, not sealing | running ones finish | as of the last position |
| Store | no | from caches only | no new content | none start | history already computed; no search |
| Workspaces | what is sealed | yes | no | yes | yes |
| Checks | where no rule asks for one first | yes | yes | no | yes |
| Index | yes | yes | yes | yes, choosing more widely | what is already computed |
| Organisation | yes, on the ledger's own copy | no | no | running ones finish | no |
| An outside decision point | what was just asked, for 60 seconds | the same | the same | running ones finish | the same |

While they share one database, PostgreSQL stopping stops all but cached content.

### Order and time

- **The moves of one ref are in order, and so is what is added to one change** (ADR 0115). Nothing orders two refs or two changes.
- **A term tells one database from the one that took over from it**, and stands on every record (ADR 0115).
- **Every follower reads a ref from the last position it handled**, and may be behind. The index says how far it has read (ADR 0119).
- **An outside's answer is used for 60 seconds at first**, counted from when it was asked. codehub's own grants have no age while all share one database; a landing reads them under a lock that whoever takes one away queues for (ADR 0115, ADR 0117).

### Moving a system out (ADR 0114)

- By a measured signal, one at a time. The calculated load suggests: reading from the store, then checks, workspaces, the index, and the ledger last, divided by repository.
- A distributed SQL store is proposed only after that (ADR 0040).

### Where each is described

- Ledger, store, workspaces and index: `source-control.md`.
- Checks: `source-control.md` for what is declared and when a revert follows, `runner.md` and `execution.md` for how a job runs.
- Organisation: `tenancy.md` and `access.md`.

## Built

- One application, `crates/app`, divided by system (`structure.md`), over the PostgreSQL schema `public` but for the tables below, with the adapters of `adapter-postgres` divided the same way. The ledger's part that `app` still holds is its module `ledger`: the reading of commits and refs, and a landing's rebase and judging.
- The test of the boundaries (ADR 0114): `cargo nextest run -p app -p adapter-postgres -E 'binary(systems)'` fails where a module names a system it may not call, calls another system's use case, or has SQL, in the adapter or in a function of its schema, that names another system's table or schema, unless the crossing is listed with the slice that removes it. Export, backup, import, collection and purge reach the systems ADR 0114 lets them.
- The ledger's crate, `crates/ledger`, and its records in the schema `ledger` (ADR 0114, ADR 0115), and each landing and revert written in one call that moves `main` with its record (ADR 0128; `source-control.md`).
- Checks follow `main` from a position of their own and state each conclusion in the ledger (ADR 0118, ADR 0129; `source-control.md`).
- The numbered history of an organisation's permissions and the lock under which they change, in the schema `organisation` (ADR 0115, ADR 0117; `access.md`).
- The schema `store` with the SHA-256 of each file stored in chunks, the store's first table there (ADR 0114; `source-control.md`).
- The roles of the server binary (`operations.md`), which share PostgreSQL and the object store.

## Decided, not built

- The schemas of the other systems (ADR 0114), and with them the end of the crossings the test lists.
- The ledger's records of seals, checks and proposals, and the feed of them (ADR 0115), rules and parts (ADR 0116), the copy of permissions (ADR 0117), the confirmed revert of ADR 0118, and the index that follows (ADR 0119).
- Caches in front of the store, and passes for many objects (ADR 0114, ADR 0117).

## Rationale

- Five systems over the organisation system, because checkouts, unfinished work and checks grow by resources and amounts the order of `main` never reaches, over scaling one application, five deployments now and three parts: ADR 0114.
- An order for each ref alone, over one record in order for a repository: ADR 0115.
- Rules judged in the ledger, over switches, an expression language and parts that move refs: ADR 0116.
- A copy with a limit, over asking on every request and over grants in a token: ADR 0117.
- Checks outside the landing, and a revert only of a confirmed cause: ADR 0118. An index that decides nothing: ADR 0119.

## Open questions

- **A protocol between the store, its caches and clients.** Recommendation: a request names a repository and a SHA-256 and carries a pass, and every tier answers it alike. It is decided when the first cache is built, since only a measurement says where that is.
- **A notice from an outside that permissions changed** (ADR 0117). Recommendation: a number for each organisation that says only that something changed, since policies do not reduce to a list of grants. It is decided when an outside can send one.
