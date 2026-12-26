# ADR 0119: The index is computed ahead, states how far it has read, and decides no landing

> Status: accepted
> Date: 2026-12-23

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

Some questions are answered from much more than was asked for: which lines did this version introduce, where is this name used, what depends on this file. codehub computes history when a commit lands, in the landing's own steps, and blame when asked (ADR 0011, ADR 0081). ADR 0113 moves the versions of files and blame out of the landing, to an index that may be late. This ADR says what else that index holds, and what its answers have to say. Agents that work without a copy of the repository will ask such questions all the time.

Computing them in the landing makes landing slower and dependent on them. Computing them afterwards means an answer can be behind `main`. Both are acceptable only if a reader can tell, and if nothing that must be right rests on it.

Two uses in the landing today look like the index's and are not: whether a base is on `main`, read from a skip list; and what `main` changed since that base.

Alternatives not taken:

- **Compute everything in the landing.** Each new kind of question would slow every landing.
- **Answer late and say nothing.** An agent then acts on an answer about a version it is not looking at.
- **A search engine as a service from the start.** One more thing to run, for repositories where reading the files is fast enough.

## Decision

- **The index owns search over content, a path's history, blame, and what depends on what.** A commit's skip pointer is the store's (ADR 0113), since it follows from the commit alone. Everything in it can be computed again from the ledger's moves and the store. Losing it loses no data, and it is in no bundle.
- **It follows refs by position** (ADR 0114), in the background, and never inside a landing.
- **No landing, check plan or permission is decided from it.** The two uses above are answered by the store: whether a base is on `main` by the skip pointers, and what changed since by comparing folders.
- **An answer about a version named by the caller is right or is not there.** A version never changes, so its history and blame do not go stale. Where they are not computed yet, the answer says so, or they are computed at once as blame is today.
- **An answer about a ref says how far it has read**: the ref, the position and the commit it speaks of.
- **A caller may ask for at least a position**, such as that of its own landing. The index waits up to a limit, 10 seconds at first, and then answers `behind` with the position it has.
- **It shows only what the caller may read.** Each result carries its paths and is left out with no trace where one is not readable (ADR 0064), and so are counts.
- **The first search reads the files of the named version** under a path prefix, with a literal or a regular expression that runs in linear time, up to a limit of bytes, and says where to continue. It needs no index and is always right. An index of content takes its place behind the same route when a measurement asks for one.
- **It needs the store.** Where the store has stopped, the first search has too (ADR 0114).

**What this supersedes:** nothing. It adds to ADR 0011's one mechanism of derivation, ADR 0081's history and blame, and ADR 0113's index.

### Not yet verified

| Promise | What verifies it |
|---|---|
| A landing needs nothing from the index | A test that lands with the index's adapters failing |
| Rebuilding gives what following gave | A test that drops the schema, rebuilds it and compares every answer |
| It keeps up at the target | The scale stage: 3.5 landings a second with history followed, and how far behind it falls |
| Reading files is a fast enough search for our repositories | The slice that builds it, on our largest repository |

## Consequences

- Landing no longer grows with each question codehub learns to answer.
- Right after a landing, `log` on `main` may be a moment behind, and says so.
- Clients have to show or use the position they are given.
- Another way to search can be put in without a change to the route.

## Signs the decision was wrong

- Agents ignore the position and act on answers that were behind.
- Most callers ask for at least a position, so everyone waits as if it were computed in the landing.
- The index is more than 10 seconds behind for minutes at the target's load.
- Search by reading files is the larger part of the store's reads.
