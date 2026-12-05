use std::collections::VecDeque;
use std::future::pending;
use std::sync::Mutex;

use async_trait::async_trait;

use crate::executor::{Environment, Stop, StopSignal, Task};
use crate::job_source::{Address, JobId};

use super::*;

fn job() -> Job {
    Job {
        id: JobId::new(7),
        organisation: "acme".into(),
        repository: 3,
        changeset: Address::new([1; 32]),
        check: "unit".into(),
        folder: String::new(),
        outputs: Vec::new(),
        caches: Vec::new(),
        command: "true".into(),
        heartbeat_interval: Duration::from_secs(5),
        files: Vec::new(),
        run: None,
    }
}

#[derive(Default)]
struct Source {
    claims: Mutex<VecDeque<Result<Option<Job>, SourceError>>>,
    answers: Mutex<VecDeque<Result<Heartbeat, SourceError>>>,
    heartbeats: Mutex<u32>,
    reports: Mutex<Vec<(JobId, Report)>>,
    releases: Mutex<Vec<JobId>>,
    claimed: Mutex<u32>,
    held: Vec<JobId>,
    asked: Mutex<Vec<Vec<JobId>>>,
}

impl Source {
    fn with_job() -> Self {
        let source = Self::default();
        source.claims.lock().unwrap().push_back(Ok(Some(job())));
        source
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
        *self.claimed.lock().unwrap() += 1;
        let next = self.claims.lock().unwrap().pop_front();
        match next {
            Some(answer) => answer,
            // A server holds a claim it has no job for.
            None => pending().await,
        }
    }

    async fn heartbeat(&self, _: JobId) -> Result<Heartbeat, SourceError> {
        *self.heartbeats.lock().unwrap() += 1;
        self.answers
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Ok(Heartbeat::Continue))
    }

    async fn report(&self, job: JobId, report: &Report) -> Result<(), SourceError> {
        self.reports.lock().unwrap().push((job, report.clone()));
        Ok(())
    }

    async fn release(&self, job: JobId) -> Result<(), SourceError> {
        self.releases.lock().unwrap().push(job);
        Ok(())
    }

    async fn held(&self, jobs: &[JobId]) -> Result<Vec<JobId>, SourceError> {
        self.asked.lock().unwrap().push(jobs.to_vec());
        Ok(self.held.clone())
    }
}

/// Ends after `after` with `end`, or when asked to stop.
struct Executes {
    after: Duration,
    end: Result<End, String>,
}

#[async_trait]
impl Executor for Executes {
    fn isolation(&self) -> Isolation {
        Isolation::None
    }

    async fn start(&self, _: &Job) -> Result<Box<dyn Environment>, ExecutorError> {
        let (after, end) = (self.after, self.end.clone());
        Ok(Task::spawn(move |mut stop: Stop| async move {
            tokio::select! {
                reason = stop.requested() => Ok(Execution {
                    end: End::Stopped(reason),
                    output: "stopped".into(),
                    produced: Produced::default(),
                    objects: None,
                    run: None,
                }),
                () = tokio::time::sleep(after) => match end {
                    Ok(end) => Ok(Execution {
                        end,
                        output: "out".into(),
                        produced: Produced::default(),
                        objects: None,
                        run: None,
                    }),
                    Err(text) => Err(ExecutorError::Mismatch { path: text }),
                },
            }
        }))
    }

    async fn remove(&self, _: JobId) -> Result<(), ExecutorError> {
        Ok(())
    }

    async fn list(&self) -> Result<Vec<JobId>, ExecutorError> {
        Ok(Vec::new())
    }
}

fn quick(end: End) -> Executes {
    Executes {
        after: Duration::from_secs(1),
        end: Ok(end),
    }
}

#[tokio::test(start_paused = true)]
async fn a_command_that_exits_zero_is_reported_passed_with_its_output() {
    let source = Arc::new(Source::with_job());
    once(&source, quick(End::Exited(0))).await.unwrap();
    assert_eq!(
        source.reported(),
        [Report {
            status: Status::Passed,
            exit_code: Some(0),
            output: "out".into(),
            produced: Produced::default(),
            objects: None,
            run: None,
        }]
    );
}

#[tokio::test(start_paused = true)]
async fn a_command_that_exits_otherwise_is_reported_failed_with_its_code() {
    let source = Arc::new(Source::with_job());
    once(&source, quick(End::Exited(3))).await.unwrap();
    let [report] = source.reported().try_into().unwrap();
    assert_eq!((report.status, report.exit_code), (Status::Failed, Some(3)));
}

#[tokio::test(start_paused = true)]
async fn a_command_ended_by_a_signal_is_reported_failed_without_a_code() {
    let source = Arc::new(Source::with_job());
    once(&source, quick(End::Signalled)).await.unwrap();
    let [report] = source.reported().try_into().unwrap();
    assert_eq!((report.status, report.exit_code), (Status::Failed, None));
}

#[tokio::test(start_paused = true)]
async fn a_driver_error_is_reported_failed_with_its_text() {
    let source = Arc::new(Source::with_job());
    let executor = Executes {
        after: Duration::from_secs(1),
        end: Err("bad".into()),
    };
    once(&source, executor).await.unwrap();
    let [report] = source.reported().try_into().unwrap();
    assert_eq!(report.status, Status::Failed);
    assert!(report.output.contains("bad"), "{}", report.output);
}

/// Answers every job with `execution`.
struct Answers(Execution);

#[async_trait]
impl Executor for Answers {
    fn isolation(&self) -> Isolation {
        Isolation::None
    }

    async fn start(&self, _: &Job) -> Result<Box<dyn Environment>, ExecutorError> {
        let execution = self.0.clone();
        Ok(Task::spawn(move |_| async move { Ok(execution) }))
    }

    async fn remove(&self, _: JobId) -> Result<(), ExecutorError> {
        Ok(())
    }

    async fn list(&self) -> Result<Vec<JobId>, ExecutorError> {
        Ok(Vec::new())
    }
}

const ONCE: Options = Options {
    mode: Mode::Once,
    max_jobs: NonZeroUsize::MIN,
    drain_timeout: Duration::from_secs(600),
};

async fn once(source: &Arc<Source>, executor: impl Executor + 'static) -> Result<(), SourceError> {
    run(source.clone(), Arc::new(executor), ONCE, pending()).await
}

fn run_source() -> Arc<Source> {
    let mut run = job();
    run.run = Some(crate::job_source::RunWork {
        draft: "feature".into(),
        add: Vec::new(),
        env: Vec::new(),
        caches: Vec::new(),
    });
    let source = Source::default();
    source.claims.lock().unwrap().push_back(Ok(Some(run)));
    Arc::new(source)
}

fn produced_one() -> Produced {
    Produced {
        outputs: vec![crate::job_source::ProducedFile {
            path: "out/a".parse().unwrap(),
            address: Address::new([5; 32]),
            executable: false,
            bytes: b"a".to_vec(),
        }],
        caches: Vec::new(),
    }
}

#[tokio::test(start_paused = true)]
async fn a_run_that_exits_nonzero_is_reported_with_its_outcome_and_its_files() {
    let source = run_source();
    let outcome = crate::job_source::RunOutcome {
        refused: vec!["x".into()],
        ..Default::default()
    };
    let executor = Answers(Execution {
        end: End::Exited(2),
        output: String::new(),
        produced: produced_one(),
        objects: None,
        run: Some(outcome.clone()),
    });
    once(&source, executor).await.unwrap();
    let [report] = source.reported().try_into().unwrap();
    assert_eq!(report.exit_code, Some(2));
    assert_eq!(report.run, Some(outcome));
    assert_eq!(report.produced.outputs.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_check_that_exits_nonzero_reports_no_files() {
    let source = Arc::new(Source::with_job());
    let executor = Answers(Execution {
        end: End::Exited(2),
        output: String::new(),
        produced: produced_one(),
        objects: None,
        run: None,
    });
    once(&source, executor).await.unwrap();
    let [report] = source.reported().try_into().unwrap();
    assert!(report.produced.outputs.is_empty());
    assert_eq!(report.run, None);
}

#[tokio::test(start_paused = true)]
async fn a_run_stopped_or_failed_by_its_executor_reports_an_empty_outcome_and_no_files() {
    let source = run_source();
    let executor = Answers(Execution {
        end: End::Stopped(StopReason::TimedOut),
        output: String::new(),
        produced: produced_one(),
        objects: None,
        run: None,
    });
    once(&source, executor).await.unwrap();
    let [report] = source.reported().try_into().unwrap();
    assert_eq!(report.status, Status::TimedOut);
    assert_eq!(report.run, Some(crate::job_source::RunOutcome::default()));
    assert!(report.produced.outputs.is_empty());

    let source = run_source();
    let executor = Executes {
        after: Duration::from_secs(1),
        end: Err("bad".into()),
    };
    once(&source, executor).await.unwrap();
    let [report] = source.reported().try_into().unwrap();
    assert_eq!(report.exit_code, None);
    assert_eq!(report.run, Some(crate::job_source::RunOutcome::default()));
}

#[tokio::test(start_paused = true)]
async fn heartbeats_are_no_closer_than_the_minimum_whatever_the_server_asks() {
    let source = Arc::new(Source::default());
    let mut asked = job();
    asked.heartbeat_interval = Duration::from_millis(10);
    source.claims.lock().unwrap().push_back(Ok(Some(asked)));
    let executor = Executes {
        after: Duration::from_millis(2500),
        end: Ok(End::Exited(0)),
    };
    once(&source, executor).await.unwrap();
    assert_eq!(*source.heartbeats.lock().unwrap(), 2);
}

#[tokio::test(start_paused = true)]
async fn the_job_is_heartbeated_while_it_runs() {
    let source = Arc::new(Source::with_job());
    let executor = Executes {
        after: Duration::from_secs(12),
        end: Ok(End::Exited(0)),
    };
    once(&source, executor).await.unwrap();
    assert_eq!(*source.heartbeats.lock().unwrap(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_stop_from_the_server_stops_the_command_and_is_reported_by_reason() {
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
        let executor = Executes {
            after: Duration::from_secs(3600),
            end: Ok(End::Exited(0)),
        };
        once(&source, executor).await.unwrap();
        let [report] = source.reported().try_into().unwrap();
        assert_eq!((report.status, report.exit_code), (status, None));
    }
}

#[tokio::test(start_paused = true)]
async fn a_job_the_server_no_longer_holds_is_stopped() {
    let source = Arc::new(Source::with_job());
    source
        .answers
        .lock()
        .unwrap()
        .push_back(Err(SourceError::NotHeld));
    let executor = Executes {
        after: Duration::from_secs(3600),
        end: Ok(End::Exited(0)),
    };
    once(&source, executor).await.unwrap();
    let [report] = source.reported().try_into().unwrap();
    assert_eq!(report.status, Status::Cancelled);
}

#[tokio::test(start_paused = true)]
async fn once_ends_after_a_claim_that_returned_nothing() {
    let source = Arc::new(Source::default());
    source.claims.lock().unwrap().push_back(Ok(None));
    once(&source, quick(End::Exited(0))).await.unwrap();
    assert!(source.reported().is_empty());
}

#[tokio::test(start_paused = true)]
async fn once_returns_a_failed_claim() {
    let source = Arc::new(Source::default());
    source
        .claims
        .lock()
        .unwrap()
        .push_back(Err(SourceError::Status(500)));
    let result = once(&source, quick(End::Exited(0))).await;
    assert_eq!(result, Err(SourceError::Status(500)));
}

#[tokio::test(start_paused = true)]
async fn forever_pauses_after_a_failed_claim_and_claims_again() {
    let source = Arc::new(Source::with_job());
    source
        .claims
        .lock()
        .unwrap()
        .push_front(Err(SourceError::Token("none".into())));
    let started = tokio::time::Instant::now();
    let forever = run(
        source.clone(),
        Arc::new(quick(End::Exited(0))),
        Options {
            mode: Mode::Forever,
            ..ONCE
        },
        pending(),
    );
    let _ = tokio::time::timeout(Duration::from_secs(30), forever).await;
    assert_eq!(source.reported().len(), 1);
    assert!(started.elapsed() >= RETRY_PAUSE);
}

/// Environments that end when a test says, and what was done to them.
#[derive(Default)]
struct Fake {
    isolating: bool,
    /// Whether `start` never completes.
    hangs: bool,
    ends: Mutex<Vec<(JobId, StopSignal)>>,
    started: Mutex<Vec<JobId>>,
    removed: Mutex<Vec<JobId>>,
    listed: Vec<JobId>,
}

#[async_trait]
impl Executor for Arc<Fake> {
    fn isolation(&self) -> Isolation {
        if self.isolating {
            Isolation::Container
        } else {
            Isolation::None
        }
    }

    async fn start(&self, job: &Job) -> Result<Box<dyn Environment>, ExecutorError> {
        if self.hangs {
            pending::<()>().await;
        }
        let (end, mut ended) = Stop::channel();
        self.ends.lock().unwrap().push((job.id, end));
        self.started.lock().unwrap().push(job.id);
        Ok(Task::spawn(move |mut stop: Stop| async move {
            let end = tokio::select! {
                reason = stop.requested() => End::Stopped(reason),
                _ = ended.requested() => End::Exited(0),
            };
            Ok(Execution {
                end,
                output: String::new(),
                produced: Produced::default(),
                objects: None,
                run: None,
            })
        }))
    }

    async fn remove(&self, job: JobId) -> Result<(), ExecutorError> {
        self.removed.lock().unwrap().push(job);
        Ok(())
    }

    async fn list(&self) -> Result<Vec<JobId>, ExecutorError> {
        Ok(self.listed.clone())
    }
}

impl Fake {
    /// Ends the environment of `job` with exit code 0.
    fn end(&self, job: u64) {
        for (id, end) in &*self.ends.lock().unwrap() {
            if id.value() == job {
                end.send(StopReason::Cancelled);
            }
        }
    }
}

fn source_with_jobs(ids: &[u64]) -> Arc<Source> {
    let source = Source::default();
    source.claims.lock().unwrap().extend(ids.iter().map(|id| {
        let mut next = job();
        next.id = JobId::new(*id);
        Ok(Some(next))
    }));
    Arc::new(source)
}

fn forever(max_jobs: usize) -> Options {
    Options {
        mode: Mode::Forever,
        max_jobs: NonZeroUsize::new(max_jobs).unwrap(),
        drain_timeout: Duration::from_secs(30),
    }
}

async fn settle() {
    tokio::time::sleep(Duration::from_secs(1)).await;
}

#[tokio::test(start_paused = true)]
async fn no_more_than_the_limit_runs_at_once_and_the_next_is_claimed_when_one_ends() {
    let source = source_with_jobs(&[1, 2, 3, 4]);
    let fake = Arc::new(Fake::default());
    tokio::spawn(run(
        source.clone(),
        Arc::new(fake.clone()),
        forever(3),
        pending(),
    ));
    settle().await;
    assert_eq!(fake.started.lock().unwrap().len(), 3);
    assert_eq!(*source.claimed.lock().unwrap(), 3);

    fake.end(2);
    settle().await;
    assert_eq!(fake.started.lock().unwrap().len(), 4);
    assert_eq!(source.reported().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_drain_releases_the_jobs_still_running_at_its_timeout() {
    let source = source_with_jobs(&[1, 2]);
    let fake = Arc::new(Fake::default());
    let (shutdown, asked) = tokio::sync::oneshot::channel();
    let running = tokio::spawn(run(
        source.clone(),
        Arc::new(fake.clone()),
        forever(2),
        async move {
            let _ = asked.await;
        },
    ));
    settle().await;
    let started = tokio::time::Instant::now();
    shutdown.send(()).unwrap();
    settle().await;
    fake.end(1);
    running.await.unwrap().unwrap();
    assert!(started.elapsed() >= Duration::from_secs(30));
    assert_eq!(source.reported().len(), 1);
    assert_eq!(*source.releases.lock().unwrap(), [JobId::new(2)]);
    assert!(fake.removed.lock().unwrap().contains(&JobId::new(2)));
}

#[tokio::test(start_paused = true)]
async fn a_job_whose_environment_does_not_start_in_time_is_removed_and_released() {
    let source = source_with_jobs(&[1]);
    let fake = Arc::new(Fake {
        hangs: true,
        ..Fake::default()
    });
    once(&source, fake.clone()).await.unwrap();
    assert_eq!(*source.releases.lock().unwrap(), [JobId::new(1)]);
    assert_eq!(*fake.removed.lock().unwrap(), [JobId::new(1)]);
    assert!(source.reported().is_empty());
}

#[tokio::test(start_paused = true)]
async fn an_ended_job_has_its_environment_removed_and_nothing_reported() {
    let source = source_with_jobs(&[1]);
    source
        .answers
        .lock()
        .unwrap()
        .push_back(Ok(Heartbeat::Ended));
    let fake = Arc::new(Fake::default());
    once(&source, fake.clone()).await.unwrap();
    assert_eq!(*fake.removed.lock().unwrap(), [JobId::new(1)]);
    assert!(source.reported().is_empty());
    assert!(source.releases.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_sweep_removes_only_the_environments_whose_jobs_no_runner_holds() {
    let source = Arc::new(Source {
        held: vec![JobId::new(8)],
        ..Source::default()
    });
    let fake = Arc::new(Fake {
        isolating: true,
        listed: vec![JobId::new(8), JobId::new(9)],
        ..Fake::default()
    });
    tokio::spawn(run(
        source.clone(),
        Arc::new(fake.clone()),
        forever(1),
        pending(),
    ));
    settle().await;
    assert_eq!(*fake.removed.lock().unwrap(), [JobId::new(9)]);
    assert_eq!(
        *source.asked.lock().unwrap(),
        [vec![JobId::new(8), JobId::new(9)]]
    );

    tokio::time::sleep(SWEEP_EVERY).await;
    assert_eq!(fake.removed.lock().unwrap().len(), 2);
}
