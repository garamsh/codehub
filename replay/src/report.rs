//! The comparison table of issue #515, from the records of the batches and GitHub's facts.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use time::OffsetDateTime;

use crate::github::Facts;
use crate::record::{CheckRun, Event};

/// The nearest-rank percentile `percent` of `values`.
fn percentile(values: &[u64], percent: usize) -> Option<u64> {
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let rank = (sorted.len() * percent).div_ceil(100);
    sorted.get(rank.checked_sub(1)?).copied()
}

fn spread(values: &[u64]) -> String {
    match (percentile(values, 50), percentile(values, 95)) {
        (Some(median), Some(high)) => {
            format!("{median} s / {high} s (n={})", values.len())
        }
        _ => String::new(),
    }
}

fn mean(values: &[u64]) -> String {
    let count = u64::try_from(values.len()).unwrap_or(u64::MAX);
    values
        .iter()
        .sum::<u64>()
        .checked_div(count)
        .map(|mean| format!("{mean} s on average (n={count})"))
        .unwrap_or_default()
}

fn hours(seconds: u64) -> String {
    format!("{}.{:02} h", seconds / 3600, seconds % 3600 / 36)
}

/// The hours `main` was red on GitHub: from a failed run on it to the next that passed.
fn broken_seconds(facts: &BTreeMap<String, Facts>) -> Option<u64> {
    let mut runs: Vec<(u64, bool)> = facts
        .values()
        .filter_map(|facts| facts.on_main.map(|(passed, ended)| (ended, passed)))
        .collect();
    runs.sort_unstable();
    let mut since = None;
    let mut total = 0;
    for (ended, passed) in &runs {
        match (passed, since) {
            (false, None) => since = Some(*ended),
            (true, Some(from)) => {
                total += ended.saturating_sub(from);
                since = None;
            }
            _ => {}
        }
    }
    (!runs.is_empty()).then_some(total)
}

fn hour(at_ms: u64) -> String {
    i64::try_from(at_ms / 1000)
        .ok()
        .and_then(|seconds| OffsetDateTime::from_unix_timestamp(seconds).ok())
        .map(|time| format!("{} {:02}:00 UTC", time.date(), time.hour()))
        .unwrap_or_default()
}

/// The seconds the checks of one landing ran, as far as they were seen; none where none was.
fn machine_seconds(checks: &[CheckRun]) -> Option<u64> {
    let seen: Vec<u64> = checks.iter().filter_map(|check| check.ran_ms).collect();
    (!seen.is_empty()).then(|| seen.iter().sum::<u64>() / 1000)
}

/// The checks that ran to an end no look saw them run before.
fn unseen(checks: &[CheckRun]) -> usize {
    checks
        .iter()
        .filter(|check| {
            check.ran_ms.is_none()
                && matches!(check.state.as_str(), "passed" | "failed" | "timed_out")
        })
        .count()
}

/// What the records say, over every batch. A batch's first landing is the folder it starts from,
/// which GitHub never landed: it is counted nowhere but in `seeds`.
/// How one check ended over the landings after the seeds.
#[derive(Default)]
struct Outcomes {
    /// Run and passed.
    passed: usize,
    /// Its result taken from an earlier run.
    reused: usize,
    not_passed: usize,
    /// No target to run at the commit.
    nothing: usize,
}

#[derive(Default)]
struct Totals<'a> {
    commits: Vec<&'a str>,
    landed: usize,
    landings: BTreeSet<&'a str>,
    same: usize,
    asked_to_main: Vec<u64>,
    concluded: Vec<u64>,
    waiting: Vec<u64>,
    machine: Vec<u64>,
    servers: BTreeSet<&'a str>,
    planned: Vec<u64>,
    unseen: usize,
    unended: usize,
    codehub_broken: Option<u64>,
    seeds: Vec<String>,
    differing: Vec<String>,
    refused: Vec<String>,
    reverted: Vec<String>,
    held: Vec<String>,
    unavailable: BTreeMap<String, usize>,
    only_apart: usize,
    none_apart: usize,
    by_check: BTreeMap<&'a str, Outcomes>,
    /// Whether every check that had something to run passed, by landed commit.
    verdicts: BTreeMap<&'a str, bool>,
    /// The same for the seeds, which are compared apart.
    seed_verdicts: Vec<(&'a str, Option<bool>)>,
    /// The commits refused behind a revert, directly or through another refused for it.
    behind_revert: BTreeSet<&'a str>,
    /// The landed commits whose checks were seen to their end.
    ended: BTreeSet<&'a str>,
    /// Whether any check of a landing after the seeds blocked, and any did not.
    blocking: bool,
    advisory: bool,
    /// The landings after the seeds with a check that did not pass.
    failing: usize,
    absent: BTreeMap<&'a str, String>,
}

impl<'a> Totals<'a> {
    fn batch(&mut self, events: &'a [Event]) {
        let mut seed = "";
        let mut paths_of: BTreeMap<&str, &[String]> = BTreeMap::new();
        // The paths on which codehub's main has left Git's behind for a reason already counted.
        let mut off: BTreeSet<&str> = BTreeSet::new();
        // The checks that had no target to run at their commit.
        let mut nothing: BTreeSet<(&str, &str)> = BTreeSet::new();
        let mut reverted_here: BTreeSet<&str> = BTreeSet::new();
        for event in events {
            match event {
                Event::Start { from, server, .. } => {
                    seed = from;
                    self.servers
                        .insert(server.as_deref().unwrap_or("not recorded"));
                }
                Event::Landed {
                    commit,
                    asked_ms,
                    landed_ms,
                    paths,
                    same,
                    differs,
                    ..
                } => {
                    if commit == seed {
                        if !same {
                            self.differing
                                .push(format!("{commit} (the seed): {}", differs.join(", ")));
                        }
                        continue;
                    }
                    paths_of.insert(commit, paths);
                    self.commits.push(commit);
                    self.landings.insert(commit);
                    self.landed += 1;
                    self.asked_to_main
                        .push(landed_ms.saturating_sub(*asked_ms) / 1000);
                    let apart = |path: &String| {
                        path.starts_with("crates/login") || path.starts_with("deploy/helm/")
                    };
                    self.only_apart += usize::from(paths.iter().all(apart));
                    self.none_apart += usize::from(!paths.iter().any(apart));
                    let line = format!("{commit}: {}", differs.join(", "));
                    if *same {
                        self.same += 1;
                    } else if !differs.is_empty()
                        && differs.iter().all(|path| off.contains(path.as_str()))
                    {
                        self.held.push(format!("{line}, the folder differs there"));
                    } else {
                        self.differing.push(line);
                    }
                }
                Event::Refused {
                    commit,
                    reason,
                    paths,
                    changes,
                    held_by,
                } => {
                    self.commits.push(commit);
                    off.extend(changes.iter().map(String::as_str));
                    let line = format!("{commit}: {reason} [{}]", paths.join(", "));
                    if held_by.iter().any(|by| {
                        reverted_here.contains(by.as_str())
                            || self.behind_revert.contains(by.as_str())
                    }) {
                        self.behind_revert.insert(commit);
                    }
                    if held_by.is_empty() {
                        self.refused.push(line);
                    } else {
                        self.held
                            .push(format!("{line}, held by {}", held_by.join(", ")));
                    }
                }
                Event::Absent { commit, checks } => {
                    let told: Vec<String> = checks
                        .iter()
                        .map(|check| {
                            if check.none {
                                nothing.insert((commit, &check.name));
                                format!("{} nothing to run", check.name)
                            } else {
                                format!("{} without {}", check.name, check.targets.join(", "))
                            }
                        })
                        .collect();
                    self.absent.insert(commit, told.join("; "));
                }
                Event::Unavailable { at_ms, .. } => {
                    *self.unavailable.entry(hour(*at_ms)).or_default() += 1;
                }
                Event::Checked {
                    commit,
                    after_ms,
                    planned_after_ms,
                    checks,
                    reverted,
                } => {
                    self.unseen += unseen(checks);
                    self.unended += usize::from(after_ms.is_none());
                    let machine = machine_seconds(checks);
                    let mut verdict = None;
                    for check in checks {
                        if nothing.contains(&(commit.as_str(), check.name.as_str())) {
                            continue;
                        }
                        let passed = matches!(check.state.as_str(), "passed" | "cached");
                        verdict = Some(verdict.unwrap_or(true) && passed);
                    }
                    let verdict = verdict.filter(|_| after_ms.is_some());
                    if commit == seed {
                        self.seed_verdicts.push((commit, verdict));
                        let machine = machine.map_or_else(
                            || "no check seen running".to_owned(),
                            |seconds| format!("{seconds} s of checks"),
                        );
                        self.seeds.push(format!("{commit}: {machine}"));
                    } else {
                        if after_ms.is_some() {
                            self.ended.insert(commit);
                        }
                        self.blocking |= checks.iter().any(|check| check.blocking);
                        self.advisory |= checks.iter().any(|check| !check.blocking);
                        self.failing += usize::from(verdict == Some(false));
                        for check in checks {
                            let outcomes = self.by_check.entry(&check.name).or_default();
                            if nothing.contains(&(commit.as_str(), check.name.as_str())) {
                                outcomes.nothing += 1;
                                continue;
                            }
                            let count = match check.state.as_str() {
                                "passed" => &mut outcomes.passed,
                                "cached" => &mut outcomes.reused,
                                _ => &mut outcomes.not_passed,
                            };
                            *count += 1;
                        }
                        if let Some(passed) = verdict {
                            self.verdicts.insert(commit, passed);
                        }
                        self.concluded.extend(after_ms.map(|after| after / 1000));
                        self.planned
                            .extend(planned_after_ms.map(|after| after / 1000));
                        self.machine.extend(machine);
                        self.waiting.extend(
                            checks
                                .iter()
                                .filter_map(|check| check.started_after_ms)
                                .min()
                                .map(|first| first / 1000),
                        );
                        *self.codehub_broken.get_or_insert(0) +=
                            after_ms.filter(|_| *reverted).unwrap_or(0) / 1000;
                    }
                    if *reverted {
                        reverted_here.insert(commit);
                        off.extend(
                            paths_of
                                .get(commit.as_str())
                                .into_iter()
                                .flat_map(|paths| paths.iter().map(String::as_str)),
                        );
                        let why: Vec<String> = checks
                            .iter()
                            .filter(|check| check.state != "passed")
                            .map(|check| {
                                format!(
                                    "{} {} (exit {}): {}",
                                    check.name,
                                    check.state,
                                    check
                                        .exit_code
                                        .map_or_else(|| "none".to_owned(), |code| code.to_string()),
                                    check.tail.trim_end().lines().last().unwrap_or_default()
                                )
                            })
                            .collect();
                        self.reverted.push(format!("{commit}: {}", why.join("; ")));
                    }
                }
            }
        }
    }
}

/// How each check ended, and whether the landings concluded as GitHub's run on `main` did.
fn check_tables(
    text: &mut String,
    all: &Totals<'_>,
    facts: &BTreeMap<String, Facts>,
    range: &[String],
) {
    text.push_str(
        "\n| Check, after the seeds | Run and passed | Result reused | Did not pass | \
         Nothing to run |\n|---|---|---|---|---|\n",
    );
    for (name, outcomes) in &all.by_check {
        let had = outcomes.passed + outcomes.reused + outcomes.not_passed;
        let share = (outcomes.reused * 100)
            .checked_div(had)
            .map_or_else(String::new, |share| format!(" ({share} %)"));
        // Writing to a String does not fail.
        let _ = writeln!(
            text,
            "| {name} | {} | {}{share} | {} | {} |",
            outcomes.passed, outcomes.reused, outcomes.not_passed, outcomes.nothing
        );
    }
    let mut same = 0;
    let mut unknown = 0;
    let (mut behind_revert, mut cut_off, mut other) = (0, 0, 0);
    let mut differing = Vec::new();
    for commit in &all.commits {
        let codehub = all.verdicts.get(commit);
        let github = facts.get(*commit);
        match codehub.zip(github.and_then(|facts| Some((facts.on_main?, facts)))) {
            Some((&codehub, ((github, _), _))) if codehub == github => same += 1,
            Some((&codehub, (_, facts))) => differing.push(format!(
                "{commit}: {} on codehub only; on GitHub {}",
                if codehub { "passed" } else { "did not pass" },
                if facts.rerun_to_green {
                    "a failed job passed when run again"
                } else {
                    "no failed job was run again to a pass"
                }
            )),
            None => {
                unknown += 1;
                if all.behind_revert.contains(commit) {
                    behind_revert += 1;
                } else if all.landings.contains(commit) && !all.ended.contains(commit) {
                    cut_off += 1;
                } else {
                    other += 1;
                }
            }
        }
    }
    let recorded: BTreeSet<&str> = all.commits.iter().copied().collect();
    let missing = range
        .iter()
        .filter(|commit| !recorded.contains(commit.as_str()))
        .count();
    unknown += missing;
    cut_off += missing;
    let _ = writeln!(
        text,
        "\nConclusion against GitHub's run of the check on `main`, over the checks that had \
         something to run: {same} landings the same, {} different, {unknown} with nothing to \
         compare.",
        differing.len()
    );
    for line in differing {
        let _ = writeln!(text, "- {line}");
    }
    let _ = writeln!(
        text,
        "\nNothing to compare, by cause: {behind_revert} refused after an earlier landing was \
         reverted, {cut_off} where the run was cut off, {other} other."
    );
    text.push('\n');
}

/// Each seed's conclusion on codehub beside GitHub's run on `main`.
fn seed_lines(all: &Totals<'_>, facts: &BTreeMap<String, Facts>) -> Vec<String> {
    let said = |passed: Option<bool>| match passed {
        Some(true) => "passed",
        Some(false) => "did not pass",
        None => "no conclusion",
    };
    all.seed_verdicts
        .iter()
        .map(|(commit, codehub)| {
            let github = facts
                .get(*commit)
                .and_then(|facts| facts.on_main)
                .map(|(passed, _)| passed);
            format!(
                "{commit}: codehub {}, GitHub's run on `main` {}",
                said(*codehub),
                said(github)
            )
        })
        .collect()
}

/// The report in Markdown over `batches`, one record each. `range` is the commits the batches
/// were to replay, for those no record holds; empty where not told. A cell that could not be
/// read is empty, and a note below the table says why.
pub fn report(batches: &[Vec<Event>], facts: &BTreeMap<String, Facts>, range: &[String]) -> String {
    let mut all = Totals::default();
    for events in batches {
        all.batch(events);
    }
    let of_landed = |read: fn(&Facts) -> Option<u64>| -> Vec<u64> {
        all.commits
            .iter()
            .filter_map(|commit| read(facts.get(*commit)?))
            .collect()
    };
    let checks = of_landed(|facts| facts.check_seconds);
    let waiting = of_landed(|facts| facts.waiting_seconds);
    let machine = of_landed(|facts| facts.machine_seconds);
    let github_broken = broken_seconds(facts).map(hours).unwrap_or_default();
    // Where no check blocked, nothing was there to revert a landing or to time.
    let advisory = all.advisory && !all.blocking;
    let codehub_broken = if advisory {
        "not done".to_owned()
    } else {
        all.codehub_broken.map(hours).unwrap_or_default()
    };
    let reverts = if advisory {
        format!("not done: no check blocked ({} did not pass)", all.failing)
    } else {
        all.reverted.len().to_string()
    };
    let failures: usize = all.unavailable.values().sum();

    let mut text = format!(
        "{} batches, {} commits after their seeds: {} landed, {} of them with the same folder, \
         {} refused, {} reverted.\n\n",
        batches.len(),
        all.commits.len(),
        all.landed,
        all.same,
        all.refused.len(),
        all.reverted.len(),
    );
    let servers: Vec<&str> = all.servers.iter().copied().collect();
    let _ = writeln!(
        text,
        "The codehub replayed into was built from: {}.\n",
        servers.join(", ")
    );
    text.push_str("| Compared (median / 95th percentile) | GitHub | codehub |\n|---|---|---|\n");
    for (compared, github, codehub) in [
        (
            "Asking to `main`",
            spread(&checks),
            spread(&all.asked_to_main),
        ),
        ("Check conclusion", spread(&checks), spread(&all.concluded)),
        (
            "Landing to its checks planned",
            String::new(),
            spread(&all.planned),
        ),
        (
            "Waiting for a runner",
            spread(&waiting),
            spread(&all.waiting),
        ),
        ("Machine time of checks", mean(&machine), mean(&all.machine)),
        ("Reverts of an innocent change", "0".to_owned(), reverts),
        ("Hours `main` was broken", github_broken, codehub_broken),
        (
            "Failures the daily full run finds",
            "not done".to_owned(),
            "not done".to_owned(),
        ),
        (
            "Landings refused or wrong that were right on GitHub",
            "0".to_owned(),
            (all.refused.len() + all.differing.len()).to_string(),
        ),
        (
            "Failures of codehub itself",
            String::new(),
            failures.to_string(),
        ),
    ] {
        // Writing to a String does not fail.
        let _ = writeln!(text, "| {compared} | {github} | {codehub} |");
    }
    text.push_str(
        "\nHow each cell was measured:\n\n\
         - GitHub's asking to `main` and check conclusion are both the check run of the pull \
         request's head, from its creation to its end; the time until a person merged is left \
         out.\n\
         - codehub's asking to `main` runs from the replay's first request for the commit to the \
         landing's answer; its check conclusion from that answer until the replay first saw every \
         check ended.\n\
         - GitHub's machine time is the job time of every run of the check for the pull request's last \
         head and for the commit on `main`; other workflows and earlier heads are not counted.\n\
         - codehub's waiting and machine time are observed by polling, since \
         `GET changesets/{id}/checks` answers no time at which a check was queued, started or \
         ended: each is late or short by up to the polling interval.\n\
         - codehub's hours broken run from a landing that was reverted until its checks had \
         ended.\n\
         - The seed of each batch, which finds the caches empty, is in no cell.\n\
         - The daily full run was not made for this replay.\n",
    );
    let _ = writeln!(
        text,
        "- Of {} landings, {} changed only login crates or the chart and {} changed neither. \
         This counts paths; it is no measured time.",
        all.landed, all.only_apart, all.none_apart
    );
    check_tables(&mut text, &all, facts, range);
    if all.unseen > 0 || all.unended > 0 {
        let _ = writeln!(
            text,
            "- {} checks ended without a look seeing them run, and add no machine time; {} \
             landings were left before their checks had ended.",
            all.unseen, all.unended
        );
    }
    let unavailable = all
        .unavailable
        .iter()
        .map(|(hour, count)| format!("{hour}: {count} unanswered or failed tries"))
        .collect();
    let compared_seeds = seed_lines(&all, facts);
    for (title, lines) in [
        ("Seeds, the first landing of each batch", all.seeds),
        ("Seeds against GitHub's conclusion", compared_seeds),
        ("Folders that differ", all.differing),
        ("Refused", all.refused),
        ("Reverted", all.reverted),
        ("Held by an earlier refusal or revert", all.held),
        ("codehub unavailable", unavailable),
        (
            "Targets a commit did not have yet",
            all.absent
                .iter()
                .map(|(commit, told)| format!("{commit}: {told}"))
                .collect(),
        ),
    ] {
        if !lines.is_empty() {
            let _ = writeln!(text, "\n{title}:\n");
            for line in lines {
                let _ = writeln!(text, "- {line}");
            }
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::targets::Absent;

    fn landed(commit: &str, path: &str, differs: &[&str], seconds: u64) -> Event {
        Event::Landed {
            commit: commit.to_owned(),
            changeset: String::new(),
            asked_ms: 0,
            landed_ms: seconds * 1000,
            paths: vec![path.to_owned()],
            same: differs.is_empty(),
            differs: differs.iter().map(|path| (*path).to_owned()).collect(),
        }
    }

    fn checked(commit: &str, waited: u64, ran: u64, reverted: bool) -> Event {
        Event::Checked {
            commit: commit.to_owned(),
            after_ms: Some((waited + ran) * 1000),
            planned_after_ms: Some(1000),
            checks: vec![CheckRun {
                name: "test".to_owned(),
                state: if reverted { "failed" } else { "passed" }.to_owned(),
                started_after_ms: Some(waited * 1000),
                ran_ms: Some(ran * 1000),
                exit_code: Some(i64::from(reverted)),
                tail: if reverted { "a test broke\n" } else { "" }.to_owned(),
                blocking: true,
            }],
            reverted,
        }
    }

    fn start(from: &str) -> Event {
        Event::Start {
            from: from.to_owned(),
            extra: Vec::new(),
            server: Some("abc123".to_owned()),
        }
    }

    fn facts(check: u64, passed: bool, ended: u64) -> Facts {
        Facts {
            check_seconds: Some(check),
            waiting_seconds: None,
            machine_seconds: Some(check * 2),
            on_main: Some((passed, ended)),
            rerun_to_green: false,
        }
    }

    #[test]
    fn names_the_landings_that_concluded_otherwise_than_on_github() {
        let events = vec![
            start("s"),
            landed("s", "a", &[], 1),
            landed("p", "b", &[], 1),
            checked("p", 1, 1, false),
            landed("q", "c", &[], 1),
            checked("q", 1, 1, true),
        ];
        let facts = BTreeMap::from([
            ("p".to_owned(), facts(1, false, 1)),
            (
                "q".to_owned(),
                Facts {
                    rerun_to_green: true,
                    ..facts(1, true, 2)
                },
            ),
        ]);
        let text = report(&[events], &facts, &[]);
        for line in [
            "0 landings the same, 2 different, 0 with nothing to compare.",
            "- p: passed on codehub only; on GitHub no failed job was run again to a pass",
            "- q: did not pass on codehub only; on GitHub a failed job passed when run again",
        ] {
            assert!(text.contains(line), "no line {line:?} in\n{text}");
        }
    }

    #[test]
    fn counts_apart_why_a_commit_has_no_comparison() {
        let refused = |commit: &str, held_by: &str| Event::Refused {
            commit: commit.to_owned(),
            reason: "codehub's base is not the commit's".to_owned(),
            paths: vec!["a".to_owned()],
            changes: vec!["a".to_owned()],
            held_by: vec![held_by.to_owned()],
        };
        let events = vec![
            start("s"),
            landed("s", "a", &[], 1),
            checked("s", 1, 1, true),
            refused("p", "s"),
            refused("q", "p"),
            landed("r", "b", &[], 1),
            landed("t", "c", &[], 1),
            checked("t", 1, 1, false),
        ];
        let range: Vec<String> = ["p", "q", "r", "t", "u"].map(str::to_owned).into();
        let facts = BTreeMap::from([("s".to_owned(), facts(1, false, 1))]);
        let text = report(&[events], &facts, &range);
        for line in [
            "0 landings the same, 0 different, 5 with nothing to compare.",
            "2 refused after an earlier landing was reverted, 2 where the run was cut off, \
             1 other.",
            "- s: codehub did not pass, GitHub's run on `main` did not pass",
        ] {
            assert!(text.contains(line), "no line {line:?} in\n{text}");
        }
    }

    #[test]
    fn claims_no_revert_count_where_no_check_blocked() {
        let mut failed = checked("p", 1, 1, true);
        if let Event::Checked {
            checks, reverted, ..
        } = &mut failed
        {
            *reverted = false;
            checks[0].blocking = false;
        }
        let events = vec![start("s"), landed("p", "a", &[], 1), failed];
        let text = report(&[events], &BTreeMap::new(), &[]);
        for line in [
            "| Reverts of an innocent change | 0 | not done: no check blocked (1 did not pass) |",
            "| Hours `main` was broken |  | not done |",
        ] {
            assert!(text.contains(line), "no line {line:?} in\n{text}");
        }
    }

    #[test]
    fn takes_the_nearest_rank() {
        let values: Vec<u64> = (1..=20).rev().collect();
        assert_eq!(percentile(&values, 50), Some(10));
        assert_eq!(percentile(&values, 95), Some(19));
        assert_eq!(percentile(&[], 50), None);
    }

    #[test]
    fn fills_the_table_over_batches_without_their_seeds() {
        let first = vec![
            start("s1"),
            landed("s1", "a", &[], 70),
            checked("s1", 1, 900, false),
            landed("b", "crates/login/a", &[], 3),
            checked("b", 2, 38, true),
            // Held: main holds what was there before "b".
            landed("c", "d", &["crates/login/a"], 5),
            checked("c", 4, 96, false),
            Event::Absent {
                commit: "g".to_owned(),
                checks: vec![Absent {
                    name: "test".to_owned(),
                    targets: vec!["test".to_owned()],
                    none: true,
                }],
            },
            checked("g", 1, 1, false),
        ];
        let second = vec![
            start("s2"),
            landed("s2", "a", &[], 70),
            landed("e", "x", &["y"], 7),
            Event::Refused {
                commit: "f".to_owned(),
                reason: "conflict".to_owned(),
                paths: vec!["Cargo.lock".to_owned()],
                changes: vec!["Cargo.lock".to_owned()],
                held_by: Vec::new(),
            },
        ];
        let facts = BTreeMap::from([
            ("b".to_owned(), facts(100, false, 3600)),
            ("c".to_owned(), facts(200, true, 9000)),
        ]);
        let text = report(&[first, second], &facts, &[]);
        for line in [
            "2 batches, 4 commits after their seeds: 3 landed, 1 of them with the same folder, \
             1 refused, 1 reverted.",
            // The seeds' 70 s and 900 s are in no column.
            "The codehub replayed into was built from: abc123.",
            "| Asking to `main` | 100 s / 200 s (n=2) | 5 s / 7 s (n=3) |",
            "| Check conclusion | 100 s / 200 s (n=2) | 40 s / 100 s (n=3) |",
            "| Landing to its checks planned |  | 1 s / 1 s (n=3) |",
            "| Waiting for a runner |  | 2 s / 4 s (n=3) |",
            "| Machine time of checks | 300 s on average (n=2) | 45 s on average (n=3) |",
            "| Reverts of an innocent change | 0 | 1 |",
            "| Hours `main` was broken | 1.50 h | 0.01 h |",
            "| Landings refused or wrong that were right on GitHub | 0 | 2 |",
            "- s1: 900 s of checks",
            "- b: test failed (exit 1): a test broke",
            "- c: crates/login/a, the folder differs there",
            "- e: y",
            "| test | 1 | 0 (0 %) | 1 | 1 |",
            "Conclusion against GitHub's run of the check on `main`, over the checks that had \
             something to run: 2 landings the same, 0 different, 2 with nothing to compare.",
            "- g: test nothing to run",
        ] {
            assert!(text.contains(line), "no line {line:?} in\n{text}");
        }
    }
}
