# ADR 0116: The ledger judges each move by the repository's rules, and parts only ask

> Status: accepted
> Date: 2026-12-23

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

Today there is one way of working, written into the code: whoever may write lands, checks run afterwards, and a failure is reverted (ADR 0035). Repositories differ. A small library wants review, a team of bots wants to land first and check after, a regulated product wants two people and a check that its authors cannot change. ADR 0035 names the last as a sign it was wrong: "Teams want checks the code under test must not change, such as a required security scan, which configuration in the repository cannot enforce."

A prototype of the record and of rules over it ran four ways of working without a change to its core: landing first, a queue, review, and a regulated one. Two more were added by someone else. That author tried 43 attacks; 41 were refused at once and all 43 after the terms were made exact. Reviewers then found further ways through, listed below, which no build closes yet.

Alternatives not taken:

- **A switch for each habit**: "require review", "require checks". Each switch is a case in the landing, and their combinations are nobody's.
- **Rules as a program or an expression language.** In the prototype an expression could say only yes or no, so an agent could not tell a check that had not run from one that failed. Expressions were also easy to get plausibly wrong: one that asked whether a passing result exists let a check through that had failed once. It can be added later for what the form below cannot say.
- **Parts that move refs themselves**, as a queue service usually does. Every part would then have to be trusted with `main`.
- **Rules in `main`'s own tree.** A landing would change the rules it is judged by.

## Decision

### Who decides

- **The ledger decides every move of every ref, by the rules in force**, within the landing's own steps (ADR 0115). Rules add to permission and never replace it: landing still asks `write` on every changed path (ADR 0021).
- **A failure to judge is a refusal.** So is a kind of requirement the server does not know.

### The rules ref

- **A repository's rules are the file `rules.toml` in the commit its ref `rules` points at.** The ref has a line of its own, apart from `main`. It is changed like `main`, by a version and a move.
- **Changing it takes the organisation's `admin` role**, and whatever the rules themselves ask of `rules`.
- **`.codehub/checks.toml` stays in the tree it checks** (ADR 0035, ADR 0049): it says how a check runs. The rules say which checks must have passed, and may fix a check's definition by its digest, so that the code under test cannot weaken it.

### Requirements

- **A rule names a ref, an area and its requirements.** An area is a path prefix, or the whole repository. `main` is one line, and each area has its own requirements and its own point known to pass, `last-green/<folder>` (ADR 0074).
- **Every rule that matches applies.** There is no first match and no order. A landing that touches three areas meets the requirements of all three.
- **A requirement is data, not a program.** It gives a kind, how many, from whom, and about what:

| Kind | Filled when |
|---|---|
| `check` | a result of the named check in force is a pass and none in force is anything else, all given by the checks system. `on = "asked"` takes the version that was asked for; `on = "result"` takes exactly what will land |
| `approve` | the given number of principals who may write the area approved, none of them an author of it |

- **An author is every principal who answers for a version of the change, for a version it came from, or for any version in the repository with the same edits.** So making the same work again as a new change does not make its author a reviewer.
- **What is said about one version counts for a later one only where the edits are the same** and the server carried it without a merge. A version settled by hand, or merged, starts with nothing. What was said about the earlier one is shown apart, as said of the original.
- **The answer names each requirement not met and why**: absent, failed, withdrawn, given by someone not entitled, or about other content. It says what would meet it.
- **A move that brings no change is allowed only where the rule for that ref says so.** "Everything that arrives is approved" is true of nothing.
- **A move that takes changes away from a ref is refused**, unless the rule for that ref allows it. No rule can allow it for `main`.

### Landing by request

- **A `request` statement asks for one exact version, by name and digest, on one ref.** While it is in force a part may carry it out.
- **It counts as the requester landing it.** The move is judged by the requester's permission at that moment, not the part's and not as of the request. The record names both.
- **It covers that version and nothing else.** The server may carry it onto a newer `main`; where that takes a merge, the requirements are judged on what the merge made. A conflict goes back to the requester.
- **It ends** when it is withdrawn, when it is carried out, when the requester may no longer write, or after a day unless the rules give another time.
- **A part cannot ask in a person's name.**

### Parts

A part is a program that watches the record and asks for moves: a queue, an automatic lander, the reverter. It keeps five promises, and the ledger relies on none of them:

1. It keeps no state that only it has. Started again from nothing, it goes on.
2. It acts on what is true now, not on the event that woke it.
3. It meets other parts only through statements.
4. It uses the doors everyone has: the API, with a principal of its own.
5. The ledger never waits for it.

### Ready ways of working

- **Four are named and versioned**: `trunk/1`, `queue/1`, `review/1`, `regulated/1`. Each is a set of rules, the parts it needs and its tests. A version's meaning never changes: a new fact or a changed meaning is a new version.

| Name | What it asks | When it can be built |
|---|---|---|
| `trunk/1` | `write`; checks run after, a confirmed failure is reverted | First. It is what codehub does today, with the confirmation of ADR 0118 |
| `review/1` | one approval by someone who is no author, and the named checks on the version asked for | First |
| `queue/1` | the named checks on what will land, several landings at a time | With batches in checks (ADR 0118) |
| `regulated/1` | two approvals, checks fixed by digest, no removed bodies before a set time | After an installation asks for it |

- **A repository without a `rules` ref is `trunk/1`.** So an existing one behaves as it did.

### Not locking oneself out

- **New rules are tried before they are in force.** The server judges the last landings and the next change of `rules` by them, and shows what would have been refused. Rules under which nobody who exists could change `rules` again are refused.
- **Rules that do not parse are refused**, and the ones in force stay.
- **The key for emergencies is the operator's.** A command of the server binary, run where the database can be reached, puts `rules` back to an earlier position. It asks no outside service, it cannot move `main`, and it is recorded as a move made with the key and shown to every reader of the repository.

### The first shape

The first build has: the `rules` ref and `rules.toml`; the two kinds above; areas; requests; `trunk/1` and `review/1`; the trial; the key. **Left with a place and not built:** an expression language, an organisation's own rules, other kinds, `queue/1` and `regulated/1`. An organisation's rules can only add to a repository's, and wait in the directory (ADR 0114).

### The attacks are tests before the code is

The 43 attacks and what the reviewers found are written as tests of the repository first, and shown to fail against a judge that allows everything. The ones the reviewers found:

| Attack | Closed by |
|---|---|
| A checked version is carried with content settled by hand, and the old result lets the new content in | Results count only for the same edits, carried without a merge |
| Reverted work is fixed on its old base and landed again, and most of it silently does not arrive | An older base is refused (ADR 0115) |
| An approval is taken back while the landing is judged | The generation (ADR 0115) |
| An approval is given, taken back, given and taken back again, and the last is dropped as a repeat | A repeat without an attempt id is a new statement (ADR 0115) |
| The same edits are made again as a new change, and their author approves them | Authors are counted by the edits |
| Someone adds a useless version to another's change and voids its approvals | Only the owner adds versions (ADR 0115) |
| A new ref is made where nothing arrives, so every approval is there | A move that brings nothing needs its own permission |
| A change dropped by hand while settling counts as arrived | What arrives is told from the content, not the names |
| A failed check is run until it passes once | A later result replaces the one it names, and flaky passes are marked (ADR 0118) |
| Hundreds of notes on a change make its rule too costly to judge | Unknown kinds are not read by a requirement |

**What this supersedes**, statement by statement. What is not listed stands.

| ADR | Superseded | Stands |
|---|---|---|
| 0006 | "evaluates no policy", for a repository's own rules: the ledger judges them. Whether a principal may take an action is still answered by the decision point (ADR 0117) | The rest |
| 0074 | "and no others", for the ref `rules` | The rest |
| 0105 | "Item 13 keeps them outside", for approvals: one is a statement in the ledger | Discussion, comments, the review's own data and its screens stay outside |

### Not yet verified

| Promise | What verifies it |
|---|---|
| Requirements as data are enough for `trunk/1` and `review/1`, and for our own repositories | The two sets written in this form, before the judge is built |
| Each attack of the table is refused | The tests above |
| Counting authors by the edits is cheap | The landing test of the gate stage |
| Trying rules on past landings warns of what matters | Changing our own repository's rules with it |

## Consequences

- A repository can ask for review or a fixed scan without a change to codehub.
- Agents are told what is missing in a form they can act on.
- A mistake in a queue delays landings and cannot let one through.
- Some rules people will want cannot be said in the first form, and have to wait.
- A branch-like ref now holds something other than source, and shows in the list of refs.

## Signs the decision was wrong

- Someone lands what the rules in force forbid.
- Repositories copy long rule files to say something simple, or most of them ask for the same kind that is not there.
- The emergency key is used more than rarely.
- Agents ask again and again on an answer that should have told them to stop.
- A part needs a door that callers do not have.
