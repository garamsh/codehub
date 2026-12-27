//! The views of ADR 0048, run as the built `ch` against the HTTP API served in process: a view is
//! opened into a directory, edited with the file system, and landed.

#[cfg(test)]
pub mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use app::port::driven::organisation::membership::Access;
use common::{Run, User, put, repository, serve, unique};

/// How long one run of `ch` may take.
#[cfg(test)]
const BOUND: Duration = Duration::from_secs(60);

/// A directory of its own, removed when dropped.
#[cfg(test)]
struct Scratch(PathBuf);

#[cfg(test)]
impl Scratch {
    fn new() -> Self {
        Self(PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(unique("view")))
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

#[cfg(test)]
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Runs `ch` with `arguments` in the working directory `dir`.
#[cfg(test)]
async fn at(user: &User, dir: &Path, arguments: &[&str]) -> Run {
    let mut command = user.command(arguments);
    command.current_dir(dir);
    let child = command.spawn().unwrap();
    let output = tokio::time::timeout(BOUND, child.wait_with_output())
        .await
        .unwrap_or_else(|_| panic!("ch {arguments:?} did not finish within the bound"))
        .unwrap();
    Run {
        code: output.status.code(),
        stdout: output.stdout,
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// Runs `ch` in `dir`, expects exit 0 and returns its stdout.
#[cfg(test)]
async fn ok_at(user: &User, dir: &Path, arguments: &[&str]) -> String {
    let run = at(user, dir, arguments).await;
    assert_eq!(run.code, Some(0), "ch {arguments:?}: {}", run.stderr);
    run.out()
}

/// Opens the draft `default` into `view`.
#[cfg(test)]
async fn open(user: &User, view: &Scratch) {
    user.ok(&["open", view.path().to_str().unwrap()]).await;
}

/// Stages `files` in `default` and lands them.
#[cfg(test)]
async fn base(user: &User, files: &[(&str, &str)]) {
    for (path, content) in files {
        put(user, "default", path, content).await;
    }
    user.ok(&["land", "-m", "base"]).await;
}

#[cfg(test)]
fn read(view: &Scratch, path: &str) -> String {
    std::fs::read_to_string(view.join(path)).unwrap()
}

#[tokio::test]
async fn edits_a_view_with_the_file_system_and_lands_it() {
    let server = serve().await;
    let ada = server.user("ada");
    let org = repository(&ada).await;
    base(
        &ada,
        &[
            ("a.txt", "one\ntwo\n"),
            ("b.txt", "keep\n"),
            ("c.txt", "gone\n"),
        ],
    )
    .await;

    let view = Scratch::new();
    open(&ada, &view).await;
    assert_eq!(read(&view, "a.txt"), "one\ntwo\n");
    assert_eq!(read(&view, "b.txt"), "keep\n");
    // The control: nothing is changed before an edit.
    assert_eq!(ok_at(&ada, view.path(), &["status"]).await, "");

    std::fs::write(view.join("a.txt"), "one\nthree\n").unwrap();
    std::fs::write(view.join("new.txt"), "fresh\n").unwrap();
    std::fs::remove_file(view.join("c.txt")).unwrap();

    let status = ok_at(&ada, view.path(), &["status"]).await;
    assert_eq!(status, "modified a.txt\ndeleted c.txt\nadded new.txt\n");
    let diff = ok_at(&ada, view.path(), &["diff", "a.txt"]).await;
    assert!(diff.contains("-two"), "{diff}");
    assert!(diff.contains("+three"), "{diff}");
    assert!(!diff.contains("new.txt"), "{diff}");

    ok_at(&ada, view.path(), &["describe", "my change"]).await;
    let landed = ok_at(&ada, view.path(), &["land"]).await.trim().to_owned();

    assert_eq!(ada.ok(&["read", "a.txt"]).await, "one\nthree\n");
    assert_eq!(ada.ok(&["read", "b.txt"]).await, "keep\n");
    assert_eq!(ada.ok(&["read", "new.txt"]).await, "fresh\n");
    let gone = ada.ch(&["read", "c.txt"]).await;
    assert_eq!(gone.code, Some(5), "{}", gone.stderr);
    assert_eq!(server.changeset_message(&org, &landed).await, "my change");
}

#[tokio::test]
async fn lands_a_link_made_in_a_view_and_lays_it_out_in_the_next_one() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    base(&ada, &[("lib/a.txt", "a\n")]).await;

    let view = Scratch::new();
    open(&ada, &view).await;
    std::os::unix::fs::symlink("a.txt", view.join("lib/now")).unwrap();
    std::os::unix::fs::symlink("../../outside", view.join("lib/out")).unwrap();
    // A link that climbs out of the repository is refused, and nothing of the snapshot recorded.
    let refused = at(&ada, view.path(), &["status"]).await;
    assert_ne!(refused.code, Some(0));
    assert!(
        refused.stderr.contains("climbs above the repository root"),
        "{}",
        refused.stderr
    );
    std::fs::remove_file(view.join("lib/out")).unwrap();

    let json = ok_at(&ada, view.path(), &["--json", "status"]).await;
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(
        json["changes"],
        serde_json::json!([{"path": "lib/now", "status": "added", "kind": "symlink"}])
    );
    ok_at(&ada, view.path(), &["land", "-m", "link"]).await;
    // `read` gives a link's content, its target, and not the file it names.
    assert_eq!(ada.ok(&["read", "lib/now"]).await, "a.txt");

    let next = Scratch::new();
    open(&ada, &next).await;
    assert_eq!(
        std::fs::read_link(next.join("lib/now")).unwrap(),
        Path::new("a.txt")
    );
    assert_eq!(read(&next, "lib/now"), "a\n");
    // The control: a view laid out with the link holds nothing to snapshot.
    assert_eq!(ok_at(&ada, next.path(), &["status"]).await, "");
}

#[tokio::test]
async fn holds_back_an_entry_not_safe_to_write_and_never_sends_it_as_deleted() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    // The server records `.git` today; a view never writes it (ADR 0112).
    base(&ada, &[(".git/config", "hooks\n"), ("a.txt", "a\n")]).await;

    let view = Scratch::new();
    let opened = ada.ch(&["open", view.path().to_str().unwrap()]).await;
    assert_eq!(opened.code, Some(0), "{}", opened.stderr);
    assert!(
        opened.stderr.contains(".git/config was not laid out"),
        "{}",
        opened.stderr
    );
    assert!(!view.join(".git").exists());
    // The control: the rest is laid out.
    assert_eq!(read(&view, "a.txt"), "a\n");

    // A snapshot and a landing send the edit alone, not the entry held back as removed.
    std::fs::write(view.join("a.txt"), "b\n").unwrap();
    let status = ok_at(&ada, view.path(), &["status"]).await;
    assert_eq!(status, "modified a.txt\n");
    ok_at(&ada, view.path(), &["land", "-m", "edit"]).await;
    assert_eq!(ada.ok(&["read", ".git/config"]).await, "hooks\n");
    assert_eq!(ada.ok(&["read", "a.txt"]).await, "b\n");
}

#[tokio::test]
async fn never_sends_writes_over_or_removes_a_file_made_where_an_entry_is_held_back_for_its_name() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    base(&ada, &[(".git/config", "hooks\n"), ("a.txt", "a\n")]).await;
    let view = Scratch::new();
    open(&ada, &view).await;
    assert!(!view.join(".git").exists());

    // `git init` in the view makes the `.git` the server's entry is held back from.
    std::fs::create_dir_all(view.join(".git")).unwrap();
    std::fs::write(view.join(".git/config"), "mine\n").unwrap();
    std::fs::write(view.join(".git/HEAD"), "ref\n").unwrap();
    assert_eq!(ok_at(&ada, view.path(), &["status"]).await, "");
    let restored = at(&ada, view.path(), &["restore", ".git/config"]).await;
    assert_eq!(restored.code, Some(0), "{}", restored.stderr);
    assert!(
        restored.stderr.contains(".git/config was not laid out"),
        "{}",
        restored.stderr
    );
    ok_at(&ada, view.path(), &["restore", ".git/HEAD"]).await;
    assert_eq!(read(&view, ".git/config"), "mine\n");
    assert_eq!(read(&view, ".git/HEAD"), "ref\n");
    assert_eq!(ok_at(&ada, view.path(), &["status"]).await, "");

    // The control: an edit beside it is sent and landed.
    std::fs::write(view.join("a.txt"), "b\n").unwrap();
    assert_eq!(
        ok_at(&ada, view.path(), &["status"]).await,
        "modified a.txt\n"
    );
    ok_at(&ada, view.path(), &["land", "-m", "edit"]).await;
    assert_eq!(ada.ok(&["read", ".git/config"]).await, "hooks\n");
    assert_eq!(ada.ok(&["read", "a.txt"]).await, "b\n");
    assert_eq!(ada.ch(&["read", ".git/HEAD"]).await.code, Some(5));
    assert_eq!(read(&view, ".git/config"), "mine\n");
    assert_eq!(read(&view, ".git/HEAD"), "ref\n");
}

#[tokio::test]
async fn refuses_put_inside_a_view_with_exit_2_and_puts_outside_it() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    let view = Scratch::new();
    open(&ada, &view).await;
    let source = common::file(b"via put\n");

    for arguments in [
        vec!["put", "p.txt", source.as_str()],
        vec!["put", "--delete", "p.txt"],
    ] {
        let refused = at(&ada, view.path(), &arguments).await;
        assert_eq!(refused.code, Some(2), "{}", refused.stderr);
        assert!(
            refused.stderr.contains(view.path().to_str().unwrap()),
            "{}",
            refused.stderr
        );
    }
    // The refusals wrote nothing to the workspace.
    assert_eq!(ok_at(&ada, view.path(), &["status"]).await, "");

    // The control: the same put outside the view succeeds and lands.
    let outside = Scratch::new();
    std::fs::create_dir(outside.path()).unwrap();
    ok_at(&ada, outside.path(), &["put", "p.txt", source.as_str()]).await;
    ok_at(&ada, outside.path(), &["land", "-m", "outside"]).await;
    assert_eq!(ada.ok(&["read", "p.txt"]).await, "via put\n");
}

#[tokio::test]
async fn lands_with_the_message_given_in_place_of_the_description() {
    let server = serve().await;
    let ada = server.user("ada");
    let org = repository(&ada).await;
    let view = Scratch::new();
    open(&ada, &view).await;
    std::fs::write(view.join("a.txt"), "one\n").unwrap();
    ok_at(&ada, view.path(), &["describe", "described"]).await;
    let landed = ok_at(&ada, view.path(), &["land", "--message", "given"]).await;

    assert_eq!(server.changeset_message(&org, landed.trim()).await, "given");
    assert_eq!(ada.ok(&["read", "a.txt"]).await, "one\n");
}

#[tokio::test]
async fn reopens_the_draft_in_a_new_directory_after_the_view_is_lost() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    base(&ada, &[("a.txt", "one\n"), ("c.txt", "gone\n")]).await;

    let view = Scratch::new();
    open(&ada, &view).await;
    std::fs::write(view.join("a.txt"), "two\n").unwrap();
    std::fs::write(view.join("new.txt"), "fresh\n").unwrap();
    std::fs::remove_file(view.join("c.txt")).unwrap();
    ok_at(&ada, view.path(), &["describe", "kept"]).await;
    let before = ok_at(&ada, view.path(), &["status"]).await;
    drop(view);

    let again = Scratch::new();
    open(&ada, &again).await;
    assert_eq!(read(&again, "a.txt"), "two\n");
    assert_eq!(read(&again, "new.txt"), "fresh\n");
    assert!(!again.join("c.txt").exists());
    assert_eq!(ok_at(&ada, again.path(), &["status"]).await, before);
    let json = ok_at(&ada, again.path(), &["--json", "status"]).await;
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(json["description"], "kept");
}

#[tokio::test]
async fn keeps_ignored_paths_out_unless_the_base_holds_them() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    base(
        &ada,
        &[
            (".codehub/ignore", "*.log\n"),
            ("kept.log", "one\n"),
            ("a.txt", "one\n"),
        ],
    )
    .await;

    let view = Scratch::new();
    open(&ada, &view).await;
    std::fs::write(view.join("new.log"), "ignored\n").unwrap();
    std::fs::write(view.join("kept.log"), "two\n").unwrap();
    std::fs::write(view.join("new.txt"), "fresh\n").unwrap();

    let status = ok_at(&ada, view.path(), &["status"]).await;
    // The control: a path the rules do not match is recorded; the base's own is still tracked.
    assert_eq!(status, "modified kept.log\nadded new.txt\n");
    assert!(!status.contains("new.log"), "{status}");
    // `.ch/` is never snapshotted.
    assert!(!status.contains(".ch"), "{status}");
}

#[tokio::test]
async fn restores_a_path_to_the_base_in_the_view_and_in_the_status() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    base(&ada, &[("a.txt", "one\n"), ("c.txt", "gone\n")]).await;

    let view = Scratch::new();
    open(&ada, &view).await;
    std::fs::write(view.join("a.txt"), "two\n").unwrap();
    std::fs::write(view.join("new.txt"), "fresh\n").unwrap();
    std::fs::remove_file(view.join("c.txt")).unwrap();
    let status = ok_at(&ada, view.path(), &["status"]).await;
    assert_eq!(status, "modified a.txt\ndeleted c.txt\nadded new.txt\n");

    ok_at(&ada, view.path(), &["restore", "a.txt"]).await;
    assert_eq!(read(&view, "a.txt"), "one\n");
    let status = ok_at(&ada, view.path(), &["status"]).await;
    assert_eq!(status, "deleted c.txt\nadded new.txt\n");

    ok_at(&ada, view.path(), &["restore", "c.txt"]).await;
    assert_eq!(read(&view, "c.txt"), "gone\n");
    ok_at(&ada, view.path(), &["restore", "new.txt"]).await;
    assert!(!view.join("new.txt").exists());
    assert_eq!(ok_at(&ada, view.path(), &["status"]).await, "");
}

#[tokio::test]
async fn returns_a_file_edited_back_to_its_base_content_as_unchanged() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    base(&ada, &[("a.txt", "one\n")]).await;

    let view = Scratch::new();
    open(&ada, &view).await;
    std::fs::write(view.join("a.txt"), "two\n").unwrap();
    assert_eq!(
        ok_at(&ada, view.path(), &["status"]).await,
        "modified a.txt\n"
    );
    std::fs::write(view.join("a.txt"), "one\n").unwrap();
    assert_eq!(ok_at(&ada, view.path(), &["status"]).await, "");
}

#[tokio::test]
async fn refuses_a_view_verb_after_land_and_outside_a_view() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    let view = Scratch::new();
    open(&ada, &view).await;
    std::fs::write(view.join("a.txt"), "one\n").unwrap();

    // The control: every verb runs while the view is open.
    for arguments in [
        &["status"][..],
        &["diff"],
        &["describe", "text"],
        &["restore", "missing.txt"],
    ] {
        let run = at(&ada, view.path(), arguments).await;
        assert_eq!(run.code, Some(0), "{arguments:?}: {}", run.stderr);
    }
    ok_at(&ada, view.path(), &["land"]).await;

    for arguments in [
        &["status"][..],
        &["diff"],
        &["describe", "text"],
        &["restore", "a.txt"],
        &["land"],
    ] {
        let run = at(&ada, view.path(), arguments).await;
        assert_eq!(run.code, Some(2), "{arguments:?}: {}", run.stderr);
        assert!(run.stderr.contains("ch open"), "{}", run.stderr);
        assert!(run.stdout.is_empty());
    }

    let outside = Scratch::new();
    std::fs::create_dir_all(outside.path()).unwrap();
    let run = at(&ada, outside.path(), &["status"]).await;
    assert_eq!(run.code, Some(2), "{}", run.stderr);
    assert!(run.stderr.contains("ch open"), "{}", run.stderr);
}

#[tokio::test]
async fn discarding_in_a_view_closes_the_workspace_and_the_view() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    let view = Scratch::new();
    open(&ada, &view).await;
    std::fs::write(view.join("a.txt"), "one\n").unwrap();
    ok_at(&ada, view.path(), &["status"]).await;

    ok_at(&ada, view.path(), &["discard"]).await;

    let run = at(&ada, view.path(), &["status"]).await;
    assert_eq!(run.code, Some(2), "{}", run.stderr);
    assert!(run.stderr.contains("ch open"), "{}", run.stderr);
    let reopened = Scratch::new();
    open(&ada, &reopened).await;
    assert_eq!(ok_at(&ada, reopened.path(), &["status"]).await, "");
}

#[tokio::test]
async fn refuses_a_view_whose_workspace_closed_without_it() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    let view = Scratch::new();
    open(&ada, &view).await;
    let outside = Scratch::new();
    std::fs::create_dir_all(outside.path()).unwrap();

    // The server holds no workspace, as after an expiry.
    ok_at(&ada, outside.path(), &["discard"]).await;
    std::fs::write(view.join("a.txt"), "one\n").unwrap();
    for arguments in [&["status"][..], &["land"], &["discard"]] {
        let run = at(&ada, view.path(), arguments).await;
        assert_eq!(run.code, Some(2), "{arguments:?}: {}", run.stderr);
        assert!(run.stderr.contains("ch open"), "{}", run.stderr);
    }

    // A reopened name is a new instance, which the old view does not write into.
    let reopened = Scratch::new();
    open(&ada, &reopened).await;
    let run = at(&ada, view.path(), &["status"]).await;
    assert_eq!(run.code, Some(2), "{}", run.stderr);
    assert_eq!(ok_at(&ada, reopened.path(), &["status"]).await, "");
}

#[tokio::test]
async fn needs_a_message_to_land_outside_a_view() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    put(&ada, "default", "a.txt", "one\n").await;
    let run = ada.ch(&["land"]).await;
    assert_eq!(run.code, Some(2), "{}", run.stderr);
    // The control: with a message it lands.
    ada.ok(&["land", "-m", "text"]).await;
}

#[tokio::test]
async fn opens_only_into_an_empty_directory() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    let view = Scratch::new();
    std::fs::create_dir_all(view.path()).unwrap();
    std::fs::write(view.join("other.txt"), "mine\n").unwrap();
    let run = ada.ch(&["open", view.path().to_str().unwrap()]).await;
    assert_eq!(run.code, Some(2), "{}", run.stderr);
    assert_eq!(read(&view, "other.txt"), "mine\n");
    assert!(!view.join(".ch").exists());
}

#[tokio::test]
async fn holds_only_the_prefix_and_leaves_the_rest_of_the_repository_alone() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    base(&ada, &[("src/a.txt", "one\n"), ("docs/b.txt", "doc\n")]).await;

    let view = Scratch::new();
    ok_at(
        &ada,
        view.path().parent().unwrap(),
        &["open", view.path().to_str().unwrap(), "--prefix", "src"],
    )
    .await;
    assert_eq!(read(&view, "src/a.txt"), "one\n");
    assert!(!view.join("docs").exists());

    std::fs::write(view.join("src/a.txt"), "two\n").unwrap();
    std::fs::write(view.join("src/new.txt"), "fresh\n").unwrap();
    let status = ok_at(&ada, view.path(), &["status"]).await;
    assert_eq!(status, "modified src/a.txt\nadded src/new.txt\n");
    ok_at(&ada, view.path(), &["land", "-m", "src only"]).await;

    assert_eq!(ada.ok(&["read", "src/a.txt"]).await, "two\n");
    assert_eq!(ada.ok(&["read", "src/new.txt"]).await, "fresh\n");
    assert_eq!(ada.ok(&["read", "docs/b.txt"]).await, "doc\n");
}

#[tokio::test]
async fn opens_a_repository_without_a_base_and_keeps_the_executable_kind() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    let view = Scratch::new();
    open(&ada, &view).await;
    std::fs::write(view.join("run.sh"), "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(view.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        ok_at(&ada, view.path(), &["status"]).await,
        "added run.sh\n"
    );
    ok_at(&ada, view.path(), &["land", "-m", "script"]).await;

    let other = Scratch::new();
    open(&ada, &other).await;
    assert_eq!(read(&other, "run.sh"), "#!/bin/sh\n");
    let mode = std::fs::metadata(other.join("run.sh"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o111, 0o111);
}

#[tokio::test]
async fn drops_a_recorded_path_a_rule_comes_to_ignore_from_the_workspace() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    base(&ada, &[("a.txt", "one\n")]).await;

    let view = Scratch::new();
    open(&ada, &view).await;
    std::fs::create_dir_all(view.join("out")).unwrap();
    std::fs::write(view.join("out/x"), "built\n").unwrap();
    assert_eq!(ok_at(&ada, view.path(), &["status"]).await, "added out/x\n");

    std::fs::create_dir_all(view.join(".codehub")).unwrap();
    std::fs::write(view.join(".codehub/ignore"), "out/\n").unwrap();
    std::fs::remove_dir_all(view.join("out")).unwrap();
    let status = ok_at(&ada, view.path(), &["status"]).await;
    assert_eq!(status, "added .codehub/ignore\n");

    ok_at(&ada, view.path(), &["land", "-m", "ignore out"]).await;
    let gone = ada.ch(&["read", "out/x"]).await;
    assert_eq!(gone.code, Some(5), "{}", gone.stderr);
    // The control: what the rules do not ignore landed.
    assert_eq!(ada.ok(&["read", ".codehub/ignore"]).await, "out/\n");
}

#[tokio::test]
async fn refuses_to_open_a_view_inside_a_view_and_scans_around_one() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    base(&ada, &[("a.txt", "one\n")]).await;

    let view = Scratch::new();
    open(&ada, &view).await;
    let inner = view.join("sub");
    let run = ada.ch(&["open", inner.to_str().unwrap()]).await;
    assert_eq!(run.code, Some(2), "{}", run.stderr);
    assert!(
        run.stderr.contains(view.path().to_str().unwrap()),
        "{}",
        run.stderr
    );
    assert!(!inner.exists());

    // A directory that holds a view of its own is not part of this one.
    std::fs::create_dir_all(view.join("nested/.ch")).unwrap();
    std::fs::write(view.join("nested/.ch/view.json"), "{}").unwrap();
    std::fs::write(view.join("nested/x.txt"), "other\n").unwrap();
    std::fs::write(view.join("new.txt"), "fresh\n").unwrap();
    assert_eq!(
        ok_at(&ada, view.path(), &["status"]).await,
        "added new.txt\n"
    );
}

#[tokio::test]
async fn keeps_an_edit_a_failed_restore_could_not_write_over() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    base(&ada, &[("d/a.txt", "one\n")]).await;

    let view = Scratch::new();
    open(&ada, &view).await;
    std::fs::write(view.join("d/a.txt"), "two\n").unwrap();
    // `ch` replaces a file by renaming a finished download over it, so the write fails where the
    // file's folder refuses new entries.
    std::fs::set_permissions(view.join("d"), std::fs::Permissions::from_mode(0o555)).unwrap();
    let run = at(&ada, view.path(), &["restore", "d/a.txt"]).await;
    std::fs::set_permissions(view.join("d"), std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_ne!(run.code, Some(0), "{}", run.stderr);
    assert_eq!(read(&view, "d/a.txt"), "two\n");

    // The edit is still the view's, so the next snapshot sends it again.
    assert_eq!(
        ok_at(&ada, view.path(), &["status"]).await,
        "modified d/a.txt\n"
    );
    ok_at(&ada, view.path(), &["land", "-m", "kept"]).await;
    assert_eq!(ada.ok(&["read", "d/a.txt"]).await, "two\n");
}

#[tokio::test]
async fn snapshots_on_land_and_on_diff_without_another_verb_first() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    base(&ada, &[("a.txt", "one\n")]).await;

    let view = Scratch::new();
    open(&ada, &view).await;
    std::fs::write(view.join("a.txt"), "two\n").unwrap();
    let diff = ok_at(&ada, view.path(), &["diff"]).await;
    assert!(diff.contains("+two"), "{diff}");

    std::fs::write(view.join("a.txt"), "three\n").unwrap();
    std::fs::write(view.join("new.txt"), "fresh\n").unwrap();
    ok_at(&ada, view.path(), &["land", "-m", "straight"]).await;
    assert_eq!(ada.ok(&["read", "a.txt"]).await, "three\n");
    assert_eq!(ada.ok(&["read", "new.txt"]).await, "fresh\n");
}

#[tokio::test]
async fn plans_the_view_after_sending_its_edits() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    let checks = server.checks_file(&[("unit", true)]);
    base(
        &ada,
        &[(".codehub/checks.toml", &checks), ("a.txt", "one\n")],
    )
    .await;
    let view = Scratch::new();
    open(&ada, &view).await;

    // The control: with nothing edited, the check's key is known and has no passed run.
    assert_eq!(
        ok_at(&ada, view.path(), &["checks", "plan"]).await,
        "unit blocking run (no passed run)\n  inputs: **\n"
    );

    std::fs::write(view.join("a.txt"), "two\n").unwrap();
    assert_eq!(
        ok_at(&ada, view.path(), &["checks", "plan"]).await,
        "unit blocking run (inputs changed)\n  inputs: **\n"
    );
}

#[tokio::test]
async fn keeps_uploads_in_the_cache_and_leaves_them_when_a_view_file_is_edited() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    base(&ada, &[("a.txt", "one\n")]).await;
    let objects = ada.home().join("ch").join("objects");

    // `put` uploaded the content, so it is cached before any view holds it.
    let view = Scratch::new();
    open(&ada, &view).await;
    std::fs::write(view.join("a.txt"), "edited\n").unwrap();
    let cached: Vec<_> = std::fs::read_dir(&objects)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(cached.len(), 1, "{cached:?}");
    assert_eq!(std::fs::read_to_string(&cached[0]).unwrap(), "one\n");
}

#[tokio::test]
async fn caches_nothing_where_the_bound_is_zero() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    base(&ada, &[("a.txt", "one\n")]).await;
    let objects = ada.home().join("ch").join("objects");
    std::fs::remove_dir_all(&objects).unwrap();

    let view = Scratch::new();
    let mut command = ada.command(&["open", view.path().to_str().unwrap()]);
    command.env("CH_CACHE_MAX_BYTES", "0");
    let output = command.spawn().unwrap().wait_with_output().await.unwrap();
    assert!(output.status.success());
    assert_eq!(read(&view, "a.txt"), "one\n");
    assert!(!objects.exists());
}

#[tokio::test]
async fn lands_a_view_of_the_readable_files_without_deleting_the_rest() {
    let server = serve().await;
    let ada = server.user("ada");
    let org = repository(&ada).await;
    base(&ada, &[("src/a", "a\n"), ("secret/b", "b\n")]).await;
    let bob = server.user("bob");
    server.grant("ada", &org, "bob", "src", Access::Write).await;
    bob.ok(&["use", &format!("{org}/app")]).await;

    let view = Scratch::new();
    open(&bob, &view).await;
    assert_eq!(read(&view, "src/a"), "a\n");
    assert!(!view.join("secret").exists());
    // A deletion of `secret/b` would be listed here, and `bob` could not write it.
    assert_eq!(ok_at(&bob, view.path(), &["status"]).await, "");
    let nothing = at(&bob, view.path(), &["land", "-m", "nothing"]).await;
    assert_eq!(nothing.code, Some(4), "{}", nothing.stderr);
    assert_eq!(nothing.stderr, "ch: the draft changes nothing\n");
    assert!(nothing.stdout.is_empty());

    assert_eq!(ada.ok(&["read", "secret/b"]).await, "b\n");
}
