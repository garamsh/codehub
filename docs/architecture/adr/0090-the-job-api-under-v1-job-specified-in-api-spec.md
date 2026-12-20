# ADR 0090: The job API is served under `/v1/job/` with a version of its own, and the published specification is the `api-spec` crate

> Status: accepted
> Date: 2026-12-20

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0077 put the job API under `/v1/runner/job/` and described it in the one OpenAPI document, which ADR 0024 commits in `crates/adapter-http`. The runner API and the job API have different callers: a runner is a registered principal, possibly built outside codehub's release, and a job's agent is a program inside a job image that holds only its job token. Under one prefix and one document, a change to either moves the version both are read by. The server, the runner, the executor and the job agent are to be coupled only loosely: the server and a runner meet only over `/v1/runner`, a job agent only over `/v1/job/` with its job token, and what they share is a published specification and nothing internal (issue #446, the bundle D principle; issue #447, item 2). A runner's tests read the document by a path into the server's adapter crate, which is the kind of coupling that principle excludes.

Alternatives not taken:

- **Keeping `/v1/runner/job/` and versioning it inside the one document**, by a tag or an extension. Clients and routing see the path, not a tag, and the prefix would keep the job API inside the runner API's routes.
- **Leaving the documents in `crates/adapter-http`.** A runner or a job agent would depend on the server's adapter to read its contract.
- **Generating the documents from the handlers.** The committed documents are what clients rely on (ADR 0024); a generator would make the code the specification.

## Decision

- The job API is served under `/v1/job/`: `GET /v1/job/{id}`, `POST /v1/job/{id}/uploads` and `POST /v1/job/{id}/result`, by the `runner-api` role and by `all`, and not by `api`. Its routes and its job token are otherwise those of ADR 0077, which this supersedes for the path.
- The job API has an OpenAPI 3.1 document of its own, `job.json`, titled `codehub job API`, at version `1.0.0`. Its version moves apart from the codehub API's: an addition keeps it, and a removal or a change of meaning is a new version. The job token's security scheme is declared there alone.
- The codehub API's document, `openapi.json`, holds the user and agent API, the runner API under `/v1/runner/`, the registry token endpoint, the probes, the metrics and the published keys, and nothing of the job API. It stays served at `/v1/openapi.json`; the job API's document is published and not served.
- Both documents live in the crate `crates/api-spec`, which exposes each as a string, depends on nothing of codehub's and is what the server, the runner and a job agent share. A schema both documents hold is the same in each.
- The runner API's compatibility promise is written down for runners built outside codehub: within `/v1/runner/` an addition keeps the version, and a removal or a change of meaning is a new path prefix served beside the old one (ADR 0024).

## Consequences

- A job image keeps working across server releases as long as the job API's version does, whatever the runner API does.
- A cluster's routing sends `/v1/job/` to `runner-api` beside `/v1/runner/`; the chart's `Ingress` and `HTTPRoute` do.
- A job agent built against `/v1/runner/job/` is refused; none has shipped.
- A schema used by both APIs is written twice, and a test keeps the copies equal.

## Signs the decision was wrong

- The two documents' shared schemas change together so often that the copy is the larger part of each change.
- A runner needs the job API, or a job agent the runner API, and the split prefixes become one again in practice.
- Clients ask the server which job API version it serves, and a document that is not served leaves them guessing.
