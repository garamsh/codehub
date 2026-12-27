//! What an agent records, what a scenario reports, and how the report is printed.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::time::Duration;

use serde::Serialize;

pub use crate::api::{Status, succeeded};
use crate::cpu::PostgresCpu;
use crate::logs::Logged;

/// The kind of operation a latency belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// Upload grant, upload to the store and stage call for one path.
    Stage,
    /// The land call.
    Land,
    /// The file lookup and the download from the store.
    Read,
    /// The history call.
    Log,
}

impl Kind {
    /// Every kind, in the order a report lists them.
    pub const ALL: [Self; 4] = [Self::Stage, Self::Land, Self::Read, Self::Log];

    const fn index(self) -> usize {
        match self {
            Self::Stage => 0,
            Self::Land => 1,
            Self::Read => 2,
            Self::Log => 3,
        }
    }

    /// The name a report prints.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Stage => "stage",
            Self::Land => "land",
            Self::Read => "read",
            Self::Log => "log",
        }
    }
}

/// Whether a non-success `status` of `kind` is one the harness expects: a landing that lost the
/// compare-and-swap, or conflicted with a landing made since its base, answers 409 and is retried.
const fn expected(kind: Kind, status: Status) -> bool {
    matches!(kind, Kind::Land) && status == 409
}

/// What one agent measured; recorders merge into the scenario's.
#[derive(Default)]
pub struct Recorder {
    latencies: [Vec<Duration>; 4],
    /// First land request to the successful one, per landing.
    landing_times: Vec<Duration>,
    errors: BTreeMap<Status, ErrorCount>,
    operations: u64,
    landings: u64,
    landings_retried: u64,
    landings_past_window: u64,
    lost_swaps: u64,
    conflicts: u64,
    abandoned: u64,
}

#[derive(Default, Clone, Copy)]
struct ErrorCount {
    expected: u64,
    unexpected: u64,
}

impl Recorder {
    /// Records one timed operation of `kind` that ended with `status`.
    pub fn record(&mut self, kind: Kind, latency: Duration, status: Status) {
        if let Some(samples) = self.latencies.get_mut(kind.index()) {
            samples.push(latency);
        }
        if succeeded(status) {
            return;
        }
        let count = self.errors.entry(status).or_default();
        if expected(kind, status) {
            count.expected += 1;
        } else {
            count.unexpected += 1;
        }
    }

    /// Records one finished operation of a scenario: a landing, a read or a log.
    pub const fn operation(&mut self) {
        self.operations += 1;
    }

    /// Records a landing that succeeded `took` after its first land request, after `lost_swaps`
    /// lost swaps, each retried by landing the same draft again, and `conflicts` conflicts, each
    /// retried by staging a fresh draft.
    pub fn landed(&mut self, took: Duration, lost_swaps: u64, conflicts: u64) {
        self.landing_times.push(took);
        self.landings += 1;
        self.lost_swaps += lost_swaps;
        self.conflicts += conflicts;
        if lost_swaps + conflicts > 0 {
            self.landings_retried += 1;
        }
    }

    /// Records a landing that started in the scenario's window and was still running after it.
    pub const fn ran_past_window(&mut self) {
        self.landings_past_window += 1;
    }

    /// Records the retries of a landing that did not succeed.
    pub const fn gave_up(&mut self, lost_swaps: u64, conflicts: u64) {
        self.lost_swaps += lost_swaps;
        self.conflicts += conflicts;
    }

    /// Records a landing given up on after losing every attempt it was allowed.
    pub const fn abandoned(&mut self) {
        self.abandoned += 1;
    }

    /// Adds what `other` recorded.
    pub fn merge(&mut self, other: Self) {
        for (mine, theirs) in self.latencies.iter_mut().zip(other.latencies) {
            mine.extend(theirs);
        }
        for (status, count) in other.errors {
            let mine = self.errors.entry(status).or_default();
            mine.expected += count.expected;
            mine.unexpected += count.unexpected;
        }
        self.landing_times.extend(other.landing_times);
        self.operations += other.operations;
        self.landings += other.landings;
        self.landings_retried += other.landings_retried;
        self.landings_past_window += other.landings_past_window;
        self.lost_swaps += other.lost_swaps;
        self.conflicts += other.conflicts;
        self.abandoned += other.abandoned;
    }

    /// The figures of a scenario that ran for `elapsed`.
    pub fn report(mut self, scenario: &str, agents: usize, elapsed: Duration) -> Report {
        let latency = Kind::ALL
            .iter()
            .filter_map(|kind| {
                let samples = self.latencies.get_mut(kind.index())?;
                samples.sort_unstable();
                Some(Latency {
                    kind: *kind,
                    count: samples.len() as u64,
                    p50_ms: percentile(samples, 50),
                    p95_ms: percentile(samples, 95),
                    p99_ms: percentile(samples, 99),
                })
            })
            .collect();
        let seconds = elapsed.as_secs_f64();
        Report {
            scenario: scenario.to_owned(),
            agents,
            elapsed_seconds: seconds,
            operations: self.operations,
            operations_per_second: ratio(self.operations, seconds),
            latency,
            landings: self.landings,
            landings_retried: self.landings_retried,
            landing_end_to_end: EndToEnd::of(self.landing_times),
            landings_past_window: self.landings_past_window,
            lost_swap_retries: self.lost_swaps,
            conflict_retries: self.conflicts,
            retries: self.lost_swaps + self.conflicts,
            retries_per_landing: ratio(self.lost_swaps + self.conflicts, self.landings as f64),
            abandoned: self.abandoned,
            errors: self
                .errors
                .into_iter()
                .map(|(status, count)| StatusCount {
                    status,
                    expected: count.expected,
                    unexpected: count.unexpected,
                })
                .collect(),
            external_calls: None,
            postgres_cpu: None,
            rate: None,
            server_log: None,
        }
    }
}

/// `count` per `per`; 0 where `per` is not above 0.
pub fn ratio(count: u64, per: f64) -> f64 {
    if per > 0.0 { count as f64 / per } else { 0.0 }
}

/// The nearest-rank percentile `p` of the sorted `samples`, in milliseconds; 0 for no samples.
fn percentile(samples: &[Duration], p: usize) -> f64 {
    let rank = (samples.len() * p).div_ceil(100).max(1);
    samples
        .get(rank - 1)
        .map_or(0.0, |sample| sample.as_secs_f64() * 1000.0)
}

/// Latency percentiles of one kind of operation.
#[derive(Serialize)]
pub struct Latency {
    kind: Kind,
    count: u64,
    p50_ms: f64,
    p95_ms: f64,
    p99_ms: f64,
}

/// Percentiles of the time a landing took, from its first land request or from its scheduled
/// start to its success.
#[derive(Serialize)]
pub struct EndToEnd {
    p50_ms: f64,
    p95_ms: f64,
    p99_ms: f64,
}

impl EndToEnd {
    /// The percentiles of `samples`, one per landing; 0 where there are none.
    pub fn of(mut samples: Vec<Duration>) -> Self {
        samples.sort_unstable();
        Self {
            p50_ms: percentile(&samples, 50),
            p95_ms: percentile(&samples, 95),
            p99_ms: percentile(&samples, 99),
        }
    }
}

/// How many times one non-success status was answered.
#[derive(Serialize)]
pub struct StatusCount {
    status: Status,
    /// A landing's 409, retried.
    expected: u64,
    unexpected: u64,
}

/// What the counting proxies saw during a scenario's measured period.
#[derive(Serialize)]
pub struct ExternalCalls {
    /// Requests the agents made to the API.
    pub api_requests: u64,
    /// Requests that reached the decision point.
    pub decision_calls: u64,
    /// Requests that reached the introspection endpoint.
    pub introspection_calls: u64,
    /// `decision_calls` per API request.
    pub decisions_per_request: f64,
    /// `introspection_calls` per API request.
    pub introspections_per_request: f64,
}

impl ExternalCalls {
    /// The calls the proxies counted against `api_requests`.
    pub fn new(api_requests: u64, decision_calls: u64, introspection_calls: u64) -> Self {
        let requests = api_requests as f64;
        Self {
            api_requests,
            decision_calls,
            introspection_calls,
            decisions_per_request: ratio(decision_calls, requests),
            introspections_per_request: ratio(introspection_calls, requests),
        }
    }
}

/// The database round trips of single land requests, made one at a time before the run.
#[derive(Serialize)]
pub struct RoundTrips {
    /// Land requests counted.
    pub count: u64,
    /// The fewest any one made.
    pub min: u64,
    /// The median, nearest rank.
    pub median: u64,
    /// The most any one made.
    pub max: u64,
}

impl RoundTrips {
    /// The figures of `counts`, one per land request; all 0 where there are none.
    pub fn of(mut counts: Vec<u64>) -> Self {
        counts.sort_unstable();
        let median = counts
            .get(counts.len().div_ceil(2).max(1) - 1)
            .copied()
            .unwrap_or(0);
        Self {
            count: counts.len() as u64,
            min: counts.first().copied().unwrap_or(0),
            median,
            max: counts.last().copied().unwrap_or(0),
        }
    }
}

/// What `landing-rate` asked for and what came of it.
#[derive(Serialize)]
pub struct Rate {
    /// Landings started a second, however long each took.
    pub landings_per_second: f64,
    /// Files in the repository before the run.
    pub files: u64,
    /// The delay added to each round trip to the database.
    pub database_delay_ms: f64,
    /// Landings started.
    pub arrivals: u64,
    /// Time from each landing's start as scheduled to its success.
    pub arrival_to_landed: EndToEnd,
    /// The most landings running at once.
    pub max_in_flight: usize,
    /// Round trips of one land request with nothing else landing.
    pub round_trips_per_land: RoundTrips,
    /// Every round trip made to the database while the landings ran, staging and the replicas'
    /// background work included, per landing that succeeded.
    pub round_trips_per_landing_over_run: f64,
}

/// The figures of one scenario.
#[derive(Serialize)]
pub struct Report {
    scenario: String,
    agents: usize,
    elapsed_seconds: f64,
    operations: u64,
    operations_per_second: f64,
    latency: Vec<Latency>,
    landings: u64,
    landings_retried: u64,
    /// Landing time from the first land request to the successful one, retries included.
    landing_end_to_end: EndToEnd,
    /// Landings that started in the window and were still running when it ended.
    landings_past_window: u64,
    /// Retries made by landing the same draft again after `main moved while landing`.
    lost_swap_retries: u64,
    /// Retries made in a fresh draft after a conflict.
    conflict_retries: u64,
    /// `lost_swap_retries` and `conflict_retries`.
    retries: u64,
    retries_per_landing: f64,
    /// Landings given up on after losing every attempt.
    abandoned: u64,
    errors: Vec<StatusCount>,
    /// Set by the `external` scenario.
    pub external_calls: Option<ExternalCalls>,
    /// The compose PostgreSQL service's CPU during the run.
    pub postgres_cpu: Option<PostgresCpu>,
    /// Set by the `landing-rate` scenario.
    pub rate: Option<Rate>,
    /// What the replicas logged, where `--logs` kept it.
    pub server_log: Option<Logged>,
}

impl Report {
    /// Whether no operation answered a status the scenario does not expect.
    pub fn clean(&self) -> bool {
        self.abandoned == 0 && self.errors.iter().all(|count| count.unexpected == 0)
    }

    /// The table printed to stdout.
    pub fn table(&self) -> String {
        let mut text = String::new();
        let _ = write!(text, "scenario {}: ", self.scenario);
        if self.agents > 0 {
            let _ = write!(text, "{} agents, ", self.agents);
        }
        let _ = writeln!(
            text,
            "{:.1} s, {} operations, {:.1} operations/s",
            self.elapsed_seconds, self.operations, self.operations_per_second
        );
        if let Some(rate) = &self.rate {
            let _ = writeln!(
                text,
                "  {:.1} landings/s asked, {} files, {:.1} ms added to each database round trip; {} started, at most {} at once",
                rate.landings_per_second,
                rate.files,
                rate.database_delay_ms,
                rate.arrivals,
                rate.max_in_flight
            );
            let _ = writeln!(
                text,
                "  landing (scheduled start to success): p50 {:.1} ms, p95 {:.1} ms, p99 {:.1} ms",
                rate.arrival_to_landed.p50_ms,
                rate.arrival_to_landed.p95_ms,
                rate.arrival_to_landed.p99_ms
            );
            let round_trips = &rate.round_trips_per_land;
            let _ = writeln!(
                text,
                "  database round trips of one land request alone: min {}, median {}, max {} ({} requests); over the run {:.1} per landing",
                round_trips.min,
                round_trips.median,
                round_trips.max,
                round_trips.count,
                rate.round_trips_per_landing_over_run
            );
        }
        let _ = writeln!(
            text,
            "  {:<6} {:>8} {:>10} {:>10} {:>10}",
            "kind", "count", "p50 ms", "p95 ms", "p99 ms"
        );
        for latency in &self.latency {
            let _ = writeln!(
                text,
                "  {:<6} {:>8} {:>10.1} {:>10.1} {:>10.1}",
                latency.kind.name(),
                latency.count,
                latency.p50_ms,
                latency.p95_ms,
                latency.p99_ms
            );
        }
        let _ = writeln!(
            text,
            "  landings {}, of which retried {}; retries {} ({:.3} per landing): {} lost swaps, {} conflicts",
            self.landings,
            self.landings_retried,
            self.retries,
            self.retries_per_landing,
            self.lost_swap_retries,
            self.conflict_retries
        );
        let _ = writeln!(
            text,
            "  landing (first request to last): p50 {:.1} ms, p95 {:.1} ms, p99 {:.1} ms",
            self.landing_end_to_end.p50_ms,
            self.landing_end_to_end.p95_ms,
            self.landing_end_to_end.p99_ms
        );
        let _ = writeln!(
            text,
            "  landings still running at the window's end: {}",
            self.landings_past_window
        );
        if let Some(cpu) = &self.postgres_cpu {
            let _ = writeln!(
                text,
                "  postgres cpu (cores): median {:.2}, max {:.2} ({} samples)",
                cpu.median_cores,
                cpu.max_cores,
                cpu.samples.len()
            );
        }
        if self.abandoned > 0 {
            let _ = writeln!(
                text,
                "  landings abandoned after repeated 409: {}",
                self.abandoned
            );
        }
        if self.errors.is_empty() {
            let _ = writeln!(text, "  errors: none");
        }
        for count in &self.errors {
            let _ = writeln!(
                text,
                "  errors: status {}: {} expected, {} unexpected",
                count.status, count.expected, count.unexpected
            );
        }
        if let Some(calls) = &self.external_calls {
            let _ = writeln!(
                text,
                "  external: {} API requests; decision point {} calls ({:.2} per request); introspection {} calls ({:.2} per request)",
                calls.api_requests,
                calls.decision_calls,
                calls.decisions_per_request,
                calls.introspection_calls,
                calls.introspections_per_request
            );
        }
        if let Some(logged) = &self.server_log {
            text.push_str(&logged.lines());
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn millis(values: &[u64]) -> Vec<Duration> {
        values.iter().map(|ms| Duration::from_millis(*ms)).collect()
    }

    #[test]
    fn takes_the_nearest_rank_percentile_of_sorted_samples() {
        let samples = millis(&(1..=100).collect::<Vec<_>>());
        assert_eq!(percentile(&samples, 50), 50.0);
        assert_eq!(percentile(&samples, 95), 95.0);
        assert_eq!(percentile(&samples, 99), 99.0);
        assert_eq!(percentile(&millis(&[7]), 99), 7.0);
        // A rank that is not whole rounds up: 9.5 of 10 samples is the tenth.
        let ten = millis(&(1..=10).collect::<Vec<_>>());
        assert_eq!(percentile(&ten, 95), 10.0);
        assert_eq!(percentile(&[], 50), 0.0);
    }

    #[test]
    fn counts_a_lost_landing_as_expected_and_any_other_failure_as_unexpected() {
        let mut recorder = Recorder::default();
        recorder.record(Kind::Land, Duration::ZERO, 409);
        recorder.record(Kind::Land, Duration::ZERO, 200);
        assert!(recorder.report("t", 1, Duration::from_secs(1)).clean());

        // The control: the same status of another kind, and another status of a landing, are not.
        for (kind, status) in [(Kind::Read, 409), (Kind::Land, 500), (Kind::Stage, 0)] {
            let mut recorder = Recorder::default();
            recorder.record(kind, Duration::ZERO, status);
            assert!(!recorder.report("t", 1, Duration::from_secs(1)).clean());
        }

        // A landing given up on after repeated 409s is not clean either.
        let mut recorder = Recorder::default();
        recorder.abandoned();
        assert!(!recorder.report("t", 1, Duration::from_secs(1)).clean());
    }

    #[test]
    fn merges_what_agents_recorded_and_derives_retries_per_landing() {
        let mut first = Recorder::default();
        first.record(Kind::Land, Duration::from_millis(10), 409);
        first.landed(Duration::from_millis(10), 1, 0);
        first.operation();
        let mut second = Recorder::default();
        second.record(Kind::Land, Duration::from_millis(30), 200);
        second.record(Kind::Land, Duration::from_millis(20), 409);
        second.record(Kind::Land, Duration::from_millis(30), 409);
        second.landed(Duration::from_millis(30), 1, 2);
        second.operation();
        first.merge(second);

        let report = first.report("t", 2, Duration::from_secs(2));
        assert_eq!(report.operations, 2);
        assert_eq!(report.landings, 2);
        assert_eq!(report.landings_retried, 2);
        assert_eq!(report.lost_swap_retries, 2);
        assert_eq!(report.conflict_retries, 2);
        assert_eq!(report.retries, 4);
        assert_eq!(report.retries_per_landing, 2.0);
        assert_eq!(report.operations_per_second, 1.0);
        let land = report.latency.iter().find(|l| l.kind == Kind::Land);
        assert_eq!(land.map(|l| l.count), Some(4));
    }

    #[test]
    fn takes_landing_percentiles_over_the_whole_landing_not_its_requests() {
        let mut recorder = Recorder::default();
        // One landing of 100 whose retries took 60 s, with a 10 ms request each.
        for took in 1..=99 {
            recorder.record(Kind::Land, Duration::from_millis(10), 200);
            recorder.landed(Duration::from_millis(took), 0, 0);
        }
        recorder.record(Kind::Land, Duration::from_millis(10), 200);
        recorder.landed(Duration::from_secs(60), 150, 0);

        let report = recorder.report("t", 1, Duration::from_secs(1));
        assert_eq!(report.landing_end_to_end.p50_ms, 50.0);
        assert_eq!(report.landing_end_to_end.p95_ms, 95.0);
        assert_eq!(report.landing_end_to_end.p99_ms, 99.0);
        // The per-request p99 stays at 10 ms, which is what hid the tail.
        let land = report.latency.iter().find(|l| l.kind == Kind::Land);
        assert_eq!(land.map(|l| l.p99_ms), Some(10.0));
        // Without landings the figures are 0, as for no requests.
        let none = Recorder::default().report("t", 1, Duration::from_secs(1));
        assert_eq!(none.landing_end_to_end.p99_ms, 0.0);
    }

    #[test]
    fn counts_landings_still_running_at_the_end_of_the_window_across_agents() {
        let mut first = Recorder::default();
        first.ran_past_window();
        let mut second = Recorder::default();
        second.ran_past_window();
        second.ran_past_window();
        first.merge(second);
        assert_eq!(
            first
                .report("t", 2, Duration::from_secs(1))
                .landings_past_window,
            3
        );
        assert_eq!(
            Recorder::default()
                .report("t", 1, Duration::from_secs(1))
                .landings_past_window,
            0
        );
    }

    #[test]
    fn takes_the_least_median_and_most_round_trips_of_the_probes() {
        let figures = RoundTrips::of(vec![9, 3, 4, 3, 30]);
        assert_eq!(
            (figures.count, figures.min, figures.median, figures.max),
            (5, 3, 4, 30)
        );
        let even = RoundTrips::of(vec![5, 1, 2, 8]);
        assert_eq!(even.median, 2);
        let none = RoundTrips::of(Vec::new());
        assert_eq!((none.count, none.min, none.median, none.max), (0, 0, 0, 0));
    }

    #[test]
    fn prints_the_rate_figures_and_leaves_out_agents_where_there_are_none() {
        let mut report = Recorder::default().report("landing-rate", 0, Duration::from_secs(1));
        report.rate = Some(Rate {
            landings_per_second: 35.0,
            files: 100,
            database_delay_ms: 0.0,
            arrivals: 35,
            arrival_to_landed: EndToEnd::of(millis(&[10])),
            max_in_flight: 2,
            round_trips_per_land: RoundTrips::of(vec![5]),
            round_trips_per_landing_over_run: 50.0,
        });
        let table = report.table();
        assert!(table.starts_with("scenario landing-rate: 1.0 s"), "{table}");
        assert!(
            table.contains("35.0 landings/s asked, 100 files"),
            "{table}"
        );
        assert!(
            table.contains("min 5, median 5, max 5 (1 requests)"),
            "{table}"
        );
        // The control: a scenario of agents names them, and prints no rate figures.
        let agents = Recorder::default().report("disjoint", 200, Duration::from_secs(1));
        let table = agents.table();
        assert!(
            table.starts_with("scenario disjoint: 200 agents, "),
            "{table}"
        );
        assert!(!table.contains("landings/s asked"), "{table}");
    }
}
