# ADR 0078: The Kubernetes executor driver runs each job as a bare Pod in a namespace of its own, under the restricted Pod Security standard and a deny-by-default network policy

> Status: superseded by ADR-0096
> Date: 2026-12-05

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

codehub runs on aurora's Talos Kubernetes cluster (api, db, registry and runner at codehub.garam.sh), and its runner there uses the host driver. Goal #365 asks for a Kubernetes driver that lets that runner take over this organisation's CI: many repositories' check jobs, isolated from each other, with caches and autoscaling (#328). ADR 0077 fixes what any isolating driver gives a job: the agent, a job token file, egress to the server and the object store only, no other credential, and removal afterwards.

Alternatives not taken:

- **A `Job` object per check job.** Its controller retries a failed Pod (`backoffLimit`), which would run a check twice, and a `Job` adds an object to watch and to delete. The runner is already the controller.
- **An owner reference from each job's Pod to the runner's Pod.** Kubernetes would collect the jobs when the runner's Pod goes, which also kills every in-flight job on a rolling update. The sweep below removes what a lost runner left without that.
- **Job Pods in the runner's namespace.** A network policy and a Pod Security level apply per namespace, and the runner's own Pod needs neither restriction.
- **Reading the exit code and logs from the Pod as the result.** It works on Kubernetes alone; ADR 0077 takes the result from the agent on every driver. The Pod's status is still read for the reason an environment ended without a report.

## Decision

**Selection and settings**
- `--executor kubernetes`. The driver talks to the API server with the Pod's mounted service-account credentials when run in-cluster, or a kubeconfig named by an option otherwise.
- Settings: the job namespace; the job image by digest; CPU, memory and ephemeral-storage requests, which are also the limits; an optional RuntimeClass; an optional node selector and tolerations; the start timeout (10 minutes by default). A missing namespace or image fails at start.
- **Isolation stated at claim** is `container`, or `vm` where a RuntimeClass is set and the operator states that it runs each Pod in its own virtual machine (such as Kata Containers). The driver cannot verify the runtime, so the operator's statement is the record.

**One job**
1. The driver creates a `Secret` holding the job token, then a `Pod` mounting it at `/run/codehub/job-token`, mode 0400. Both are named `codehub-job-<job id>` and carry the labels `codehub.garam.sh/pool`, `codehub.garam.sh/runner` (the runner instance's name) and `codehub.garam.sh/job`. The Secret has an owner reference to the Pod, set once the Pod exists, so Kubernetes deletes it with the Pod.
2. The Pod has one container and:
   - `restartPolicy: Never` and `activeDeadlineSeconds` of the job's timeout plus a minute, so the cluster ends a Pod the runner no longer watches;
   - `automountServiceAccountToken: false`, a service account with no role bindings, and `enableServiceLinks: false`;
   - `runAsNonRoot`, a non-zero user, `allowPrivilegeEscalation: false`, every capability dropped and the `RuntimeDefault` seccomp profile; no host namespace, host path or privileged mode;
   - requests equal to limits, so the Pod is in the Guaranteed class and is not the first evicted;
   - an `emptyDir` working directory bounded by the ephemeral-storage limit.
3. The driver watches the Pod. It ends the environment when the Pod's phase is `Succeeded` or `Failed`, and also when the Pod is unschedulable, or its image cannot be pulled, past the start timeout. The reason given with an executor error is the container's termination reason (such as `OOMKilled`), the Pod's (such as `DeadlineExceeded`, `Evicted`) or the waiting reason (such as `ImagePullBackOff`).
4. On stop the driver deletes the Pod with a grace period of 10 seconds; after any end it deletes the Pod, and the Secret goes with it.

**The namespace** is the operator's, made once per pool, and the Helm chart (ADR 0057) renders it:
- labelled `pod-security.kubernetes.io/enforce: restricted`, so the cluster refuses a Pod the driver would build wrongly;
- a `NetworkPolicy` that selects every Pod in it, admits no ingress, and admits egress to cluster DNS, to the server's address and to the object store's, and to further destinations the operator lists for what checks fetch (a package registry, for example). It admits no egress to the runner, to another Pod of the namespace, or to the API server;
- a `ResourceQuota` bounding the Pods and resources the pool may take.

**The runner's permissions** are a `Role` in the job namespace only: create, get, list, watch and delete `pods`; create, get, list, update and delete `secrets`. No `pods/exec`, `pods/attach` or `pods/log`, and nothing cluster-wide.

**`check-executor`** (ADR 0047) on this driver places the description in the Secret beside the token, and the agent, with no server, writes the last 4 KiB of its output to the container's termination message. The driver prints the container's exit code and that message, so the runner needs no `pods/log`.

**Leftovers.** The sweep of ADR 0080 lists Pods and Secrets by `codehub.garam.sh/pool` and deletes those whose job the server says no runner holds.

**Caches.** A job's build caches arrive as cache trees through the job API (ADR 0049), as on every driver. A cache on the node beside them is executor caches' (#330).

**Autoscaling.** A runner on this driver drives up to `--max-jobs` Pods (ADR 0080). Pods that do not fit stay `Pending`, and the cluster's own node autoscaler, where it has one, adds nodes for them; a Pod still pending at the start timeout releases its job.

## Consequences

- Jobs from many repositories share nodes but not a filesystem, a network path, a service account or a credential beyond their own job token. Under `container` they share the node's kernel, so a kernel escape crosses jobs; a pool that must not accept that requires `vm` (ADR 0080), met by a RuntimeClass here or by the Machine driver (ADR 0079).
- The cluster enforces the restrictions as well as the driver: a Pod the driver built wrongly is refused by the namespace's Pod Security level.
- An operator who lists no egress destinations gets jobs that reach only the server and the object store; checks that fetch packages need the list.
- On aurora, Kubernetes nodes are naru guests, so a `vm` RuntimeClass there needs nested virtualisation in those guests. Whether aurora offers it is aurora's.
- The driver is tested against a fake API server for every step above, and once on aurora (#328).

## Signs the decision was wrong

- Jobs routinely end `OOMKilled` or are evicted because requests equal to limits are set too low for the checks a pool runs, and per-check sizes are needed before this driver serves CI.
- The restricted Pod Security level refuses what ordinary checks need (such as building container images), and a pool must weaken it.
- The sweep leaves Pods and Secrets behind that only an owner reference to the runner would have removed.
