# ADR 0079: The microVM executor driver runs each job as a naru Machine through the Machine API, and codehub drives no VMM

> Status: superseded by ADR-0096
> Date: 2026-12-05

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0008 makes a microVM driver the isolating driver, and left the VMM unchosen. Its gaon form (ADR 0046) is gone with gaon. Goal #365 names the replacement: a microVM driver aligned with naru Machines, or a VMM codehub drives (#328).

naru's Machine API was read at naru `main` = `c99665536a3688fff564c734764beced86fd9001` (`docs/architecture/machines.md`; goal garamsh/naru#378):
- `machines/v1alpha1` is a versioned public interface with a conformance test (`lib/machineapi/machineapitest`) and an in-memory implementation (`lib/machineapi/machineapifake`), served by orch over HTTPS with mutual TLS. Additions keep the version.
- A caller holds a certificate of the role `caller`, registers once with a one-time token and a key it makes where it runs, and renews its own certificate. It reaches only its own Machines.
- A Machine is created by name with an image digest, `cpu`, `memoryBytes`, `rootDiskBytes`, `command`, `args`, `env`, `files`, an egress `networkPolicy` and a `shape`; secrets in `env` and `files` are never read back. Its status has a `phase` and a `reason`, and `GET .../events` follows changes.
- A Machine's microVM leaves its host only under its `networkPolicy`, and reaches no other Machine but through naru's proxy.
- A Machine that stops on its own while desired running is started again, at most once a minute (§State, Restarts). The status carries no exit code.
- A Machine with no host that fits waits `pending` with a reason.
- `POST .../machines/{name}/exec` runs a command in a running Machine for at most 600 seconds, takes no input, and returns the exit code with standard output and standard error whole, at most 16 MiB together. The entrypoint's own output and exit code are not returned. naru's lead confirmed these bounds, and that create, run and delete are on naru `main`, on 2026-12-05 (relayed to codehub's coordinator).
- Volumes survive a stop, a start and a move and go with the Machine; a snapshot of them can seed a new Machine (`fromSnapshot`). No volume is shared by several Machines.

Alternatives not taken:

- **A VMM codehub drives** (Firecracker, Cloud Hypervisor or QEMU, with a jailer). codehub would place microVMs, account for host capacity, build root filesystems, wire networking and clean up after lost hosts: what naru and mvmd already do, a second time. The runner would need `/dev/kvm` and privileged host access, which a Kubernetes Pod should not hold.
- **mvmd's runtime API directly.** It runs microVMs on one host; naru's layering sends every use through the Machine API so that placement and moves stay naru's (`machines.md` §Layers).
- **A Machine with a long-lived entrypoint, and the job run by exec**, as naru's lead suggested for CI. A job longer than 600 seconds would be split into execs or run detached and polled by short execs, its output would come back whole and bounded at 16 MiB, and the runner would carry every byte: a second result path beside the job API, used by this driver alone. With the agent as the entrypoint (ADR 0077), the job runs as long as its timeout and reports to the server, and no async exec is asked of naru.
- **Kata Containers through the Kubernetes driver as the only VM isolation.** It is kept as the Kubernetes driver's `vm` option (ADR 0078), but on aurora it needs nested virtualisation inside naru's guests, and it would make Kubernetes a dependency of VM isolation.

## Decision

**Selection and settings**
- `--executor machine`. Settings: the Machine API's URL; the CA that signs orch's certificate; a directory holding the caller's key and certificate, which the runner renews there itself in the last 30 days of its life; the job image by digest; `cpu`, `memoryBytes` and `rootDiskBytes`; the `shape` labels; the egress destinations beyond the server and the object store; the start timeout (10 minutes by default). A missing setting fails at start.
- Registration is an operator step: a one-time token from naru's root (`naructl caller token`), given once with `codehub-runner machine-register`. The runner then holds the credential.
- **Isolation stated at claim** is `vm`.

**One job**
1. The driver creates a Machine named `cj-<job id>` with:
   - the job image and `command` `codehub-runner run-job`;
   - `env` holding `CODEHUB_SERVER` and `CODEHUB_JOB`, and `files` holding the job token at `/run/codehub/job-token`, mode 0400 (ADR 0077);
   - a `networkPolicy` admitting egress to the server, the object store and the configured destinations only;
   - no volume and no service, so nothing reaches it.

   The name carries the job's id, which the sweep of ADR 0080 reads.
2. It follows the Machine through `GET .../events`. The environment has ended when the phase is `stopped` or `failed` after it was `running`, and also when it is still `pending` at the start timeout.
3. On stop, and after any end, it deletes the Machine.

**Run-once under restarts.** naru starts again a Machine whose entrypoint exits. The design holds without a run-once option:
- the agent's report is taken once, and the job's token is refused from then on (ADR 0077);
- a Machine started again finds its token refused at describe and exits without running the command;
- the runner deletes the Machine when its heartbeat answers `ended`, normally well within the minute before a restart.

A run-once option, or an entrypoint exit code in the status, is asked of naru's lead and would be an addition to `v1alpha1`; the driver would use it without a new decision here.

**`check-executor`** (ADR 0047) on this driver creates the Machine with a long-lived entrypoint, runs the check's command by one exec, which bounds it at 600 seconds, its default timeout, prints the exit code and output the exec returns, and deletes the Machine.

**Caches.** Cache trees come through the job API (ADR 0049). A working-cache volume attached to the Machine, in place of downloaded trees, is executor caches' (#330), which builds on Machine volumes: a volume has a name, a size and a mount path, is kept across a stop, a start and a move, and can be seeded with `fromSnapshot`. naru's lead confirmed on 2026-12-05 that these are available now; garamsh/mvmd#833 (disk clones) is not needed for them.

## Consequences

- Each job has its own kernel, and naru's placement, capacity accounting and lost-host handling apply to jobs without codehub code.
- The driver is tested against `machineapifake` and, once naru's v1 goal ships, against orch (#328 item 3).
- A Machine is a full placement per job, so its start time is part of every job's wait. It is measured on aurora before a pool depends on it.
- The caller's key and certificate need durable storage beside the runner: a persistent volume under Kubernetes.
- Until naru offers run-once, an ended job's Machine may start once more before it is deleted, and exits at describe.
- The image is pulled by naru. Whether orch can pull from codehub's registry (ADR 0053) or only from a registry it is configured for is naru's, asked of its lead.

## Signs the decision was wrong

- Machine start time dominates job time for ordinary checks, and pooled warm microVMs that naru does not offer are needed.
- naru's Machine API cannot express what a job needs (run-once, an exit code, egress by name) within `v1alpha1` or its successor.
- naru's quotas or churn limits for a caller cannot carry a CI pool's create and delete rate.
