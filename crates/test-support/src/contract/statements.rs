//! What a check concluded becomes one statement of the checks system in the ledger (ADR 0118,
//! ADR 0129).

use std::sync::Arc;

use app::domain::checks::job::{End, Job, JobId, JobResult, Outcome, Produced};
use app::domain::store::address::Address;
use app::port::driven::checks::check_definitions::{CheckDefinitions, CheckFileError};
use app::port::driven::checks::check_planning::CheckPlanning;
use app::port::driven::checks::unstated_jobs::{UnstatedJobs, UnstatedJobsError};
use app::port::driven::ledger::changeset_log::{ChangesetLog, Ref};
use app::port::driving::checks::job_api::{AgentReport, JobApi};
use app::port::driving::checks::jobs::Jobs;
use app::use_case::checks::check_statements::CheckStatements;
use ledger::domain::digest::CommitName;
use ledger::domain::field::{Count, List, Text};
use ledger::domain::record::{Conclusion, Kind, StatementRecord};
use ledger::domain::who::{CHECKS, Who};

use super::runner_deployment::{RunnerDeployment, check, land_checks, organisation, runner};
use super::{At, Repo, draft};

/// Jobs whose mark is lost: what is stated is stated again, as where the worker stopped between
/// the statement and the mark.
struct Forgets<P>(Arc<P>);

#[async_trait::async_trait]
impl<P: UnstatedJobs> UnstatedJobs for Forgets<P> {
    async fn unstated(
        &self,
        after: Option<JobId>,
        limit: usize,
    ) -> Result<Vec<Job>, UnstatedJobsError> {
        self.0.unstated(after, limit).await
    }

    async fn stated(&self, _job: JobId) -> Result<(), UnstatedJobsError> {
        Ok(())
    }
}

fn statements<H: RunnerDeployment>(
    harness: &H,
    jobs: Arc<dyn UnstatedJobs>,
) -> CheckStatements<At> {
    CheckStatements::new(jobs, harness.landings(), harness.ledger(), Arc::new(At(1)))
}

/// What the ledger says of `changeset`'s version, in the order it was said.
async fn said<H: RunnerDeployment>(repo: &Repo<'_, H>, changeset: Address) -> Vec<StatementRecord> {
    let repository = Count::new(repo.id.value()).unwrap();
    let name = CommitName::Stored(*changeset.digest());
    let Some(position) = repo
        .harness
        .landings()
        .arrived_at(repository, &name)
        .await
        .unwrap()
    else {
        return Vec::new();
    };
    let movement = repo
        .harness
        .ledger()
        .move_at(repository, &Text::from("main"), position)
        .await
        .unwrap()
        .unwrap();
    let arrived = movement.record.given.arrived.into_iter().next().unwrap();
    let history = repo
        .harness
        .ledger()
        .change(repository, arrived.change)
        .await
        .unwrap()
        .unwrap();
    history
        .statements
        .into_iter()
        .map(|recorded| {
            assert!(recorded.holds());
            recorded.record
        })
        .collect()
}

fn result(outcome: Outcome, exit_code: Option<i32>, output: &str) -> JobResult {
    JobResult {
        outcome,
        exit_code,
        output: output.as_bytes().to_vec(),
    }
}

fn conclusion_of(statement: &StatementRecord) -> &'static str {
    let conclusion = statement.given.content.conclusion.as_ref().unwrap();
    conclusion.known().map(Conclusion::as_str).unwrap()
}

/// Each job that ends is stated once by the checks system, with what it concluded and the digests
/// of what it ran, however often it is stated.
pub async fn a_conclusion_stated_twice_is_one_statement<H: RunnerDeployment>()
where
    H::Planning: UnstatedJobs,
{
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    let landed = land_checks(
        &repo,
        &ada,
        "checks",
        &[check("unit").non_blocking(), check("lint").non_blocking()],
    )
    .await;
    while let Some(claimed) = harness.jobs().claim(&bot, 0).await.unwrap() {
        let result = if claimed.job.check.name.as_str() == "unit" {
            result(Outcome::Passed, Some(0), "ok")
        } else {
            result(Outcome::Failed, Some(1), "")
        };
        harness
            .jobs()
            .report(&bot, claimed.job.id, result, Produced::default(), 0)
            .await
            .unwrap();
    }

    let forgetting = Arc::new(Forgets(Arc::clone(harness.planning())));
    assert!(statements(&harness, forgetting.clone()).pass().await);
    assert!(statements(&harness, forgetting).pass().await);
    assert!(
        statements(&harness, harness.planning().clone())
            .pass()
            .await
    );

    let mut said = said(&repo, landed).await;
    said.sort_by(|a, b| a.given.content.check.cmp(&b.given.content.check));
    let words: Vec<_> = said.iter().map(conclusion_of).collect();
    assert_eq!(words, ["failed", "passed"]);
    for statement in &said {
        assert_eq!(statement.given.kind, Kind::Check);
        assert_eq!(statement.given.header.who, Who::principal(CHECKS));
        assert_eq!(statement.given.content.path, None);
        assert!(statement.given.content.definition.is_some());
        assert!(statement.given.content.key.is_some());
    }
    assert_eq!(said[0].given.content.report, None);
    assert!(said[1].given.content.report.is_some());
    assert!(
        harness
            .planning()
            .unstated(None, 10)
            .await
            .unwrap()
            .is_empty()
    );
}

/// Definitions nobody could read are stated as a check that could not run, naming no check, about
/// the folder that declares them.
pub async fn unreadable_definitions_are_stated_as_could_not_run<H: RunnerDeployment>()
where
    H::Planning: UnstatedJobs,
{
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let broken = "not a check file";
    harness.teach(
        broken,
        Err(CheckFileError::Syntax {
            line: 1,
            description: broken.to_owned(),
        }),
    );
    let file = harness.definitions().file().to_string();
    for (organisation, at, path) in [
        ("acme", file.clone(), None),
        ("other", format!("svc/{file}"), Some(Text::from("svc"))),
    ] {
        let repo = harness.repository(&ada, organisation).await;
        let name = draft("broken");
        repo.stage(&ada, &name, &[(&at, broken)]).await;
        let landed = repo.land(&ada, &name, "broken").await.unwrap();
        harness.follow().await;

        assert!(
            statements(&harness, harness.planning().clone())
                .pass()
                .await
        );

        let said = said(&repo, landed).await;
        let [statement] = said.as_slice() else {
            panic!("one statement, not {said:?}");
        };
        assert_eq!(conclusion_of(statement), "could_not_run");
        assert_eq!(statement.given.content.check, None);
        assert_eq!(statement.given.content.definition, None);
        assert_eq!(statement.given.content.path, path);
    }
}

/// A check may bear the name that stands for unreadable definitions, and is stated as any check.
pub async fn a_check_named_checks_file_is_stated_as_any_check<H: RunnerDeployment>()
where
    H::Planning: UnstatedJobs,
{
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    let specs = [check("checks-file").non_blocking()];
    let landed = land_checks(&repo, &ada, "checks", &specs).await;
    let claimed = harness.jobs().claim(&bot, 0).await.unwrap().unwrap();
    harness
        .jobs()
        .report(
            &bot,
            claimed.job.id,
            result(Outcome::Failed, Some(1), "broken"),
            Produced::default(),
            0,
        )
        .await
        .unwrap();

    assert!(
        statements(&harness, harness.planning().clone())
            .pass()
            .await
    );

    let said = said(&repo, landed).await;
    let [statement] = said.as_slice() else {
        panic!("one statement, not {said:?}");
    };
    assert_eq!(conclusion_of(statement), "failed");
    assert_eq!(
        statement.given.content.check,
        Some(Text::from("checks-file"))
    );
    assert!(statement.given.content.definition.is_some());
}

/// A changeset `main` moved to without a record has no version, and nothing is said of it.
pub async fn nothing_is_stated_of_a_changeset_that_arrived_without_a_record<H: RunnerDeployment>()
where
    H::Planning: UnstatedJobs,
{
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    let landed = land_checks(&repo, &ada, "checks", &[check("unit")]).await;
    let mut head = harness.log().get(repo.id, landed).await.unwrap();
    head.parents = vec![landed];
    let unrecorded = harness.log().append(repo.id, head).await.unwrap();
    harness
        .log()
        .compare_and_swap(repo.id, Ref::Main, Some(landed), unrecorded)
        .await
        .unwrap();
    harness.follow().await;
    while let Some(claimed) = harness.jobs().claim(&bot, 0).await.unwrap() {
        let passed = result(Outcome::Passed, Some(0), "ok");
        harness
            .jobs()
            .report(&bot, claimed.job.id, passed, Produced::default(), 0)
            .await
            .unwrap();
    }

    assert!(
        statements(&harness, harness.planning().clone())
            .pass()
            .await
    );

    assert!(said(&repo, unrecorded).await.is_empty());
    assert!(
        harness
            .planning()
            .unstated(None, 10)
            .await
            .unwrap()
            .is_empty()
    );
}

/// A command a signal ended failed, with the shell's exit code for it; one that never started
/// could not run.
pub async fn a_signalled_command_failed_and_one_never_started_could_not_run<H: RunnerDeployment>()
where
    H::Planning: UnstatedJobs,
{
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    let landed = land_checks(
        &repo,
        &ada,
        "checks",
        &[
            check("killed").non_blocking(),
            check("unstarted").non_blocking(),
        ],
    )
    .await;
    while let Some(claimed) = harness.jobs().claim(&bot, 0).await.unwrap() {
        let end = if claimed.job.check.name.as_str() == "killed" {
            End::Signalled(9)
        } else {
            End::NotStarted
        };
        let report = AgentReport::Check {
            end,
            output: Vec::new(),
            produced: Produced::default(),
        };
        harness
            .jobs()
            .report_job(claimed.job.id, &claimed.token, report, 0)
            .await
            .unwrap();
    }

    assert!(
        statements(&harness, harness.planning().clone())
            .pass()
            .await
    );

    let mut said = said(&repo, landed).await;
    said.sort_by(|a, b| a.given.content.check.cmp(&b.given.content.check));
    let words: Vec<_> = said.iter().map(conclusion_of).collect();
    assert_eq!(words, ["failed", "could_not_run"]);
    let jobs = harness
        .planning()
        .of_changeset(repo.id, landed)
        .await
        .unwrap();
    let killed = jobs.iter().find(|job| job.check.name.as_str() == "killed");
    assert_eq!(killed.and_then(|job| job.exit_code), Some(137));
}
