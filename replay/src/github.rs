//! What GitHub says of the replayed commits, read with `gh api`: how long their checks took, on
//! how much machine time, and how `main` fared.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;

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
}

#[derive(Deserialize)]
struct Pull {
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
    path: String,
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
}

impl Github {
    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, Stop> {
        let path = format!("repos/{}/{path}", self.repository);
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

    async fn runs(&self, head: &str) -> Result<Vec<Run>, Stop> {
        let runs: Runs = self
            .get(&format!("actions/runs?head_sha={head}&per_page=100"))
            .await?;
        Ok(runs.workflow_runs)
    }

    async fn jobs(&self, run: u64) -> Result<Vec<(u64, u64)>, Stop> {
        let jobs: Jobs = self
            .get(&format!("actions/runs/{run}/jobs?filter=all&per_page=100"))
            .await?;
        Ok(jobs
            .jobs
            .iter()
            .filter_map(|job| {
                let started = seconds(job.started_at.as_deref()?)?;
                let completed = seconds(job.completed_at.as_deref()?)?;
                Some((started, completed))
            })
            .collect())
    }

    /// The facts of each of `commits`, those `file` holds read from it and the rest asked for
    /// and added to it one commit at a time, so that a failed run asks for none of them again.
    ///
    /// # Errors
    ///
    /// Fails where `gh` does, or where `file` cannot be read or written.
    pub async fn facts_kept(
        &self,
        commits: &[&str],
        file: &Path,
    ) -> Result<BTreeMap<String, Facts>, Stop> {
        let mut all: BTreeMap<String, Facts> = match std::fs::read(file) {
            Ok(held) => serde_json::from_slice(&held)
                .map_err(|error| Stop::Failed(format!("{}: {error}", file.display())))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => return Err(error.into()),
        };
        for commit in commits {
            if all.contains_key(*commit) {
                continue;
            }
            all.append(&mut self.facts(&[*commit]).await?);
            let part = file.with_extension("part");
            let held = serde_json::to_vec(&all).map_err(|error| Stop::Failed(error.to_string()))?;
            std::fs::write(&part, held)?;
            std::fs::rename(&part, file)?;
        }
        Ok(all)
    }

    /// The facts of each of `commits`.
    ///
    /// # Errors
    ///
    /// Fails where `gh` does.
    pub async fn facts(&self, commits: &[&str]) -> Result<BTreeMap<String, Facts>, Stop> {
        let mut all = BTreeMap::new();
        for commit in commits {
            let pulls: Vec<Pull> = self.get(&format!("commits/{commit}/pulls")).await?;
            let mut facts = Facts::default();
            let mut runs = Vec::new();
            if let Some(pull) = pulls.first() {
                runs = self.runs(&pull.head.sha).await?;
            }
            let check = runs
                .iter()
                .filter(|run| {
                    run.path == self.workflow && run.conclusion.as_deref() == Some("success")
                })
                .max_by_key(|run| run.id);
            if let Some(run) = check {
                let asked = seconds(&run.created_at);
                let ended = seconds(&run.updated_at);
                facts.check_seconds = asked
                    .zip(ended)
                    .map(|(asked, ended)| ended.saturating_sub(asked));
                let first = self.jobs(run.id).await?.into_iter().map(|job| job.0).min();
                facts.waiting_seconds = asked
                    .zip(first)
                    .map(|(asked, first)| first.saturating_sub(asked));
            }
            let pushed = self.runs(commit).await?;
            facts.on_main = pushed
                .iter()
                .filter(|run| run.path == self.workflow && run.event == "push")
                .filter_map(|run| {
                    let passed = match run.conclusion.as_deref()? {
                        "success" => true,
                        "failure" | "timed_out" => false,
                        _ => return None,
                    };
                    Some((passed, seconds(&run.updated_at)?))
                })
                .next();
            let mut machine = None;
            // Only the check counts: the repository's other workflows have no counterpart among
            // codehub's checks.
            for run in runs
                .iter()
                .chain(pushed.iter().filter(|run| run.event == "push"))
                .filter(|run| run.path == self.workflow)
            {
                for (started, completed) in self.jobs(run.id).await? {
                    machine = Some(machine.unwrap_or(0) + completed.saturating_sub(started));
                }
            }
            facts.machine_seconds = machine;
            all.insert((*commit).to_owned(), facts);
        }
        Ok(all)
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    /// A `gh` that answers one pull request whose head has a passing run of the check, and a
    /// commit on `main` with a failed one and a run of another workflow.
    const GH: &str = r#"#!/bin/sh
run() { printf '{"id":%s,"path":"%s","event":"%s","conclusion":"%s","created_at":"2026-12-01T00:00:00Z","updated_at":"2026-12-01T00:%s:00Z"}' "$@"; }
job() { printf '{"jobs":[{"started_at":"2026-12-01T00:%s:00Z","completed_at":"2026-12-01T00:%s:00Z"}]}' "$@"; }
case "$2" in
  */commits/c1/pulls) echo '[{"head":{"sha":"h1"}}]' ;;
  *head_sha=h1*) printf '{"workflow_runs":[%s]}' "$(run 1 ci.yml pull_request success 10)" ;;
  *head_sha=c1*) printf '{"workflow_runs":[%s,%s]}' "$(run 2 ci.yml push failure 20)" "$(run 3 other.yml schedule success 30)" ;;
  */runs/1/jobs*) job 02 09 ;;
  */runs/2/jobs*) job 11 15 ;;
  */runs/3/jobs*) job 20 30 ;;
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
            program: program.into(),
            repository: "o/r".to_owned(),
            workflow: "ci.yml".to_owned(),
        };
        let kept = directory.join("facts.json");
        let facts = github.facts_kept(&["c1"], &kept).await.unwrap();
        // What the file holds is not asked for again: `gh` is gone.
        std::fs::remove_file(directory.join("gh")).unwrap();
        let again = github.facts_kept(&["c1"], &kept).await.unwrap();
        assert_eq!(again["c1"].machine_seconds, facts["c1"].machine_seconds);
        std::fs::remove_dir_all(&directory).unwrap();
        let facts = &facts["c1"];
        assert_eq!(facts.check_seconds, Some(600));
        assert_eq!(facts.waiting_seconds, Some(120));
        // The pull request's job of 7 minutes and the push's of 4; the schedule's is not counted.
        assert_eq!(facts.machine_seconds, Some(660));
        assert_eq!(facts.on_main.map(|(passed, _)| passed), Some(false));
    }
}
