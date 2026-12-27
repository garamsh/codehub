//! Tests of the host driver: it starts real processes, a shell script standing for the agent.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Instant;

use runner::driver::EnvironmentFile;

use super::*;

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
        image: None,
        command: vec!["/bin/sh".into(), "-c".into(), script.into()],
        variables: variables
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
        files,
        deadline: None,
    }
}

/// Starts `environment`, waits for its end and removes it, as the runner does.
async fn run(driver: &HostDriver, environment: &Environment) -> Ended {
    driver.start(environment).await.unwrap();
    let ended = driver.wait(&environment.name).await.unwrap();
    driver.remove(&environment.name).await.unwrap();
    ended
}

/// The names of what is left in `dir`.
fn left(dir: &Path) -> Vec<std::ffi::OsString> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect()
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
    let left = left(&work);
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
    // A variable of the runner's own is one its process was started with, and this crate sets
    // none at run, so the check runs in a process of this binary started with one.
    const RUNNERS: &str = "CODEHUB_RUNNER_TOKEN_FILE";
    if std::env::var_os(RUNNERS).is_none() {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "tests::the_program_is_given_the_shared_cache_and_none_of_the_runners_codehub_variables",
                "--exact",
            ])
            .env(RUNNERS, "/runner/token")
            .output()
            .unwrap();
        let report = String::from_utf8_lossy(&child.stdout);
        // A filter that names no test also succeeds, so the count is asserted too.
        assert!(
            child.status.success() && report.contains("1 passed"),
            "{report}\n{}",
            String::from_utf8_lossy(&child.stderr)
        );
        return;
    }
    // The setup: the runner holds the variable the program must not be given.
    assert_eq!(std::env::var(RUNNERS).unwrap(), "/runner/token");

    let work = scratch();
    let driver = HostDriver::new(work.clone());
    let ended = run(
        &driver,
        &environment(
            "echo \"$CODEHUB_CACHE_DIR|${PATH:+path}|$CODEHUB_JOB|${CODEHUB_RUNNER_TOKEN_FILE-unset}\"",
            &[("CODEHUB_JOB", "7")],
            Vec::new(),
        ),
    )
    .await;
    assert_eq!(
        ended.log,
        format!("{}|path|7|unset\n", work.join("objects").display())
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
    assert_eq!(left(&work), ["objects"]);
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
        let environment = environment(script, &[], Vec::new());
        driver.start(&environment).await.unwrap();
        let waiting = driver.wait(&environment.name);
        tokio::pin!(waiting);
        let started = Instant::now();
        tokio::select! {
            _ = &mut waiting => panic!("it ended by itself"),
            () = tokio::time::sleep(Duration::from_millis(300)) => {
                driver.stop(&environment.name).await.unwrap();
            }
        }
        let ended = waiting.await.unwrap();
        assert_eq!(ended.end, End::Stopped);
        assert!(started.elapsed() < Duration::from_secs(20), "{script}");
        driver.remove(&environment.name).await.unwrap();
    }
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_stop_asked_before_the_wait_stops_the_program_once_waited_for() {
    let work = scratch();
    let driver = HostDriver::new(work.clone()).with_grace(Duration::from_millis(300));
    let environment = environment("sleep 60", &[], Vec::new());
    driver.start(&environment).await.unwrap();
    driver.stop(&environment.name).await.unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(20), driver.wait(&environment.name))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ended.end, End::Stopped);
    driver.remove(&environment.name).await.unwrap();
    assert!(left(&work).is_empty());
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn removing_a_started_environment_no_wait_took_kills_its_program_and_its_directory() {
    let work = scratch();
    let driver = HostDriver::new(work.clone());
    let marker = work.join("marker");
    // The program marks only once told to, which is after it was removed, so that it cannot
    // mark before the removal on a slow machine.
    let go = work.join("go");
    let script = format!(
        "while [ ! -e {} ]; do sleep 0.05; done; touch {}",
        go.display(),
        marker.display()
    );
    let environment = environment(&script, &[], Vec::new());
    driver.start(&environment).await.unwrap();
    assert_eq!(left(&work).len(), 1, "its directory is made");
    driver.remove(&environment.name).await.unwrap();
    assert!(left(&work).is_empty());
    std::fs::write(&go, "").unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!marker.exists(), "the program was killed");
    // The environment is gone: it is not waited for, and removing it again succeeds.
    assert!(matches!(
        driver.wait(&environment.name).await,
        Err(DriverError::Unknown(_))
    ));
    driver.remove(&environment.name).await.unwrap();
    driver.stop(&environment.name).await.unwrap();
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_second_start_of_a_started_name_is_refused() {
    let work = scratch();
    let driver = HostDriver::new(work.clone());
    let environment = environment("sleep 60", &[], Vec::new());
    driver.start(&environment).await.unwrap();
    let error = driver.start(&environment).await.unwrap_err();
    assert!(matches!(error, DriverError::Environment(_)), "{error}");
    driver.remove(&environment.name).await.unwrap();
    // The control: once removed, the name starts again.
    driver.start(&environment).await.unwrap();
    driver.remove(&environment.name).await.unwrap();
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_program_that_is_not_there_is_a_start_error_and_its_directory_is_removed() {
    let work = scratch();
    let environment = Environment {
        command: vec!["/nonexistent/job-agent".into()],
        ..environment("", &[], Vec::new())
    };
    let driver = HostDriver::new(work.clone());
    let error = driver.start(&environment).await.unwrap_err();
    assert!(matches!(error, DriverError::Start(_)), "{error}");
    assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0);
    assert!(matches!(
        driver.wait(&environment.name).await,
        Err(DriverError::Unknown(_))
    ));
    std::fs::remove_dir_all(&work).unwrap();
}

#[test]
fn a_file_path_is_kept_inside_the_directory() {
    assert_eq!(inside(Path::new("/run/a")), PathBuf::from("run/a"));
    assert_eq!(inside(Path::new("../../etc/x")), PathBuf::from("etc/x"));
}

/// Work queued for the runtime's blocking threads that holds the thread running it until released.
struct Hold {
    held: mpsc::Receiver<()>,
    release: mpsc::Sender<()>,
}

impl Hold {
    /// Queues a hold behind the work already queued.
    fn queue() -> Self {
        let (holding, held) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        drop(tokio::task::spawn_blocking(move || {
            holding.send(()).unwrap();
            let _ = released.recv();
        }));
        Self { held, release }
    }

    /// Waits until the hold has the thread, so the work queued before it has run.
    fn wait(&self) {
        self.held.recv().unwrap();
    }

    fn release(self) {
        drop(self.release);
    }
}

#[test]
fn a_start_abandoned_partway_leaves_the_removal_its_directory() {
    // The one blocking thread runs the queued work in order, and a hold on it keeps the start's
    // next step off the async threads from running: each poll takes the start one step further.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let work = scratch();
        let driver = HostDriver::new(work.clone());
        let token = EnvironmentFile {
            path: PathBuf::from("/run/codehub/job-token"),
            bytes: b"secret".to_vec(),
            mode: 0o600,
        };
        let environment = environment("sleep 60", &[], vec![token]);
        let mut hold = Hold::queue();
        hold.wait();
        {
            let mut start = std::pin::pin!(driver.start(&environment));
            let mut context = std::task::Context::from_waker(std::task::Waker::noop());
            loop {
                let poll = start.as_mut().poll(&mut context);
                assert!(poll.is_pending(), "the start is not abandoned: {poll:?}");
                if !left(&work).is_empty() {
                    break;
                }
                let next = Hold::queue();
                hold.release();
                next.wait();
                hold = next;
            }
        }
        hold.release();
        assert_eq!(
            left(&work).len(),
            1,
            "the abandoned start made its directory"
        );
        driver.remove(&environment.name).await.unwrap();
        let left = left(&work);
        assert!(left.is_empty(), "{left:?}");
        std::fs::remove_dir_all(&work).unwrap();
    });
}

#[tokio::test]
async fn a_directory_that_cannot_be_removed_is_a_removal_error_and_the_removal_is_kept() {
    let work = scratch();
    let driver = HostDriver::new(work.clone());
    let environment = environment("true", &[], Vec::new());
    driver.start(&environment).await.unwrap();
    driver.wait(&environment.name).await.unwrap();
    // A file where the directory was is not removed as one, whoever the runner's user is.
    let [name] = left(&work).try_into().unwrap();
    let dir = work.join(name);
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::write(&dir, "not a directory").unwrap();
    let error = driver.remove(&environment.name).await.unwrap_err();
    assert!(matches!(error, DriverError::Environment(_)), "{error}");
    // Removing the environment again tries again.
    std::fs::remove_file(&dir).unwrap();
    std::fs::create_dir(&dir).unwrap();
    driver.remove(&environment.name).await.unwrap();
    assert!(left(&work).is_empty());
    std::fs::remove_dir_all(&work).unwrap();
}
