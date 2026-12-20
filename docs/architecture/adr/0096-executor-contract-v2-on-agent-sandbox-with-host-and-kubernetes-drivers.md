# ADR 0096: Executor contract v2 names no binary, the drivers are host and kubernetes on agent-sandbox, and the driver port speaks only of environments

> Status: accepted
> Date: 2026-12-20

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0077 fixed the environment contract `executor/v1`: the image holds `codehub-runner`, started as `codehub-runner run-job`, with `CODEHUB_SERVER` and `CODEHUB_JOB` in the environment and the job token at `/run/codehub/job-token`. It built drivers into `codehub-runner` and gave as its reason that the backends were themselves versioned public interfaces, the Kubernetes API and naru's `machines/v1alpha1`. ADR 0078 ran a job on Kubernetes as a bare Pod, and ADR 0079 ran one as a naru Machine. The host driver ran a job in the runner's own process.

Issue #446 decides otherwise ("정해진 것", CI 실행):

- the drivers are host and kubernetes; kubernetes uses the agent-sandbox `Sandbox` and a RuntimeClass, and capabilities follow garamsh/sandbox-capabilities;
- the naru Machine driver (ADR 0079) is removed, and ADR 0078 is superseded.

and lays down a principle for bundle D: the server, the runner, the executor and the job agent are coupled loosely. The server and a runner meet only over `/v1/runner`, a job agent only over `/v1/job/` with its job token, a runner and an executor only through the driver port, and the executor knows nothing of codehub. Reading `.codehub/checks.toml`, choosing checks and reusing results are the server's. What they share is `api-spec` alone, besides general libraries with no internal types. Issue #447 (item 9) fixes contract v2 to that principle, and items 2 and 8 put the job API under `/v1/job/` and keep secrets out of drivers.

Alternatives not taken:

- **Keeping `executor/v1`.** It names a binary and a path, so a job agent other than `codehub-runner`, or one built apart from it, would break the contract.
- **A bare Pod per job (ADR 0078).** Issue #446 puts kubernetes jobs on the agent-sandbox `Sandbox` with a RuntimeClass instead; the restrictions ADR 0078 laid on the Pod are kept.
- **Keeping the naru Machine driver (ADR 0079).** It is removed by decision; a VM-isolated job runs under a RuntimeClass that gives each Pod its own VM.
- **A driver port in codehub's terms** (a job, a check, a changeset). The executor would have to know codehub, which the principle excludes.

## Decision

**Contract `executor/v2`.** What a driver gives the job agent; nothing in it names a binary or a fixed path:

- the configured job agent image under kubernetes, or the configured path of the agent on the host, started with the configured command;
- the server's URL and the job's id, in environment variables whose names are configured;
- the job token, delivered as configured: a file at a configured path, or an environment variable of a configured name;
- a writable working directory and the configured resources;
- egress to the server, the object store and the destinations the operator lists, and to nothing else: no path to the runner or to another job's environment;
- no other credential, no codehub secret among them (issue #447, item 8);
- removal after the job, whatever its end.

**The driver port speaks only of environments**: an image, a command, environment variables, files, resources and outgoing network. Its operations stay start, wait for the end, stop, remove and list the environments a pool's runners made (ADR 0077). It carries no job, check, repository or changeset; the runner turns a job into an environment. `check-executor` (ADR 0047) asks the port for one environment with its command.

**Isolation maps to capabilities.** The levels `none`, `container` and `vm` (ADR 0080) each correspond to capabilities defined by garamsh/sandbox-capabilities. A driver states the capabilities its environments give, and the level it states at claim is the one they meet. The correspondence is written in `execution.md` against a revision of garamsh/sandbox-capabilities when the kubernetes driver is built.

**The drivers are host and kubernetes**, built into the runner and selected by `--executor`:

- **host** starts the job agent as a process on the runner's host under the same contract, so every job reports through the job API; it states `none`;
- **kubernetes** runs each job as an agent-sandbox `Sandbox` in the pool's job namespace, with the RuntimeClass the operator configures, and states the level that runtime's capabilities meet. What ADR 0078 laid on the job's Pod and namespace carries over to the Sandbox's Pod: no service-account token, a non-root user with every capability dropped and the `RuntimeDefault` seccomp profile, requests equal to limits, the namespace's `restricted` Pod Security level, a deny-by-default `NetworkPolicy` and a `ResourceQuota`, and a runner `Role` in that namespace alone with no exec, attach or log access.

**Drivers stay built into the runner, with no plugin protocol**, on the Sandbox basis and not on the one ADR 0077 gave. ADR 0077 refused an out-of-process driver protocol because the Kubernetes API and naru's Machine API were the versioned backends, each with more than one implementation. The backends are now the host and the Kubernetes agent-sandbox `Sandbox`, with the RuntimeClass the operator configures chosen by sandbox-capabilities; the naru Machine API is gone. The `Sandbox` is the versioned interface, and any isolation a runtime gives reaches it through the RuntimeClass, so a new isolation level needs a RuntimeClass and not a driver of a new kind. The host driver is a process start and has no interface to put a protocol on. A socket API each driver served would have one implementation per driver and add a process to every deployment, so the driver port stays a Rust trait inside `codehub-runner` (issue #447, decision 9).

**The job agent is a crate and a binary of its own** (issue #446, bundle H), sharing only `api-spec` with the server.

**What this supersedes:**

- ADR 0077's `executor/v1`, its rationale that drivers are built in because the Kubernetes API and naru's Machine API are the versioned backends (restated on the Sandbox basis above), and its host driver that runs the job in the runner's process. Its job token, the job API's operations and the runner's part in a job stand; the job API's path is #447 item 2's.
- ADR 0078 in full: the bare Pod is replaced by a `Sandbox`; the restrictions above carry over.
- ADR 0079 in full: the naru Machine driver is removed, with its settings and `machine-register`.

## Consequences

- An operator can run a job agent built apart from codehub's release, under any name, as long as it speaks the job API.
- The host driver's jobs leave the runner's process, so the runner's object cache no longer serves them directly; whether the agent on the host uses a cache is open in `execution.md`.
- Kubernetes jobs need the agent-sandbox controller and its resource in the cluster, and a RuntimeClass whose runtime gives the stated isolation.
- VM isolation comes only through a RuntimeClass, so on aurora, where nodes are naru guests, a `vm` pool needs a runtime that works inside them.
- The gaon leftovers and the naru Machine driver's settings are removed (issue #446, bundle H).

## Signs the decision was wrong

- The `Sandbox` resource cannot express what ADR 0078 laid on the Pod, and the driver needs a bare Pod after all.
- No RuntimeClass available to the owner's cluster gives `vm`, so VM-isolated pools cannot run without a Machine driver.
- Configured names for the command, variables and token path are set to the same values everywhere, and the configuration only adds a way to misconfigure.
