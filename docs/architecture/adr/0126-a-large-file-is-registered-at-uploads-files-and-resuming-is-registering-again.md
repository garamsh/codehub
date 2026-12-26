# ADR 0126: A large file is registered at `uploads/files` and asked after by its id, and resuming is registering again

> Status: accepted
> Date: 2026-12-26

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0113 "Large files" decides that a client uploads a file's chunks above 8 MiB and registers their list, that the `worker` reads them in order, checks the size, puts each chunk at its own key and names the whole file, and that the client asks until the file is accepted. It names no route, no answer, and what a `worker` that stops leaves. Its sentence on resuming, "Resuming is asking for grants again: a chunk this caller uploaded under a grant that still stands, or already possesses, is answered as held", taken for every grant, would answer as held a small file that was uploaded and not yet accepted. The client accepts an upload by its id, which a held answer does not carry, so it would record the file and be answered missing (issue #512).

The lead decided on issue #512 on 2026-12-26:

- **The route, option (a) with its question apart.** Registering again with the whole body to ask would send about 12 MB at each question for a 64 GiB file. Also weighed: (b) the encoded chunk list uploaded as content and registered by its address, whose meaning changes when the list stops being an object; (c) `uploads/accept` taking the files too, one route with two answers.
- **Resuming, option (a).** Grants stay as ADR 0113's "Upload, and who holds what" has them; a registration answers the chunks it misses. Weighed: (b) grants answering held for an upload under a grant that still stands, with acceptances finding uploads by address, which changes what held means and the acceptance's body.

## Decision

- **Registering:** `POST /v1/orgs/{org}/repos/{repo}/uploads/files` with `{draft, path, size, chunks: [{address, size}]}`, and `POST /v1/job/{id}/uploads/files` with `{size, chunks}`. A job's is an addition, so `job.json` keeps its version (ADR 0090).
- **Asking:** `GET …/uploads/files/{id}?wait=<seconds>`, at most 60, as `runs/{id}` waits. The id is opaque, drawn at random. One of another holder is 404, as one that never was.
- **The answer is `{id, state, missing}`**, with `reason` where it is refused. The same holder's same chunks are one registration with one id.
  - `missing`: the chunks the holder neither holds, uploaded under a grant that still stands, nor may read at `path` now (for a job, was sent). They are uploaded and registered again. That a path holds them where the caller may not read it is not told. The holder's uploads of the others whose bytes arrived are then accepted as its holds, as many as one acceptance takes, so that a file whose chunks take longer to upload than a grant stands is still named.
  - `pending`: the `worker` has yet to name the file; it is asked again. A store that does not answer for a moment leaves it pending.
  - `accepted`: the `worker` read every chunk, put each, wrote the list and holds them for the holder, and the whole file's SHA-256 is known. Only then is the file recorded as source. Registered again, it takes the list's hold anew; one whose list its holder no longer holds is answered as a new registration would be, and named anew.
  - `refused`: it cannot be named however often it is registered: a chunk's bytes are not as long as the list says, or not that chunk's, or the stated size is not what the chunks add up to. One refused for its stated size is registered anew when it is stated as another.
- **Resuming is registering again.** This replaces ADR 0113's sentence on resuming. A chunk uploaded under a grant that still stands is held at registration as if accepted: the sweep of uploads keeps it while the registration is pending, and a chunk held or read at the path takes its hold anew, so neither collection nor the sweep removes it before the `worker` reads it. `ch` and the job agent accept the chunks of each batch as soon as they are uploaded, as they do any other upload, so that what is uploaded is held past its grant and a registration cut short resumes from it.
- **The body is large, so it is read late and few at once.** It is read only after the caller's token, and its drafting in the repository or the job's token, is checked, up to what the chunks of a file of `CODEHUB_MAX_FILE_SIZE` take, about 16 MiB for 64 GiB. A process reads `--file-registration-concurrency` of them at once, 2 by default; one more is answered 503 with `Retry-After` before its body is read.
- **A `worker` names one file at a time**, so that the other background work goes on. It claims a registration for 60 seconds and renews the claim every 20. Once a claim ends, another `worker` takes the file over and starts over; what the first put is held and read again from the store.
- **A holder that ends takes its registrations with it**: the sweep that removes its holds removes them, and a `worker` naming one stops at its next renewal.
- **What is named is the SHA-256 alone** until the server knows a repository's format (ADR 0112, issue #497 slice 8). Until then the file is recorded by its chunk list's address, which the `worker` writes.
- **The outputs and caches of a check or a run are not source** (ADR 0113 "Layout"): their chunks and list are accepted within the request as before.

**What this supersedes:** in ADR 0113 "Large files", "Resuming is asking for grants again: a chunk this caller uploaded under a grant that still stands, or already possesses, is answered as held." Nothing else in it.

## Consequences

- A client makes one more request for a large file than for a small one: its registration, then each question while it is pending.
- An earlier client, which accepted a chunk list as content, is answered missing when it records the file.
- A client that registers before its uploads have arrived waits as long as their grants stand, and is then answered missing.
- A large file waits behind those registered before it, one `worker` naming one at a time.

## Signs the decision was wrong

- Registrations wait in `pending` longer than reading their chunks takes, because one `worker` at a time is too few.
- Registrations are answered 503 often enough that clients give up.
- A chunk uploaded and registered is swept or collected before it is named.
