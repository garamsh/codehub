//! The executor check on the host driver: the real job agent runs the command with no server.

use std::time::Duration;

use driver_host::HostDriver;
use runner::check_executor::run;

#[cfg(test)]
fn host() -> HostDriver {
    HostDriver::new(std::env::temp_dir())
}

#[cfg(test)]
fn agent() -> String {
    test_support::job_agent().display().to_string()
}

const LONG: Duration = Duration::from_secs(60);

#[tokio::test]
async fn a_command_that_exits_0_gives_code_0_and_its_output_after_the_line_naming_the_end() {
    let outcome = run(&host(), &agent(), None, "echo x", LONG).await;
    assert_eq!(outcome.code, 0);
    assert_eq!(outcome.stdout, "exited with code 0\nx\n");
    assert_eq!(outcome.stderr, "");
}

#[tokio::test]
async fn a_command_that_exits_with_a_code_gives_that_code() {
    let outcome = run(&host(), &agent(), None, "echo no; exit 7", LONG).await;
    assert_eq!(outcome.code, 7);
    assert_eq!(outcome.stdout, "exited with code 7\nno\n");
}

#[tokio::test]
async fn a_timeout_stops_the_command_and_names_the_stop_with_code_1() {
    let started = std::time::Instant::now();
    let outcome = run(
        &host(),
        &agent(),
        None,
        "sleep 60",
        Duration::from_millis(200),
    )
    .await;
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "it was stopped"
    );
    assert_eq!(outcome.code, 1);
    assert_eq!(outcome.stdout, "stopped: timed out\n");
}

#[tokio::test]
async fn a_command_that_ends_before_the_timeout_is_not_stopped() {
    let outcome = run(&host(), &agent(), None, "true", Duration::from_secs(30)).await;
    assert_eq!(outcome.stdout, "exited with code 0\n");
}

#[tokio::test]
async fn a_host_directory_that_cannot_be_made_is_a_driver_error() {
    let blocker: std::path::PathBuf =
        std::env::temp_dir().join(format!("check-blocker-{}", std::process::id()));
    std::fs::write(&blocker, "a file, not a directory").unwrap();
    let driver = HostDriver::new(blocker.join("under"));
    let outcome = run(&driver, &agent(), None, "true", LONG).await;
    assert_eq!(outcome.code, 125);
    assert!(outcome.stderr.contains("environment"), "{}", outcome.stderr);
    std::fs::remove_file(blocker).unwrap();
}

#[tokio::test]
async fn an_agent_that_is_not_there_is_a_driver_error() {
    let outcome = run(&host(), "/nonexistent/job-agent", None, "true", LONG).await;
    assert_eq!(outcome.code, 125);
    assert!(
        outcome.stderr.contains("program failed"),
        "{}",
        outcome.stderr
    );
}
