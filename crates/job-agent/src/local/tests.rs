//! Tests of the local executor: they start real processes and a stub file server, and need no
//! codehub server.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

use axum::Router;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;

use crate::job::{Download, JobId, RunCache, Secrets, StopReason};

use super::*;

static NEXT: AtomicU64 = AtomicU64::new(1);

/// A new empty directory to work in.
fn scratch() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "runner-host-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn address_of(bytes: &[u8]) -> Address {
    Address::new(Sha256::digest(bytes).into())
}

fn job(command: &str) -> Job {
    Job {
        id: JobId::new(1),
        env: check_env("unit", ""),
        outputs: Vec::new(),
        caches: Vec::new(),
        command: command.into(),
        files: Vec::new(),
        run: None,
        secrets: Secrets::default(),
        identity: None,
    }
}

/// The variables the job API gives a check's command.
fn check_env(check: &str, folder: &str) -> Vec<(String, String)> {
    vec![
        ("CODEHUB_ORGANISATION".into(), "acme".into()),
        ("CODEHUB_REPOSITORY".into(), "42".into()),
        ("CODEHUB_CHANGESET".into(), CHANGESET.into()),
        ("CODEHUB_CHECK".into(), check.into()),
        ("CODEHUB_FOLDER".into(), folder.into()),
    ]
}

const CHANGESET: &str = "sha256:0909090909090909090909090909090909090909090909090909090909090909";

fn executor(work: &Path) -> LocalExecutor {
    LocalExecutor::new(
        work.to_owned(),
        work.join("objects"),
        u64::MAX,
        reqwest::Client::new(),
    )
    .with_grace(Duration::from_millis(300))
}

async fn run(executor: &LocalExecutor, job: &Job) -> Result<Execution, ExecutorError> {
    let (_signal, stop) = Stop::channel();
    executor.run(job, stop).await
}

/// Serves `/file` with `bytes` to a request that carries the header `x-grant: ok`.
async fn serve(bytes: &'static [u8]) -> String {
    let app = Router::new().route(
        "/file",
        get(move |headers: HeaderMap| async move {
            if headers.get("x-grant").map(|value| value.as_bytes()) == Some(b"ok") {
                (StatusCode::OK, bytes.to_vec())
            } else {
                (StatusCode::FORBIDDEN, Vec::new())
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    format!("http://{address}/file")
}

fn file(path: &str, address_bytes: &[u8], url: &str, executable: bool) -> JobFile {
    JobFile {
        path: path.parse().unwrap(),
        address: address_of(address_bytes),
        executable,
        symlink: false,
        download: Download {
            url: url.into(),
            headers: vec![("x-grant".into(), "ok".into())],
        },
        chunked: false,
        chunks: Vec::new(),
    }
}

/// Whether the process is not running: absent, or a zombie waiting to be reaped.
fn is_gone(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).map_or(true, |stat| {
        stat.rsplit(')')
            .next()
            .is_some_and(|rest| rest.trim_start().starts_with('Z'))
    })
}

async fn wait_gone(pid: u32) -> bool {
    let until = Instant::now() + Duration::from_secs(30);
    while Instant::now() < until {
        if is_gone(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

/// Waits for `pidfile` to hold a pid and returns it.
async fn pid_in(pidfile: &Path) -> u32 {
    let until = Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(text) = std::fs::read_to_string(pidfile)
            && let Ok(pid) = text.trim().parse()
        {
            return pid;
        }
        assert!(Instant::now() < until, "no pid in {}", pidfile.display());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn the_command_runs_in_a_fresh_directory_with_the_job_in_its_environment() {
    let work = scratch();
    let job = job(
        "pwd; echo $CODEHUB_ORGANISATION $CODEHUB_REPOSITORY $CODEHUB_CHANGESET $CODEHUB_CHECK; \
         echo oops >&2",
    );
    let execution = run(&executor(&work), &job).await.unwrap();
    assert_eq!(execution.end, End::Exited(0));
    let lines: Vec<&str> = execution.output.lines().collect();
    assert!(
        lines
            .first()
            .is_some_and(|dir| dir.contains("codehub-job-")),
        "{lines:?}"
    );
    let expected = format!("acme 42 {CHANGESET} unit");
    assert_eq!(lines.get(1).copied(), Some(expected.as_str()));
    assert_eq!(lines.get(2).copied(), Some("oops"));
    assert_eq!(
        std::fs::read_dir(&work).unwrap().count(),
        0,
        "the directory is removed"
    );
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn the_environment_carries_the_folder_beside_the_other_variables() {
    let work = scratch();
    let mut job = job("echo \"$CODEHUB_CHECK|$CODEHUB_FOLDER|$CODEHUB_ORGANISATION\"");
    job.env = check_env("web:unit", "web");
    let execution = run(&executor(&work), &job).await.unwrap();
    assert_eq!(execution.output, "web:unit|web|acme\n");
    // Control: a check at the repository root has an empty folder, set and not absent.
    let mut root = job.clone();
    root.env = check_env("unit", "");
    root.command = "echo \"${CODEHUB_FOLDER-unset}|$CODEHUB_CHECK\"".into();
    let execution = run(&executor(&work), &root).await.unwrap();
    assert_eq!(execution.output, "|unit\n");
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn the_files_left_under_outputs_and_caches_are_collected_when_the_command_exits_0() {
    let work = scratch();
    let mut job = job(
        "mkdir -p web/dist/sub web/.cache web/other; echo a > web/dist/sub/a; echo b > web/.cache/b; \
         echo c > web/other/c; printf '#!/bin/sh\\n' > web/dist/run; chmod +x web/dist/run",
    );
    job.outputs = vec!["web/dist".parse().unwrap()];
    job.caches = vec!["web/.cache".parse().unwrap()];
    let execution = run(&executor(&work), &job).await.unwrap();
    let names = |files: &[ProducedFile]| -> Vec<(String, bool)> {
        files
            .iter()
            .map(|file| (file.path.to_string(), file.executable))
            .collect()
    };
    assert_eq!(
        names(&execution.produced.outputs),
        [
            ("web/dist/run".to_owned(), true),
            ("web/dist/sub/a".to_owned(), false)
        ],
        "a file outside the declared paths (web/other/c) is not collected"
    );
    assert_eq!(
        names(&execution.produced.caches),
        [("web/.cache/b".to_owned(), false)]
    );
    let a = &execution.produced.outputs[1];
    assert_eq!(
        (a.bytes.as_slice(), a.address),
        (&b"a\n"[..], address_of(b"a\n"))
    );
    // Control: the same command that exits otherwise collects nothing.
    job.command.push_str("; exit 1");
    let execution = run(&executor(&work), &job).await.unwrap();
    assert_eq!(execution.produced, Produced::default());
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn the_exit_code_is_returned() {
    let work = scratch();
    let execution = run(&executor(&work), &job("echo no; exit 3"))
        .await
        .unwrap();
    assert_eq!(execution.end, End::Exited(3));
    assert_eq!(execution.output, "no\n");
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_command_killed_by_a_signal_has_no_exit_code() {
    let work = scratch();
    let execution = run(&executor(&work), &job("kill -9 $$")).await.unwrap();
    assert_eq!(execution.end, End::Signalled(9));
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn files_are_downloaded_verified_and_given_their_modes() {
    let work = scratch();
    let bytes: &'static [u8] = b"#!/bin/sh\necho ran\n";
    let url = serve(bytes).await;
    let mut job = job("sh bin/tool; stat -c %a bin/tool data.txt");
    job.files = vec![
        file("bin/tool", bytes, &url, true),
        file("data.txt", bytes, &url, false),
    ];
    let execution = run(&executor(&work), &job).await.unwrap();
    assert_eq!(execution.end, End::Exited(0));
    assert_eq!(execution.output, "ran\n755\n644\n");
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_file_whose_bytes_do_not_match_its_address_fails_the_job_and_runs_no_command() {
    let work = scratch();
    let marker = work.join("ran");
    let url = serve(b"the real bytes").await;
    let mut job = job(&format!("touch {}", marker.display()));
    job.files = vec![file("lib/x.sh", b"other bytes", &url, false)];
    let error = run(&executor(&work), &job).await.unwrap_err();
    assert!(
        matches!(&error, ExecutorError::Mismatch { path } if path == "lib/x.sh"),
        "{error}"
    );
    assert!(error.to_string().contains("lib/x.sh"));
    assert!(!marker.exists(), "the command ran");
    assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0);
    std::fs::remove_dir_all(&work).unwrap();
}

/// A link at `path` to the `target` its object holds, served at `url`.
fn link(path: &str, target: &[u8], url: &str) -> JobFile {
    JobFile {
        symlink: true,
        ..file(path, target, url, false)
    }
}

#[tokio::test]
async fn a_link_is_laid_out_as_one_and_left_as_it_was_it_is_no_change() {
    let work = scratch();
    let (target, data) = (serve(b"../data.txt").await, serve(b"data").await);
    let job = run_of(
        "test \"$(readlink lib/data)\" = ../data.txt && test \"$(cat lib/data)\" = data",
        vec![
            link("lib/data", b"../data.txt", &target),
            file("data.txt", b"data", &data, false),
        ],
        &[],
    );
    let execution = run(&executor(&work), &job).await.unwrap();
    assert_eq!(execution.end, End::Exited(0));
    let outcome = outcome(&execution);
    assert!(outcome.changes.is_empty(), "{:?}", outcome.changes);
    assert!(outcome.refused.is_empty(), "{:?}", outcome.refused);
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_link_that_climbs_out_of_the_job_is_held_back_and_the_job_runs_on() {
    let work = scratch();
    let marker = work.join("ran");
    let (out, data) = (serve(b"../../../etc").await, serve(b"data").await);
    let mut job = job(&format!(
        "test ! -e lib/out && test ! -L lib/out && test \"$(cat data.txt)\" = data && touch {}",
        marker.display()
    ));
    job.files = vec![
        link("lib/out", b"../../../etc", &out),
        file("data.txt", b"data", &data, false),
    ];
    let execution = run(&executor(&work), &job).await.unwrap();
    assert_eq!(execution.end, End::Exited(0), "{}", execution.output);
    assert!(marker.exists(), "the command did not run");
    assert!(
        execution
            .output
            .starts_with("codehub: lib/out was not laid out: a link's target climbs above"),
        "{}",
        execution.output
    );
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_file_under_a_link_of_the_job_is_held_back_and_never_written_through_it() {
    let work = scratch();
    let marker = work.join("ran");
    let (target, data) = (serve(b"..").await, serve(b"data").await);
    // `lib/up` names `lib/`'s parent, the job's directory, so a file under it would be written
    // through the link, at `x.txt`.
    let mut job = job(&format!("test ! -e x.txt && touch {}", marker.display()));
    job.files = vec![
        link("lib/up", b"..", &target),
        file("lib/up/x.txt", b"data", &data, false),
    ];
    let execution = run(&executor(&work), &job).await.unwrap();
    assert_eq!(execution.end, End::Exited(0), "{}", execution.output);
    assert!(marker.exists(), "the command did not run");
    assert!(
        execution.output.contains(
            "codehub: lib/up/x.txt was not laid out: a folder above it is a symbolic link"
        ),
        "{}",
        execution.output
    );
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_run_reports_no_deletion_of_a_file_held_back() {
    let work = scratch();
    let (out, data) = (serve(b"/etc").await, serve(b"data").await);
    let job = run_of(
        "rm data.txt",
        vec![
            link("lib/out", b"/etc", &out),
            file("data.txt", b"data", &data, false),
        ],
        &[],
    );
    let execution = run(&executor(&work), &job).await.unwrap();
    let outcome = outcome(&execution);
    // The control: the file the command removed is a deletion; the link never laid out is not.
    assert!(deleted(outcome, "data.txt"));
    assert!(!deleted(outcome, "lib/out"), "{:?}", outcome.changes);
    assert_eq!(outcome.changes.len(), 1, "{:?}", outcome.changes);
    let stderr = String::from_utf8_lossy(&outcome.stderr.as_ref().unwrap().bytes).into_owned();
    assert!(
        stderr.starts_with("codehub: lib/out was not laid out: a link's target is absolute"),
        "{stderr}"
    );
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_run_that_makes_a_file_where_a_folder_held_back_would_stand_reports_no_change_of_it() {
    let work = scratch();
    let (config, data) = (serve(b"hooks").await, serve(b"data").await);
    let job = run_of(
        "touch .git && rm data.txt",
        vec![
            file(".git/config", b"hooks", &config, false),
            file("data.txt", b"data", &data, false),
        ],
        &[],
    );
    let execution = run(&executor(&work), &job).await.unwrap();
    let outcome = outcome(&execution);
    // The control: the file the command removed is still a deletion.
    assert!(deleted(outcome, "data.txt"));
    assert_eq!(outcome.changes.len(), 1, "{:?}", outcome.changes);
    std::fs::remove_dir_all(&work).unwrap();
}

/// A filesystem that folds names, over the one the test runs on, where a hard link stands at
/// `.0` for a name it takes for another: the path resolves and reads as the file it is taken for,
/// and its folder does not list it.
struct Folded(PathBuf);

impl Names for Folded {
    fn resolves(&self, path: &Path) -> std::io::Result<bool> {
        disk::Disk.resolves(path)
    }

    fn lists(&self, folder: &Path, name: &OsStr) -> std::io::Result<bool> {
        Ok(folder.join(name) != self.0 && disk::Disk.lists(folder, name)?)
    }
}

#[tokio::test]
async fn a_run_reports_no_change_of_a_name_held_back_that_the_filesystem_takes_for_another() {
    let work = scratch();
    let job = run_of(
        "true",
        vec![
            file("README", b"one", "http://127.0.0.1:1/file", false),
            file("readme", b"two", "http://127.0.0.1:1/file", false),
        ],
        &[],
    );
    let run = job.run.as_ref().unwrap();
    // As a filesystem that folds case lays the job out: `README` is written and `readme` held
    // back, and its path reaches `README`.
    std::fs::write(work.join("README"), "one").unwrap();
    std::fs::hard_link(work.join("README"), work.join("readme")).unwrap();
    let held = HashSet::from(["readme".to_owned()]);
    let folded = Folded(work.join("readme"));
    let (found, refused) = changes(&work, &job, run, &held, &folded).await.unwrap();
    assert!(found.is_empty(), "{found:?}");
    assert!(refused.is_empty(), "{refused:?}");

    // The control: a `readme` the folder lists under its own name, as one the run made, is a
    // change.
    let (found, _) = changes(&work, &job, run, &held, &disk::Disk).await.unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    let Some(Change::Written(written)) = found.first() else {
        panic!("{found:?}");
    };
    assert_eq!(written.path.to_string(), "readme");
    assert_eq!(written.bytes, b"one".to_vec());
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_cache_lays_out_its_git_checkouts_and_holds_back_a_link_out_of_the_job() {
    let work = scratch();
    let (head, out) = (serve(b"ref").await, serve(b"../../../etc").await);
    let config = serve(b"hooks").await;
    // The control: the workspace's own `.git` is held back.
    let mut job = run_of(
        "test ! -e .git && test \"$(cat target/dep/.git/HEAD)\" = ref && test ! -e target/dep/out && test ! -L target/dep/out",
        vec![file(".git/config", b"hooks", &config, false)],
        &[],
    );
    job.caches = vec!["target".parse().unwrap()];
    if let Some(run) = &mut job.run {
        run.caches = vec![RunCache {
            path: "target".parse().unwrap(),
            files: vec![
                file("dep/.git/HEAD", b"ref", &head, false),
                link("dep/out", b"../../../etc", &out),
            ],
        }];
    }
    let execution = run(&executor(&work), &job).await.unwrap();
    assert_eq!(execution.end, End::Exited(0), "{}", execution.output);
    let stderr =
        String::from_utf8_lossy(&outcome(&execution).stderr.as_ref().unwrap().bytes).into_owned();
    assert!(
        stderr.starts_with("codehub: .git/config was not laid out: a part of its path is `.git`"),
        "{stderr}"
    );
    assert!(
        stderr.contains("codehub: target/dep/out was not laid out: a link's target climbs above"),
        "{stderr}"
    );
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_checks_files_under_a_cache_path_lay_out_its_git_checkouts_and_no_other_git() {
    let work = scratch();
    let (head, config) = (serve(b"ref").await, serve(b"hooks").await);
    // The control: the check's own `.git` is held back.
    let mut job = job("test ! -e .git && test \"$(cat target/dep/.git/HEAD)\" = ref");
    job.caches = vec!["target".parse().unwrap()];
    job.files = vec![
        file(".git/config", b"hooks", &config, false),
        file("target/dep/.git/HEAD", b"ref", &head, false),
    ];
    let execution = run(&executor(&work), &job).await.unwrap();
    assert_eq!(execution.end, End::Exited(0), "{}", execution.output);
    assert!(
        execution
            .output
            .starts_with("codehub: .git/config was not laid out: a part of its path is `.git`"),
        "{}",
        execution.output
    );
    assert!(
        !execution.output.contains("target/dep/.git/HEAD"),
        "{}",
        execution.output
    );
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_download_the_server_refuses_fails_the_job() {
    let work = scratch();
    let url = serve(b"x").await;
    let mut job = job("true");
    let mut refused = file("x", b"x", &url, false);
    refused.download.headers.clear();
    job.files = vec![refused];
    let error = run(&executor(&work), &job).await.unwrap_err();
    assert!(matches!(error, ExecutorError::Download { .. }), "{error}");
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_stop_ends_the_command_and_the_process_group() {
    let work = scratch();
    let pidfile = work.join("child.pid");
    let job = job(&format!(
        "sleep 300 & echo $! > {}; wait",
        pidfile.display()
    ));
    let executor = executor(&work);
    let (signal, stop) = Stop::channel();
    let running = tokio::spawn({
        let job = job.clone();
        async move { executor.run(&job, stop).await }
    });
    let pid = pid_in(&pidfile).await;
    assert!(!is_gone(pid), "the child is running before the stop");
    signal.send(StopReason::Stopped);
    let execution = running.await.unwrap().unwrap();
    assert_eq!(execution.end, End::Stopped(StopReason::Stopped));
    assert!(
        wait_gone(pid).await,
        "the child sleep {pid} outlived the stop"
    );
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_command_that_ignores_the_request_is_killed_after_the_grace() {
    let work = scratch();
    let started = work.join("started");
    let job = job(&format!(
        "trap '' TERM; touch {}; while true; do sleep 1; done",
        started.display()
    ));
    let executor = executor(&work);
    let (signal, stop) = Stop::channel();
    let running = tokio::spawn({
        let job = job.clone();
        async move { executor.run(&job, stop).await }
    });
    let until = Instant::now() + Duration::from_secs(30);
    while !started.exists() {
        assert!(Instant::now() < until, "the command never started");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let asked = Instant::now();
    signal.send(StopReason::Stopped);
    let execution = running.await.unwrap().unwrap();
    assert_eq!(execution.end, End::Stopped(StopReason::Stopped));
    assert!(
        asked.elapsed() >= Duration::from_millis(250),
        "{:?}",
        asked.elapsed()
    );
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_process_left_running_does_not_outlive_the_job() {
    let work = scratch();
    let pidfile = work.join("left.pid");
    let job = job(&format!("sleep 300 & echo $! > {}", pidfile.display()));
    let execution = run(&executor(&work), &job).await.unwrap();
    assert_eq!(execution.end, End::Exited(0));
    let pid = pid_in(&pidfile).await;
    assert!(wait_gone(pid).await, "sleep {pid} outlived its job");
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn only_the_end_of_the_output_is_kept() {
    let work = scratch();
    let execution = run(
        &executor(&work),
        &job("head -c 200000 /dev/zero | tr '\\0' a; echo; echo the-end"),
    )
    .await
    .unwrap();
    assert!(execution.output.len() <= OUTPUT_LIMIT);
    assert!(execution.output.ends_with("aaa\nthe-end\n"));
    std::fs::remove_dir_all(&work).unwrap();
}

#[test]
fn the_kept_output_is_cut_at_a_character_boundary() {
    let mut tail = Tail::default();
    tail.push("é".repeat(OUTPUT_LIMIT).as_bytes());
    tail.push(b"a");
    let kept = tail.masked(&[]);
    assert!(kept.len() <= OUTPUT_LIMIT);
    assert!(kept.len() >= OUTPUT_LIMIT - 2);
    assert!(kept.ends_with("éa"));
    assert!(
        kept.chars().all(|c| c == 'é' || c == 'a'),
        "a character was cut"
    );
}

/// Like [`serve`], and counts the requests it answers.
async fn serve_counted(bytes: &'static [u8]) -> (String, Arc<AtomicUsize>) {
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&requests);
    let app = Router::new().route(
        "/file",
        get(move || async move {
            seen.fetch_add(1, Ordering::SeqCst);
            bytes.to_vec()
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    (format!("http://{address}/file"), requests)
}

async fn run_counted(executor: &LocalExecutor, job: &Job) -> (Execution, ObjectCounts) {
    let (_signal, stop) = Stop::channel();
    let (result, counts) = executor.run_counted(job, stop).await;
    (result.unwrap(), counts)
}

fn cached_name(bytes: &[u8]) -> String {
    address_of(bytes).to_string().replace("sha256:", "")
}

#[tokio::test]
async fn a_second_job_with_the_same_files_downloads_none_and_takes_all_from_the_cache() {
    let work = scratch();
    let (url, requests) = serve_counted(b"shared bytes").await;
    let mut job = job("cat a.txt b.txt");
    job.files = vec![
        file("a.txt", b"shared bytes", &url, false),
        file("b.txt", b"shared bytes", &url, false),
    ];
    let executor = executor(&work);
    let (first, counts) = run_counted(&executor, &job).await;
    // Two paths of one address: the second is already cached when it is reached.
    assert_eq!(
        counts,
        ObjectCounts {
            downloaded: 1,
            cached: 1
        }
    );
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    let (second, counts) = run_counted(&executor, &job).await;
    assert_eq!(
        counts,
        ObjectCounts {
            downloaded: 0,
            cached: 2
        }
    );
    assert_eq!(
        requests.load(Ordering::SeqCst),
        1,
        "the second job downloaded"
    );
    assert_eq!(second.output, first.output);
    assert_eq!(second.output, "shared bytesshared bytes");
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_cached_object_altered_on_disk_is_downloaded_again_and_not_served() {
    let work = scratch();
    let (url, requests) = serve_counted(b"genuine").await;
    let mut job = job("cat a.txt");
    job.files = vec![file("a.txt", b"genuine", &url, false)];
    let executor = executor(&work);
    run_counted(&executor, &job).await;
    let cached = work.join("objects").join(cached_name(b"genuine"));
    assert_eq!(std::fs::read(&cached).unwrap(), b"genuine");
    std::fs::write(&cached, b"tampered").unwrap();
    let (execution, counts) = run_counted(&executor, &job).await;
    assert_eq!(execution.output, "genuine");
    assert_eq!(
        counts,
        ObjectCounts {
            downloaded: 1,
            cached: 0
        }
    );
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    assert_eq!(
        std::fs::read(&cached).unwrap(),
        b"genuine",
        "the cache is repaired"
    );
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_command_that_writes_into_a_given_file_leaves_the_cached_object_unchanged() {
    let work = scratch();
    let (url, requests) = serve_counted(b"original").await;
    let mut reading = job("cat a.txt");
    reading.files = vec![file("a.txt", b"original", &url, false)];
    let mut writing = job("echo changed > a.txt");
    writing.files = reading.files.clone();
    let executor = executor(&work);
    run_counted(&executor, &reading).await;
    // The writing job's file comes from the cache, so a link would let it reach the object.
    let (_, counts) = run_counted(&executor, &writing).await;
    assert_eq!(
        counts,
        ObjectCounts {
            downloaded: 0,
            cached: 1
        }
    );
    let (execution, counts) = run_counted(&executor, &reading).await;
    assert_eq!(execution.output, "original");
    assert_eq!(
        counts,
        ObjectCounts {
            downloaded: 0,
            cached: 1
        }
    );
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn the_cache_is_brought_within_its_limit_after_a_job_oldest_used_first() {
    let work = scratch();
    let executor = LocalExecutor::new(
        work.clone(),
        work.join("objects"),
        4,
        reqwest::Client::new(),
    );
    let objects = work.join("objects");
    let names = || {
        let mut names: Vec<String> = std::fs::read_dir(&objects)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    let (url, _) = serve_counted(b"1234").await;
    let mut first = job("true");
    first.files = vec![file("a", b"1234", &url, false)];
    run_counted(&executor, &first).await;
    assert_eq!(names(), [cached_name(b"1234")], "one object fits the limit");
    // The first object was last used long ago; a second one takes its place.
    std::fs::File::options()
        .write(true)
        .open(objects.join(cached_name(b"1234")))
        .unwrap()
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(600))
        .unwrap();
    let (url, _) = serve_counted(b"5678").await;
    let mut second = job("true");
    second.files = vec![file("b", b"5678", &url, false)];
    run_counted(&executor, &second).await;
    assert_eq!(names(), [cached_name(b"5678")]);
    std::fs::remove_dir_all(&work).unwrap();
}

/// A run of `command`, whose workspace holds `files` and whose `add` paths are `add`.
fn run_of(command: &str, files: Vec<JobFile>, add: &[&str]) -> Job {
    let mut job = job(command);
    job.env = vec![
        ("CODEHUB_ORGANISATION".into(), "acme".into()),
        ("CODEHUB_DRAFT".into(), "feature".into()),
    ];
    job.files = files;
    job.run = Some(RunWork {
        add: add.iter().map(|path| path.parse().unwrap()).collect(),
        caches: Vec::new(),
    });
    job
}

fn outcome(execution: &Execution) -> &RunOutcome {
    execution.run.as_ref().unwrap()
}

fn written(outcome: &RunOutcome, path: &str) -> Option<ProducedFile> {
    outcome.changes.iter().find_map(|change| match change {
        Change::Written(file) if file.path.to_string() == path => Some(file.clone()),
        Change::Written(_) | Change::Deleted(_) => None,
    })
}

fn deleted(outcome: &RunOutcome, path: &str) -> bool {
    outcome
        .changes
        .iter()
        .any(|change| matches!(change, Change::Deleted(gone) if gone.to_string() == path))
}

#[tokio::test]
async fn a_run_reports_its_modified_deleted_and_added_files_and_not_an_untracked_one() {
    let work = scratch();
    let (kept, edited, removed) = (
        serve(b"kept").await,
        serve(b"old").await,
        serve(b"gone").await,
    );
    let job = run_of(
        "echo new > edited.txt; rm removed.txt; mkdir -p docs; echo fresh > docs/new.md; echo x > stray.txt",
        vec![
            file("kept.txt", b"kept", &kept, false),
            file("edited.txt", b"old", &edited, false),
            file("removed.txt", b"gone", &removed, false),
        ],
        &["docs"],
    );
    let execution = run(&executor(&work), &job).await.unwrap();
    assert_eq!(execution.end, End::Exited(0));
    let outcome = outcome(&execution);
    assert_eq!(
        written(outcome, "edited.txt").unwrap().address,
        address_of(b"new\n")
    );
    assert!(deleted(outcome, "removed.txt"));
    assert_eq!(
        written(outcome, "docs/new.md").unwrap().bytes,
        b"fresh\n".to_vec()
    );
    assert_eq!(outcome.changes.len(), 3, "{:?}", outcome.changes);
    assert!(outcome.refused.is_empty());
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_changed_executable_bit_is_a_change_and_the_new_bit_is_reported() {
    let work = scratch();
    let url = serve(b"#!/bin/sh\n").await;
    let job = run_of(
        "chmod +x tool.sh",
        vec![file("tool.sh", b"#!/bin/sh\n", &url, false)],
        &[],
    );
    let execution = run(&executor(&work), &job).await.unwrap();
    assert!(written(outcome(&execution), "tool.sh").unwrap().executable);
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_run_that_fails_still_reports_its_changes_and_streams() {
    let work = scratch();
    let url = serve(b"old").await;
    let job = run_of(
        "echo new > a.txt; echo out; echo err >&2; exit 4",
        vec![file("a.txt", b"old", &url, false)],
        &[],
    );
    let execution = run(&executor(&work), &job).await.unwrap();
    assert_eq!(execution.end, End::Exited(4));
    let outcome = outcome(&execution);
    assert!(written(outcome, "a.txt").is_some());
    assert_eq!(outcome.stdout.as_ref().unwrap().bytes, b"out\n".to_vec());
    assert_eq!(outcome.stderr.as_ref().unwrap().bytes, b"err\n".to_vec());
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_run_keeps_stdout_and_stderr_apart_and_whole_beyond_the_check_limit() {
    let work = scratch();
    let job = run_of(
        "head -c 200000 /dev/zero | tr '\\0' o; head -c 100000 /dev/zero | tr '\\0' e >&2",
        Vec::new(),
        &[],
    );
    let execution = run(&executor(&work), &job).await.unwrap();
    let outcome = outcome(&execution);
    let (out, err) = (
        outcome.stdout.as_ref().unwrap(),
        outcome.stderr.as_ref().unwrap(),
    );
    assert_eq!(out.bytes, vec![b'o'; 200_000]);
    assert_eq!(err.bytes, vec![b'e'; 100_000]);
    assert!(!out.cut && !err.cut);
    assert_eq!(out.address, address_of(&out.bytes));
    std::fs::remove_dir_all(&work).unwrap();
}

#[test]
fn a_value_is_masked_out_of_the_tail_where_the_cut_falls_inside_it() {
    let mut tail = Tail::with_margin(10, 6);
    tail.push(b"aaaas3cr3tbbbbbbb");
    assert_eq!(tail.masked(&["s3cr3t"]), "***bbbbbbb");
    // The control: unmasked, the last ten bytes hold the value's end.
    assert_eq!(tail.masked(&[]), "r3tbbbbbbb");
}

#[test]
fn a_value_is_masked_whole_however_the_stream_was_cut_before_it() {
    let mut stream = "x".repeat(1000).into_bytes();
    stream.extend_from_slice(b"s3cr3tyyyyy");
    for split in 1..=17 {
        let mut tail = Tail::with_margin(10, 6);
        for chunk in stream.chunks(split) {
            tail.push(chunk);
        }
        assert_eq!(tail.masked(&["s3cr3t"]), "***yyyyy", "{split}");
    }
}

#[test]
fn no_part_of_a_value_written_many_times_is_left_in_the_tail() {
    let value = "S3CRET-abcdefghijklmnop";
    let mut tail = Tail::with_margin(64, value.len());
    for _ in 0..40 {
        tail.push(value.as_bytes());
    }
    assert_eq!(tail.masked(&[value]), "***");
    // Every part of the value two bytes or longer, looked for in tails of every length, the
    // stream written in pieces of several sizes.
    let parts: Vec<&str> = (0..value.len())
        .flat_map(|from| (from + 2..=value.len()).filter_map(move |to| value.get(from..to)))
        .collect();
    let stream = format!("{value}:").repeat(40);
    for limit in 4..=100 {
        for split in [1, 7, 25, 1000] {
            let mut tail = Tail::with_margin(limit, value.len());
            for chunk in stream.as_bytes().chunks(split) {
                tail.push(chunk);
            }
            let masked = tail.masked(&[value]);
            assert!(masked.len() <= limit, "{limit}: {masked}");
            assert!(
                parts.iter().all(|part| !masked.contains(part)),
                "{limit}, {split}: {masked}"
            );
            assert!(masked.ends_with("***:"), "{limit}: {masked}");
        }
    }
}

#[test]
fn a_stream_past_its_limit_keeps_the_last_of_it_and_says_it_was_cut() {
    let mut tail = Tail::with_limit(10);
    tail.push(b"0123456789");
    tail.push(b"abcdefghij");
    tail.push(b"XYZ");
    let stream = tail.into_stream();
    assert_eq!(stream.bytes, b"defghijXYZ".to_vec());
    assert!(stream.cut);
    let mut tail = Tail::with_limit(10);
    tail.push(b"0123456789");
    let stream = tail.into_stream();
    assert_eq!(stream.bytes, b"0123456789".to_vec());
    assert!(!stream.cut, "exactly the limit is whole");
}

#[tokio::test]
async fn a_run_killed_by_a_signal_exits_with_128_plus_the_signal() {
    let work = scratch();
    let execution = run(&executor(&work), &run_of("kill -9 $$", Vec::new(), &[]))
        .await
        .unwrap();
    assert_eq!(execution.end, End::Exited(137));
    assert!(execution.run.is_some());
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_run_stopped_after_it_started_reports_its_streams() {
    let work = scratch();
    let (signal, stop) = Stop::channel();
    let executor = executor(&work);
    let job = run_of("echo begun; echo trouble >&2; sleep 30", Vec::new(), &[]);
    let running = tokio::spawn(async move { executor.run(&job, stop).await });
    tokio::time::sleep(Duration::from_millis(500)).await;
    signal.send(StopReason::Stopped);
    let execution = running.await.unwrap().unwrap();
    assert_eq!(execution.end, End::Stopped(StopReason::Stopped));
    let outcome = outcome(&execution);
    assert_eq!(outcome.stdout.as_ref().unwrap().bytes, b"begun\n".to_vec());
    assert_eq!(
        outcome.stderr.as_ref().unwrap().bytes,
        b"trouble\n".to_vec()
    );
    assert!(outcome.changes.is_empty());
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_run_collects_its_outputs_and_cache_paths_with_their_executable_bits() {
    let work = scratch();
    let mut job = run_of(
        "mkdir -p out target; echo a > out/a; echo '#!/bin/sh' > out/run; chmod +x out/run; echo c > target/c",
        Vec::new(),
        &[],
    );
    job.outputs = vec!["out".parse().unwrap()];
    job.caches = vec!["target".parse().unwrap()];
    let execution = run(&executor(&work), &job).await.unwrap();
    let paths = |files: &[ProducedFile]| {
        files
            .iter()
            .map(|file| (file.path.to_string(), file.executable))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        paths(&execution.produced.outputs),
        [("out/a".to_owned(), false), ("out/run".to_owned(), true)]
    );
    assert_eq!(
        paths(&execution.produced.caches),
        [("target/c".to_owned(), false)]
    );
    assert!(
        outcome(&execution).changes.is_empty(),
        "a cache path is never a change"
    );
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_cache_tree_is_written_at_its_cache_path_and_changes_under_it_are_no_changes() {
    let work = scratch();
    let url = serve(b"warm").await;
    let mut job = run_of(
        "cat target/deps/lib > seen.txt; echo changed > target/deps/lib; echo z > target/extra",
        Vec::new(),
        &["seen.txt", "target"],
    );
    job.caches = vec!["target".parse().unwrap()];
    if let Some(run) = &mut job.run {
        run.caches = vec![RunCache {
            path: "target".parse().unwrap(),
            files: vec![file("deps/lib", b"warm", &url, false)],
        }];
    }
    let execution = run(&executor(&work), &job).await.unwrap();
    let outcome = outcome(&execution);
    assert_eq!(
        written(outcome, "seen.txt").unwrap().bytes,
        b"warm".to_vec()
    );
    assert_eq!(outcome.changes.len(), 1, "{:?}", outcome.changes);
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn an_empty_cache_path_is_a_directory_the_command_can_write_to() {
    let work = scratch();
    let mut job = run_of("echo x > target/new", Vec::new(), &[]);
    job.caches = vec!["target".parse().unwrap()];
    if let Some(run) = &mut job.run {
        run.caches = vec![RunCache {
            path: "target".parse().unwrap(),
            files: Vec::new(),
        }];
    }
    let execution = run(&executor(&work), &job).await.unwrap();
    assert_eq!(execution.end, End::Exited(0));
    assert_eq!(execution.produced.caches.len(), 1);
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_link_and_a_path_through_a_link_are_refused_and_never_read() {
    let work = scratch();
    let secret = scratch();
    std::fs::write(secret.join("key"), "secret").unwrap();
    let (a, b) = (serve(b"a").await, serve(b"b").await);
    let job = run_of(
        &format!(
            "rm a.txt; ln -s {0}/key a.txt; rm -r sub; ln -s {0} sub; ln -s {0}/key docs-link; mkdir docs; ln -s {0}/key docs/l; echo ok > docs/plain",
            secret.display()
        ),
        vec![
            file("a.txt", b"a", &a, false),
            file("sub/b.txt", b"b", &b, false),
        ],
        &["docs", "docs-link"],
    );
    let execution = run(&executor(&work), &job).await.unwrap();
    let outcome = outcome(&execution);
    assert_eq!(
        outcome.refused,
        ["a.txt", "docs-link", "docs/l", "sub/b.txt"]
    );
    // The control: the plain file next to the refused link is an ordinary change.
    assert_eq!(
        written(outcome, "docs/plain").unwrap().bytes,
        b"ok\n".to_vec()
    );
    assert_eq!(outcome.changes.len(), 1, "{:?}", outcome.changes);
    assert!(
        outcome
            .changes
            .iter()
            .all(|change| !matches!(change, Change::Written(file) if file.bytes == b"secret"))
    );
    std::fs::remove_dir_all(&work).unwrap();
    std::fs::remove_dir_all(&secret).unwrap();
}

#[tokio::test]
async fn an_output_reached_through_a_link_is_not_collected() {
    let work = scratch();
    let secret = scratch();
    std::fs::write(secret.join("key"), "secret").unwrap();
    let mut job = run_of(&format!("ln -s {} out", secret.display()), Vec::new(), &[]);
    job.outputs = vec!["out/key".parse().unwrap()];
    let execution = run(&executor(&work), &job).await.unwrap();
    assert!(execution.produced.outputs.is_empty());
    assert_eq!(outcome(&execution).refused, ["out/key"]);
    std::fs::remove_dir_all(&work).unwrap();
    std::fs::remove_dir_all(&secret).unwrap();
}

#[tokio::test]
async fn a_run_has_the_environment_its_job_gives() {
    let work = scratch();
    let job = run_of(
        "printf '%s|%s|%s|%s' \"$CODEHUB_DRAFT\" \"${CODEHUB_CHECK-unset}\" \"${CODEHUB_FOLDER-unset}\" \"${CODEHUB_CHANGESET-unset}\"",
        Vec::new(),
        &[],
    );
    let execution = run(&executor(&work), &job).await.unwrap();
    assert_eq!(
        outcome(&execution).stdout.as_ref().unwrap().bytes,
        b"feature|unset|unset|unset".to_vec()
    );
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_local_execution_reports_the_objects_it_took() {
    let work = scratch();
    let url = serve(b"x").await;
    let mut job = job("true");
    job.files = vec![file("x", b"x", &url, false)];
    let execution = run(&executor(&work), &job).await.unwrap();
    assert_eq!(
        execution.objects,
        Some(ObjectCounts {
            downloaded: 1,
            cached: 0
        })
    );
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn cleaning_removes_old_partial_files_and_keeps_objects_and_recent_partial_files() {
    let work = scratch();
    let objects = work.join("objects");
    std::fs::create_dir_all(&objects).unwrap();
    std::fs::write(objects.join("tmp-1-abc"), "half").unwrap();
    std::fs::write(objects.join("abc"), "whole").unwrap();
    std::fs::write(objects.join("tmp-2-fresh"), "live").unwrap();
    let old = std::fs::File::options()
        .write(true)
        .open(objects.join("tmp-1-abc"))
        .unwrap();
    old.set_modified(std::time::SystemTime::now() - Duration::from_secs(2 * 60 * 60))
        .unwrap();
    executor(&work).clean().await.unwrap();
    assert!(!objects.join("tmp-1-abc").exists());
    assert!(
        objects.join("tmp-2-fresh").exists(),
        "a recent partial file may be a running runner's"
    );
    assert!(objects.join("abc").exists());
    executor(&scratch()).clean().await.unwrap();
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_sent_file_under_a_cache_path_is_no_change_when_the_command_leaves_it() {
    let work = scratch();
    let (sent, cached) = (serve(b"sent").await, serve(b"from the cache").await);
    let mut job = run_of(
        "true",
        vec![file("target/tracked", b"sent", &sent, false)],
        &[],
    );
    job.caches = vec!["target".parse().unwrap()];
    if let Some(run) = &mut job.run {
        run.caches = vec![RunCache {
            path: "target".parse().unwrap(),
            files: vec![file("tracked", b"from the cache", &cached, false)],
        }];
    }
    let execution = run(&executor(&work), &job).await.unwrap();
    let outcome = outcome(&execution);
    assert!(outcome.changes.is_empty(), "{:?}", outcome.changes);
    assert!(outcome.refused.is_empty());
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn an_add_path_over_a_cache_path_neither_changes_nor_refuses_what_is_under_it() {
    let work = scratch();
    let mut job = run_of(
        "mkdir -p docs/target; echo a > docs/a; ln -s /nowhere docs/target/l; echo b > docs/target/b",
        Vec::new(),
        &["docs"],
    );
    job.caches = vec!["docs/target".parse().unwrap()];
    let execution = run(&executor(&work), &job).await.unwrap();
    let outcome = outcome(&execution);
    assert_eq!(outcome.changes.len(), 1, "{:?}", outcome.changes);
    assert!(written(outcome, "docs/a").is_some());
    assert!(outcome.refused.is_empty(), "{:?}", outcome.refused);
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn overlapping_add_paths_report_each_file_once() {
    let work = scratch();
    let job = run_of(
        "mkdir -p docs; echo a > docs/a",
        Vec::new(),
        &["docs", "docs/a", "docs"],
    );
    let execution = run(&executor(&work), &job).await.unwrap();
    assert_eq!(outcome(&execution).changes.len(), 1);
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_restored_cache_file_is_older_than_every_job_file() {
    let work = scratch();
    let (source, cached) = (serve(b"src").await, serve(b"warm").await);
    let mut job = run_of(
        "stat -c '%Y %a' src.txt target/deps/lib",
        vec![file("src.txt", b"src", &source, true)],
        &[],
    );
    job.caches = vec!["target".parse().unwrap()];
    if let Some(run) = &mut job.run {
        run.caches = vec![RunCache {
            path: "target".parse().unwrap(),
            files: vec![file("deps/lib", b"warm", &cached, false)],
        }];
    }
    let execution = run(&executor(&work), &job).await.unwrap();
    let stdout = String::from_utf8(outcome(&execution).stdout.clone().unwrap().bytes).unwrap();
    let lines: Vec<(u64, &str)> = stdout
        .lines()
        .map(|line| {
            let (time, mode) = line.split_once(' ').unwrap();
            (time.parse().unwrap(), mode)
        })
        .collect();
    // The job file is a source, written now and executable; the cache file keeps its mode.
    assert_eq!(lines.get(1).copied(), Some((1, "644")), "{stdout}");
    let (source_time, source_mode) = lines.first().copied().unwrap();
    assert_eq!(source_mode, "755");
    assert!(source_time > 1, "the job file has the time it was written");
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_second_job_takes_the_objects_the_first_one_produced_from_the_cache() {
    let work = scratch();
    let mut first = run_of(
        "printf edited > src.txt; mkdir -p dist target; printf out > dist/x; printf warm > target/lib",
        Vec::new(),
        &["src.txt"],
    );
    first.outputs = vec!["dist".parse().unwrap()];
    first.caches = vec!["target".parse().unwrap()];
    let executor = executor(&work);
    let (_, counts) = run_counted(&executor, &first).await;
    assert_eq!(counts, ObjectCounts::default());
    // The second job is sent those bytes by the server; its download would be counted.
    let (edited, requests) = serve_counted(b"edited").await;
    let (out, out_requests) = serve_counted(b"out").await;
    let (warm, warm_requests) = serve_counted(b"warm").await;
    let second = run_of(
        "cat src.txt dist/x target/lib",
        vec![
            file("src.txt", b"edited", &edited, false),
            file("dist/x", b"out", &out, false),
            file("target/lib", b"warm", &warm, false),
        ],
        &[],
    );
    let (execution, counts) = run_counted(&executor, &second).await;
    assert_eq!(
        counts,
        ObjectCounts {
            downloaded: 0,
            cached: 3
        }
    );
    for seen in [&requests, &out_requests, &warm_requests] {
        assert_eq!(seen.load(Ordering::SeqCst), 0, "the second job downloaded");
    }
    assert_eq!(
        outcome(&execution).stdout.clone().unwrap().bytes,
        b"editedoutwarm"
    );
    std::fs::remove_dir_all(&work).unwrap();
}

/// Bytes above the largest file stored whole, which do not repeat, so they cut into several
/// chunks.
fn large() -> &'static [u8] {
    let length = usize::try_from(chunking::WHOLE_FILE_MAX).unwrap() * 3 / 2;
    let mut state: u64 = 1;
    let bytes: Vec<u8> = (0..length)
        .map(|_| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            (state >> 56) as u8
        })
        .collect();
    Box::leak(bytes.into_boxed_slice())
}

/// The chunked file of `bytes` at `path`, its list and each chunk served on their own.
async fn chunked_file(path: &str, bytes: &'static [u8]) -> (JobFile, ChunkList) {
    let list = ChunkList::of(bytes).unwrap();
    let encoded: &'static [u8] = Box::leak(list.encode().into_boxed_slice());
    let mut file = file(path, encoded, &serve(encoded).await, false);
    file.chunked = true;
    for (offset, chunk) in list.placed() {
        let from = usize::try_from(offset).unwrap();
        let to = from + usize::try_from(chunk.length).unwrap();
        let piece = &bytes[from..to];
        file.chunks.push(crate::job::JobChunk {
            address: address_of(piece),
            download: Download {
                url: serve(piece).await,
                headers: vec![("x-grant".into(), "ok".into())],
            },
        });
    }
    (file, list)
}

#[tokio::test]
async fn a_chunked_file_is_put_together_from_its_chunks() {
    let work = scratch();
    let bytes = large();
    let (file, list) = chunked_file("big.bin", bytes).await;
    assert!(list.chunks().len() > 1);
    let mut job = job("sha256sum big.bin");
    job.files = vec![file];
    let execution = run(&executor(&work), &job).await.unwrap();
    assert_eq!(execution.end, End::Exited(0), "{}", execution.output);
    let digest: String = Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(execution.output, format!("{digest}  big.bin\n"));
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_chunk_other_than_the_list_names_fails_the_job_and_runs_no_command() {
    let work = scratch();
    let marker = work.join("ran");
    let (mut file, _) = chunked_file("big.bin", large()).await;
    file.chunks.swap(0, 1);
    let mut job = job(&format!("touch {}", marker.display()));
    job.files = vec![file];
    let error = run(&executor(&work), &job).await.unwrap_err();
    assert!(
        matches!(&error, ExecutorError::Mismatch { path } if path == "big.bin"),
        "{error}"
    );
    assert!(!marker.exists(), "the command ran");
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn a_large_file_a_run_writes_is_reported_as_chunks_and_their_list() {
    let work = scratch();
    let bytes = large();
    let (file, list) = chunked_file("big.bin", bytes).await;
    let job = run_of(
        "printf x >> big.bin; printf small > small.txt",
        vec![file],
        &["small.txt"],
    );
    let execution = run(&executor(&work), &job).await.unwrap();
    assert_eq!(execution.end, End::Exited(0), "{}", execution.output);
    let outcome = outcome(&execution);
    let big = written(outcome, "big.bin").unwrap();
    let mut grown = bytes.to_vec();
    grown.push(b'x');
    assert_eq!(big.bytes, grown);
    let written_list = big.list.clone().unwrap();
    assert_ne!(written_list, list);
    assert_eq!(big.address, address_of(&written_list.encode()));
    let objects = big.objects();
    assert_eq!(objects.len(), written_list.chunks().len() + 1);
    let joined: Vec<u8> = objects[..objects.len() - 1]
        .iter()
        .flat_map(|(address, piece)| {
            assert_eq!(*address, address_of(piece));
            piece.iter().copied()
        })
        .collect();
    assert_eq!(joined, grown);
    let small = written(outcome, "small.txt").unwrap();
    assert!(!small.chunked());
    assert_eq!(
        small.objects(),
        [(address_of(b"small"), b"small".as_slice().into())]
    );
    std::fs::remove_dir_all(&work).unwrap();
}

#[tokio::test]
async fn an_unchanged_chunked_file_is_no_change() {
    let work = scratch();
    let (file, _) = chunked_file("big.bin", large()).await;
    let job = run_of("true", vec![file], &[]);
    let execution = run(&executor(&work), &job).await.unwrap();
    assert_eq!(outcome(&execution).changes, []);
    std::fs::remove_dir_all(&work).unwrap();
}
