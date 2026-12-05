# ADR 0063: a rate limit across replicas, statement timing, and runner spans

> Status: accepted
> Date: 2026-12-05

## Context

ADR 0055 limits a principal's rate per process, so the limit multiplies with the replicas, and left a limit across them to the load balancer because a shared one needs a shared store. ADR 0056 did not time statements, finding no hook around one in sqlx, probed the pool's acquire time instead of measuring each, and had the runner send `traceparent` without exporting spans. The replicas already share PostgreSQL; a new stateful store and calls between server roles are ruled out. sqlx 0.9.0 does emit a `tracing` event with the elapsed time of each statement (`sqlx::query`) and, where asked, of each acquire (`sqlx::pool::acquire`).

Alternatives for the limit: a statement per request (a write on every call, which ADR 0055 rejected); dividing the rate by a configured replica count (wrong under autoscaling and uneven balancing); the load balancer alone (it does not know the principal). For timing: wrapping every call of the adapter (every statement and transaction changes, and a new one can forget it).

## Decision

- **`--rate-limit-scope replicas`** makes every process sharing the database take from one bucket per principal, kept as one row of PostgreSQL and changed by one statement on the database's clock. A process takes a tenth of a second of the rate at a time and drops what it has not spent within a second; an empty bucket is remembered until it holds a token. `process`, ADR 0055's limit, stays the default. Where the take fails or exceeds 250 ms the process limits by itself for 5 seconds.
- **Statements and acquires are timed from sqlx's events:** two histograms, `codehub_db_statement_seconds` labelled by the statement's text and `codehub_db_connection_acquire_seconds`, and the events themselves in the exported span of the request. The probed `codehub_db_pool_acquire_seconds` stays, since an acquire that gives up emits no event.
- **The runner exports spans** over OTLP where the environment names an endpoint: a span per job, its execution and each call, whose `traceparent` it then sends. Without an endpoint it behaves as ADR 0056 says. The export setup the binaries share is the library `otlp-export`.

## Consequences

- A principal is never given more than one bucket across replicas, except while a replica limits by itself; it can be given less, by at most the tokens other replicas hold unspent.
- A busy principal costs about ten writes a second per replica it reaches; one calling rarely costs a write a request.
- Rows of buckets that are full again are deleted once a minute by whichever process takes next.
- Statement labels are as many as the statements written, cut to 80 characters, so two long statements with the same start share a series. Statement text, which holds no bound value, reaches the trace collector and the unauthenticated scrape.
- Timing depends on the field names of sqlx's log events, which are not an interface; a test of the recording does not notice sqlx renaming them.
- The host driver removes the OTLP header variables from a job's environment, since they may hold a credential.

## Signs the decision was wrong

- The rate allowance's statement is among the slowest or most frequent in `codehub_db_statement_seconds`.
- Principals are refused well below the configured rate when their calls spread over many replicas.
- An sqlx upgrade leaves either histogram empty.
- Operators need one trace from claim to result.
