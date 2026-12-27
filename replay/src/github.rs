//! What GitHub says of the replayed commits, read with `gh api`: how long their checks took, on
//! how much machine time, and how `main` fared.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio::process::Command;

use crate::Stop;

/// What GitHub says of one commit of `main`.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Facts {
    /// From asking for the check run of the pull request's head to its conclusion.
    pub check_seconds: Option<u64>,
    /// From asking for that run to its first job starting.
    pub waiting_seconds: Option<u64>,
    /// The job time of the check's runs for the pull request's head and for the commit on `main`.
    pub machine_seconds: Option<u64>,
    /// The check run on `main`: whether it passed, and when it ended, in seconds since 1970.
    pub on_main: Option<(bool, u64)>,
    /// Whether a job of the check failed in a run that was run again and passed.
    pub rerun_to_green: bool,
}

/// The entries asked for in one call.
const PAGE: usize = 100;

#[derive(Deserialize)]
struct Pull {
    merge_commit_sha: Option<String>,
    merged_at: Option<String>,
    head: Head,
}

#[derive(Deserialize)]
struct Head {
    sha: String,
}

#[derive(Deserialize)]
struct Runs {
    workflow_runs: Vec<Run>,
}

#[derive(Deserialize)]
struct Run {
    id: u64,
    head_sha: String,
    event: String,
    conclusion: Option<String>,
    created_at: String,
    updated_at: String,
}

#[derive(Deserialize)]
struct Jobs {
    jobs: Vec<Job>,
}

#[derive(Deserialize)]
struct Job {
    conclusion: Option<String>,
    started_at: Option<String>,
    completed_at: Option<String>,
}

fn seconds(timestamp: &str) -> Option<u64> {
    let time = OffsetDateTime::parse(timestamp, &Rfc3339).ok()?;
    u64::try_from(time.unix_timestamp()).ok()
}

/// A repository on GitHub.
pub struct Github {
    /// The command run as `gh`.
    pub program: OsString,
    /// `owner/name`.
    pub repository: String,
    /// The path of the workflow that is the repository's check.
    pub workflow: String,
    /// The time waited before each call, the limit on calls being shared with others.
    pub pace: Duration,
}

/// The check's runs and the merged pull requests' heads, listed once for every commit asked of.
struct Listing {
    heads: BTreeMap<String, String>,
    runs: Vec<Run>,
}

impl Github {
    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, Stop> {
        let path = format!("repos/{}/{path}", self.repository);
        tokio::time::sleep(self.pace).await;
        let output = Command::new(&self.program)
            .args(["api", &path])
            .output()
            .await?;
        if !output.status.success() {
            return Err(Stop::Failed(format!(
                "gh api {path}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        serde_json::from_slice(&output.stdout)
            .map_err(|error| Stop::Failed(format!("gh api {path}: {error}")))
    }

    /// Lists the pull requests until those that merged `commits` are found, and every run of
    /// the check.
    async fn listing(&self, commits: &[&str]) -> Result<Listing, Stop> {
        let mut wanted: BTreeSet<&str> = commits.iter().copied().collect();
        let mut heads = BTreeMap::new();
        for page in 1.. {
            let pulls: Vec<Pull> = self
                .get(&format!(
                    "pulls?state=closed&sort=updated&direction=desc&per_page={PAGE}&page={page}"
                ))
                .await?;
            let last = pulls.len() < PAGE;
            for pull in pulls {
                if let Some(merged) = pull.merge_commit_sha.filter(|_| pull.merged_at.is_some())
                    && wanted.remove(merged.as_str())
                {
                    heads.insert(merged, pull.head.sha);
                }
            }
            if last || wanted.is_empty() {
                break;
            }
        }
        // The list of one workflow without a filter is whole; a filtered one ends at 1,000.
        let workflow = self.workflow.rsplit('/').next().unwrap_or_default();
        let mut runs = Vec::new();
        for page in 1.. {
            let listed: Runs = self
                .get(&format!(
                    "actions/workflows/{workflow}/runs?per_page={PAGE}&page={page}"
                ))
                .await?;
            let last = listed.workflow_runs.len() < PAGE;
            runs.extend(listed.workflow_runs);
            if last {
                break;
            }
        }
        Ok(Listing { heads, runs })
    }

    async fn jobs(&self, run: u64) -> Result<Vec<Job>, Stop> {
        let jobs: Jobs = self
            .get(&format!(
                "actions/runs/{run}/jobs?filter=all&per_page={PAGE}"
            ))
            .await?;
        Ok(jobs.jobs)
    }

    async fn commit_facts(&self, commit: &str, listing: &Listing) -> Result<Facts, Stop> {
        let head = listing.heads.get(commit);
        let of_head: Vec<&Run> = listing
            .runs
            .iter()
            .filter(|run| Some(&run.head_sha) == head)
            .collect();
        let pushed: Vec<&Run> = listing
            .runs
            .iter()
            .filter(|run| run.head_sha == commit && run.event == "push")
            .collect();
        let mut facts = Facts {
            on_main: pushed.iter().find_map(|run| {
                let passed = match run.conclusion.as_deref()? {
                    "success" => true,
                    "failure" | "timed_out" => false,
                    _ => return None,
                };
                Some((passed, seconds(&run.updated_at)?))
            }),
            ..Facts::default()
        };
        let check = of_head
            .iter()
            .filter(|run| run.conclusion.as_deref() == Some("success"))
            .max_by_key(|run| run.id)
            .map(|run| run.id);
        for run in of_head.iter().chain(&pushed) {
            let jobs = self.jobs(run.id).await?;
            let mut first = None;
            for job in &jobs {
                facts.rerun_to_green |= run.conclusion.as_deref() == Some("success")
                    && job.conclusion.as_deref() == Some("failure");
                let times = job
                    .started_at
                    .as_deref()
                    .and_then(seconds)
                    .zip(job.completed_at.as_deref().and_then(seconds));
                if let Some((started, completed)) = times {
                    first = Some(first.map_or(started, |first: u64| first.min(started)));
                    facts.machine_seconds = Some(
                        facts.machine_seconds.unwrap_or(0) + completed.saturating_sub(started),
                    );
                }
            }
            if check == Some(run.id) {
                let asked = seconds(&run.created_at);
                facts.check_seconds = asked
                    .zip(seconds(&run.updated_at))
                    .map(|(asked, ended)| ended.saturating_sub(asked));
                facts.waiting_seconds = asked
                    .zip(first)
                    .map(|(asked, first)| first.saturating_sub(asked));
            }
        }
        Ok(facts)
    }

    /// The facts of each of `commits`, those `file` holds read from it and the rest asked for
    /// and added to it one commit at a time, so that a failed run asks for none of them again.
    ///
    /// # Errors
    ///
    /// Fails where `gh` does, or where `file` cannot be read or written.
    pub async fn facts(
        &self,
        commits: &[&str],
        file: Option<&Path>,
    ) -> Result<BTreeMap<String, Facts>, Stop> {
        let mut all: BTreeMap<String, Facts> = match file.map(std::fs::read) {
            Some(Ok(held)) => {
                serde_json::from_slice(&held).map_err(|error| Stop::Failed(error.to_string()))?
            }
            Some(Err(error)) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(error.into());
            }
            _ => BTreeMap::new(),
        };
        let wanted: Vec<&str> = commits
            .iter()
            .copied()
            .filter(|commit| !all.contains_key(*commit))
            .collect();
        if wanted.is_empty() {
            return Ok(all);
        }
        let listing = self.listing(&wanted).await?;
        for commit in wanted {
            let facts = self.commit_facts(commit, &listing).await?;
            all.insert(commit.to_owned(), facts);
            if let Some(file) = file {
                let part = file.with_extension("part");
                let held =
                    serde_json::to_vec(&all).map_err(|error| Stop::Failed(error.to_string()))?;
                std::fs::write(&part, held)?;
                std::fs::rename(&part, file)?;
            }
        }
        Ok(all)
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    /// A `gh` that lists one merged pull request, the check's runs of its head and of the
    /// commit on `main`, and each run's jobs, the first run's failing before it passed.
    const GH: &str = r#"#!/bin/sh
run() { printf '{"id":%s,"head_sha":"%s","event":"%s","conclusion":"%s","created_at":"2026-12-01T00:00:00Z","updated_at":"2026-12-01T00:%s:00Z"}' "$@"; }
job() { printf '{"conclusion":"%s","started_at":"2026-12-01T00:%s:00Z","completed_at":"2026-12-01T00:%s:00Z"}' "$@"; }
case "$2" in
  */pulls?*) echo '[{"merge_commit_sha":"c1","merged_at":"2026-12-01T00:00:00Z","head":{"sha":"h1"}}]' ;;
  */actions/workflows/ci.yml/runs?*) printf '{"workflow_runs":[%s,%s]}' "$(run 2 c1 push failure 20)" "$(run 1 h1 pull_request success 10)" ;;
  */runs/1/jobs*) printf '{"jobs":[%s,%s]}' "$(job failure 02 03)" "$(job success 03 09)" ;;
  */runs/2/jobs*) printf '{"jobs":[%s]}' "$(job failure 11 15)" ;;
  *) echo "unexpected $2" >&2; exit 1 ;;
esac
"#;

    #[tokio::test]
    async fn reads_a_commits_check_times_from_the_pull_requests_head_and_main() {
        let directory = std::env::temp_dir().join(format!("replay-gh-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let program = directory.join("gh");
        std::fs::write(&program, GH).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let github = Github {
            program: program.clone().into(),
            repository: "o/r".to_owned(),
            workflow: ".github/workflows/ci.yml".to_owned(),
            pace: Duration::ZERO,
        };
        let kept = directory.join("facts.json");
        let facts = github.facts(&["c1"], Some(&kept)).await.unwrap();
        // What the file holds is not asked for again: `gh` is gone.
        std::fs::remove_file(&program).unwrap();
        let again = github.facts(&["c1"], Some(&kept)).await.unwrap();
        assert_eq!(again["c1"].machine_seconds, facts["c1"].machine_seconds);
        std::fs::remove_dir_all(&directory).unwrap();
        let facts = &facts["c1"];
        assert_eq!(facts.check_seconds, Some(600));
        assert_eq!(facts.waiting_seconds, Some(120));
        // The pull request's jobs of 1 and 6 minutes and the push's of 4.
        assert_eq!(facts.machine_seconds, Some(660));
        assert_eq!(facts.on_main.map(|(passed, _)| passed), Some(false));
        assert!(facts.rerun_to_green);
    }
}
