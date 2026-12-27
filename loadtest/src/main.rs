//! A load harness for codehub: many concurrent agents, or landings started at a set rate, drive two
//! `codehub` replicas over HTTP against the compose services, and the figures of each scenario are
//! printed. It exits non-zero
//! where a replica dies or an operation answers a status the scenario does not expect.

mod cpu;
mod host;
mod logs;
mod proxy;
mod remote;
mod scenario;
mod services;
mod stats;
mod tokens;

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, ValueEnum};
use loadtest::api;
use serde::Serialize;

use crate::host::Host;
use crate::scenario::{Limit, Pace, Plan, Scenario, Server};
use crate::stats::Report;

/// Why the harness could not finish.
#[derive(Debug)]
pub struct Failure(String);

impl Failure {
    /// A failure with `message`.
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&logs::redact(&self.0))
    }
}

impl std::error::Error for Failure {}

macro_rules! failure_from {
    ($($error:ty),*) => {$(
        impl From<$error> for Failure {
            fn from(error: $error) -> Self {
                Self(error.to_string())
            }
        }
    )*};
}

failure_from!(
    std::io::Error,
    reqwest::Error,
    sqlx::Error,
    serde_json::Error
);

/// Which scenarios to run.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum Choice {
    All,
    Disjoint,
    SameFile,
    ReadHeavy,
    External,
    LandingRate,
}

impl Choice {
    fn scenarios(self) -> Vec<Scenario> {
        match self {
            Self::All => Scenario::ALL.to_vec(),
            Self::Disjoint => vec![Scenario::Disjoint],
            Self::SameFile => vec![Scenario::SameFile],
            Self::ReadHeavy => vec![Scenario::ReadHeavy],
            Self::External => vec![Scenario::External],
            Self::LandingRate => vec![Scenario::LandingRate],
        }
    }
}

#[derive(Parser)]
#[command(about = "Drives codehub with many concurrent agents and reports the figures")]
struct Cli {
    /// The scenario to run; `all` runs the four of agents, not `landing-rate`.
    #[arg(long, value_enum, default_value_t = Choice::All)]
    scenario: Choice,
    /// Concurrent agents, each with a draft of its own.
    #[arg(long, default_value_t = 200, value_parser = clap::value_parser!(u32).range(1..))]
    agents: u32,
    /// Seconds each scenario runs; 10 where neither this nor `--operations` is given.
    #[arg(long, conflicts_with = "operations", value_parser = clap::value_parser!(u64).range(1..))]
    duration: Option<u64>,
    /// Operations each agent makes, instead of a duration; in `landing-rate`, the landings started.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    operations: Option<u64>,
    /// Files each landing of `external` and `landing-rate` stages.
    #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..))]
    paths_per_landing: u32,
    /// Landings `landing-rate` starts a second, however long each takes; several, comma-separated,
    /// are measured one after another on one seed.
    #[arg(long, value_delimiter = ',', default_value = "3.5", value_parser = positive)]
    rate: Vec<f64>,
    /// Files `landing-rate` seeds the repository with before it starts landing.
    #[arg(long, default_value_t = 10_000, value_parser = clap::value_parser!(u64).range(1..))]
    files: u64,
    /// Milliseconds `landing-rate` adds to each round trip to the database, through its relay;
    /// several, comma-separated, are each measured at every rate.
    #[arg(long, value_delimiter = ',', default_value = "0", value_parser = not_negative)]
    database_delay_ms: Vec<f64>,
    /// Also write the figures, the commit and the machine to this file as JSON; `landing-rate`
    /// writes a file for each rate and delay, `-<rate>-<delay>` added to this name.
    #[arg(long)]
    json: Option<PathBuf>,
    /// Write each replica's log to a file in this folder, with tokens and signed URLs cut out,
    /// and its metrics after each measurement; the statuses and server errors it logged are
    /// reported with the figures.
    #[arg(long)]
    logs: Option<PathBuf>,
    #[command(flatten)]
    remote: remote::Options,
}

/// A number above 0.
fn positive(text: &str) -> Result<f64, String> {
    match text.parse::<f64>() {
        Ok(value) if value.is_finite() && value > 0.0 => Ok(value),
        _ => Err(format!("{text} is not a number above 0")),
    }
}

/// A number of 0 or more.
fn not_negative(text: &str) -> Result<f64, String> {
    match text.parse::<f64>() {
        Ok(value) if value.is_finite() && value >= 0.0 => Ok(value),
        _ => Err(format!("{text} is not a number of 0 or more")),
    }
}

#[derive(Serialize)]
struct Parameters {
    agents: u32,
    replicas: u32,
    duration_seconds: Option<u64>,
    operations_per_agent: Option<u64>,
    paths_per_landing: u32,
    landings_per_second: f64,
    files: u64,
    database_delay_ms: f64,
}

#[derive(Serialize)]
struct Output<'a> {
    host: &'a Host,
    parameters: Parameters,
    scenarios: &'a [Report],
}

/// Each of `rates` at each of `delays_ms`, rate by rate, as (rate, delay in milliseconds).
fn combinations(rates: &[f64], delays_ms: &[f64]) -> Vec<(f64, f64)> {
    rates
        .iter()
        .flat_map(|rate| delays_ms.iter().map(move |delay| (*rate, *delay)))
        .collect()
}

/// `path` with `-<rate>-<delay>` added before its extension.
fn per_combination(path: &Path, rate: f64, delay_ms: f64) -> PathBuf {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let name = match path.extension() {
        Some(extension) => format!("{stem}-{rate}-{delay_ms}.{}", extension.to_string_lossy()),
        None => format!("{stem}-{rate}-{delay_ms}"),
    };
    path.with_file_name(name)
}

fn write_json(path: &Path, output: &Output<'_>) -> Result<(), Failure> {
    std::fs::write(path, serde_json::to_string_pretty(output)?)?;
    Ok(())
}

async fn run(cli: &Cli) -> Result<bool, Failure> {
    if cli.remote.print_token {
        return remote::print_token(&cli.remote).await;
    }
    if let Some(path) = &cli.remote.verify {
        return remote::verify(&cli.remote, path).await;
    }
    if cli.remote.server.is_some() {
        return remote::run(&cli.remote, cli.agents, cli.duration.unwrap_or(10)).await;
    }
    let binary = std::env::current_exe()?.with_file_name("codehub");
    if !binary.exists() {
        return Err(Failure::new(format!(
            "{} is not built; run `cargo build -p codehub` first",
            binary.display()
        )));
    }
    let (limit, duration_seconds, operations_per_agent) = match (cli.duration, cli.operations) {
        (_, Some(count)) => (Limit::Operations(count), None, Some(count)),
        (Some(seconds), None) => (
            Limit::Duration(Duration::from_secs(seconds)),
            Some(seconds),
            None,
        ),
        (None, None) => (Limit::Duration(Duration::from_secs(10)), Some(10), None),
    };
    let landing_rate = matches!(cli.scenario, Choice::LandingRate);
    let combinations = combinations(&cli.rate, &cli.database_delay_ms);
    let single = if let [combination] = combinations.as_slice() {
        Some(*combination)
    } else {
        None
    };
    if single.is_none() && !landing_rate {
        return Err(Failure::new(
            "several rates or delays are measured by `landing-rate` alone",
        ));
    }
    let paces: Vec<Pace> = combinations
        .iter()
        .map(|(rate, delay_ms)| Pace {
            rate: *rate,
            database_delay: Duration::from_secs_f64(delay_ms / 1000.0),
        })
        .collect();
    let plan = Plan {
        agents: cli.agents as usize,
        limit,
        paths_per_landing: cli.paths_per_landing as usize,
        files: cli.files,
    };
    let parameters = |landings_per_second, database_delay_ms| Parameters {
        agents: cli.agents,
        replicas: 2,
        duration_seconds,
        operations_per_agent,
        paths_per_landing: cli.paths_per_landing,
        landings_per_second,
        files: cli.files,
        database_delay_ms,
    };
    let host = Host::read();
    println!("{}", host.line());
    if let Some(folder) = &cli.logs {
        std::fs::create_dir_all(folder)?;
    }
    let server = Server {
        binary: &binary,
        logs: cli.logs.as_deref(),
    };
    let mut reports = Vec::new();
    for scenario in cli.scenario.scenarios() {
        scenario::run(scenario, plan, &paces, server, |report| {
            println!("{}", report.table());
            if let (Some(path), Some(rate)) = (&cli.json, &report.rate) {
                let (rate, delay_ms) = (rate.landings_per_second, rate.database_delay_ms);
                write_json(
                    &per_combination(path, rate, delay_ms),
                    &Output {
                        host: &host,
                        parameters: parameters(rate, delay_ms),
                        scenarios: std::slice::from_ref(&report),
                    },
                )?;
            }
            reports.push(report);
            Ok(())
        })
        .await?;
    }
    if let (Some(path), Some((rate, delay_ms)), false) = (&cli.json, single, landing_rate) {
        write_json(
            path,
            &Output {
                host: &host,
                parameters: parameters(rate, delay_ms),
                scenarios: &reports,
            },
        )?;
    }
    Ok(reports.iter().all(Report::clean))
}

#[tokio::main]
async fn main() -> ExitCode {
    match run(&Cli::parse()).await {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => {
            eprintln!(
                "loadtest: the run did not pass (an unexpected status, a lost landing or a recovery too slow)"
            );
            ExitCode::FAILURE
        }
        Err(failure) => {
            eprintln!("loadtest: {failure}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_a_rate_above_0_and_a_delay_of_0_or_more() {
        assert_eq!(positive("3.5"), Ok(3.5));
        assert_eq!(not_negative("0"), Ok(0.0));
        assert_eq!(not_negative("1"), Ok(1.0));
        // The control: 0 is a delay but not a rate, and a negative or non-finite number is neither.
        assert!(positive("0").is_err());
        for text in ["-1", "inf", "NaN", "fast"] {
            assert!(positive(text).is_err(), "{text}");
            assert!(not_negative(text).is_err(), "{text}");
        }
    }

    #[test]
    fn reads_the_landing_rate_command_the_issue_names() {
        let cli = Cli::try_parse_from([
            "loadtest",
            "--scenario",
            "landing-rate",
            "--files",
            "100000",
            "--rate",
            "35",
            "--database-delay-ms",
            "1",
        ])
        .unwrap();
        assert!(matches!(cli.scenario, Choice::LandingRate));
        assert_eq!(
            (cli.files, cli.rate, cli.database_delay_ms),
            (100_000, vec![35.0], vec![1.0])
        );
        // Unnamed, the rate is the target's peak and the delay none.
        let defaults = Cli::try_parse_from(["loadtest", "--scenario", "landing-rate"]).unwrap();
        assert_eq!(
            (defaults.files, defaults.rate, defaults.database_delay_ms),
            (10_000, vec![3.5], vec![0.0])
        );
    }

    #[test]
    fn measures_each_rate_at_each_delay_from_comma_separated_lists() {
        let cli = Cli::try_parse_from([
            "loadtest",
            "--scenario",
            "landing-rate",
            "--rate",
            "3.5,35",
            "--database-delay-ms",
            "0,1",
        ])
        .unwrap();
        assert_eq!(
            combinations(&cli.rate, &cli.database_delay_ms),
            vec![(3.5, 0.0), (3.5, 1.0), (35.0, 0.0), (35.0, 1.0)]
        );
        // Every item is checked: a list with one rate of 0 is refused as a single 0 is.
        assert!(Cli::try_parse_from(["loadtest", "--rate", "3.5,0"]).is_err());
    }

    #[test]
    fn names_each_combinations_json_by_its_rate_and_delay() {
        assert_eq!(
            per_combination(Path::new("target/loadtest-rate-1000000.json"), 3.5, 0.0),
            Path::new("target/loadtest-rate-1000000-3.5-0.json")
        );
        assert_eq!(
            per_combination(Path::new("target/rate"), 35.0, 1.0),
            Path::new("target/rate-35-1")
        );
    }
}
