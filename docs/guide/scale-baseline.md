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
- `make loadtest-smoke` runs it with 200 files at 5 a second for 5 seconds, with no delay and then 1 ms on one seed, in the debug build, and checks that it wrote the two files.

### The runs for the figures

Each run seeds a fresh database, prints how long the seed took, and writes the figures of each rate and delay to `target/loadtest-rate-<files>-<rate>-<delay>.json`. The four runs of 1,000,000 files are one command, which seeds once and measures the four in turn.

| Files | Landings a second | Delay (ms) | Command |
|---|---|---|---|
| 100,000 | 3.5 | 0 | `make loadtest-rate LOADTEST_FILES=100000 LOADTEST_RATE=3.5 LOADTEST_DELAY_MS=0` |
| 100,000 | 3.5 | 1 | `make loadtest-rate LOADTEST_FILES=100000 LOADTEST_RATE=3.5 LOADTEST_DELAY_MS=1` |
| 100,000 | 35 | 0 | `make loadtest-rate LOADTEST_FILES=100000 LOADTEST_RATE=35 LOADTEST_DELAY_MS=0` |
| 100,000 | 35 | 1 | `make loadtest-rate LOADTEST_FILES=100000 LOADTEST_RATE=35 LOADTEST_DELAY_MS=1` |
| 1,000,000 | 3.5, 35 | 0, 1 | `make loadtest-rate LOADTEST_FILES=1000000 LOADTEST_RATE=3.5,35 LOADTEST_DELAY_MS=0,1` |

- Each runs for `LOADTEST_DURATION` seconds, 60 unless given. The issue's own command, `cargo run --release -p loadtest -- --scenario landing-rate`, is the same run at 10,000 files, 3.5 a second and no delay, with the variables of `dev/test.env` set.
- The table of figures records, for each run: landings started and succeeded, the most running at once, landing p50 / p95 / p99 from the scheduled start, land-request p50 / p95 / p99, the round trips of one land request alone (least, median, most) and per landing over the run, and the PostgreSQL CPU.

### Figures

None are recorded yet. The runs above are garamsh/codehub#505's, and their figures go here with the commit and machine they hold for.

