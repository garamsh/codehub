# ADR 0125: `/metrics` may be served on an address of its own, which the chart uses

> Status: accepted
> Date: 2026-12-26

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0056 serves `GET /metrics` "on the role's listening address", unauthenticated. A kubernetes runner's jobs reach `runner-api` on that address, since the jobs' `NetworkPolicy` opens its http port for the job API (ADR 0096), so a job reads every request count and duration, and every runner pool's queued and held jobs by organisation and pool name (ADR 0056, errata of 2026-12-22). A job runs a tenant's command, so the scrape is read by tenants once the pool takes organisations beyond one installation's own (issue #590, from the first runner pool on aurora, #384).

ADR 0056 named the step for this sign: "putting the route behind a token or its own port". ADR 0060 had set a port of its own aside, as a change to every role for a path a route could leave out; a `NetworkPolicy` that must open the job API's port cannot leave out one path of it.

Choices considered and not taken:

- **A token on `/metrics`.** A scraper holds none, for the reasons ADR 0045 gives the probes and ADR 0056 repeats.
- **Answering `/metrics` with 404 to a request from a job's address.** The server would have to know the job namespace's addresses, which the cluster assigns and the server does not see.
- **A second `runner-api` Deployment for the jobs, with no `/metrics`.** Twice the pods and probes for one path.

## Decision

- **`--metrics-listen` (`CODEHUB_METRICS_LISTEN`) gives `/metrics` an address of its own** on every role that serves, `api`, `runner-api`, `worker` and `all`. Where it is given, that address serves `/metrics` alone and the listening address answers `/metrics` 404; where it is absent, the listening address serves it, as ADR 0056 says. The `login` role takes no such address and serves `/metrics` on its own listening address, `CODEHUB_LOGIN_LISTEN`; in `all`, the login module's listener serves no `/metrics`, which `all` serves on its own addresses. This replaces ADR 0056's "on the role's listening address" and nothing else of it: the route is still unauthenticated, outside `/v1`, in the OpenAPI document and unmeasured.
- **The chart sets it by default**, `metrics.port` 9090, names the port `metrics` on each role's pod and on the `api` and `runner-api` Services, and points the scrape annotations at it. The jobs' `NetworkPolicy` still opens `runner-api`'s http port alone, so a job does not reach the scrape. An empty `metrics.port` serves it on the serving port, and a `metrics.port` that a role already serves on fails the render.

## Consequences

- A scraper that read `/metrics` on the serving port of a chart release reads 404 there after the upgrade; one that follows the pod annotations, as the chart's are written, follows the move.
- Each serving process binds one more address, which the probes do not check: a metrics address that cannot be bound stops the process at start, as the listening address does.
- Supersedes ADR 0056's "on the role's listening address", in part.

## Signs the decision was wrong

- A workload other than a job, with no `NetworkPolicy` of the chart's around it, reads the scrape from inside the cluster, and the metrics address needs a policy of its own or a token after all.
- Operators set `metrics.port` empty to keep one port, so the default protects no deployment that needs it.
