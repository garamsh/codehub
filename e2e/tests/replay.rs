//! The replay of a Git branch into the built `codehub`: that every commit lands once on its own
//! base with Git's folder, whenever the replay is stopped, that a folder or a base that is not
//! Git's is told, and that each landing's checks and revert are recorded.

#[cfg(test)]
pub mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use common::{Server, TestDatabase, TokenUser, binary, keycloak_token, principal_id, unique};
use replay::codehub::Codehub;
use replay::engine::{Replay, Wait};
use replay::git::Repository;
use replay::record::{Event, Record};
use replay::token::Token;
use serde_json::json;

/// A Git repository of its own under the test's directory.
#[cfg(test)]
struct Clone(PathBuf);

#[cfg(test)]
impl Clone {
    fn new(directory: &Path) -> Self {
        let clone = Self(directory.join("clone"));
        std::fs::create_dir_all(&clone.0).unwrap();
        clone.git(&["init", "--quiet", "--initial-branch=main"]);
        clone
    }

    fn git(&self, arguments: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(&self.0)
            .args(arguments)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .output()
            .unwrap();
        assert!(output.status.success(), "git {arguments:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn write(&self, path: &str, bytes: &[u8]) {
        let path = self.0.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    fn commit(&self, subject: &str) -> String {
        self.git(&["add", "--all"]);
        self.git(&["commit", "--quiet", "--message", subject]);
        self.git(&["rev-parse", "HEAD"])
    }
}

/// A repository of codehub's, a directory for what the replay keeps and alice's token file.
#[cfg(test)]
struct Target {
    server: Server,
    organisation: String,
    directory: PathBuf,
    alice: TokenUser,
}

#[cfg(test)]
impl Target {
    async fn new(database: &TestDatabase) -> Self {
        Self::on(Server::start_oidc(database)).await
    }

    async fn on(server: Server) -> Self {
        let alice = TokenUser::new(&server, "TEST", "alice").await;
        let organisation = unique("org");
        alice.ok(&["org", "create", &organisation]).await;
        alice
            .ok(&["repo", "create", &format!("{organisation}/app")])
            .await;
        let directory = Path::new(env!("CARGO_TARGET_TMPDIR")).join(unique("replay"));
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("token"), alice.token()).unwrap();
        Self {
            server,
            organisation,
            directory,
            alice,
        }
    }

    fn codehub(&self) -> Codehub {
        Codehub::new(
            self.server.base.clone(),
            self.organisation.clone(),
            "app".to_owned(),
        )
    }

    fn record(&self) -> PathBuf {
        self.directory.join("record")
    }

    fn replay(&self, clone: &Clone, extra: &[(&str, &str)]) -> Replay {
        let extra = extra
            .iter()
            .map(|(path, content)| ((*path).to_owned(), content.as_bytes().to_vec()))
            .collect::<BTreeMap<_, _>>();
        Replay::new(
            Repository::new(clone.0.clone()),
            self.codehub(),
            Token::File(self.directory.join("token")),
            None,
            Record::open(&self.record()).unwrap(),
            extra,
        )
    }

    async fn main(&self) -> String {
        let codehub = self.codehub();
        let caller = codehub.caller(self.alice.token());
        caller.main().await.unwrap().unwrap()
    }

    /// Lands `content` at `path` as someone else than the replay.
    async fn land(&self, path: &str, content: &str) {
        let codehub = self.codehub();
        let caller = codehub.caller(self.alice.token());
        caller.open("other").await.unwrap().unwrap();
        let content = content.as_bytes().to_vec();
        let address = loadtest::api::address(&content);
        caller.upload("other", &[content]).await.unwrap().unwrap();
        let change = json!({
            "path": path, "action": "file", "kind": "regular", "content": address,
        });
        caller.snapshot("other", &[change]).await.unwrap().unwrap();
        caller.land("other", "by hand").await.unwrap().unwrap();
    }
}

/// The landed events of `events`: the commit, the changeset, whether the folder is Git's and the
/// paths that differ.
#[cfg(test)]
fn landed(events: &[Event]) -> Vec<(&str, &str, bool, &[String])> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Landed {
                commit,
                changeset,
                same,
                differs,
                ..
            } => Some((
                commit.as_str(),
                changeset.as_str(),
                *same,
                differs.as_slice(),
            )),
            Event::Start { .. }
            | Event::Refused { .. }
            | Event::Absent { .. }
            | Event::Unavailable { .. }
            | Event::Checked { .. } => None,
        })
        .collect()
}

/// Drops the last line of the record at `record`.
#[cfg(test)]
fn forget_the_last_event(record: &Path) {
    let text = std::fs::read_to_string(record).unwrap();
    let mut lines: Vec<&str> = text.split_inclusive('\n').collect();
    lines.pop();
    std::fs::write(record, lines.concat()).unwrap();
}

#[tokio::test]
async fn lands_every_commit_once_with_gits_folder_though_stopped_and_resumed() {
    let database = TestDatabase::new().await;
    let target = Target::new(&database).await;
    let clone = Clone::new(&target.directory);
    clone.write("a.txt", b"one\n");
    clone.write("docs/b.txt", b"two\n");
    clone.write("run.sh", b"#!/bin/sh\n");
    let seed = clone.commit("seed");
    clone.git(&["mv", "docs/b.txt", "moved.txt"]);
    clone.git(&["update-index", "--chmod=+x", "run.sh"]);
    clone.git(&["config", "core.fileMode", "false"]);
    let renamed = clone.commit("rename and make executable");
    std::fs::remove_file(clone.0.join("a.txt")).unwrap();
    clone.write("image.bin", &[0, 159, 146, 150, 0]);
    std::os::unix::fs::symlink("moved.txt", clone.0.join("link")).unwrap();
    let binary = clone.commit("delete, add a binary and a link");
    std::fs::remove_file(clone.0.join("link")).unwrap();
    let last = clone.commit("delete only");
    let commits = [seed, renamed, binary, last];
    let extra = [(".codehub/note", "kept beside\n")];

    // Stopped after two commits, and killed between the second landing and its record.
    target
        .replay(&clone, &extra)
        .run(&commits[..2])
        .await
        .unwrap();
    let second = target.main().await;
    forget_the_last_event(&target.record());
    let mut resumed = target.replay(&clone, &extra);
    resumed.run(&commits).await.unwrap();
    let events = resumed.record.events().to_vec();
    let all = landed(&events);
    assert_eq!(
        all.iter().map(|one| one.0).collect::<Vec<_>>(),
        commits.iter().map(String::as_str).collect::<Vec<_>>()
    );
    assert!(all.iter().all(|one| one.2), "{events:?}");
    assert_eq!(all[1].1, second);
    let head = target.main().await;
    assert_eq!(all[3].1, head);

    // The same for a commit that only deletes.
    forget_the_last_event(&target.record());
    let mut again = target.replay(&clone, &extra);
    again.run(&commits).await.unwrap();
    assert_eq!(landed(again.record.events()), all);
    assert_eq!(target.main().await, head);
}

#[tokio::test]
async fn tells_a_folder_that_differs_and_refuses_a_base_that_is_not_the_commits() {
    let database = TestDatabase::new().await;
    let target = Target::new(&database).await;
    let clone = Clone::new(&target.directory);
    clone.write("a.txt", b"one\n");
    clone.write("b.txt", b"one\n");
    let seed = clone.commit("seed");
    clone.write("b.txt", b"two\n");
    let beside = clone.commit("change b");
    clone.write("a.txt", b"two\n");
    let over = clone.commit("change a");
    clone.write("a.txt", b"three\n");
    let after = clone.commit("change a again");
    target
        .replay(&clone, &[])
        .run(std::slice::from_ref(&seed))
        .await
        .unwrap();
    target.land("stray.txt", "not in git\n").await;
    target.land("a.txt", "someone else's\n").await;

    let mut replay = target.replay(&clone, &[]);
    replay
        .run(&[seed, beside, over.clone(), after])
        .await
        .unwrap();
    let events = replay.record.events();

    // The control is the seed, whose folder was Git's before anyone else landed.
    let all = landed(events);
    assert!(all[0].2);
    assert!(!all[1].2);
    assert_eq!(all[1].3, ["a.txt", "stray.txt"]);
    let refused: Vec<(&[String], &[String])> = events
        .iter()
        .filter_map(|event| match event {
            Event::Refused { paths, held_by, .. } => Some((paths.as_slice(), held_by.as_slice())),
            Event::Start { .. }
            | Event::Landed { .. }
            | Event::Absent { .. }
            | Event::Unavailable { .. }
            | Event::Checked { .. } => None,
        })
        .collect();
    assert_eq!(refused.len(), 2);
    assert_eq!(refused[0].0, ["a.txt"]);
    assert!(refused[0].1.is_empty());
    assert_eq!(refused[1].1, [over]);
}

/// Registers bob as a runner of the target's organisation and starts `codehub-runner` as bob, which
/// runs one job after another until dropped.
#[cfg(test)]
async fn runner(target: &Target) -> tokio::process::Child {
    let token = keycloak_token("TEST", "bob").await;
    let token_file = target.directory.join("runner-token");
    std::fs::write(&token_file, &token).unwrap();
    let principal = principal_id(&target.server.base, &token).await;
    let repository = format!("{}/app", target.organisation);
    target.alice.ok(&["use", &repository]).await;
    target.alice.ok(&["runner", "register", &principal]).await;
    let work = target.directory.join("work");
    std::fs::create_dir_all(&work).unwrap();
    tokio::process::Command::new(binary("codehub-runner"))
        .args(["--server", &target.server.base, "--token-file"])
        .arg(&token_file)
        .arg("--work-dir")
        .arg(&work)
        .arg("--job-agent-command")
        .arg(binary("job-agent"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap()
}

#[tokio::test]
async fn waits_for_each_landings_checks_and_records_the_revert_that_follows() {
    let database = TestDatabase::new().await;
    let target = Target::on(Server::start_runners(&database)).await;
    let _runner = runner(&target).await;
    let clone = Clone::new(&target.directory);
    clone.write("a.txt", b"one\n");
    let seed = clone.commit("seed");
    clone.write("bad.txt", b"one\n");
    let bad = clone.commit("add what the check refuses");
    clone.write("b.txt", b"one\n");
    let beside = clone.commit("add beside it");
    clone.write("bad.txt", b"two\n");
    let over = clone.commit("change it again");
    let checks = "version = 1\n\n[[check]]\nname = \"unit\"\n\
                  command = \"sleep 2; test ! -e bad.txt || { echo found bad.txt; exit 3; }\"\n";
    let extra = [(".codehub/checks.toml", checks)];
    let commits = [seed.clone(), bad.clone(), beside.clone(), over.clone()];

    // The seed lands without waiting, as if the replay was stopped before its checks ended.
    target
        .replay(&clone, &extra)
        .run(&commits[..1])
        .await
        .unwrap();
    let mut replay = target.replay(&clone, &extra);
    replay.wait = Some(Wait {
        every: Duration::from_millis(200),
        limit: Duration::from_secs(60),
    });
    replay.run(&commits).await.unwrap();
    let events = replay.record.events();

    let checked: Vec<(&str, bool, &str, Option<i64>)> = events
        .iter()
        .filter_map(|event| match event {
            Event::Checked {
                commit,
                checks,
                reverted,
                ..
            } => Some((
                commit.as_str(),
                *reverted,
                checks[0].state.as_str(),
                checks[0].exit_code,
            )),
            Event::Start { .. }
            | Event::Landed { .. }
            | Event::Refused { .. }
            | Event::Absent { .. }
            | Event::Unavailable { .. } => None,
        })
        .collect();
    // The revert takes bad.txt out of main, so the check beside it passes.
    assert_eq!(
        checked,
        [
            (seed.as_str(), false, "passed", Some(0)),
            (bad.as_str(), true, "failed", Some(3)),
            (beside.as_str(), false, "passed", Some(0)),
        ],
        "{events:?}"
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            Event::Checked { commit, checks, .. }
                if *commit == bad
                    && checks[0].ran_ms.is_some_and(|ran| ran >= 1000)
                    && checks[0].tail.contains("found bad.txt")
        )),
        "{events:?}"
    );
    assert_eq!(landed(events)[2].3, ["bad.txt"]);
    assert!(
        events.iter().any(|event| matches!(
            event,
            Event::Refused { commit, held_by, .. }
                if *commit == over && *held_by == [bad.clone()]
        )),
        "{events:?}"
    );
}
