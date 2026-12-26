# ADR 0117: Permissions are judged on a numbered copy with a time limit, and reads at the store on a short pass

> Status: accepted; the name `directory` superseded by ADR-0120
> Date: 2026-12-23

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

Every request asks the decision point, and nothing is remembered (ADR 0030, ADR 0033). In external mode that makes an outside service part of every read and every landing: when it stops, codehub stops, and at the target of issue #499 it would answer for every one of 2,894 checkouts a second at the peak. It is also an answer that cannot be shown later: the record of a landing cannot say what it was allowed under.

ADR 0030 did not take caching because "A revocation then takes effect late, by a delay the core does not bound." It also named the opposite as a sign it was wrong: "operators ask for a bounded cache". The bound is what this ADR sets.

What an outside decision point can give depends on what it speaks:

- **AuthZEN 1.0** (https://openid.net/specs/authorization-api-1_0.html) answers whether a subject may take an action on a resource, and in its Search APIs which subjects, resources or actions are allowed. It has no way to send changes. garam is used this way today.
- **garam judges by policies**: allows and denies, with conditions on the path. They cannot all be written out as a list of grants, and it does not plan to send one.

Alternatives not taken:

- **Keep asking every time.** The outside's failure stays ours.
- **Remember answers with no stated limit.** That is the cache ADR 0030 refused.
- **Put the grants in a token for each caller.** A path permission can be a long list, and a token cannot be taken back.
- **Take in a whole directory by SCIM.** ADR 0066 dropped it, and grants, not people, are what is missing.
- **Have the outside send its grants.** The only one in use judges by policies, which do not reduce to a list.

## Decision

### The copy

- **The directory gives out a numbered copy of permissions, and each system that decides keeps its own.** It holds, for an organisation: principals, teams and their members, grants with their path prefix, which repositories are public, which are deleted, and the narrowings of bots. The number rises with every change, and **the directory keeps what each number changed, by whom and when**, so a number can be read years later.
- **The ledger judges a move only by the newest copy it has**, and records what it used with the move (ADR 0115). The transaction that moves the ref takes the organisation's permission lock before it reads them again, and whoever changes a permission takes the same lock alone (ADR 0115). So a change that arrives meanwhile either waits a few milliseconds or makes the landing judge again. An outside's answers need no lock: they are read again there, and their promise is the limit.
- **The ledger's copy is in its own tables.** For reading, a process may keep an outside's answers in memory, under the same limits. codehub's own grants are read from the database each time.

### How it is filled

| Source | What the copy is | How it is refreshed |
|---|---|---|
| codehub's own grants | The grants themselves | Each change makes a new number and is handed to the systems. The call that takes a grant away is answered when the ledger has the new copy |
| An outside asked by AuthZEN, garam today | The answers received, with the time each was asked | Asked again in the background once half its limit is gone, while it is in use; asked at once where there is none |

- **codehub's own copy has no age while all share one database.** It is handed over in the call, so it is never behind. An age comes with the first system that is moved to another database.
- **An answer's age counts from when the question was sent**, by the database's clock. The outside may have judged it at any moment after that.
- **An answer is kept for the whole question**: the principal, the action, the resource and everything in the context, which is the path and the bot. Another path can have another answer, so an answer is never stretched over one.
- **So a landing on paths nobody asked about lately always asks the outside.** What is kept helps the same caller on the same paths. A landing may ask nearly as much as today.
- **A place, and no code: a notice.** An outside could tell that an organisation's permissions changed, with a number for that organisation. codehub would drop the answers it holds for it and ask again, so access taken away would stop sooner than the limit. It gets a port when an outside sends one.
- **An approval counted in a landing asks for its approver too**, so a landing under review asks the outside about more than one person.
- **An allow and a deny are kept alike.** What codehub cannot tell apart from a failure is not kept.
- **Batch questions stand** (ADR 0038, ADR 0041), as the way the second row is filled.

### Limits

| What | Limit at first | Past it |
|---|---|---|
| An outside's answer, for moving a ref | 60 seconds | The outside is asked; where it fails, the landing is answered `busy`. Nothing moves |
| An outside's answer, for reading, listing and editing | 60 seconds | The outside is asked; where it fails, the request fails as ADR 0033 says |
| A pass for one object, today's presigned URL | 15 minutes, as now (ADR 0023) | The client asks for another |
| A bot's token | 600 seconds, as now (ADR 0102) | A new exchange |

- **The longest a permission taken away can still work:**

| Action | codehub's own grants | An outside |
|---|---|---|
| Landing | none once the call is answered | 60 seconds |
| Reading a listing or a small file through the API | none once the call is answered | 60 seconds |
| Downloading an object by a pass already given | 15 minutes | 16 minutes |

- **The outside's column counts from when its policy service has the change.** How long a change of role or team takes to reach garam's policy service is garam's, and comes on top.
- **The pass's lifetime goes to 5 minutes once `ch` and the job agent ask for a new one by themselves** when one has expired. Opening a large view can take longer than that. The last row is then 6 minutes.
- **The limits are an operator's settings, with a highest value of 5 minutes for moving a ref.** We will run with 60 seconds.

### Passes

- **A pass lets its holder take named content from the store, or a cache in front of it, without a question to the directory.** It is signed, short, names what it covers and cannot be used to write.
- **In the first shape a pass covers one object.** It is given only for a path the caller may read, so ADR 0112's rule holds and a cache needs to know no paths.
- **A pass for many objects comes with the cache layer**, and only for a caller who may read the whole repository. A cache cannot tell which folder a piece of content is in, so a caller who may read part of a repository keeps getting one pass for each object. Content nobody has landed is answered under such a pass as missing.

### Bots

- **ADR 0102 stands whole and is built first** (issue #474). Its checks of the token, its proof and its scope are made on every call and never remembered.
- **A bot is judged as its owner, narrowed by its scope and its narrowing.** An answer kept from an outside is kept for that bot and owner together, since `context.actor` can change it.
- **A request to land made by a bot** (ADR 0116) asks `write` within its scope when it is made, and the scope is written into it. When it is carried out it is judged by three things together: what the owner may do now, the scope written then, and the bot's narrowing now.
- **A bot switched off at its issuer keeps the requests it made** until they end, a day at most, or are withdrawn; codehub is not told of the switch. Narrowing the bot in codehub stops them at once.

**What this supersedes**, statement by statement. What is not listed stands.

| ADR | Superseded | Stands |
|---|---|---|
| 0030 | "with no caching" | The external mode, the adapter, no members or grants administered in it |
| 0033 | "and no decision is cached" | A failure allows nothing; where no answer within its limit is held, it fails the request as a server error |
| 0006 | nothing further: the decision point still says what is allowed | |
| 0066 | nothing: a notice that something changed carries no grant and no person | All of it |
| 0067 | nothing: a deny in the copy deletes nothing | All of it |

### Not yet verified

No part of this has been run.

| Promise | What verifies it |
|---|---|
| A grant taken away stops a landing being judged at that moment | A test that takes it away between judging and moving |
| After the outside stops, a landing asked about within 60 seconds goes on, one on new paths is answered `busy`, and after 60 seconds all are | A test with a decision point that is switched off, for each limit |
| A bot's request never does more than its scope | A test for each of the three: the owner's grant taken away, a scope of `repo.propose` only, the bot narrowed after it asked |
| Answers are asked again early enough that a busy caller never waits | The external scenario of `loadtest/`, with the questions counted |
| A partial reader gets no byte outside its paths | ADR 0112's table of leaks, run against the pass |
| How many questions keeping answers saves | The same scenario, for reads and for landings apart |

## Consequences

- When garam stops, codehub goes on for up to a minute, for the callers and paths just asked about. A landing on other paths stops at once.
- Someone whose access is taken away outside can land for up to a minute more. Today it is at once.
- Every landing can show what it was allowed under.
- The number of questions to the outside falls for reads with how often the same ones are asked, and little for landings.
- Each system holds a copy to keep fresh, which is one more thing to watch: the age of the oldest answer in use is a metric.

## Signs the decision was wrong

- Something is landed or read after the longest time in the table.
- Landings are often answered `busy` for age while the outside is well.
- Most questions are asked once only, so the copy of answers saves nothing.
- An outside's answer turns out to depend on something that was not in the question, such as the hour or an address.
- Someone who answers for access asks for less than a minute.
