//! Tests of the runner's loop against a scripted server and a scripted driver.

use std::collections::{HashMap, VecDeque};

use async_trait::async_trait;

use crate::driver::DriverError;

use super::*;

fn job() -> Job {
    job_numbered(7)
}

fn job_numbered(id: u64) -> Job {
    Job {
        id: JobId::new(id),
        token: "job-token".into(),
        heartbeat_interval: Duration::from_secs(5),
        timeout: Duration::from_secs(600),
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
        image: Some("registry.example/agent@sha256:01".into()),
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
    releases: Mutex<Vec<JobId>>,
    /// The jobs the server says are held, and the questions it was asked.
    held: Mutex<Vec<JobId>>,
    asked: Mutex<Vec<Vec<JobId>>>,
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

    async fn release(&self, job: JobId) -> Result<(), SourceError> {
        self.releases.lock().unwrap().push(job);
        Ok(())
    }

    async fn held(&self, jobs: &[JobId]) -> Result<Vec<JobId>, SourceError> {
        self.asked.lock().unwrap().push(jobs.to_vec());
        let held = self.held.lock().unwrap();
        Ok(jobs
            .iter()
            .filter(|job| held.contains(job))
            .copied()
            .collect())
    }
}

/// How the scripted driver answers a start.
#[derive(Clone)]
enum Starting {
    /// It starts at once.
    Starts,
    /// It cannot start, for this reason.
    Fails(String),
    /// It starts after this long.
    Slow(Duration),
    /// It never starts, as a backend that finds no place for the environment.
    Hangs,
}

/// Starts as `starting` says, then ends after `after` with `end`, or once asked to stop; keeps the
/// environments it was given, how many run at once, the stops it was asked and what it was asked
/// to remove. An isolating one lists `listed`. A removal takes `removing` and fails while
/// `remove_failures` is above zero, counting it down; a stop fails the same way.
struct Runs {
    starting: Starting,
    after: Duration,
    end: End,
    reason: Option<String>,
    started: Mutex<Vec<Environment>>,
    running: Mutex<(usize, usize)>,
    isolation: Isolation,
    listed: Vec<String>,
    stops: Mutex<HashMap<String, watch::Sender<bool>>>,
    stopped: Mutex<Vec<String>>,
    removed: Mutex<Vec<String>>,
    removing: Duration,
    remove_failures: Mutex<u32>,
    stop_failures: Mutex<u32>,
}

/// Counts `failures` down and answers whether this attempt fails.
fn fails(failures: &Mutex<u32>, what: &str) -> Result<(), DriverError> {
    let mut failures = failures.lock().unwrap();
    if *failures == 0 {
        return Ok(());
    }
    *failures -= 1;
    Err(DriverError::Environment(std::io::Error::other(format!(
        "{what} failed"
    ))))
}

#[async_trait]
impl Driver for Runs {
    fn isolation(&self) -> Isolation {
        self.isolation
    }

    async fn start(&self, environment: &Environment) -> Result<(), DriverError> {
        self.started.lock().unwrap().push(environment.clone());
        match self.starting.clone() {
            Starting::Starts => {}
            Starting::Fails(text) => {
                return Err(DriverError::Start(std::io::Error::other(text)));
            }
            Starting::Slow(after) => tokio::time::sleep(after).await,
            Starting::Hangs => pending::<()>().await,
        }
        let (sender, _) = watch::channel(false);
        self.stops
            .lock()
            .unwrap()
            .insert(environment.name.clone(), sender);
        let mut running = self.running.lock().unwrap();
        running.0 += 1;
        running.1 = running.1.max(running.0);
        Ok(())
    }

    async fn wait(&self, name: &str) -> Result<Ended, DriverError> {
        let ended = self.waited(name).await;
        self.running.lock().unwrap().0 -= 1;
        ended
    }

    async fn stop(&self, name: &str) -> Result<(), DriverError> {
        self.stopped.lock().unwrap().push(name.to_owned());
        fails(&self.stop_failures, "stopping")?;
        if let Some(sender) = self.stops.lock().unwrap().get(name) {
            sender.send_replace(true);
        }
        Ok(())
    }

    async fn list(&self) -> Result<Vec<String>, DriverError> {
        Ok(self.listed.clone())
    }

    async fn remove(&self, name: &str) -> Result<(), DriverError> {
        self.removed.lock().unwrap().push(name.to_owned());
        tokio::time::sleep(self.removing).await;
        fails(&self.remove_failures, "removing")
    }
}

impl Runs {
    async fn waited(&self, name: &str) -> Result<Ended, DriverError> {
        let Some(mut stop) = self
            .stops
            .lock()
            .unwrap()
            .get(name)
            .map(watch::Sender::subscribe)
        else {
            return Err(DriverError::Unknown(name.to_owned()));
        };
        tokio::select! {
            () = stopped(&mut stop) => Ok(Ended { end: End::Stopped, reason: None, log: String::new() }),
            () = tokio::time::sleep(self.after) => Ok(Ended { end: self.end, reason: self.reason.clone(), log: "agent log".into() }),
        }
    }
}

/// Waits until `stop` holds a stop request, or forever where its sender is gone without one.
async fn stopped(stop: &mut watch::Receiver<bool>) {
    if stop.wait_for(|stop| *stop).await.is_err() {
        std::future::pending::<()>().await;
    }
}

fn ends(end: End) -> Runs {
    ends_after(Duration::from_secs(1), end)
}

fn ends_after(after: Duration, end: End) -> Runs {
    Runs {
        starting: Starting::Starts,
        after,
        end,
        reason: None,
        started: Mutex::new(Vec::new()),
        running: Mutex::new((0, 0)),
        isolation: Isolation::None,
        listed: Vec::new(),
        stops: Mutex::new(HashMap::new()),
        stopped: Mutex::new(Vec::new()),
        removed: Mutex::new(Vec::new()),
        removing: Duration::ZERO,
        remove_failures: Mutex::new(0),
        stop_failures: Mutex::new(0),
    }
}

fn options(mode: Mode, max_jobs: usize) -> Options {
    Options {
        mode,
        max_jobs: NonZeroUsize::new(max_jobs).unwrap(),
        drain_timeout: Duration::from_secs(30),
        start_timeout: Duration::from_secs(600),
    }
}

/// Runs one claim of `source` through `driver`.
async fn once(source: &Arc<Source>, driver: &Arc<Runs>) -> Result<(), SourceError> {
    run(
        source.clone(),
        driver.clone(),
        &agent(),
        options(Mode::Once, 1),
        pending(),
    )
    .await
}

#[tokio::test(start_paused = true)]
async fn the_agents_environment_carries_the_contract_and_the_token_in_its_file() {
    let source = Arc::new(Source::with_job().answering(Ok(Heartbeat::Ended)));
    let driver = Arc::new(ends(End::Exited(0)));
    once(&source, &driver).await.unwrap();
    let [environment] = driver.started.lock().unwrap().clone().try_into().unwrap();
    assert_eq!(environment.command, ["job-agent"]);
    assert_eq!(
        environment.image.as_deref(),
        Some("registry.example/agent@sha256:01")
    );
    assert_eq!(
        environment.deadline,
        Some(Duration::from_secs(660)),
        "the job's timeout and a minute"
    );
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
    let source = Arc::new(Source::with_job().answering(Ok(Heartbeat::Ended)));
    once(&source, &Arc::new(ends(End::Exited(1))))
        .await
        .unwrap();
    assert_eq!(source.reported(), []);
}

#[tokio::test(start_paused = true)]
async fn an_agent_that_ended_without_reporting_is_reported_failed_with_its_log() {
    let source = Arc::new(Source::with_job());
    once(&source, &Arc::new(ends(End::Exited(1))))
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
async fn a_job_its_agent_gave_back_is_released_and_not_reported_failed() {
    // The agent could not fetch the job's secrets, as when OpenBao stalls: the job goes back to
    // the queue, so no failure is reported and no revert follows from one.
    let source = Arc::new(Source::with_job());
    let driver = Arc::new(ends(End::Exited(75)));
    once(&source, &driver).await.unwrap();
    assert_eq!(source.reported(), []);
    assert_eq!(*source.releases.lock().unwrap(), [JobId::new(7)]);
    assert_eq!(*driver.removed.lock().unwrap(), ["job-7"]);
}

#[tokio::test(start_paused = true)]
async fn a_job_its_agent_reported_is_not_released_whatever_the_agents_code() {
    // A command may exit with the same code; its agent reports it, so it is not given back.
    let source = Arc::new(Source::with_job().answering(Ok(Heartbeat::Ended)));
    once(&source, &Arc::new(ends(End::Exited(75))))
        .await
        .unwrap();
    assert_eq!(source.reported(), []);
    assert_eq!(*source.releases.lock().unwrap(), []);
}

#[tokio::test(start_paused = true)]
async fn the_executors_reason_for_the_end_is_reported_with_it() {
    let source = Arc::new(Source::with_job());
    let driver = Arc::new(Runs {
        reason: Some("OOMKilled".into()),
        ..ends(End::Exited(137))
    });
    once(&source, &driver).await.unwrap();
    let [report] = source.reported().try_into().unwrap();
    assert!(
        report
            .output
            .starts_with("the job agent exited with code 137 (OOMKilled) without reporting"),
        "{}",
        report.output
    );
}

#[tokio::test(start_paused = true)]
async fn a_failed_question_whether_the_agent_reported_is_asked_again() {
    let source = Arc::new(Source::with_job().answering(Ok(Heartbeat::Ended)));
    source
        .answers
        .lock()
        .unwrap()
        .extend([Err(SourceError::Status(503)), Err(SourceError::Status(503))]);
    once(&source, &Arc::new(ends(End::Exited(0))))
        .await
        .unwrap();
    assert_eq!(source.reported(), []);
    assert_eq!(*source.heartbeats.lock().unwrap(), 3);
}

#[tokio::test(start_paused = true)]
async fn an_environment_the_driver_could_not_start_is_reported_failed_with_the_error() {
    let source = Arc::new(Source::with_job());
    let driver = Arc::new(Runs {
        starting: Starting::Fails("bad".into()),
        ..ends(End::Exited(0))
    });
    once(&source, &driver).await.unwrap();
    let [report] = source.reported().try_into().unwrap();
    assert_eq!(report.status, Status::Failed);
    assert!(report.output.contains("bad"), "{}", report.output);
    assert_eq!(*source.heartbeats.lock().unwrap(), 0, "nothing is asked");
    assert_eq!(*driver.removed.lock().unwrap(), ["job-7"]);
    assert_eq!(*source.releases.lock().unwrap(), []);
}

#[tokio::test(start_paused = true)]
async fn an_environment_that_does_not_start_in_time_is_removed_and_its_job_released() {
    let source = Arc::new(Source::with_job());
    let driver = Arc::new(Runs {
        starting: Starting::Hangs,
        ..ends(End::Exited(0))
    });
    let begun = Instant::now();
    let quick = Options {
        start_timeout: Duration::from_secs(22),
        ..options(Mode::Once, 1)
    };
    run(source.clone(), driver.clone(), &agent(), quick, pending())
        .await
        .unwrap();
    assert_eq!(
        begun.elapsed(),
        Duration::from_secs(22),
        "the start timeout"
    );
    assert_eq!(*source.releases.lock().unwrap(), [JobId::new(7)]);
    assert_eq!(source.reported(), []);
    assert_eq!(*driver.removed.lock().unwrap(), ["job-7"]);
    // The job was heartbeated every 5 s while it waited for its start, so its lease held.
    assert_eq!(*source.heartbeats.lock().unwrap(), 4);
}

#[tokio::test(start_paused = true)]
async fn an_environment_that_starts_within_the_timeout_runs_to_its_end() {
    // The control of the release above: a slow start, within the same timeout.
    let source = Arc::new(Source::with_job().answering(Ok(Heartbeat::Ended)));
    let driver = Arc::new(Runs {
        starting: Starting::Slow(Duration::from_secs(15)),
        ..ends(End::Exited(0))
    });
    let quick = Options {
        start_timeout: Duration::from_secs(22),
        ..options(Mode::Once, 1)
    };
    run(source.clone(), driver.clone(), &agent(), quick, pending())
        .await
        .unwrap();
    assert_eq!(*source.releases.lock().unwrap(), []);
    assert_eq!(source.reported(), [], "its agent reported");
    assert_eq!(driver.started.lock().unwrap().len(), 1);
    assert_eq!(*driver.removed.lock().unwrap(), ["job-7"]);
}

/// A driver whose environments never start, a removal of which takes `removing` and fails
/// `failures` times first.
fn hangs_removing(removing: Duration, failures: u32) -> Runs {
    Runs {
        starting: Starting::Hangs,
        removing,
        remove_failures: Mutex::new(failures),
        ..ends(End::Exited(0))
    }
}

fn quick_start() -> Options {
    Options {
        start_timeout: Duration::from_secs(22),
        ..options(Mode::Once, 1)
    }
}

#[tokio::test(start_paused = true)]
async fn the_job_is_heartbeated_while_its_environment_is_removed() {
    let source = Arc::new(Source::with_job());
    let driver = Arc::new(hangs_removing(Duration::from_secs(60), 0));
    let begun = Instant::now();
    run(
        source.clone(),
        driver.clone(),
        &agent(),
        quick_start(),
        pending(),
    )
    .await
    .unwrap();
    assert_eq!(begun.elapsed(), Duration::from_secs(82), "22 s, then 60 s");
    // Every 5 s from 5 s to 80 s: the lease held through the removal's minute.
    assert_eq!(*source.heartbeats.lock().unwrap(), 16);
    assert_eq!(*source.releases.lock().unwrap(), [JobId::new(7)]);
}

#[tokio::test(start_paused = true)]
async fn a_job_is_released_only_once_a_removal_asked_again_succeeds() {
    let source = Arc::new(Source::with_job());
    let driver = Arc::new(hangs_removing(Duration::ZERO, 2));
    let begun = Instant::now();
    run(
        source.clone(),
        driver.clone(),
        &agent(),
        quick_start(),
        pending(),
    )
    .await
    .unwrap();
    assert_eq!(*driver.removed.lock().unwrap(), ["job-7", "job-7", "job-7"]);
    assert_eq!(
        begun.elapsed(),
        Duration::from_secs(25),
        "pauses of 1 s and 2 s after the failures at 22 s and 23 s"
    );
    assert_eq!(*source.releases.lock().unwrap(), [JobId::new(7)]);
}

#[tokio::test(start_paused = true)]
async fn a_job_whose_environment_was_not_removed_before_its_lease_was_lost_is_not_released() {
    let source = Arc::new(Source::with_job().answering(Err(SourceError::NotHeld)));
    // Held while it starts, at 5, 10, 15 and 20 s, and no longer at 25 s.
    source
        .answers
        .lock()
        .unwrap()
        .extend((0..4).map(|_| Ok(Heartbeat::Continue)));
    let driver = Arc::new(hangs_removing(Duration::ZERO, u32::MAX));
    let ran = tokio::time::timeout(
        Duration::from_secs(3600),
        run(
            source.clone(),
            driver.clone(),
            &agent(),
            quick_start(),
            pending(),
        ),
    )
    .await;
    assert!(ran.is_ok(), "the removal is not asked forever");
    assert_eq!(*source.releases.lock().unwrap(), []);
    assert_eq!(source.reported(), []);
    assert!(driver.removed.lock().unwrap().len() >= 2, "asked again");
}

#[tokio::test(start_paused = true)]
async fn a_job_the_drain_gave_up_whose_environment_was_not_removed_is_not_released() {
    let source = Arc::new(Source::with_job());
    let driver = Arc::new(Runs {
        remove_failures: Mutex::new(u32::MAX),
        ..ends_after(Duration::from_secs(3600), End::Exited(0))
    });
    let begun = Instant::now();
    let ran = tokio::time::timeout(
        Duration::from_secs(3600),
        run(
            source.clone(),
            driver.clone(),
            &agent(),
            options(Mode::Forever, 1),
            sleep(Duration::from_secs(1)),
        ),
    )
    .await;
    assert!(ran.is_ok(), "the removal is not asked past the drain");
    assert_eq!(begun.elapsed(), Duration::from_secs(31), "the drain's 30 s");
    assert_eq!(*driver.removed.lock().unwrap(), ["job-7"]);
    assert_eq!(*source.releases.lock().unwrap(), []);
    assert_eq!(source.reported(), []);
}

#[tokio::test(start_paused = true)]
async fn a_job_that_ended_is_reported_after_one_removal_however_it_went() {
    let source = Arc::new(Source::with_job());
    let driver = Arc::new(Runs {
        remove_failures: Mutex::new(u32::MAX),
        ..ends(End::Exited(1))
    });
    let ran = tokio::time::timeout(Duration::from_secs(3600), once(&source, &driver)).await;
    assert!(ran.is_ok(), "the removal is not asked again");
    let [report] = source.reported().try_into().unwrap();
    assert_eq!(report.status, Status::Failed);
    assert_eq!(
        *driver.removed.lock().unwrap(),
        ["job-7"],
        "the rest is the sweep's"
    );
    assert_eq!(*source.releases.lock().unwrap(), []);
}

#[tokio::test(start_paused = true)]
async fn a_stop_that_failed_is_asked_again() {
    let source = Arc::new(Source::with_job());
    source
        .answers
        .lock()
        .unwrap()
        .push_back(Ok(Heartbeat::Stop(StopReason::Cancelled)));
    let driver = Arc::new(Runs {
        stop_failures: Mutex::new(2),
        ..ends_after(Duration::from_secs(3600), End::Exited(0))
    });
    let begun = Instant::now();
    once(&source, &driver).await.unwrap();
    assert_eq!(*driver.stopped.lock().unwrap(), ["job-7", "job-7", "job-7"]);
    assert_eq!(
        begun.elapsed(),
        Duration::from_secs(8),
        "asked at 5 s, and again after 1 s and 2 s"
    );
    let [report] = source.reported().try_into().unwrap();
    assert_eq!(report.status, Status::Cancelled);
}

#[tokio::test(start_paused = true)]
async fn a_stop_while_the_environment_starts_abandons_the_start_and_reports_the_reason() {
    let source = Arc::new(Source::with_job());
    source
        .answers
        .lock()
        .unwrap()
        .push_back(Ok(Heartbeat::Stop(StopReason::Cancelled)));
    let driver = Arc::new(Runs {
        starting: Starting::Hangs,
        ..ends(End::Exited(0))
    });
    once(&source, &driver).await.unwrap();
    let [report] = source.reported().try_into().unwrap();
    assert_eq!(report.status, Status::Cancelled);
    assert_eq!(*source.releases.lock().unwrap(), []);
    assert_eq!(*driver.removed.lock().unwrap(), ["job-7"]);
}

#[tokio::test(start_paused = true)]
async fn heartbeats_are_no_closer_than_the_minimum_whatever_the_server_asks() {
    let source = Arc::new(Source::default().answering(Ok(Heartbeat::Ended)));
    let mut fast = job();
    fast.heartbeat_interval = Duration::ZERO;
    source.claims.lock().unwrap().push_back(Ok(Some(fast)));
    let driver = Arc::new(ends_after(Duration::from_millis(5500), End::Exited(0)));
    once(&source, &driver).await.unwrap();
    // Five while it ran, one once it ended.
    assert_eq!(*source.heartbeats.lock().unwrap(), 6);
}

#[tokio::test(start_paused = true)]
async fn the_job_is_heartbeated_while_it_runs_and_an_ended_answer_does_not_stop_it() {
    let source = Arc::new(Source::with_job().answering(Ok(Heartbeat::Ended)));
    let driver = Arc::new(ends_after(Duration::from_secs(12), End::Exited(0)));
    once(&source, &driver).await.unwrap();
    assert_eq!(*source.heartbeats.lock().unwrap(), 3);
    assert_eq!(source.reported(), []);
}

#[tokio::test(start_paused = true)]
async fn a_stop_from_the_server_stops_the_environment_and_is_reported_by_reason() {
    for (reason, status) in [
        (StopReason::TimedOut, Status::TimedOut),
        (StopReason::Cancelled, Status::Cancelled),
    ] {
        let source = Arc::new(Source::with_job());
        source
            .answers
            .lock()
            .unwrap()
            .push_back(Ok(Heartbeat::Stop(reason)));
        let driver = Arc::new(ends_after(Duration::from_secs(3600), End::Exited(0)));
        once(&source, &driver).await.unwrap();
        let [report] = source.reported().try_into().unwrap();
        assert_eq!(report.status, status);
        assert_eq!(*driver.stopped.lock().unwrap(), ["job-7"]);
        assert_eq!(*driver.removed.lock().unwrap(), ["job-7"]);
    }
}

#[tokio::test(start_paused = true)]
async fn a_job_the_server_no_longer_holds_is_stopped_and_not_reported() {
    let source = Arc::new(Source::with_job().answering(Err(SourceError::NotHeld)));
    let driver = Arc::new(ends_after(Duration::from_secs(3600), End::Exited(0)));
    once(&source, &driver).await.unwrap();
    assert_eq!(source.reported(), []);
}

#[tokio::test(start_paused = true)]
async fn once_ends_after_a_claim_that_returned_nothing() {
    let source = Arc::new(Source::default());
    source.claims.lock().unwrap().push_back(Ok(None));
    once(&source, &Arc::new(ends(End::Exited(0))))
        .await
        .unwrap();
    assert_eq!(source.reported(), []);
}

#[tokio::test(start_paused = true)]
async fn once_returns_a_failed_claim() {
    let source = Arc::new(Source::default());
    source
        .claims
        .lock()
        .unwrap()
        .push_back(Err(SourceError::Status(500)));
    let error = once(&source, &Arc::new(ends(End::Exited(0))))
        .await
        .unwrap_err();
    assert_eq!(error, SourceError::Status(500));
}

#[tokio::test(start_paused = true)]
async fn forever_pauses_after_a_failed_claim_and_claims_again() {
    let source = Arc::new(Source::default().answering(Ok(Heartbeat::Ended)));
    source
        .claims
        .lock()
        .unwrap()
        .extend([Err(SourceError::Status(500)), Ok(Some(job()))]);
    let driver = Arc::new(ends(End::Exited(0)));
    let agent = agent();
    let forever = run(
        source.clone(),
        driver.clone(),
        &agent,
        options(Mode::Forever, 1),
        pending(),
    );
    let _ = tokio::time::timeout(RETRY_PAUSE + Duration::from_secs(10), forever).await;
    assert_eq!(driver.started.lock().unwrap().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn up_to_max_jobs_run_at_once_and_a_claim_follows_each_end() {
    let source = Arc::new(Source::default().answering(Ok(Heartbeat::Ended)));
    source
        .claims
        .lock()
        .unwrap()
        .extend((1..=3).map(|id| Ok(Some(job_numbered(id)))));
    let driver = Arc::new(ends_after(Duration::from_secs(10), End::Exited(0)));
    let agent = agent();
    let forever = run(
        source.clone(),
        driver.clone(),
        &agent,
        options(Mode::Forever, 2),
        pending(),
    );
    let _ = tokio::time::timeout(Duration::from_secs(30), forever).await;
    let names: Vec<String> = driver
        .started
        .lock()
        .unwrap()
        .iter()
        .map(|environment| environment.name.clone())
        .collect();
    assert_eq!(names, ["job-1", "job-2", "job-3"]);
    assert_eq!(driver.running.lock().unwrap().1, 2, "never more than two");
}

#[tokio::test(start_paused = true)]
async fn a_drain_claims_no_more_and_lets_a_job_that_ends_in_time_end() {
    let source = Arc::new(Source::with_job());
    source
        .claims
        .lock()
        .unwrap()
        .push_back(Ok(Some(job_numbered(8))));
    let driver = Arc::new(ends_after(Duration::from_secs(20), End::Exited(1)));
    run(
        source.clone(),
        driver.clone(),
        &agent(),
        options(Mode::Forever, 1),
        sleep(Duration::from_secs(1)),
    )
    .await
    .unwrap();
    assert_eq!(driver.started.lock().unwrap().len(), 1);
    let [report] = source.reported().try_into().unwrap();
    assert_eq!(report.status, Status::Failed);
    assert_eq!(*source.releases.lock().unwrap(), []);
}

#[tokio::test(start_paused = true)]
async fn a_drain_that_times_out_stops_the_jobs_left_and_releases_them() {
    let source = Arc::new(Source::default());
    source
        .claims
        .lock()
        .unwrap()
        .extend([Ok(Some(job_numbered(1))), Ok(Some(job_numbered(2)))]);
    let driver = Arc::new(ends_after(Duration::from_secs(3600), End::Exited(0)));
    let started = Instant::now();
    run(
        source.clone(),
        driver.clone(),
        &agent(),
        options(Mode::Forever, 2),
        sleep(Duration::from_secs(1)),
    )
    .await
    .unwrap();
    assert_eq!(
        started.elapsed(),
        Duration::from_secs(31),
        "the drain's 30 s"
    );
    let mut released = source.releases.lock().unwrap().clone();
    released.sort_by_key(|job| job.value());
    assert_eq!(released, [JobId::new(1), JobId::new(2)]);
    assert_eq!(source.reported(), []);
}

#[tokio::test(start_paused = true)]
async fn a_job_whose_environment_ends_by_itself_during_the_drain_is_not_released() {
    let source = Arc::new(Source::with_job());
    let driver = Arc::new(ends_after(Duration::from_secs(10), End::Exited(1)));
    let shutdown = async {
        sleep(Duration::from_secs(1)).await;
    };
    let quick = Options {
        drain_timeout: Duration::from_secs(60),
        ..options(Mode::Forever, 1)
    };
    run(source.clone(), driver, &agent(), quick, shutdown)
        .await
        .unwrap();
    assert_eq!(*source.releases.lock().unwrap(), []);
    assert_eq!(source.reported().len(), 1);
}

fn isolating(listed: &[&str]) -> Runs {
    Runs {
        isolation: Isolation::Container,
        listed: listed.iter().map(|name| (*name).to_owned()).collect(),
        ..ends(End::Exited(0))
    }
}

#[tokio::test(start_paused = true)]
async fn the_sweep_removes_the_job_environments_no_runner_holds_and_leaves_any_other() {
    let source = Arc::new(Source::default());
    *source.held.lock().unwrap() = vec![JobId::new(2)];
    let driver = Arc::new(isolating(&["job-1", "job-2", "other", "job-x"]));
    let agent = agent();
    let forever = run(
        source.clone(),
        driver.clone(),
        &agent,
        options(Mode::Forever, 1),
        pending(),
    );
    let _ = tokio::time::timeout(SWEEP_EVERY + Duration::from_secs(1), forever).await;
    assert_eq!(
        *source.asked.lock().unwrap(),
        [
            vec![JobId::new(1), JobId::new(2)],
            vec![JobId::new(1), JobId::new(2)]
        ],
        "at start and a minute on"
    );
    assert_eq!(*driver.removed.lock().unwrap(), ["job-1", "job-1"]);
}

#[tokio::test(start_paused = true)]
async fn a_driver_that_isolates_nothing_is_not_swept() {
    let source = Arc::new(Source::default());
    let driver = Arc::new(Runs {
        isolation: Isolation::None,
        ..isolating(&["job-1"])
    });
    let agent = agent();
    let forever = run(
        source.clone(),
        driver.clone(),
        &agent,
        options(Mode::Forever, 1),
        pending(),
    );
    let _ = tokio::time::timeout(SWEEP_EVERY * 2, forever).await;
    assert_eq!(*source.asked.lock().unwrap(), Vec::<Vec<JobId>>::new());
    assert_eq!(*driver.removed.lock().unwrap(), Vec::<String>::new());
}

#[tokio::test(start_paused = true)]
async fn the_sweep_removes_the_environment_a_check_left_once_its_time_has_passed() {
    let source = Arc::new(Source::default());
    let future = format!("check-executor-{}", u64::MAX);
    let driver = Arc::new(isolating(&[
        "check-executor-1",
        &future,
        "check-executor-x",
    ]));
    let agent = agent();
    let forever = run(
        source.clone(),
        driver.clone(),
        &agent,
        options(Mode::Forever, 1),
        pending(),
    );
    let _ = tokio::time::timeout(Duration::from_secs(1), forever).await;
    assert_eq!(*driver.removed.lock().unwrap(), ["check-executor-1"]);
    assert_eq!(
        *source.asked.lock().unwrap(),
        Vec::<Vec<JobId>>::new(),
        "a check is no job the server holds"
    );
}
