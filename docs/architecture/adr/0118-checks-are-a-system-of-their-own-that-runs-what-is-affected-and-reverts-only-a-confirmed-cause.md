# ADR 0118: Checks are a system of their own, which runs what a change affects and asks for a revert only of a confirmed cause

> Status: accepted
> Date: 2026-12-23

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

Each landing now queues every check whose key has not passed, one job each, and the first failure reverts it (ADR 0035, ADR 0049). At the target of issue #499 that asks for 1,000 to 4,800 machines of four cores, calculated from what our own checks cost. And one failure that was not the change's fault undoes good work.

Measured on 698 landings of three repositories of ours, as a share of the machine time of running everything:

| What is run | The three repositories |
|---|---|
| Everything | 100 %, 100 %, 100 % |
| What the build tool says is affected | 29 %, 50 %, 60 % |
| The same, with results reused | 21 %, 37 %, 45 % |
| The same, with slow checks run in batches only | 12 %, 14 %, 26 % |

- **Choosing by the build tool missed files that tests open by path**: 16, 20 and 3 source files opened some. A table of folders written by hand missed nothing in that time and chose too much.
- **Checks disagree with themselves.** Of 285 pairs of runs with the same input, 2.1 % differed (95 % interval 0.8 to 4.5).
- **Reverting at the first failure is often wrong with checks like that.** In a model of the target with that rate, searching by halves alone put half of the reverts on an innocent change; with each step confirmed, 0.1 %. Google reports the same in operation: a search right 99.54 % of the time for one test was right for 77.37 % of the changes it blamed, which would have been 20 to 130 wrong reverts a day (https://hackthology.com/pdfs/icst-2024.pdf).

Two facts used below:

- Checks after landing may skip the versions between: a newer version contains the older ones (Uber's open implementation, `doc/rfc/stovepipe/steps/process.md` at commit `814b8ae5d7b02586c970de1c2863f556b76dc269`, https://github.com/uber/submitqueue).
- A cache of results has to be written only by who is trusted: "You may want only your CI system to be able to write to the remote cache" (https://bazel.build/remote/caching).

Alternatives not taken:

- **Run everything before landing, in a queue.** A queue passes at most (1 − q) / (q × T) landings when it restarts at each failure, with q the share that fails and T the time of a check. At the target that is far too few for one line. A rule can still ask for it on an area (ADR 0116).
- **Guess what is affected from past results.** It needs a history no repository of ours has, and cannot be explained to an author.
- **An outside CI service.** ADR 0049 examined it; nothing has changed.

## Decision

### What it owns and what it says

- **Checks own plans, jobs, runs, runners and pools, logs, reports, per-test results, the result cache, build caches, and how often each check disagrees with itself.**
- **They tell the ledger a conclusion and digests** (ADR 0115): passed, failed, timed out, cancelled or could not run, with the digests of the report, the definition, the key and the tool image. The statement is made by the checks system's own principal, and no other principal's `check` statement fills a requirement.
- **They follow `main` by position in the ledger's moves.** Stopped for a while, they go on from the last position handled. A landing never waits for them, unless its rules ask for a check.

### Which checks run

- **Computed for the exact version to be checked.** Not from the index, which may be behind.
- **The default is what a check declares**: its `inputs` (ADR 0049).
- **A repository may add a planner**, a check that asks its build tool and writes a file: for each check, the files it reads. The file is an output like any other, so it can be read, compared and reused while the build files are the same. This is what ADR 0049 missed in inferred dependencies: "A wrong inference cannot be found by reading a file".
- **Where the plan is not certain, more is run and never less:**
  - a changed file that no check claims runs every check of its area, and of the whole repository where it lies in none;
  - a planner that fails, or takes longer than its timeout, has every check of the changed areas run.
- **A plan that leaves something out is found in three ways**: a job is given only the files its check declares, so an undeclared one is missing; the rule above for unclaimed files; and once a day every check runs at the newest `main` with no result reused.

### When a result is reused

A result is reused where all of these hold. Otherwise the check runs.

- The key is the same: the check's definition, its files, the results it needs (ADR 0049, ADR 0112), and the tool image and environment. The key is computed again after a version is carried.
- The run was made by the checks system, on a runner the author of the change could not write to.
- Only the checks system can write to the cache of results.
- The check is not declared to read the clock or the network.
- It passed, and not after failing with the same key.

### When checks run

- **After landing, by default.** Before landing where the rules ask.
- **A guide, not a rule in the code.** Checking after landing suits an area where 3 × n × p is under 5 %, with n the landings during one check and p the share that break something. Where n × q is above one third, a queue stops keeping up and the area is divided.
- **Batches.** When landings come faster than checks, a check runs at the newest version and skips those between. A check may say how long it may wait for a batch; slow ones should.
- **`last-green` moves only to a version whose blocking checks passed or were reused at that version** (ADR 0035, ADR 0074). With batches it skips the versions between.

### From a failure to a revert

1. **Run the failed check again** at the same version. If it passes, the check is marked flaky at that key, nothing is reverted, and its owner is told.
2. **Find the cause** among the landings since the check last passed whose changes the check reads, by halves. One landing needs no search.
3. **Confirm it**: run the check twice at the version before the suspect and twice at the suspect. Only passes before and failures after confirm it.
4. **Ask the ledger for a revert**, by a request that names the landing and carries the runs as its reason. It is judged and merged like any landing.

- **Without a confirmed cause nothing is reverted.** `last-green` stays, the failure is shown, and the owners of the landings in question are told.
- **A landing is reverted at most once, a revert is never reverted automatically, and a revert that conflicts is recorded and left** (ADR 0035). Landing the work again is a new landing and can be reverted again.
- **The change is open again after its revert**, and the principal who answers for it is told, since the session that did the work is probably gone.
- **A check that disagrees with itself in more than 5 % of its last 100 runs loses the power to revert**, and keeps showing its results. It gets it back below that.

### The first shape

The first build has: following by position, conclusions as statements, the daily full run, and the four steps above with a search by halves. **Batches and the planner come with the scale stage.** Until then each landing's affected checks run, as now.

**What this supersedes**, statement by statement. What is not listed stands.

| ADR | Superseded | Stands |
|---|---|---|
| 0035 | "Each landing on `main` queues one job per check of the landed changeset"; "When a blocking check of a changeset fails or times out, the server lands a new changeset on `main` that undoes that changeset's delta", now after the four steps | Blocking or not, when `last-green` moves, at most one revert, cancelled checks revert nothing |
| 0049 | "A check whose key already passed is not run", for the daily run, checks declared to read the clock or the network, and passes after a failure | Declaration, `needs`, outputs, caches, order, planning; `inputs` as what a check is given |
| 0076 | with ADR 0114: checks follow the moves in place of an owed entry | Queuing is idempotent |

### Not yet verified

| Promise | What verifies it |
|---|---|
| The four steps leave no wrong revert at our rate of disagreement | The model gave none in ten days at the target. A run over our own repository with injected failures and injected flakiness, then the comparison with GitHub |
| The confirming runs cost little | The model says about 36 machines at the target. The same run, with machine time counted |
| The shares measured on three repositories hold elsewhere | The comparison, for ours only |
| The daily run finds what a plan leaves out | A test repository with a file read and not declared |
| 5 % of 100 runs is the right line | Watching it on our repositories |

## Consequences

- A broken change stays on `main` a little longer, for the time of a rerun, a search and four runs. Fewer good ones are undone.
- Deployment has to start from `last-green`, as before, and more so.
- Not every version of `main` has results of its own.
- Checks can stop, move or be replaced without a landing noticing, where the rules do not ask for one.
- The daily run is a fixed cost, whatever was reused.

## Signs the decision was wrong

- A confirmed revert turns out to be of an innocent change more than once in a thousand.
- Failures wait unreverted for want of confirmation, and `last-green` stands still for hours.
- The daily run often finds failures the plans had left out.
- Owners do not act on checks marked flaky, and most of them lose the power to revert.
- Confirming takes more machine time than checking.
