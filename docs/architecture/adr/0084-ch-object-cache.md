# ADR 0084: `ch` keeps a bounded object cache by address and lays out a view by copying from it

> Status: accepted
> Date: 2026-12-05

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0048 lays out a view by downloading every file of its base, and decides nothing about a cache: opening a second view of the same repository downloads every file again. ADR 0003 lets a client keep at most a bounded cache of objects. ADR 0051 gives the runner an object cache by address and rejects hard links from it into a job's directory, because a command writing a file in place would change the cached copy. A lazy view, fetching on first read, is a separate open question with its own trigger (`interfaces.md`, issue #333). How a client lays out a working copy from cached objects was left open in `source-control.md` and is settled here for the long-term final form (issue #336).

Alternatives not taken:

- **No cache.** Every `ch open` downloads the whole base again, and agents open a view per task.
- **A cache per repository or per view.** Objects are addressed by content, and an address names the same bytes in every repository.
- **Hard links into the view.** An editor or tool writing in place would corrupt the cache under a correct address (ADR 0051's reason).
- **An unbounded cache.** It grows with every base ever opened.

## Decision

- `ch` keeps one object cache per user, in `$XDG_CACHE_HOME/ch/objects/`, one file per object named by its address's hex digest.
- An object enters the cache only when its bytes hash to its address, and is written to a temporary file and renamed into place, so a reader never sees a partial object. Uploaded content enters it as well as downloaded content, chunks and chunk lists included (ADR 0082).
- The cache is bounded by `CH_CACHE_MAX_BYTES`, 4 GiB by default; when a write takes it over the bound, the least recently used objects are removed until it is under. `0` turns the cache off.
- `ch open` lays out the view by copying each file from the cache, by reflink where the filesystem offers one, and downloads only the objects the cache lacks. A chunked file is assembled from its chunks.
- The cache is not state (ADR 0025, ADR 0048): removing it changes nothing but speed, and no command reads a cached object without its address from the server.

## Consequences

- Opening a view of a base close to one opened before downloads only what changed.
- The user's cache holds objects of every repository the user opened. Reading one still needs its address, which comes only from a listing the server authorised.
- A view is independent of the cache: editing a file in it does not touch the cached copy.
- The lazy view of #333 reads through the same cache.

## Signs the decision was wrong

- The default bound evicts a repository's base between two views of it, on repositories agents actually open.
- Copying a large base from the cache still dominates `ch open`, and hard links or a shared read-only layer are asked for.
- Two `ch` processes writing the cache at once corrupt it or evict each other's objects mid-copy.
