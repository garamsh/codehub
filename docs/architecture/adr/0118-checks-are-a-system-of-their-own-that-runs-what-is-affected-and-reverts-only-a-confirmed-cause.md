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
- **An undeclared file shows by not being there**: a job is given only the files its check declares, so a check that reads another one fails.
- **Once a day every check runs at the newest `main` with no result reused.** This finds what changed outside the files, such as an image, a clock or a service, and checks that disagree with themselves. It does not find an undeclared file, since it is given the same files.

### When a check passes

The same rule holds for a requirement (ADR 0116), for `last-green` and for reusing a result:

- **A check passes at a key where its last runs there passed: one if it never failed at that key, and three in a row for each time it failed.** After one failure three, after two six.
- **Where a check fails, checks run it again by themselves** until it passes or fails a second time. A check that passes after failing is marked flaky at that key, and its owner is told.
- **What this gives, calculated:**

| A single run fails | Passes in the end, after a first failure | With one later pass being enough |
|---|---|---|
| 1 % of the time | nearly always | always |
| 10 % | 98 % | always |
| 50 % | 14 % | always |
| 80 % | 1 % | always |

- So one that mostly fails is not let through by asking often. Runs that were cancelled or could not run count as neither.
- **A failed result is reused like a passed one.** A landing that meets a key which failed is told so, and nothing runs. That holds for checks that read the clock or the network too, whose passes are not reused. Otherwise a stopped outside service would add a failure with every landing: after 50, a check that is wrong 1 % of the time passes 150 times in a row with a chance of 22 %.
- **A key that failed is run again only:**
  - by itself, one hour after it settled, four hours after, and then with the daily full run, while `main` or a landing still waits for it;
  - when someone asks who may `write` where the check is declared, at most three times a day for a key. Who asked is recorded with the run.
- **Such a rerun goes on until it has passed often enough or has failed once**, so it adds one failure at most.
- **So the door does not stay shut.** After a service that was down for a day a key has at most five failures by itself: two at first, and one, four and 24 hours later. Reruns that someone asks for are not in that number and add up to three a day. With eight it needs 24 passes in a row: a check that is wrong 1.06 % of the time gets there with a chance of 77 % at the first try and 98 % within three.

### When a result is reused

A pass is reused where all of these hold. Otherwise the check runs. A failure is reused as said above.

- The key is the same: the check's definition, its files, the results it needs (ADR 0049, ADR 0112), and the tool image and environment. The key is computed again after a version is carried.
- The run was made by the checks system, on a runner the author of the change could not write to.
- Only the checks system can write to the cache of results.
- The check is not declared to read the clock or the network.
- It passes at that key, as above.

### When checks run

- **After landing, by default.** Before landing where the rules ask.
- **A guide, not a rule in the code.** Checking after landing suits an area where 3 × n × p is under 5 %, with n the landings during one check and p the share that break something. Where n × q is above one third, a queue stops keeping up and the area is divided.
- **Batches.** When landings come faster than checks, a check runs at the newest version and skips those between. A check may say how long it may wait for a batch; slow ones should.
- **`last-green` moves only to a version whose blocking checks passed or were reused at that version** (ADR 0035, ADR 0074). With batches it skips the versions between.

### From a failure to a revert

1. **Run the failed check again** at the same version. If it passes as above, nothing is reverted.
2. **Find a suspect** by halves: the first landing since the check last passed at which it fails, among those whose changes the check reads.
3. **Try `main` as it is now without the suspect**, before asking for anything: five runs one after another, never side by side: the newest `main` fails, `main` with the suspect's edits taken out passes, `main` fails, without them it passes, and passes again. Only this order confirms it. Any other ends the search unconfirmed, but for a second run that fails, which is step 4.
4. **Set the suspect aside where it still fails** without it, and look again among the landings after it, each tried without those set aside where their edits come out. When `main` passes without all of them, each is put back in turn, and only those whose return makes it fail are confirmed. Each such failure is followed by `main` without all of them passing once more; where it does not, that one is not confirmed. After three suspects the search stops.
   - **A landing already undone, and one whose edits do not come out without a conflict, are set aside at once and not counted among the three.** The search goes on after them.
   - A person is told of each that conflicts: it may be the cause, and cannot be reverted automatically. Where it is, `main` fails whatever else is taken out, so nothing is confirmed until they have dealt with it.
5. **Ask the ledger for a revert** of each confirmed landing, by a request that names it and carries the runs as its reason. The right it is judged by is in ADR 0116.

- **These runs are new ones**, and are no reused results. They count at their keys like any other.
- **They take turns because an outside service can stop and come back.** While it is stopped everything fails, so the suspect is the first landing after the last pass, whatever it did. Two failures and then three passes would confirm it if the service came back between them. Taking turns, it would have to stop twice at the right moments. In a model with no cause at all and stops of 3, 6 and 12 runs on average, the first order reverted an innocent change in 3 to 5 % of the stops, and this one in none; with 1.06 % of runs wrong as well, in 0.04 to 0.06 %.
- **A search that ends unconfirmed starts again from step 2** when the failed key is next run again, by itself or because someone asked, and fails.
- **Three passes and not two**, since one more run makes a wrong revert four times rarer at 4 % (below).
- **Step 3 takes the place of trying the version before the suspect and the suspect itself.** It tries what will be on `main` afterwards. The older pair can both hold for a landing that was reverted or repaired since: with one landing breaking a check, a second breaking it otherwise and the first reverted, it blames the first for ever. Step 4 then finds the second.
- **Without a confirmed cause nothing is reverted.** `last-green` stays, the failure is shown, and the owners of the landings in question are told.
- **A landing is reverted at most once, a revert is never reverted automatically, and a revert that conflicts is recorded and left** (ADR 0035). Landing the work again is a new landing and can be reverted again.
- **The change is open again after its revert**, and the principal who answers for it is told, since the session that did the work is probably gone.

**The power to revert.** A check that is often wrong loses it, and keeps showing its results:

- **Counted are the runs that ended otherwise than their key was settled in the end**, among the check's last 300. One failure followed by three passes is one wrong run, not four.
- **Above 3 % it loses the power, and below 1.5 % it gets it back.**
- **The promise: less than one automatic revert in a thousand is of an innocent change, for a check that is wrong in up to 4 % of its runs.** The window does not make the share smaller, it only makes such reverts few. So the lines are there to keep checks beyond the promise from reverting at all.

| A single run is wrong | Has the power, share of the time | Innocent among the reverts, in a thousand | The same with two passes in step 3 |
|---|---|---|---|
| 1.06 % | 99.3 % | 0.004 | 0.01 |
| 2 % | 73 % | 0.02 | 0.06 |
| 3 % | 21 % | 0.06 | 0.2 |
| 4 % | 3 % | 0.1 | 0.4 |
| 5 % | 0.3 % | 0.2 | 0.8 |
| 7 % | not calculated | 0.7 | 2.2 |

- **Calculated by a model, not measured**: 4,000,000 histories for each rate, of up to 16 landings and two causes, with landings undone, repaired by hand and in conflict among them; and 20,000,000 runs for the share of time. **It takes each run to be wrong independently of the others**, which a stopped service is not: that is what taking turns is for. Beyond 4 % the promise is not made. This model still keeps it at 7 %, and another mix of histories gives other figures.
- **Our own checks are at about 1.06 %**: 2.1 % of pairs of runs differed, and either run of a pair can be the wrong one.
- **300 runs**, since with 200 a check at 1.06 % is without the power 2.3 % of the time and one at 5 % has it for 1 %.
- A check beyond the lines waits for a person, so an error here is cheap.

### The first shape

The first build has: following by position, conclusions as statements, the daily full run, when a check passes, and the five steps above. **Batches and the planner come with the scale stage.** Until then each landing's affected checks run, as now.

**What this supersedes**, statement by statement. What is not listed stands.

| ADR | Superseded | Stands |
|---|---|---|
| 0035 | "Each landing on `main` queues one job per check of the landed changeset"; "When a blocking check of a changeset fails or times out, the server lands a new changeset on `main` that undoes that changeset's delta", now after the five steps | Blocking or not, when `last-green` moves, at most one revert, cancelled checks revert nothing |
| 0049 | "A check whose key already passed is not run", for the daily run, checks declared to read the clock or the network, and passes too few after a failure; "A failed, timed-out or cancelled run is not cached, so a later landing with the same key runs it again", for failed and timed-out runs | Declaration, `needs`, outputs, caches, order, planning; `inputs` as what a check is given |
| 0076 | with ADR 0114: checks follow the moves in place of an owed entry | Queuing is idempotent |

### Not yet verified

| Promise | What verifies it |
|---|---|
| The steps revert an innocent change less than once in a thousand, up to 4 % | Runs with failures and flakiness injected. At 1.06 %: 3,000 reverts and none wrong, which puts the rate under 0.1 % with 95 % confidence. At 4 %: 15,000 reverts and at most 8 wrong, which does the same; about 2 are expected. Among them a service that stops and comes back, at every point of the five runs and of step 4. Nothing is promised at 5 %. The comparison with GitHub is too short: none in 200 says only under 1.5 % |
| The search finds the cause that is still there | The same runs. The model finds it where the first cause was undone, where it was repaired by hand, and where three were undone and a fourth is live |
| The confirming runs cost little | An earlier model, with four runs in place of five, says about 36 machines at the target. The same run, with machine time counted |
| The shares measured on three repositories hold elsewhere | The comparison, for ours only |
| An undeclared file is noticed at once | A test repository with a file read and not declared |
| 3 % and 1.5 % of 300 are the right lines, and one hour, four hours and three requests a day the right spacing | Watching it on our repositories |

## Consequences

- A broken change stays on `main` a little longer, for the time of a rerun, a search and five runs, and longer where there is more than one cause. Fewer good ones are undone.
- Deployment has to start from `last-green`, as before, and more so.
- Not every version of `main` has results of its own.
- Checks can stop, move or be replaced without a landing noticing, where the rules do not ask for one.
- The daily run is a fixed cost, whatever was reused.
- A check that failed for a cause outside the files stays failed for an hour after the cause is gone, unless someone asks.
- A check wrong in 2 % of its runs reverts only about three quarters of the time.

## Signs the decision was wrong

- A confirmed revert turns out to be of an innocent change more than once in a thousand.
- Failures wait unreverted for want of confirmation, and `last-green` stands still for hours.
- A file that a check reads and does not declare goes unnoticed.
- Owners do not act on checks marked flaky, and most of them lose the power to revert.
- Confirming takes more machine time than checking.
