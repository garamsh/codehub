//! Tests of the runner's loop against a scripted server and a scripted driver.

use std::collections::VecDeque;
use std::sync::Mutex;

use async_trait::async_trait;

use crate::driver::DriverError;
use crate::job_source::JobId;

use super::*;

fn job() -> Job {
    Job {
        id: JobId::new(7),
        token: "job-token".into(),
        heartbeat_interval: Duration::from_secs(5),
        organisation: "acme".into(),
        repository: 3,
        kind: JobKind::Check {
            check: "unit".into(),
            changeset: "sha256:01".into(),
        },
    }
}

fn agent() -> Agent {
    Agent {
        command: "job-agent".into(),
        server: "http://server".into(),
        token_file: Some(PathBuf::from("/run/codehub/job-token")),
    }
}

#[derive(Default)]
struct Source {
    claims: Mutex<VecDeque<Result<Option<Job>, SourceError>>>,
    /// The answers to heartbeats, in order; once none is left, `rest`.
    answers: Mutex<VecDeque<Result<Heartbeat, SourceError>>>,
    rest: Mutex<Option<Result<Heartbeat, SourceError>>>,
    heartbeats: Mutex<u32>,
    reports: Mutex<Vec<(JobId, Report)>>,
}

impl Source {
    fn with_job() -> Self {
        let source = Self::default();
        source.claims.lock().unwrap().push_back(Ok(Some(job())));
        source
    }

    /// The same source, answering every heartbeat with `answer` once the scripted ones are used.
    fn answering(self, answer: Result<Heartbeat, SourceError>) -> Self {
        *self.rest.lock().unwrap() = Some(answer);
        self
    }

    fn reported(&self) -> Vec<Report> {
        self.reports
            .lock()
            .unwrap()
            .iter()
            .map(|(_, report)| report.clone())
            .collect()
    }
}

#[async_trait]
impl JobSource for Source {
    async fn claim(&self) -> Result<Option<Job>, SourceError> {
        let next = self.claims.lock().unwrap().pop_front();
        match next {
            Some(answer) => answer,
            // A server holds a claim it has no job for.
            None => std::future::pending().await,
        }
    }

    async fn heartbeat(&self, _: JobId) -> Result<Heartbeat, SourceError> {
        *self.heartbeats.lock().unwrap() += 1;
        let next = self.answers.lock().unwrap().pop_front();
        next.unwrap_or_else(|| {
            self.rest
                .lock()
                .unwrap()
                .clone()
                .unwrap_or(Ok(Heartbeat::Continue))
        })
    }

    async fn report(&self, job: &Job, report: &Report) -> Result<(), SourceError> {
        self.reports.lock().unwrap().push((job.id, report.clone()));
        Ok(())
    }
}

/// Ends after `after` with `end`, or when asked to stop; keeps the environments it was given.
struct Runs {
    after: Duration,
    end: Result<End, String>,
    started: Mutex<Vec<Environment>>,
}

#[async_trait]
impl Driver for Runs {
    async fn run(&self, environment: &Environment, mut stop: Stop) -> Result<Ended, DriverError> {
        self.started.lock().unwrap().push(environment.clone());
        tokio::select! {
            () = stop.requested() => Ok(Ended { end: End::Stopped, log: String::new() }),
            () = tokio::time::sleep(self.after) => match &self.end {
                Ok(end) => Ok(Ended { end: *end, log: "agent log".into() }),
                Err(text) => Err(DriverError::Start(std::io::Error::other(text.clone()))),
            },
        }
    }
}

fn ends(end: End) -> Runs {
    ends_after(Duration::from_secs(1), end)
}

fn ends_after(after: Duration, end: End) -> Runs {
    Runs {
        after,
        end: Ok(end),
        started: Mutex::new(Vec::new()),
    }
}

#[tokio::test(start_paused = true)]
async fn the_agents_environment_carries_the_contract_and_the_token_in_its_file() {
    let source = Source::with_job().answering(Ok(Heartbeat::Ended));
    let driver = ends(End::Exited(0));
    run(&source, &driver, &agent(), Mode::Once).await.unwrap();
    let [environment] = driver.started.lock().unwrap().clone().try_into().unwrap();
    assert_eq!(environment.command, ["job-agent"]);
    assert_eq!(
        environment.variables,
        [
            ("CODEHUB_SERVER".to_owned(), "http://server".to_owned()),
            ("CODEHUB_JOB".to_owned(), "7".to_owned()),
            (
                "CODEHUB_JOB_TOKEN_FILE".to_owned(),
                "/run/codehub/job-token".to_owned()
            ),
        ]
    );
    let [file] = environment.files.try_into().unwrap();
    assert_eq!(
        (file.path, file.bytes, file.mode),
        (
            PathBuf::from("/run/codehub/job-token"),
            b"job-token".to_vec(),
            0o600
        )
    );
}

#[test]
fn with_no_token_file_the_token_goes_in_its_variable_and_no_file_is_given() {
    let agent = Agent {
        token_file: None,
        ..agent()
    };
    let environment = agent.environment(&job());
    assert!(environment.files.is_empty());
    assert!(
        environment
            .variables
            .contains(&("CODEHUB_JOB_TOKEN".to_owned(), "job-token".to_owned()))
    );
    assert!(
        !environment
            .variables
            .iter()
            .any(|(name, _)| name == "CODEHUB_JOB_TOKEN_FILE")
    );
}

#[tokio::test(start_paused = true)]
async fn a_job_its_agent_reported_is_not_reported_again() {
    let source = Source::with_job().answering(Ok(Heartbeat::Ended));
    run(&source, &ends(End::Exited(1)), &agent(), Mode::Once)
        .await
        .unwrap();
    assert_eq!(source.reported(), []);
}

#[tokio::test(start_paused = true)]
async fn an_agent_that_ended_without_reporting_is_reported_failed_with_its_log() {
    let source = Source::with_job();
    run(&source, &ends(End::Exited(1)), &agent(), Mode::Once)
        .await
        .unwrap();
    let [report] = source.reported().try_into().unwrap();
    assert_eq!(report.status, Status::Failed);
    assert!(
        report.output.contains("exited with code 1") && report.output.contains("agent log"),
        "{}",
        report.output
    );
}

#[tokio::test(start_paused = true)]
async fn a_failed_question_whether_the_agent_reported_is_asked_again() {
    let source = Source::with_job().answering(Ok(Heartbeat::Ended));
    source
        .answers
        .lock()
        .unwrap()
        .extend([Err(SourceError::Status(503)), Err(SourceError::Status(503))]);
    run(&source, &ends(End::Exited(0)), &agent(), Mode::Once)
        .await
        .unwrap();
    assert_eq!(source.reported(), []);
    assert_eq!(*source.heartbeats.lock().unwrap(), 3);
}

#[tokio::test(start_paused = true)]
async fn an_environment_the_driver_could_not_start_is_reported_failed_with_the_error() {
    let source = Source::with_job();
    let driver = Runs {
        after: Duration::from_secs(1),
        end: Err("bad".into()),
        started: Mutex::new(Vec::new()),
    };
    run(&source, &driver, &agent(), Mode::Once).await.unwrap();
    let [report] = source.reported().try_into().unwrap();
    assert_eq!(report.status, Status::Failed);
    assert!(report.output.contains("bad"), "{}", report.output);
    assert_eq!(*source.heartbeats.lock().unwrap(), 0, "nothing is asked");
}

#[tokio::test(start_paused = true)]
async fn heartbeats_are_no_closer_than_the_minimum_whatever_the_server_asks() {
    let source = Source::default().answering(Ok(Heartbeat::Ended));
    let mut fast = job();
    fast.heartbeat_interval = Duration::ZERO;
    source.claims.lock().unwrap().push_back(Ok(Some(fast)));
    let driver = ends_after(Duration::from_millis(5500), End::Exited(0));
    run(&source, &driver, &agent(), Mode::Once).await.unwrap();
    // Five while it ran, one once it ended.
    assert_eq!(*source.heartbeats.lock().unwrap(), 6);
}

#[tokio::test(start_paused = true)]
async fn the_job_is_heartbeated_while_it_runs_and_an_ended_answer_does_not_stop_it() {
    let source = Source::with_job().answering(Ok(Heartbeat::Ended));
    let driver = ends_after(Duration::from_secs(12), End::Exited(0));
    run(&source, &driver, &agent(), Mode::Once).await.unwrap();
    assert_eq!(*source.heartbeats.lock().unwrap(), 3);
    assert_eq!(source.reported(), []);
}

#[tokio::test(start_paused = true)]
async fn a_stop_from_the_server_stops_the_environment_and_is_reported_by_reason() {
    for (reason, status) in [
        (StopReason::TimedOut, Status::TimedOut),
        (StopReason::Cancelled, Status::Cancelled),
    ] {
        let source = Source::with_job();
        source
            .answers
            .lock()
            .unwrap()
            .push_back(Ok(Heartbeat::Stop(reason)));
        let driver = ends_after(Duration::from_secs(3600), End::Exited(0));
        run(&source, &driver, &agent(), Mode::Once).await.unwrap();
        let [report] = source.reported().try_into().unwrap();
        assert_eq!(report.status, status);
    }
}

#[tokio::test(start_paused = true)]
async fn a_job_the_server_no_longer_holds_is_stopped_and_not_reported() {
    let source = Source::with_job().answering(Err(SourceError::NotHeld));
    let driver = ends_after(Duration::from_secs(3600), End::Exited(0));
    run(&source, &driver, &agent(), Mode::Once).await.unwrap();
    assert_eq!(source.reported(), []);
}

#[tokio::test(start_paused = true)]
async fn once_ends_after_a_claim_that_returned_nothing() {
    let source = Source::default();
    source.claims.lock().unwrap().push_back(Ok(None));
    run(&source, &ends(End::Exited(0)), &agent(), Mode::Once)
        .await
        .unwrap();
    assert_eq!(source.reported(), []);
}

#[tokio::test(start_paused = true)]
async fn once_returns_a_failed_claim() {
    let source = Source::default();
    source
        .claims
        .lock()
        .unwrap()
        .push_back(Err(SourceError::Status(500)));
    let error = run(&source, &ends(End::Exited(0)), &agent(), Mode::Once)
        .await
        .unwrap_err();
    assert_eq!(error, SourceError::Status(500));
}

#[tokio::test(start_paused = true)]
async fn forever_pauses_after_a_failed_claim_and_claims_again() {
    let source = Source::default().answering(Ok(Heartbeat::Ended));
    source
        .claims
        .lock()
        .unwrap()
        .extend([Err(SourceError::Status(500)), Ok(Some(job()))]);
    let driver = ends(End::Exited(0));
    let agent = agent();
    let forever = run(&source, &driver, &agent, Mode::Forever);
    let _ = tokio::time::timeout(RETRY_PAUSE + Duration::from_secs(10), forever).await;
    assert_eq!(driver.started.lock().unwrap().len(), 1);
}
