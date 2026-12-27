# ADR 0128: Until commits have Git names a landing is recorded by their addresses, and codehub records its own acts under an id no principal has

> Status: accepted; that a landing of paths `main` has the same already lands superseded by ADR-0130
> Date: 2026-12-27

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0115 says what a landing writes and in which order. Building it (issue #508) meets five things that ADR 0115 leaves open or takes for granted:

- **Commits have no Git name yet.** Records name a commit `git-sha1:` or `git-sha256:` and its folder `digest-v1:`. Both come with the storage format of ADR 0112 (issue #497). Until then the store knows a commit and a folder by the SHA-256 of codehub's own encoding.
- **The ledger has no copy of the permissions yet** (ADR 0117). A landing has to read again, under the lock, what it was allowed by.
- **Codehub acts by itself**: it reverts what a check failed, and it has to record a move that another server made without a record. Who that was has no principal.
- **The API says nothing of an attempt**, though ADR 0115 gives one an id, and answers such as `expired` and `unknown`.
- **What an attempt's content is** is not said. The commit is made by the server and is another one when `main` has moved in between, so it cannot be the commit.

Alternatives not taken:

- **Recording landings only once commits have Git names.** The order of ADR 0115, which is what keeps a landing whole when a server is killed, would wait for the largest change of the storage format.
- **Computing Git names beside today's encoding.** Two names for one commit before anything reads the second, and each landing would read whole files to hash them.
- **A principal made for codehub at start.** It would be a row that could be given grants and an identity, and another id in every installation.
- **A move that another server made is judged again after the fact.** Nobody judged it then, and a record that says somebody did would be false.
- **The attempt's content is every byte the caller sent and the server made.** A repeat after `main` moved would then be refused as other content, which is the case an attempt id is for.
- **`used` names every grant that covers a path.** The body grows with grants that changed nothing, and the same landing gives other bytes when an unrelated grant is added.

## Decision

### Names until issue #497

- **A record written before commits have Git names holds `sha256:<64 hex>` as both the name and the digest of a commit**: the address of the commit and of its root folder in today's store. It is the only exception to the name formats of ADR 0115.
- **It stays inside the ledger.** No API, no `ch` output and no bundle shows it.
- **Issue #497 removes it.** Once every commit has its Git name no record keeps this form, and the code no longer takes it.
- **The ledger's transaction reads no object.** Where the digest of the edits needs the SHA-256 of a file the store knows only by its chunks, it is computed in step 2.

### Reading permissions until the ledger has a copy

- **Step 4 reads the tables of permissions where they are**, under the lock whoever takes one away also takes. It reads the rows themselves and not only the number of the newest change, since a server of the previous version changes a row without raising the number.
- **It is a crossing of the boundary of ADR 0114 that only reads**, removed by issue #516.

### What codehub does by itself

- **Its principal is `00000000-0000-7000-8000-000000000000`**, the same in every installation. It is a form a UUIDv7 can have and that none is issued with. It is no principal: the database refuses one with it, so it signs in nowhere, is a member of nothing and is given nothing.
- **A move of `main` found without a record is recorded as one move**, from the last recorded place to where `main` is, before the landing that found it and in its transaction. Its `who` is codehub. `rules`, `judge` and `used` are left out, since nobody judged it: the move says only that `main` got there.

### What `used` holds

| Who was allowed by | `used` |
|---|---|
| A grant of their own or of a team | `copy`, and in `grants` the first grant that covers each path, in the order of ADR 0121 |
| The role of an administrator | `copy`, and in `grants` one element with the principal, the action `admin` and an empty `prefix`, never with `team` |
| Nobody: a revert codehub makes by itself | `paths` alone. `judge` is 1 |
| Nothing, since the landing changes no path | No move: such a landing is refused, and a person's move whose `used` names neither a grant nor a question is refused when written |

- **`admin` is no row of a grant.** It says the principal was an administrator of the organisation at that moment. Where the same person also holds grants, the role alone is written, since it is what is asked first.
- **A `used` with neither `copy` nor `questions` means that nobody's permission was used**, and is right only for a revert whose `who` is codehub. In any other move, and in every statement, it is refused when written. A revert a person asked for has that person's permissions.
- **`copy` 0 is the state before the numbers of ADR 0117 began.** An organisation made since has its creation as number 1 and its first administrator as number 2, so 0 is never read there, nor in any organisation where a permission or a role has changed since. The exception is an organisation a server of an earlier version made while one of this version ran beside it: its numbers begin with the first change this version makes there.

**Test vectors.** With 32 bytes of `0x22`:

```
{"copy":9,"grants":[{"action":"admin","prefix":"","principal":"01890a5d-ac96-774b-bcce-b302099a8057"}],"paths":["docs/link","src/run"]}
body-v1:4a0efa4f206f75099cab51ceb8bf5b32972e9f5f43da7d89739f2efe2461c023

{"copy":0,"grants":[{"action":"write","prefix":"src","team":"crew"}],"paths":["src/run"]}
body-v1:2d39dad70a091fdba81cecf9eaeaa72615fd5e47a8fe23516335d02bbaae0a83

{"paths":["src/run"]}
body-v1:39d913da0d713952dcc0fb14d251fd33e8b51f1887c2b0eb0b924b2689567b92
```

### An attempt

- **Its content is the repository, `main`, and the workspace by its name, which opening of the name it is, and the version of it that landed.** A revert codehub makes has no workspace. Its content is the repository, `main` and the landing it undoes, by the position of its move.
- **Asked again for the same opening it answers what it did**, also where more was recorded in the workspace since. That stays in the workspace and does not land. Asked for another opening, another workspace, another repository or, of a revert, another landing to undo, it is refused as other content.
- **One id is for one landing, and new work takes a new one.** The API's description says so, and `ch land` says when the workspace is ahead of the version the answer is about.

### The API and `ch`

- **A landing's request takes `attempt`**, a UUIDv7, optional. The server makes one where it is left out.
- **Its answer gains `position`, `change`, `version` and `attempt`.**
- **A refusal gains `answer`**, one of ADR 0115's words, and `unknown` also `attempt`. The statuses and texts of today stay.

| Answer | Status |
|---|---|
| `conflict`, `changed`, `expired`, an attempt id used for other content | 409 |
| `busy` | 503 with `Retry-After` |
| `unknown` | 503 |

- **A landing that changes no path is refused** with 409, "the draft changes nothing", and no `answer`: it is judged by nothing, so it is not one of ADR 0115's answers. Until now it moved `main` to a commit equal to the one before, and since no path asked for `write`, for whoever could open a workspace. An attempt that landed is answered with what it did before this is asked. A landing whose paths `main` has the same already changes paths, and lands.
- **`conflict` names those of the paths the caller may read.** Where there are others it says that there are, and not which.
- **`ch land` makes one id and asks again with it** where the connection breaks or the answer is `unknown`.

**What this supersedes:** nothing. It settles what ADR 0115 left open, and its `sha256:` form ends with issue #497.

## Consequences

- A landing is whole in the record from the first server that writes one, and the record of what an older server moved beside it says that it is not known who judged it.
- The records made until issue #497 change their names with it, and so their digests, once. None is shown before then.
- An administrator's landing says less than a member's: that they were an administrator, not which grant would have done.
- A caller that uses one attempt id for two landings of one workspace gets the first one's answer twice. The description, and `ch`, are what keep that from being taken for the second.

## Signs the decision was wrong

- A record with a `sha256:` name is found outside the ledger, or is relied on by its digest before issue #497.
- Callers of the API take a repeated answer for a new landing.
- An audit needs to know which grants an administrator held beside the role.
- The interval moves are not rare after every server writes records, so something else moves `main`.
