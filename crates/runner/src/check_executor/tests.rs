//! Tests of the executor check against a recording driver: the environment it builds, the
//! timeout, and the outcome of each end. The host driver's tests run it on the real job agent.

use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;
use tokio::sync::watch;

use crate::driver::Isolation;

use super::*;

const LONG: Duration = Duration::from_secs(60);

/// Records every environment it is given and what it was asked, and ends with `end` after
/// `after`, or as stopped once asked.
struct Recording {
    environments: Mutex<Vec<Environment>>,
    stops: Mutex<HashMap<String, watch::Sender<bool>>>,
    removed: Mutex<Vec<String>>,
    after: Duration,
    end: End,
}

impl Recording {
    fn new(end: End) -> Self {
        Self::after(Duration::ZERO, end)
    }

    fn after(after: Duration, end: End) -> Self {
        Self {
            environments: Mutex::new(Vec::new()),
            stops: Mutex::new(HashMap::new()),
            removed: Mutex::new(Vec::new()),
            after,
            end,
        }
    }
}

#[async_trait]
impl Driver for Recording {
    fn isolation(&self) -> Isolation {
        Isolation::None
    }

    async fn start(&self, environment: &Environment) -> Result<(), DriverError> {
        self.environments.lock().unwrap().push(environment.clone());
        let (sender, _) = watch::channel(false);
        self.stops
            .lock()
            .unwrap()
            .insert(environment.name.clone(), sender);
        Ok(())
    }

    async fn wait(&self, name: &str) -> Result<Ended, DriverError> {
        let subscribed = self
            .stops
            .lock()
            .unwrap()
            .get(name)
            .map(watch::Sender::subscribe);
        let Some(mut stop) = subscribed else {
            return Err(DriverError::Unknown(name.to_owned()));
        };
        tokio::select! {
            () = stopped(&mut stop) => Ok(Ended { end: End::Stopped, reason: None, log: String::new() }),
            () = tokio::time::sleep(self.after) => Ok(Ended { end: self.end, reason: None, log: String::new() }),
        }
    }

    async fn stop(&self, name: &str) -> Result<(), DriverError> {
        if let Some(sender) = self.stops.lock().unwrap().get(name) {
            sender.send_replace(true);
        }
        Ok(())
    }

    async fn list(&self) -> Result<Vec<String>, DriverError> {
        Ok(Vec::new())
    }

    async fn remove(&self, name: &str) -> Result<(), DriverError> {
        self.removed.lock().unwrap().push(name.to_owned());
        Ok(())
    }
}

/// Waits until `stop` holds a stop request, or forever where its sender is gone without one.
async fn stopped(stop: &mut watch::Receiver<bool>) {
    if stop.wait_for(|stop| *stop).await.is_err() {
        std::future::pending::<()>().await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_timeout_stops_the_job_names_the_stop_and_removes_the_environment() {
    let driver = Recording::after(Duration::from_secs(3600), End::Exited(0));
    let outcome = run(
        &driver,
        "job-agent",
        None,
        "sleep 3600",
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(outcome.code, 1);
    assert_eq!(outcome.stdout, "stopped: timed out\n");
    assert_eq!(*driver.removed.lock().unwrap(), ["check-executor"]);
}

#[tokio::test(start_paused = true)]
async fn a_job_that_ends_before_the_timeout_is_not_stopped() {
    // The control of the stop above: the same driver, ending in time.
    let driver = Recording::after(Duration::from_secs(3), End::Exited(4));
    let outcome = run(&driver, "job-agent", None, "exit 4", Duration::from_secs(5)).await;
    assert_eq!(outcome.code, 4);
    assert_eq!(*driver.removed.lock().unwrap(), ["check-executor"]);
}

#[test]
fn an_end_that_is_not_a_code_from_0_to_255_gives_code_1_and_the_line_names_it() {
    let of = |end| {
        Outcome::of(Ok(Ended {
            end,
            reason: None,
            log: String::new(),
        }))
    };
    let signalled = of(End::Signalled(9));
    assert_eq!(
        (signalled.code, signalled.stdout.as_str()),
        (1, "ended by a signal\n")
    );
    assert_eq!(of(End::Exited(-1)).code, 1);
    let terminated = of(End::Terminated);
    assert_eq!(
        (terminated.code, terminated.stdout.as_str()),
        (1, "ended by the executor\n")
    );
    assert_eq!(of(End::Exited(256)).code, 1);
    assert_eq!(of(End::Exited(255)).code, 255);
}

#[test]
fn the_executors_reason_follows_the_end_it_explains() {
    let outcome = Outcome::of(Ok(Ended {
        end: End::Exited(137),
        reason: Some("OOMKilled".into()),
        log: "killed\n".into(),
    }));
    assert_eq!(outcome.code, 137);
    assert_eq!(outcome.stdout, "exited with code 137 (OOMKilled)\nkilled\n");
}

#[test]
fn a_driver_error_goes_to_standard_error_with_code_125() {
    let error = DriverError::Start(std::io::Error::other("down"));
    let outcome = Outcome::of(Err(error));
    assert_eq!(outcome.code, 125);
    assert_eq!(outcome.stdout, "");
    assert_eq!(
        outcome.stderr,
        "check-executor: starting the environment's program failed: down\n"
    );
}

#[tokio::test]
async fn the_agent_is_given_a_description_of_a_check_with_no_files_and_the_given_command() {
    let driver = Recording::new(End::Exited(0));
    run(
        &driver,
        "job-agent",
        Some("registry.example/agent@sha256:01"),
        "make test",
        LONG,
    )
    .await;
    let environments = driver.environments.lock().unwrap().clone();
    let [environment] = environments.as_slice() else {
        panic!("one environment runs, got {}", environments.len());
    };
    assert_eq!(environment.command, ["job-agent"]);
    assert_eq!(
        environment.image.as_deref(),
        Some("registry.example/agent@sha256:01")
    );
    assert_eq!(
        environment.variables,
        [("CODEHUB_JOB".to_owned(), DESCRIPTION.to_owned())],
        "no server is named"
    );
    let [file] = environment.files.as_slice() else {
        panic!("one file is given");
    };
    assert_eq!(file.path, std::path::PathBuf::from(DESCRIPTION));
    let description: JobDescription = serde_json::from_slice(&file.bytes).unwrap();
    let JobDescription::Check { command, files, .. } = description else {
        panic!("a check's description");
    };
    assert_eq!(command, "make test");
    assert!(files.is_empty());
}
