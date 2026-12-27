# Scale baseline

Throughput and latency of codehub at 200 concurrent agents, and of landings started at a given rate, measured with the load harness `loadtest/` (`make loadtest`, `make loadtest-rate`; `crates/loadtest` before garamsh/codehub#446 bundle A), and the commit and machine each figure holds for.

## How it is measured

- `make loadtest` builds the release binaries and runs `loadtest/` against two `codehub` replicas. The replicas share the PostgreSQL, RustFS, Keycloak and Cerbos services of `compose.yaml`.
- 200 agents drive the HTTP API for 60 seconds per scenario. A landing stages 20 paths.
- The harness answers a 409 whose detail starts with "main moved" by landing the same draft again, and counts it as a lost swap. It answers any other 409 by staging again, and counts it as a conflict.
- There is no fixed target. A figure is compared only with another taken on the same machine with the same harness.

| Scenario | What each agent does |
|---|---|
| `disjoint` | Lands changes to paths no other agent touches |
| `same-file` | Lands changes to its own region of one file shared by every agent |
| `read-heavy` | Mostly reads files and history, and sometimes lands |
| `external` | Lands changes to many paths, with authorisation through AuthZEN (Cerbos), its bearer token by `private_key_jwt` from a stand-in token endpoint in the harness (`loadtest/src/tokens.rs`), and identity through introspection (Keycloak) |

## Before any improvement

Commit `1cdea4a5f773cedcc53c73c44a8e99a76ffc94d2`, on 12 x AMD Ryzen 5 9600X with 31248 MiB of memory. Pool size 10 per replica, the default at that commit.

| Scenario | Operations/s | Landings | Land p50 / p95 / p99 (ms) | Retries per landing | Lost swaps | Conflicts |
|---|---|---|---|---|---|---|
| `disjoint` | 5.5 | 335 | 421.9 / 4427.2 / 5685.9 | 36.4 | 12187 | 0 |
| `same-file` | 9.1 | 557 | 610.5 / 1552.9 / 2153.5 | 29.1 | 16114 | 103 |
| `read-heavy` | 154.5 | 710 | 464.0 / 2014.4 / 3214.9 | 20.6 | 14604 | 0 |
| `external` | 2.3 | 144 | 717.4 / 2928.6 / 3802.1 | 69.4 | 9996 | 0 |

- Land latency is per landing request, so a landing retried N times counts N + 1 requests.
- `read-heavy` reads: p50 34.6 ms, p95 87.5 ms, p99 261.5 ms. History: p50 49.6 ms, p95 125.0 ms, p99 342.1 ms.
- `same-file` staging: p50 67.8 ms, p95 3017.6 ms, p99 4084.8 ms.
- `external`: 23540 API requests made 263280 decision-point calls, 11.18 per request, and 23540 introspection calls, 1.00 per request.
- In `disjoint`, 62 of the 335 landings were retried, and those 62 took the 12187 lost swaps between them.

## Findings

- **Lost swaps dominate.** Every scenario spends 20 to 70 retries per landing, and nearly every retry is a lost compare-and-swap on `main`, not a conflict. Each one goes back to the client, which pays a round trip, the authorisation of every staged path, a draft read and a rebase. ADR 0036 moves the retry into the server.
- **Authorisation is asked once per path.** In `external` mode a landing of 20 paths asks the decision point 20 times on every attempt. ADR 0038 asks once per request.
- **The connection pool limits reads.** A sweep of the pool size per replica, at 30 seconds per scenario on the same commit and machine, ADR 0037:

| Pool size | `disjoint` operations/s | `disjoint` land p50 (ms) | `read-heavy` operations/s |
|---|---|---|---|
| 4 | 11.6 | 479 | 140.5 |
| 10 | 4.6 | 370 | 165.8 |
| 40 | 19.5 | 257 | 215.6 |

- `disjoint` throughput varies widely between runs at one pool size, because a few landings take most of the lost swaps. `read-heavy` throughput and `disjoint` land p50 move in one direction with the pool size.

## After the server-side retry and the landing gate

Two runs back to back on the same machine, with other projects loading it: load average 7 to 34 on 12 cores during both. Pool size 40 per replica.

- **Before**: main at `595f4c3476ea656417705560beccb86fc3391685`, with no server-side retry. Decisions are still asked once per path at both commits: ADR 0038 is decided and not yet built (#119).
- **After**: PR #125 at `68b887dd9202134f547ab6d75b4ca2b75c375b14` merged onto it (merge `e80ee3e992fca2e59de61c62539d0a7254c55cba`), with the server-side retry (ADR 0036, 32 attempts) and the fair gate in each process (ADR 0039). PR #125 merged as `edb866a` at head `8571c2f`, which differs from `68b887d` only in a test file.

| Scenario | Operations/s before → after | Landings before → after | Land p50 / p95 / p99 (ms) before | Land p50 / p95 / p99 (ms) after | Lost swaps at the client before → after |
|---|---|---|---|---|---|
| `disjoint` | 8.6 → 41.1 | 533 → 3237 | 780.1 / 1878.3 / 5817.0 | 1893.3 / 5488.9 / 63625.7 | 11989 → 18 |
| `same-file` | 10.4 → 31.7 | 632 → 2361 | 637.4 / 1472.0 / 1800.9 | 2608.5 / 7635.2 / 64983.6 | 16104 → 25 |
| `read-heavy` | 152.8 → 266.5 | 732 → 1960 | 504.0 / 1980.2 / 3482.5 | 3253.1 / 38136.4 / 65016.0 | 14687 → 14 |
| `external` | 3.1 → 19.3 | 195 → 1443 | 861.9 / 1786.6 / 3522.8 | 3771.8 / 59266.8 / 61827.8 | 11295 → 12 |

- Land latency is per request, so the two columns measure different things. Before, a landing that lost the swap was retried by the client: in `disjoint`, 79 of 533 landings took the 11989 lost swaps between them, about 152 requests each, about 2 minutes end to end. After, nearly every landing is one request, and its latency includes the wait at the gate.
- After, land p99 is 61.8 to 65.0 s in every scenario, and each scenario ran 72.8 to 78.8 s against a window of 60 s. The tail is not explained; ADR 0039 names it among the signs to watch.
- `same-file` conflicts: 121 before, 30 after.
- `read-heavy` reads after: p50 1.9 ms, p95 15.0 ms, p99 66.0 ms. History: p50 19.7 ms, p95 192.3 ms, p99 394.1 ms.
- `external` after: 59175 API requests made 205170 decision-point calls, 3.47 per request, against 11.08 before: fewer landings are retried, so fewer requests ask for every staged path again.
- PostgreSQL CPU, sampled every 10 seconds with `docker stats` beside the harness: a median of about 2.0 cores, at most 2.7, before; a median of about 0.9 cores, at most 3.3, after. ADR 0040 reads the trigger for distributed SQL from this figure. `make loadtest` now reports the PostgreSQL CPU per scenario, from the container's cgroup `cpu.stat` read every second; the figures above are not re-measured.

## Landings at a given rate

The scenario `landing-rate` (`make loadtest-rate`) measures landing at the rates ADR 0114 calculates: 3.5 landings a second at the target's peak, 35 at ten times it.

- **Open loop.** A landing starts every `1 / rate` seconds whether or not the ones before have answered, and its time is counted from when it was due to start, so a server that falls behind shows as latency and not as a lower rate.
- **A repository of a chosen size.** Before the run the repository is seeded with `--files` files, a hundred to a folder, landed in drafts of 1,000, 16 at once. Each landing then changes `--paths-per-landing` (20) of those files, each landing different ones.
- **A delay to the database.** The two replicas reach PostgreSQL through a relay in the harness, which holds what a replica sends for `--database-delay-ms` before passing it on, so each round trip takes that much longer. The answers are not held, and the seed runs before the delay starts.
- **Round trips.** The relay counts a round trip each time a replica writes after an answer. Before the run, 10 landings are landed one at a time and the round trips of each land request alone are counted: the least, the median and the most are printed. Every round trip of the run, staging and the replicas' background work included, is also divided by the landings that succeeded.
- **Its own window.** A landing that starts in the window runs to its end; none is cut at the deadline. A run fails where any landing does not succeed.
- **One seed, several measurements.** `--rate` and `--database-delay-ms` take comma-separated lists, and each rate is measured at each delay, rate by rate, on the one seed. Each measurement starts once every landing of the one before has ended, counts its own round trips first, and changes files the ones before did not. Each prints its table and writes its own JSON; one that fails does not stop the rest, and the exit code says so at the end. The harness fetches its tokens again every minute, so a seed of hours keeps a valid one.
- **The replicas' logs.** With `--logs <folder>`, as `make loadtest-rate` gives it, each replica's log is written to a file with tokens and signed URLs cut out, each replica's `/metrics` is saved after the seed and after each measurement, and each table ends with the requests logged by status and the server errors by cause.
- `make loadtest-smoke` runs it with 200 files at 5 a second for 5 seconds, with no delay and then 1 ms on one seed, in the debug build, and checks that it wrote the two files and a log.

### The runs for the figures

The workflow `loadtest` (`.github/workflows/loadtest.yml`, run by hand) runs one of the commands below on one GitHub-hosted runner, under `ulimit -n 65536`, and keeps the tables, the JSON files, the logs and the metrics as its artifact. Its inputs name the commit whose server is measured, the file count, the rates and the delays. Each command seeds a fresh database once, prints how long the seed took, measures each rate at each delay on it, and writes `target/loadtest-rate-<files>-<rate>-<delay>.json`. The harness holds more connections at 35 a second than the common default of 1,024 open files allows.

| Files | Landings a second | Delay (ms) | Command |
|---|---|---|---|
| 100,000 | 3.5, 35 | 0, 1 | `make loadtest-rate LOADTEST_FILES=100000 LOADTEST_RATE=3.5,35 LOADTEST_DELAY_MS=0,1` |
| 1,000,000 | 3.5, 35 | 0, 1 | `make loadtest-rate LOADTEST_FILES=1000000 LOADTEST_RATE=3.5,35 LOADTEST_DELAY_MS=0,1` |

- Each runs for `LOADTEST_DURATION` seconds, 60 unless given. The issue's own command, `cargo run --release -p loadtest -- --scenario landing-rate`, is the same run at 10,000 files, 3.5 a second and no delay, with the variables of `dev/test.env` set.
- The table of figures records, for each run: landings started and succeeded, the most running at once, landing p50 / p95 / p99 from the scheduled start, land-request p50 / p95 / p99, the round trips of one land request alone (least, median, most) and per landing over the run, and the PostgreSQL CPU.

### Figures

Measured on 2026-12-27 at 30e5fb7deca8b611ce7b8c8876393b20055601c2 (the server of that commit, with the log capture of the harness added), 100,000 files, by two runs of the workflow side by side, each on a runner of its own. **A figure here is compared only with one taken by the same workflow on the same runner label**, and the two runs show how much two such runners differ. 1,000,000 files are not measured.

| | Run A | Run B |
|---|---|---|
| Runner | `ubuntu-24.04`, image 20261129.29.1 | `ubuntu-24.04`, image 20261129.29.1 |
| CPU | 4 × AMD EPYC 9V45 | 4 × AMD EPYC 9V74 |
| Memory / disk | 15,983 MiB / 145 GB | 15,983 MiB / 145 GB |
| Seed of 100,000 files | 2,020.9 s | 2,390.8 s |

The replicas, the harness and the services share the runner's 4 CPUs. The run queue averaged 24 (A) and 20 (B) over the whole job, so these are figures of a runner with less CPU than the load asks for.

Times are p50 / p95 / p99 in seconds. "Landing" counts from the scheduled start to success. "Land request" is every land request, failed ones included. "Round trips" are those of one land request alone (least, median, most).

| Rate / delay | Run | Started / succeeded | Most at once | Landing | Land request | Round trips | Per landing over the run | PostgreSQL CPU, cores (median / max) |
|---|---|---|---|---|---|---|---|---|
| 3.5 / 0 ms | A | 210 / 210 | 194 | 92.6 / 97.5 / 98.7 | 38.3 / 67.3 / 69.0 | 3,211, 3,230, 3,265 | 5,644 | 1.92 / 2.19 |
| 3.5 / 0 ms | B | 210 / 210 | 199 | 93.6 / 96.6 / 97.3 | 37.5 / 60.2 / 63.3 | 3,210, 3,235, 3,286 | 5,623 | 1.96 / 2.53 |
| 3.5 / 1 ms | A | 210 / 210 | 200 | 97.4 / 101.3 / 102.3 | 39.4 / 71.7 / 73.3 | 3,301, 3,306, 3,332 | 5,637 | 1.91 / 2.16 |
| 3.5 / 1 ms | B | 210 / 210 | 195 | 96.2 / 99.8 / 100.3 | 38.9 / 64.5 / 67.0 | 3,263, 3,286, 3,333 | 5,638 | 1.93 / 2.57 |
| 35 / 0 ms | A | 2,100 / 184 | 1,026 | 357.8 / 371.9 / 387.4 | 28.2 / 42.1 / 70.4 | 3,206, 3,235, 3,252 | 14,319 | 2.22 / 2.61 |
| 35 / 0 ms | B | 2,100 / 2 | 1,080 | 378.2 / 378.2 / 378.2 | 0.002 / 82.6 / 82.6 | 3,212, 3,217, 3,280 | 1,031,495 | 2.39 / 2.80 |
| 35 / 1 ms | A | 2,100 / 29 | 1,026 | 321.3 / 323.5 / 323.9 | 8.9 / 9.9 / 10.1 | 3,257, 3,277, 3,308 | 63,926 | 2.33 / 2.60 |
| 35 / 1 ms | B | 2,100 / 0 | 1,036 | none | none | 3,260, 3,280, 3,299 | none | 2.49 / 2.95 |

At 3.5 a second every landing succeeded and no request failed, but the 210 took about 146 to 150 s to finish: about 1.4 a second were completed.

At 35 a second no request answered 500. The failures were two:

| Run, delay | 503 | 401 |
|---|---|---|
| A, 0 ms | 1,076 | 840 |
| A, 1 ms | 1,076 | 995 |
| B, 0 ms | 1,076 | 1,022 |
| B, 1 ms | 1,076 | 1,024 |

- **503:** each replica serves 512 requests at once (`--max-in-flight`), 1,024 together, and 2,100 landings less 1,024 is 1,076.
- **401:** in the harness these runs used, a landing kept the token it took when it started, and the realm's tokens last 300 s, so a landing still running then was refused. That was the harness's limit and not the server's: **the successes and latencies at 35 a second are not a measure of what the server can complete**. The harness now sends the newest token it has fetched on each request; the figures at 35 a second are not measured again yet.

Where the time of a landing goes at 3.5 a second, from the replicas' metrics (run A / run B, delay 0; 220 landings with the probes):

| | Mean |
|---|---|
| Land request | 41.4 / 39.7 s |
| of which waiting at the repository's landing gate | 13.7 / 15.2 s |
| Gate held | 1.0 / 1.0 s |
| `select encoding from trees`, about 1,000 times a landing | 6.7 / 6.3 ms each |
| `select address from content_holds`, 60 times a landing | 92 / 120 ms each |
| Acquiring a database connection, all requests | 27 / 23 ms each |

The rest of a landing's time before its land request is staging its 20 files (stage p50 2.4 / 2.6 s each).
