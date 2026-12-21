//! Runners of one host with the default `--work-dir`: the built binary, started several times over
//! one temporary directory, removes only the environments whose runner is dead.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

/// The built runner with `temporary` as the system's temporary directory and no other setting.
#[cfg(test)]
fn runner(temporary: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codehub-runner"));
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("TMPDIR", temporary);
    command
}

/// A runner process holding one environment, whose agent runs until its files are removed, or a
/// minute at most, so that a failing test leaves nothing running.
#[cfg(test)]
fn holding(temporary: &Path, agent: &Path) -> Child {
    runner(temporary)
        .args(["check-executor", "--command", "true", "--job-agent-command"])
        .arg(agent)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

/// Starts a runner that clears, then fails its one claim, since no server answers it.
#[cfg(test)]
fn start(temporary: &Path) -> Output {
    let output = runner(temporary)
        .args(["--once", "--server", "http://127.0.0.1:1", "--token-file"])
        .arg(temporary.join("token"))
        .output()
        .unwrap();
    // It got past the clearing: what stopped it is the claim.
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("takes up to 1 jobs"), "{stderr}");
    output
}

/// The environments whose agent has started.
#[cfg(test)]
fn environments(temporary: &Path) -> Vec<PathBuf> {
    let mut found: Vec<_> = std::fs::read_dir(temporary)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.join("started").exists())
        .collect();
    found.sort();
    found
}

#[test]
fn a_starting_runner_removes_a_dead_runners_environment_and_leaves_a_living_ones() {
    use std::os::unix::fs::PermissionsExt;

    let temporary = std::env::temp_dir().join(format!("shared-work-dir-{}", std::process::id()));
    std::fs::create_dir_all(&temporary).unwrap();
    std::fs::write(temporary.join("token"), "token").unwrap();
    let agent = temporary.join("agent");
    std::fs::write(
        &agent,
        "#!/bin/sh\n: > started\ni=0\n\
         while [ -e run/codehub/job.json ] && [ $i -lt 1200 ]; do i=$((i+1)); sleep 0.05; done\n",
    )
    .unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut first = holding(&temporary, &agent);
    let mut second = holding(&temporary, &agent);
    let waited = Instant::now();
    while environments(&temporary).len() < 2 {
        assert!(waited.elapsed() < Duration::from_secs(30), "no environment");
        std::thread::sleep(Duration::from_millis(20));
    }
    let held = environments(&temporary);

    let output = start(&temporary);
    assert_eq!(environments(&temporary), held);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("removed"), "{stderr}");

    // SIGKILL: the runner removes nothing itself, and its environment outlives it.
    first.kill().unwrap();
    first.wait().unwrap();
    assert_eq!(environments(&temporary), held);

    let output = start(&temporary);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("removed 1 environments"), "{stderr}");
    let left = environments(&temporary);
    assert_eq!(left.len(), 1);
    // The one left is the living runner's: it still ends by itself once its file is gone.
    assert!(second.try_wait().unwrap().is_none());
    std::fs::remove_file(left[0].join("run/codehub/job.json")).unwrap();
    second.wait().unwrap();
    assert!(environments(&temporary).is_empty());
    std::fs::remove_dir_all(&temporary).unwrap();
}
