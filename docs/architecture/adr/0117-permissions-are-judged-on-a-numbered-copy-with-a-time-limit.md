# ADR 0117: Permissions are judged on a numbered copy with a time limit, and reads at the store on a short pass

> Status: accepted
> Date: 2026-12-23

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

Every request asks the decision point, and nothing is remembered (ADR 0030, ADR 0033). In external mode that makes an outside service part of every read and every landing: when it stops, codehub stops, and at the target of issue #499 it would answer for every one of 2,894 checkouts a second at the peak. It is also an answer that cannot be shown later: the record of a landing cannot say what it was allowed under.

ADR 0030 did not take caching because "A revocation then takes effect late, by a delay the core does not bound." It also named the opposite as a sign it was wrong: "operators ask for a bounded cache". The bound is what this ADR sets.

What an outside decision point can give depends on what it speaks:

- **AuthZEN 1.0** (https://openid.net/specs/authorization-api-1_0.html) answers whether a subject may take an action on a resource, and in its Search APIs which subjects, resources or actions are allowed. It has no way to send changes. garam is used this way today.
- **A decision point that sends its grants** would let codehub judge what was never asked before. None does so today.

Alternatives not taken:

- **Keep asking every time.** The outside's failure stays ours.
- **Remember answers with no stated limit.** That is the cache ADR 0030 refused.
- **Put the grants in a token for each caller.** A path permission can be a long list, and a token cannot be taken back.
- **Take in a whole directory by SCIM.** ADR 0066 dropped it, and grants, not people, are what is missing.

## Decision

### The copy

- **The directory gives out a numbered copy of permissions, and each system that decides keeps its own.** It holds, for an organisation: principals, teams and their members, grants with their path prefix, which repositories are public, and the narrowings of bots. The number rises with every change.
- **The ledger judges a move only by the newest copy it has**, and records the copy's number with the move (ADR 0115). The transaction that moves the ref checks that what the judgment used is still the newest: the number for grants, and for answers each answer used. So a change that arrives while a landing is judged is not missed.
- **A copy has an age**, counted from when its source last confirmed it, by the database's clock.
- **The ledger's copy is in its own tables.** For reading, a process may keep an outside's answers in memory, under the same limits. codehub's own grants are read from the database each time.

### How it is filled

| Source | What the copy is | How it is refreshed |
|---|---|---|
| codehub's own grants | The grants themselves | Each change makes a new number and is handed to the systems. The call that takes a grant away is answered when the ledger has the new copy, or says by when it will |
| An outside that only answers AuthZEN, garam today | The answers received, each for one principal, bot, action and resource, with its time | Asked again in the background once half its limit is gone, while it is in use; asked at once where there is none |
| An outside that sends its grants | The grants, under the outside's own number | As it sends them, and confirmed at least every half limit |

- **An answer that was never asked for is not there when the outside stops.** Full independence needs the third row. It gets a port when an outside can use it; until then it is a place and not code.
- **Where the outside judges by policies and not by grants**, it has to send what they come to. A policy that depends on the time or the network address cannot be copied, and stays an answer with a limit.
- **An allow and a deny are kept alike.** What codehub cannot tell apart from a failure is not kept.
- **Batch questions stand** (ADR 0038, ADR 0041), as the way the second row is filled.

### Limits

| What | Limit at first | Past it |
|---|---|---|
| Moving a ref | 60 seconds since the copy was confirmed | The landing is answered `busy`. Nothing moves |
| Reading, listing, editing | 60 seconds | The outside is asked; where it fails, the request fails as ADR 0033 says |
| A pass for one object, today's presigned URL | 15 minutes, as now (ADR 0023) | The client asks for another |
| A bot's token | 600 seconds, as now (ADR 0102) | A new exchange |

- **The longest a permission taken away can still work:**

| Action | codehub's own grants | An outside that only answers |
|---|---|---|
| Landing | none once the call is answered | 60 seconds |
| Reading a listing or a small file through the API | none once the call is answered | 60 seconds |
| Downloading an object by a pass already given | 15 minutes | 16 minutes |

- **The pass's lifetime goes to 5 minutes once `ch` and the job agent ask for a new one by themselves** when one has expired. Opening a large view can take longer than that.
- **The limits are an operator's settings, with a highest value of 5 minutes for moving a ref.**

### Passes

- **A pass lets its holder take named content from the store, or a cache in front of it, without a question to the directory.** It is signed, short, names what it covers and cannot be used to write.
- **In the first shape a pass covers one object.** It is given only for a path the caller may read, so ADR 0112's rule holds and a cache needs to know no paths.
- **A pass for many objects comes with the cache layer**, and only for a caller who may read the whole repository. A cache cannot tell which folder a piece of content is in, so a caller who may read part of a repository keeps getting one pass for each object. Content nobody has landed is answered under such a pass as missing.

### Bots

- **ADR 0102 stands whole and is built first** (issue #474). Its checks of the token, its proof and its scope are made on every call and never remembered.
- **A bot is judged as its owner, narrowed by its scope and its narrowing.** An answer kept from an outside is kept for that bot and owner together, since `context.actor` can change it.
- **A request to land made by a bot** (ADR 0116) is judged for the owner when it is carried out. A bot switched off at its issuer keeps the requests it made until they end or are withdrawn; codehub is not told of the switch.

**What this supersedes**, statement by statement. What is not listed stands.

| ADR | Superseded | Stands |
|---|---|---|
| 0030 | "with no caching" | The external mode, the adapter, no members or grants administered in it |
| 0033 | "and no decision is cached" | A failure allows nothing; where no answer within its limit is held, it fails the request as a server error |
| 0006 | nothing further: the decision point still says what is allowed | |
| 0066 | nothing yet. The third row, when built, narrows "The core receives no provisioning" for grants, and not for people | All of it |
| 0067 | nothing: a deny in the copy deletes nothing | All of it |

### Not yet verified

No part of this has been run.

| Promise | What verifies it |
|---|---|
| A grant taken away stops a landing being judged at that moment | A test that takes it away between judging and moving |
| Landing goes on for 60 seconds after the outside stops, and then stops | A test with a decision point that is switched off, for each limit |
| Answers are asked again early enough that a busy caller never waits | The external scenario of `loadtest/`, with the questions counted |
| A partial reader gets no byte outside its paths | ADR 0112's table of leaks, run against the pass |
| 60 seconds is acceptable to those who answer for access | The lead, and garam's |

## Consequences

- codehub goes on for a minute when garam stops, and longer only when garam sends its grants.
- Someone whose access is taken away outside can land for up to a minute more. Today it is at once.
- Every landing can show what it was allowed under.
- The number of questions to the outside falls with how often the same ones are asked.
- Each system holds a copy to keep fresh, which is one more thing to watch: its age is a metric.

## Signs the decision was wrong

- Something is landed or read after the longest time in the table.
- Landings are often answered `busy` for age while the outside is well.
- Most questions are asked once only, so the copy of answers saves nothing.
- The outside's policies cannot be brought to grants, and the third row is never used.
- Someone who answers for access asks for less than a minute.
