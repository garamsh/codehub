# ADR 0065: Runners serve a pool that admits repositories, job kinds and a least isolation, and a persistent runner drives several disposable environments at once

> Status: accepted
> Date: 2026-12-05

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0034 registers a principal as a runner of an organisation or of one repository, with labels, and left pools, lifecycle and several jobs per runner open until a placement need appeared that labels within one organisation cannot express (`runner.md` §Open questions; #337). Goal #365 brings three such needs, from taking over this organisation's CI on aurora's Kubernetes:
- **Which repositories share runners.** CI for many repositories wants one set of runners serving a chosen set of them. A registration admits one repository or all, and nothing between.
- **Which runners a job may land on.** A runner on the host driver isolates nothing (ADR 0034), so a job of one repository on it can leave state for another's. Labels say what a runner offers; nothing says what an administrator refuses. Runs of a workspace (ADR 0051) are code no review has seen, and an administrator may want them kept off the runners that run `main`'s checks.
- **Throughput.** A runner runs one job at a time, so a Kubernetes or Machine driver (ADR 0063, ADR 0064), which moves no bytes itself (ADR 0062), would need one runner process per concurrent job. Scaling then means scaling processes, each holding credentials.

GitHub's model, which ADR 0009 follows in shape, answers the first two with runner groups (a set of runners with a list of repositories allowed to use it) and its scale sets with one controller driving many ephemeral environments.

Alternatives not taken:

- **A pool as a label convention.** It admits by what a job asks for, so any repository can name it; it cannot refuse.
- **Pools shared across organisations.** codehub has no authority above an organisation admin (`access.md`), so nobody could decide what a shared pool admits. Sharing waits for such an authority.
- **Ephemeral runners, one registration per job.** The runner, with its credentials, would live inside the environment of the code it runs, or be registered and removed for each job. ADR 0062 makes the environment disposable instead, and the runner a persistent controller outside it.
- **A job naming its pool.** A check's configuration would then encode an organisation's deployment, which moves; labels already say what a job needs.

## Decision

**Pools**
- A **pool** belongs to an organisation and has a name, unique in it. It holds:
  - **the repositories it admits**: all of the organisation's, or a listed set;
  - **the job kinds it admits**: checks, runs, or both;
  - **its least isolation**: `none`, `container` or `vm`, required when the pool is made, with no default.
- Organisation admins create, change, list and remove pools under the administer-runners action (ADR 0034). A pool with registrations is not removed.
- A **registration** names a principal, one pool of the same organisation, and labels. A principal is registered in at most one pool per organisation.
- **Routing.** A job goes to a claiming runner when the runner's pool admits the job's repository and kind, the runner's labels include every label of the job, and the isolation the runner states at claim is at least the pool's least isolation. A claim stating less is refused, so a host runner cannot join a pool that refuses `none`.
- **Migration.** Each existing organisation-wide registration moves to a pool `default` admitting all repositories and both kinds, and each repository registration to a pool `repository-<id>` admitting that repository. Both take `none`, which keeps what runs today running.

**Lifecycle**
- A runner is a persistent process. Each job gets a fresh environment from its driver, removed after it (ADR 0062); on the host driver, a fresh directory (ADR 0034).
- Each runner process has an **instance name**, `--name`, by default the host name (the Pod's name under Kubernetes). It is unique among the instances of one pool and labels what the instance creates. Several instances may share one principal.
- The server records each instance's last claim or heartbeat and its held jobs; listing a pool's registrations shows them.
- **Release.** A runner may give back a held job it has not finished: the job returns to the queue at once, unchanged, and its job token is refused. A runner releases a job whose environment did not start within the start timeout, and each job it holds when a drain ends.
- **Drain.** On SIGTERM a runner stops claiming, lets its jobs run for up to `--drain-timeout` (10 minutes by default), then stops and removes the environments still running, releases their jobs, and exits. A Kubernetes Deployment's termination grace period is set above the drain timeout.
- **Sweep.** At start and once a minute, a runner on an isolating driver lists the environments labelled with its pool and removes each whose job the server says no runner holds. It asks the server about those job ids only. An environment left by a lost runner is so removed by any live runner of its pool.

**Several jobs per runner**
- `--max-jobs <n>`, 1 by default. A runner keeps one claim outstanding while it holds fewer than `n` jobs, and runs each claimed job with its own heartbeat and its own environment.
- The host driver's jobs then share the runner's user and object cache; the cache admits concurrent use, and a pool of host runners at `n` above 1 is trusting each job with the others.

**Autoscaling**
- The server reports, per pool, the queued jobs and the jobs held (ADR 0056, `/metrics`).
- A deployment scales runner instances on the queued count, and a cluster scales nodes on Pods or Machines that wait for a place. Neither is codehub's code; the Helm chart (ADR 0057) offers the first.

## Consequences

- One pool serves this organisation's CI from a few runner processes on aurora, each driving many environments, and admits exactly the repositories chosen.
- An administrator can keep runs off the runners that run `main`'s checks, and can refuse any runner that isolates nothing.
- The runner registry gains pools, and registration's shape changes from a scope to a pool; the API and `ch` follow (#337).
- A job that names labels no runner of an admitting pool offers waits in the queue, as today.
- Pools are per organisation, so hosted runners shared by several organisations are not offered.
- Executor caches shared by a pool's jobs (#330) must not let a run or an unlanded change write what `main`'s checks read: ADR 0007's trusted-job rule applies to them.

## Signs the decision was wrong

- Administrators make one pool per repository, so the repository list carried nothing that a registration's scope did not.
- Pools are wanted across organisations before codehub has an authority to decide them.
- One runner process cannot keep up with `--max-jobs` environments' heartbeats and watches, so throughput scales with processes after all.
