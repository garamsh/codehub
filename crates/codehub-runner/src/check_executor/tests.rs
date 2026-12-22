//! Tests of the executor check: the host driver starts the real job agent, and a recording
//! driver shows the environment the check builds.

use std::sync::Mutex;

use async_trait::async_trait;

use crate::driver::Isolation;
use crate::host::HostDriver;

use super::*;

fn host() -> HostDriver {
    HostDriver::new(std::env::temp_dir())
}

fn agent() -> String {
    test_support::job_agent().display().to_string()
}

const LONG: Duration = Duration::from_secs(60);

/// Records every environment it is given and answers with `end`.
struct Recording {
    environments: Mutex<Vec<Environment>>,
    end: End,
}

impl Recording {
    fn new(end: End) -> Self {
        Self {
            environments: Mutex::new(Vec::new()),
            end,
        }
    }
}

#[async_trait]
impl Driver for Recording {
    fn isolation(&self) -> Isolation {
        Isolation::None
    }

    async fn list(&self) -> Result<Vec<String>, DriverError> {
        Ok(Vec::new())
    }

    async fn remove(&self, _: &str) -> Result<(), DriverError> {
        Ok(())
    }

    async fn run(&self, environment: &Environment, _stop: Stop) -> Result<Ended, DriverError> {
        self.environments.lock().unwrap().push(environment.clone());
        Ok(Ended {
            end: self.end,
            log: String::new(),
        })
    }
}

#[tokio::test]
async fn a_command_that_exits_0_gives_code_0_and_its_output_after_the_line_naming_the_end() {
    let outcome = run(&host(), &agent(), "echo x", LONG).await;
    assert_eq!(outcome.code, 0);
    assert_eq!(outcome.stdout, "exited with code 0\nx\n");
    assert_eq!(outcome.stderr, "");
}

#[tokio::test]
async fn a_command_that_exits_with_a_code_gives_that_code() {
    let outcome = run(&host(), &agent(), "echo no; exit 7", LONG).await;
    assert_eq!(outcome.code, 7);
    assert_eq!(outcome.stdout, "exited with code 7\nno\n");
}

#[tokio::test]
async fn a_timeout_stops_the_command_and_names_the_stop_with_code_1() {
    let started = std::time::Instant::now();
    let outcome = run(&host(), &agent(), "sleep 60", Duration::from_millis(200)).await;
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "it was stopped"
    );
    assert_eq!(outcome.code, 1);
    assert_eq!(outcome.stdout, "stopped: timed out\n");
}

#[tokio::test]
async fn a_command_that_ends_before_the_timeout_is_not_stopped() {
    let outcome = run(&host(), &agent(), "true", Duration::from_secs(30)).await;
    assert_eq!(outcome.stdout, "exited with code 0\n");
}

#[test]
fn an_end_that_is_not_a_code_from_0_to_255_gives_code_1_and_the_line_names_it() {
    let of = |end| {
        Outcome::of(Ok(Ended {
            end,
            log: String::new(),
        }))
    };
    let signalled = of(End::Signalled(9));
    assert_eq!(
        (signalled.code, signalled.stdout.as_str()),
        (1, "ended by a signal\n")
    );
    assert_eq!(of(End::Exited(-1)).code, 1);
    assert_eq!(of(End::Exited(256)).code, 1);
    assert_eq!(of(End::Exited(255)).code, 255);
}

#[test]
fn a_driver_error_goes_to_standard_error_with_code_125() {
    let error = DriverError::Start(std::io::Error::other("down"));
    let outcome = Outcome::of(Err(error));
    assert_eq!(outcome.code, 125);
    assert_eq!(outcome.stdout, "");
    assert_eq!(
        outcome.stderr,
        "check-executor: starting the job agent failed: down\n"
    );
}

#[tokio::test]
async fn a_host_directory_that_cannot_be_made_is_a_driver_error() {
    let blocker: std::path::PathBuf =
        std::env::temp_dir().join(format!("check-blocker-{}", std::process::id()));
    std::fs::write(&blocker, "a file, not a directory").unwrap();
    let driver = HostDriver::new(blocker.join("under"));
    let outcome = run(&driver, &agent(), "true", LONG).await;
    assert_eq!(outcome.code, 125);
    assert!(outcome.stderr.contains("environment"), "{}", outcome.stderr);
    std::fs::remove_file(blocker).unwrap();
}

#[tokio::test]
async fn an_agent_that_is_not_there_is_a_driver_error() {
    let outcome = run(&host(), "/nonexistent/job-agent", "true", LONG).await;
    assert_eq!(outcome.code, 125);
    assert!(outcome.stderr.contains("job agent"), "{}", outcome.stderr);
}

#[tokio::test]
async fn the_agent_is_given_a_description_of_a_check_with_no_files_and_the_given_command() {
    let driver = Recording::new(End::Exited(0));
    run(&driver, "job-agent", "make test", LONG).await;
    let environments = driver.environments.lock().unwrap().clone();
    let [environment] = environments.as_slice() else {
        panic!("one environment runs, got {}", environments.len());
    };
    assert_eq!(environment.command, ["job-agent"]);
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
