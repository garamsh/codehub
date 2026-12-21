//! The composition site of `actions-to-checks` (ADR 0104): reads the workflows under a folder's
//! `.github/workflows/`, converts them with `adapter-github-actions`, writes the file with
//! `adapter-toml` and prints it, with what was left out on standard error or, under `--json`, both
//! in one JSON document on standard output.

use std::ffi::OsString;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use adapter_github_actions::{Conversion, ConvertedCheck, Workflow, convert};
use adapter_toml::{WrittenCheck, write_checks};
use clap::Parser;
use serde::Serialize;

/// Where a folder keeps its workflows.
const WORKFLOWS: &str = ".github/workflows";

/// The exit code of a workflow that cannot be read.
const UNREADABLE: u8 = 1;

/// The exit code of a usage error, as `clap` gives it.
const USAGE: u8 = 2;

/// Prints a `.codehub/checks.toml` carried over from GitHub Actions workflows.
///
/// Reads every `*.yml` and `*.yaml` under FOLDER/.github/workflows and prints the file for the
/// root on standard output. Each job carried exactly is a check; each other job, and each job
/// that needs one, is written commented out with the reasons above it. What was left out is
/// reported on standard error. Exits 0 when it printed a file, 1 when a workflow cannot be read,
/// 2 on a usage error.
#[derive(Parser, Debug)]
#[command(name = "actions-to-checks", version, about, long_about)]
struct Arguments {
    /// The folder whose `.github/workflows` is read.
    #[arg(default_value = ".")]
    folder: PathBuf,
    /// Print one JSON document holding the file and what was left out, instead of the file
    /// alone.
    #[arg(long)]
    json: bool,
}

/// The comment lines the file opens with.
const HEADER: [&str; 2] = [
    "Carried over from GitHub Actions workflows by actions-to-checks.",
    "A commented-out check was not converted; the reasons are above it.",
];

/// The sentence the report closes with.
const AFTER_LANDING: &str = "checks run after a change lands on main, not before a pull request \
     merges, and a blocking check that fails reverts the landing";

/// What a label from `runs-on` asks of the runners.
const LABELS: &str = "a label such as ubuntu-latest is GitHub's name for its machines: register \
     a runner offering it, or change it in the file to a label your runners offer";

/// One check in the JSON report.
#[derive(Serialize)]
struct CheckReport<'c> {
    name: String,
    workflow: &'c str,
    job: &'c str,
    matrix: Vec<[&'c str; 2]>,
    carried: bool,
    reasons: &'c [String],
}

/// The JSON document `--json` prints.
#[derive(Serialize)]
struct Report<'c> {
    file: &'c str,
    checks: Vec<CheckReport<'c>>,
    skipped: Vec<[&'c str; 2]>,
    inputs_left_out: Vec<[&'c str; 3]>,
    labels: Vec<String>,
}

/// Where a check came from, as its comment and the report give it.
fn source(check: &ConvertedCheck) -> String {
    let mut text = format!("{}, job {}", check.workflow, check.job);
    if !check.matrix.is_empty() {
        let values: Vec<String> = check
            .matrix
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect();
        text.push_str(&format!(" ({})", values.join(", ")));
    }
    text
}

/// The text of the checks file for `conversion`.
fn file(conversion: &Conversion) -> String {
    let checks: Vec<WrittenCheck> = conversion
        .checks
        .iter()
        .map(|check| {
            let mut comments = Vec::new();
            if check.carried() {
                comments.push(format!("From {}.", source(check)));
            } else {
                comments.push(format!("From {}. Not converted:", source(check)));
                comments.extend(check.left_out.iter().map(|reason| format!("- {reason}")));
            }
            WrittenCheck {
                definition: check.definition.clone(),
                comments,
                commented_out: !check.carried(),
            }
        })
        .collect();
    let header: Vec<String> = HEADER.iter().map(|line| (*line).to_owned()).collect();
    write_checks(&header, &checks)
}

/// The report on standard error: a line per check left out, workflow skipped and filter left
/// out, the labels needed, and the note on when checks run.
fn report(conversion: &Conversion) -> String {
    let carried = conversion
        .checks
        .iter()
        .filter(|check| check.carried())
        .count();
    let mut text = format!(
        "actions-to-checks: {carried} checks carried, {} written commented out\n",
        conversion.checks.len() - carried
    );
    for check in conversion.checks.iter().filter(|check| !check.carried()) {
        text.push_str(&format!(
            "not converted: {} ({}): {}\n",
            check.definition.name,
            source(check),
            check.left_out.join("; ")
        ));
    }
    for skipped in &conversion.skipped {
        text.push_str(&format!(
            "skipped: {}: {}\n",
            skipped.workflow, skipped.reason
        ));
    }
    for left_out in &conversion.inputs_left_out {
        text.push_str(&format!(
            "inputs left out: {}: `{}`: {}; its checks read the whole repository\n",
            left_out.workflow, left_out.pattern, left_out.reason
        ));
    }
    let labels: Vec<String> = conversion
        .labels()
        .iter()
        .map(ToString::to_string)
        .collect();
    if !labels.is_empty() {
        text.push_str(&format!(
            "labels: the carried checks need runners offering {}; {LABELS}\n",
            labels.join(", ")
        ));
    }
    text.push_str(&format!("note: {AFTER_LANDING}\n"));
    text
}

/// The JSON document of `file` and `conversion`.
fn json(file: &str, conversion: &Conversion) -> String {
    let report = Report {
        file,
        checks: conversion
            .checks
            .iter()
            .map(|check| CheckReport {
                name: check.definition.name.to_string(),
                workflow: &check.workflow,
                job: &check.job,
                matrix: check
                    .matrix
                    .iter()
                    .map(|(key, value)| [key.as_str(), value.as_str()])
                    .collect(),
                carried: check.carried(),
                reasons: &check.left_out,
            })
            .collect(),
        skipped: conversion
            .skipped
            .iter()
            .map(|skipped| [skipped.workflow.as_str(), skipped.reason.as_str()])
            .collect(),
        inputs_left_out: conversion
            .inputs_left_out
            .iter()
            .map(|left| {
                [
                    left.workflow.as_str(),
                    left.pattern.as_str(),
                    left.reason.as_str(),
                ]
            })
            .collect(),
        labels: conversion
            .labels()
            .iter()
            .map(ToString::to_string)
            .collect(),
    };
    serde_json::to_string_pretty(&report).unwrap_or_default()
}

/// The workflow files under `folder`, by name, each with its text, sorted by name.
fn workflows(folder: &std::path::Path) -> Result<Vec<(String, String)>, String> {
    let directory = folder.join(WORKFLOWS);
    let entries = std::fs::read_dir(&directory)
        .map_err(|error| format!("{}: {error}", directory.display()))?;
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| format!("{}: {error}", directory.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !(name.ends_with(".yml") || name.ends_with(".yaml")) {
            continue;
        }
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let text = std::fs::read_to_string(&path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        files.push((name, text));
    }
    files.sort();
    Ok(files)
}

/// Runs the tool on `arguments`, the first being the program's name, and gives its exit code.
pub fn main(arguments: impl IntoIterator<Item = OsString>) -> ExitCode {
    let arguments = match Arguments::try_parse_from(arguments) {
        Ok(arguments) => arguments,
        Err(error) => {
            let _ = error.print();
            return ExitCode::from(if error.use_stderr() { USAGE } else { 0 });
        }
    };
    let files = match workflows(&arguments.folder) {
        Ok(files) => files,
        Err(error) => {
            eprintln!("actions-to-checks: {error}");
            return ExitCode::from(UNREADABLE);
        }
    };
    let given: Vec<Workflow<'_>> = files
        .iter()
        .map(|(file, text)| Workflow { file, text })
        .collect();
    let conversion = match convert(&given) {
        Ok(conversion) => conversion,
        Err(error) => {
            eprintln!("actions-to-checks: {WORKFLOWS}/{error}");
            return ExitCode::from(UNREADABLE);
        }
    };
    let text = file(&conversion);
    let mut out = std::io::stdout().lock();
    if arguments.json {
        let _ = writeln!(out, "{}", json(&text, &conversion));
    } else {
        let _ = out.write_all(text.as_bytes());
        eprint!("{}", report(&conversion));
    }
    let _ = out.flush();
    ExitCode::SUCCESS
}
