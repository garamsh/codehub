//! Tests of the host driver: it starts real processes, a shell script standing for the agent.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use super::*;
use crate::driver::EnvironmentFile;

static NEXT: AtomicU64 = AtomicU64::new(1);

/// A new empty directory to work in.
fn scratch() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "runner-host-driver-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// An environment that runs `script` under `/bin/sh`, with `variables` and `files`.
fn environment(
    script: &str,
    variables: &[(&str, &str)],
    files: Vec<EnvironmentFile>,
) -> Environment {
    Environment {
        name: "job-7".into(),
        command: vec!["/bin/sh".into(), "-c".into(), script.into()],
        variables: variables
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
        files,
    }
}

async fn run(driver: &HostDriver, environment: &Environment) -> Ended {
    let (_signal, stop) = Stop::channel();
    driver.run(environment, stop).await.unwrap()
}

#[tokio::test]
async fn the_program_runs_in_a_directory_of_its_own_that_is_removed_after() {
    let work = scratch();
    let ended = run(
        &HostDriver::new(work.clone()),
        &environment("pwd; echo oops >&2; exit 3", &[], Vec::new()),
    )
    .await;
    assert_eq!(ended.end, End::Exited(3));
    assert!(ended.log.contains("codehub-env-job-7-"), "{}", ended.log);
    assert!(ended.log.contains("oops"), "{}", ended.log);
    let left: Vec<_> = std::fs::read_dir(&work)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert!(left.is_empty(), "{left:?}");
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_file_lands_under_the_directory_and_the_variable_naming_it_names_where() {
    let work = scratch();
    let token = EnvironmentFile {
        path: PathBuf::from("/run/codehub/job-token"),
        bytes: b"secret".to_vec(),
        mode: 0o600,
    };
    let ended = run(
        &HostDriver::new(work.clone()),
        &environment(
            "case \"$CODEHUB_JOB_TOKEN_FILE\" in \"$PWD\"/run/codehub/job-token) echo inside;; esac; \
             cat \"$CODEHUB_JOB_TOKEN_FILE\"; echo; echo \"$CODEHUB_SERVER\"",
            &[
                ("CODEHUB_JOB_TOKEN_FILE", "/run/codehub/job-token"),
                ("CODEHUB_SERVER", "http://server"),
            ],
            vec![token],
        ),
    )
    .await;
    assert_eq!(ended.log, "inside\nsecret\nhttp://server\n");
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn the_environments_directories_are_0700_and_its_token_file_0600() {
    let work = scratch();
    let token = EnvironmentFile {
        path: PathBuf::from("/run/codehub/job-token"),
        bytes: b"secret".to_vec(),
        mode: 0o600,
    };
    let ended = run(
        &HostDriver::new(work.clone()),
        &environment(
            "stat -c '%a %n' . run run/codehub run/codehub/job-token",
            &[],
            vec![token],
        ),
    )
    .await;
    assert_eq!(
        ended.log,
        "700 .\n700 run\n700 run/codehub\n600 run/codehub/job-token\n"
    );
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn the_program_is_given_the_shared_cache_and_none_of_the_runners_codehub_variables() {
    let work = scratch();
    let driver = HostDriver::new(work.clone()).hiding("HOME".into());
    let ended = run(
        &driver,
        &environment(
            "echo \"$CODEHUB_CACHE_DIR|${HOME-unset}|${PATH:+path}|$CODEHUB_JOB\"",
            &[("CODEHUB_JOB", "7")],
            Vec::new(),
        ),
    )
    .await;
    assert_eq!(
        ended.log,
        format!("{}|unset|path|7\n", work.join("objects").display())
    );
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_cache_size_is_given_to_the_program_only_where_set() {
    let work = scratch();
    let script = environment("echo \"${CODEHUB_CACHE_MAX_BYTES-unset}\"", &[], Vec::new());
    let sized = HostDriver::new(work.clone()).with_cache_size(1024);
    assert_eq!(run(&sized, &script).await.log, "1024\n");
    // The control: with no size, none is given and the agent keeps its default.
    assert_eq!(
        run(&HostDriver::new(work.clone()), &script).await.log,
        "unset\n"
    );
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn clearing_removes_the_environments_no_runner_holds_and_nothing_else() {
    let work = scratch();
    std::fs::create_dir_all(work.join("codehub-env-job-3-00000000000000ff/run")).unwrap();
    std::fs::write(
        work.join("codehub-env-job-3-00000000000000ff/run/token"),
        "x",
    )
    .unwrap();
    std::fs::create_dir_all(work.join("objects")).unwrap();
    let driver = HostDriver::new(work.clone());
    assert_eq!(driver.clear().await.unwrap(), 1);
    let left: Vec<_> = std::fs::read_dir(&work)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(left, ["objects"]);
    // A work directory that is not there yet has nothing to clear.
    let absent = HostDriver::new(work.join("absent"));
    assert_eq!(absent.clear().await.unwrap(), 0);
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn an_environment_made_while_other_runners_clear_is_never_removed() {
    let work = scratch();
    let token = EnvironmentFile {
        path: PathBuf::from("/token"),
        bytes: b"secret".to_vec(),
        mode: 0o600,
    };
    let script = environment("cat token", &[], vec![token]);
    let making = Arc::new(AtomicBool::new(true));
    let clearing: Vec<_> = (0..2)
        .map(|_| {
            let other = HostDriver::new(work.clone());
            let making = Arc::clone(&making);
            tokio::spawn(async move {
                while making.load(Ordering::SeqCst) {
                    other.clear().await.unwrap();
                }
            })
        })
        .collect();
    let driver = HostDriver::new(work.clone());
    for _ in 0..200 {
        let ended = run(&driver, &script).await;
        assert_eq!((ended.end, ended.log.as_str()), (End::Exited(0), "secret"));
    }
    making.store(false, Ordering::SeqCst);
    for clearing in clearing {
        clearing.await.unwrap();
    }
    std::fs::remove_dir_all(&work).unwrap();
}

#[test]
fn a_directory_removed_between_its_opening_and_its_lock_is_not_claimed() {
    let work = scratch();
    let dir = work.join("codehub-env-job-7-0");
    std::fs::create_dir(&dir).unwrap();
    // The control: the same directory, still there, is claimed.
    let there = lock_opened(File::open(&dir).unwrap(), &dir).unwrap();
    assert!(there.is_some());
    drop(there);
    let opened = File::open(&dir).unwrap();
    std::fs::remove_dir(&dir).unwrap();
    assert!(lock_opened(opened, &dir).unwrap().is_none());
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_stop_asks_the_program_to_end_and_kills_it_after_the_grace() {
    let work = scratch();
    let driver = HostDriver::new(work.clone()).with_grace(Duration::from_millis(300));
    // A program that ends on SIGTERM, and one that ignores it.
    for script in ["sleep 60 & wait", "trap '' TERM; while :; do sleep 1; done"] {
        let (signal, stop) = Stop::channel();
        let environment = environment(script, &[], Vec::new());
        let running = driver.run(&environment, stop);
        tokio::pin!(running);
        let started = Instant::now();
        tokio::select! {
            _ = &mut running => panic!("it ended by itself"),
            () = tokio::time::sleep(Duration::from_millis(300)) => signal.send(),
        }
        let ended = running.await.unwrap();
        assert_eq!(ended.end, End::Stopped);
        assert!(started.elapsed() < Duration::from_secs(20), "{script}");
    }
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_program_that_is_not_there_is_a_start_error_and_its_directory_is_removed() {
    let work = scratch();
    let (_signal, stop) = Stop::channel();
    let environment = Environment {
        command: vec!["/nonexistent/job-agent".into()],
        ..environment("", &[], Vec::new())
    };
    let error = HostDriver::new(work.clone())
        .run(&environment, stop)
        .await
        .unwrap_err();
    assert!(matches!(error, DriverError::Start(_)), "{error}");
    assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0);
    std::fs::remove_dir_all(&work).unwrap();
}

#[test]
fn a_file_path_is_kept_inside_the_directory() {
    assert_eq!(inside(Path::new("/run/a")), PathBuf::from("run/a"));
    assert_eq!(inside(Path::new("../../etc/x")), PathBuf::from("etc/x"));
}
