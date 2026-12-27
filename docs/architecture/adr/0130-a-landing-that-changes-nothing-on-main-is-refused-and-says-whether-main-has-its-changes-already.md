# ADR 0130: A landing that changes nothing on `main` is refused, and says whether `main` has its changes already

> Status: accepted
> Date: 2026-12-27

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0128 refuses a landing that changes no path, and lets one land whose paths `main` has the same already. Such a landing moves `main` to a commit whose folder is its parent's. It has no digest of edits, leaves a move and a version that say nothing, is something a person can undo to no effect, and is checked again though nothing changed. ADR 0128 gives no reason for letting it land.

A draft reaches it by putting a file as `main` has it, by deleting a file that `main` never had, and by being landed after another landed the same change.

A landing that is refused for what `main` holds answers a question about what `main` holds. Under codehub's own grants whoever may write a path may read it. A decision point outside may allow a write without a read (ADR 0030), and such a caller could learn whether `main` holds some content at a path by putting it and landing.

Alternatives not taken:

- **Leaving such a landing to land**, as ADR 0128 has it, for the reasons above.
- **Refusing before the permissions are judged.** It would tell whoever may open a workspace what `main` holds at a path it may neither read nor write.
- **Refusing for every caller.** Whoever may write a path and not read it would learn from the answer what `main` holds there.
- **One text for both refusals.** A draft whose change another landed first would read as though its own work had been lost.

## Decision

- **A path the draft puts as `main` has it, with the same content address and file kind, and a path it deletes where `main` has nothing, are no changes of the landing**: the commit does not list them, also where other paths of the draft do change.
- **A landing left with no change is refused** with 409, after its permissions are judged, and only where the caller may read every path of the draft. It says "main already has these changes" where the draft changes something on its own base, and "the draft changes nothing" where it does not. `ch land` exits with 4 for both.
- **A caller that may not read every path of the draft is answered as though the paths differed**: it lands, also where no path is left, so that its answer is the same whatever `main` holds.
- **Whether the caller may read the draft's paths is asked with whether it may write them**, before the gate and of every landing where a decision point outside answers, so that whether it is asked, how long it takes and whether it fails do not depend on what `main` holds. Codehub's own grants let whoever writes a path read it, and are not asked.\n- **A changeset that changes no path is told only to who reads the whole repository**: to another, who made it, when and why are `null` and it is not listed, as for one whose paths that reader may not read. One landed before this decision is told the same way.\n- **A changeset's summary of its checks is of the jobs the reader is shown**, those whose declaring file it may read (ADR 0112).\n- **A revert codehub makes, and what moves `main` without a landing, are not refused by this.**
- **A plan and a proposal leave out the deletion of what is not there** as a landing does, a proposal against the base it is made on.

**What this supersedes:** of ADR 0128, "A landing whose paths `main` has the same already changes paths, and lands." A draft of no path at all is refused as ADR 0128 says.

## Consequences

- Every landing of a caller that reads what it writes moves `main` to another folder.
- A retry without an attempt id of a landing that was applied is answered that `main` has the changes, or that the workspace is gone, and not with a second landing.
- Under a decision point that allows a write without a read, a changeset that changes no path can still land.\n- A reader of part of a repository no longer sees who made a changeset that changes no path, one landed before included.\n- Under a decision point outside that answers no question about a repository's whole contents, nobody is told a changeset that changes no path.

## Signs the decision was wrong

- A caller lands on purpose to mark a point in history, and has no other way to.
- Commits that change nothing are still found on `main` in number.
