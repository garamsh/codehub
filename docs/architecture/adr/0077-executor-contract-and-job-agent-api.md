# ADR 0077: An isolating executor driver runs the job agent in a disposable environment, and the agent speaks a versioned job API to the server with a per-job token

> Status: accepted; partly superseded by ADR-0096, on the grounds of drivers built into the runner with no plugin protocol, which stand on the Sandbox basis and no longer on the Kubernetes and Machine APIs; the job API's path under `/v1/runner/job/` and its place in the one OpenAPI document superseded by ADR-0090; `executor/v1`, the drivers built in on the Kubernetes and Machine APIs as its reason, and the host driver running the job in the runner's process superseded by ADR-0096
> Date: 2026-12-05

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0008 keeps the environment inside executor drivers, and ADR 0034 built the host driver, which isolates nothing. ADR 0046 added a gaon driver: the runner put a job description with download URLs and a result secret into a gaon `Secret`, and `codehub-runner run-job` inside the MicroVM posted its end and the bytes of the files it left to a plain-HTTP listener on the runner. gaon is gone (garamsh/garam-bot#1247), and goal #365 names two drivers in its place, a Kubernetes driver and a microVM driver on naru Machines (#328). The goal also asks that codehub's runner be able to take over this organisation's CI: many repositories' check jobs, isolated from each other.

Read at `main` = `b4ccf07dabce0ff61f538eb5efd1d30c1cd9d866`, the gaon design has four faults that a second and third backend would copy:
- The job reaches the runner. A listener on the runner, which holds the runner's codehub credential and its backend credential, takes connections from the code under test, and every backend must route jobs to it.
- The result secret crosses the network in plain text, so anyone between a job and its runner can forge a result (ADR 0046, Consequences).
- The runner relays every byte a job leaves: the job posts its files in base64, and the runner uploads them (`crates/codehub-runner/src/run_job.rs`, `PostedProduced`). A runner driving many environments is the bottleneck.
- The description is written at claim, into an object of the backend with its own bound (512 KiB under gaon), so its download URLs age while the environment waits for a place, and a large changeset fails before it starts.

The organisation's rule for components is a versioned public interface with swappable implementations, as CRI, CNI and CSI are to Kubernetes (goal #365, `Rule for every decision`).

Alternatives not taken:

- **Keep ADR 0046's result listener, with TLS added.** It closes the forging, not the other three faults, and a runner certificate is one more thing to issue.
- **The runner reads the result from the environment** (a file through the backend's file or exec API, or the container's termination message). Kubernetes reads no file of an exited container and bounds a termination message at 4 KiB; naru's file call is bounded at 16 MiB and needs the Machine running. Each backend would need its own path.
- **An ephemeral runner inside each environment**, as GitHub's Actions Runner Controller does: the code under test would hold a runner principal's credential, which can claim other repositories' jobs.
- **An out-of-process driver plugin protocol** (a socket API each driver serves, as a CRI runtime does). The backends codehub targets already are versioned public interfaces with more than one implementation: the Kubernetes API (with any CRI runtime, a sandboxed one included) and naru's `machines/v1alpha1` (with orch and `machineapifake`). The runner's own protocol, `/v1/runner/`, is public too, so a different runner can be written against it. A fourth seam would have one implementation per driver and add a process to every deployment.

## Decision

**The interfaces, and which is versioned**
- **The job API** is the versioned interface between a job's environment and codehub. It is part of the HTTP API under `/v1/runner/job/` (ADR 0024), so the `runner-api` role serves it (ADR 0052) and the chart's routes already carry it (ADR 0060). It is described in the OpenAPI document and follows its compatibility rule: an addition keeps the version, and a removal or a change of meaning is a new one. A job image built from an older release keeps working against a newer server.
- **The environment contract, `executor/v1`,** is what any isolating driver gives the agent, recorded in `execution.md` §Executors:
  - the configured image, which holds `codehub-runner`, started with the command `codehub-runner run-job`;
  - `CODEHUB_SERVER`, the server's URL, and `CODEHUB_JOB`, the job's id, in the environment;
  - the job token as a file at `/run/codehub/job-token`, mode 0400, readable by the agent's user;
  - a writable working directory and the resources the driver was configured with;
  - network egress to the server and to the object store. The environment reaches neither the runner nor another job's environment;
  - no other credential: no runner token, no backend credential, no service-account token;
  - removal after the job, whatever its end.

  An addition to the contract (a variable, a file) keeps `executor/v1`; anything else is `executor/v2`. The agent refuses to run when a contract variable it needs is missing.
- **The executor driver port** stays a Rust trait inside `codehub-runner`, and drivers are built into it, selected by `--executor`. Its operations: start an environment for a job, wait for it to end, stop it, remove it, and list the environments a pool's runners made. Each driver states its isolation (`none`, `container`, `vm`), which the runner states at claim (ADR 0080).

**The job token**
- The server makes a job token of 32 random bytes at each claim, returns it in the claim's answer, and keeps only its SHA-256 on the job record.
- It authorises the job API for that job only, and only while that claim holds the job. Once the job ends, is cancelled, times out, is released or returns to the queue on a lapsed lease, the token is refused. A requeued job is claimed with a new token, so an environment left by a lost runner cannot report.
- It is not a principal (ADR 0027): it names no subject, reaches nothing outside its job, and is accepted by the job API's routes only, which accept no other token. It is a capability the server issues for its own job record, as a presigned URL is for an object.

**The job API** (route names are the build's; the operations are these)
- **Describe:** the job's command, `CODEHUB_*` values, timeout, and its files and cache trees with download URLs presigned at this call, so their lifetime starts when the environment starts.
- **Grant uploads:** for a list of addresses with sizes, the presigned upload URLs of those the object store lacks.
- **Report:** the end (an exit code, a signal or a failure to start), the output tail, and what `runner.md` says the job reports (output and cache files by path and address, a run's streams and changes), naming only objects the store now holds. The first report ends the job; any later one is refused.

**The agent, `codehub-runner run-job`,** describes, fetches and checks each file against its address, runs the command as the host driver does, uploads what the store lacks through granted URLs, reports, and exits with the command's code, or 1 where the report failed. It retries a failed call for up to 30 seconds. It never contacts the runner.

**The runner's part** in a job on an isolating driver:
- it claims, starts the environment, and heartbeats the lease (ADR 0034) as for any job;
- a heartbeat answers `ended` once the job's own report was taken, and the runner then removes the environment and reports nothing;
- when the server answers stop (cancelled or timed out), the runner stops and removes the environment, and the token is already refused;
- when the environment ends with no report taken, the runner reports an executor error naming the backend's reason (such as an image that would not pull, or a lack of memory). It never invents an exit code;
- an environment that has not started within the driver's start timeout is removed and the job released (ADR 0080).

**The host driver** keeps running the job in the runner's own process (ADR 0034, ADR 0051), with the runner's object cache. It is the one driver with isolation `none`, and it takes no job token.

**What this supersedes**
- ADR 0046 in full: the gaon driver, its result listener and result secret, and its description in a `Secret`. The gaon driver and its settings are removed (#328).
- ADR 0051's "a run's job is handed only to a runner whose executor is `host`": the job API carries a run's report, so a run's job goes to any runner whose pool admits runs (ADR 0080).
- ADR 0047's gaon cleanup clause. `check-executor` stays: it starts one environment through the configured driver with no server, the agent taking the description from a file the driver places in place of the job API, and prints the end and log tail the backend gives.

## Consequences

- The code under test holds one capability: its own job's token. It reaches the server and the object store, never the runner, so the runner's credentials are out of its reach.
- A runner moves no job's bytes, so one runner process can drive many environments (ADR 0080).
- The description has no backend bound, and its URLs are fresh when the job starts.
- The server gains a route family and a token column; the runner protocol gains the `ended` heartbeat answer, the token in the claim's answer and the release operation.
- The environment must reach the server's public URL. A cluster that cannot is not a place for an isolating driver.
- A job image must hold `codehub-runner`. A job image that does not is image-based job environments' (#329).
- A driver outside `codehub-runner` needs a change to codehub, not a plugin.

## Signs the decision was wrong

- A backend is needed that is neither Kubernetes nor naru's Machine API, and building its driver into `codehub-runner` is refused or impractical, so a plugin protocol was needed after all.
- Jobs routinely cannot reach the server's public URL where they can reach the object store.
- The job API's version cannot be kept across a release because an older agent breaks against a newer server.
