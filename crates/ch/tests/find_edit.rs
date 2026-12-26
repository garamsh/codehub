//! `find` and `edit` (ADR 0062), run as the built `ch` against the HTTP API served in process.

#[cfg(test)]
pub mod common;

use app::domain::store::address::Address;
use app::port::driven::organisation::membership::Access;
use common::{User, put, repository, serve, unique};
use serde_json::{Value, json};

#[cfg(test)]
fn address(content: &str) -> String {
    Address::of(content.as_bytes()).to_string()
}

/// Stages `files` in `default` and lands them, returning the changeset.
#[cfg(test)]
async fn land(user: &User, files: &[(&str, &str)]) -> String {
    for (path, content) in files {
        put(user, "default", path, content).await;
    }
    user.ok(&["land", "-m", "files"]).await.trim().to_owned()
}

#[tokio::test]
async fn finds_the_paths_of_main_by_pattern_and_prefix() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    let head = land(
        &ada,
        &[("a.rs", "a\n"), ("docs/b.md", "b\n"), ("src/c.rs", "c\n")],
    )
    .await;
    // A staged change is not on `main`.
    put(&ada, "default", "d.rs", "d\n").await;

    assert_eq!(ada.ok(&["find"]).await, "a.rs\ndocs/b.md\nsrc/c.rs\n");
    assert_eq!(ada.ok(&["find", "*.rs"]).await, "a.rs\nsrc/c.rs\n");
    assert_eq!(
        ada.ok(&["find", "*.rs", "--prefix", "src"]).await,
        "src/c.rs\n"
    );
    assert_eq!(ada.ok(&["find", "*.none"]).await, "");
    let found: Value = serde_json::from_str(&ada.ok(&["find", "docs", "--json"]).await).unwrap();
    assert_eq!(
        found,
        json!({"changeset": head, "files": [
            {"path": "docs/b.md", "kind": "regular", "content": address("b\n")}
        ]})
    );
}

#[tokio::test]
async fn exits_5_finding_where_main_is_unset_and_2_for_a_negated_pattern() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    let unset = ada.ch(&["find"]).await;
    assert_eq!(unset.code, Some(5), "{}", unset.stderr);
    let negated = ada.ch(&["find", "!a"]).await;
    assert_eq!(negated.code, Some(2), "{}", negated.stderr);
}

#[tokio::test]
async fn edits_a_file_of_the_base_and_then_the_drafts_own_change() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    land(&ada, &[("src/a.txt", "one\ntwo\n")]).await;

    assert_eq!(
        ada.ok(&["edit", "src/a.txt", "--old", "one", "--new", "-1"])
            .await,
        ""
    );
    let second: Value = serde_json::from_str(
        &ada.ok(&["edit", "src/a.txt", "--old", "two", "--new", "2", "--json"])
            .await,
    )
    .unwrap();
    assert_eq!(
        second,
        json!({"path": "src/a.txt", "replacements": 1, "content": address("-1\n2\n")})
    );
    ada.ok(&["land", "-m", "edited"]).await;
    assert_eq!(ada.ok(&["read", "src/a.txt"]).await, "-1\n2\n");
}

#[tokio::test]
async fn refuses_an_edit_that_does_not_name_one_place_and_stages_nothing() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    land(&ada, &[("a.txt", "x x\n")]).await;

    let twice = ada.ch(&["edit", "a.txt", "--old", "x", "--new", "y"]).await;
    assert_eq!(twice.code, Some(1), "{}", twice.stderr);
    let absent = ada.ch(&["edit", "a.txt", "--old", "z", "--new", "y"]).await;
    assert_eq!(absent.code, Some(1), "{}", absent.stderr);
    let no_file = ada.ch(&["edit", "b.txt", "--old", "x", "--new", "y"]).await;
    assert_eq!(no_file.code, Some(5), "{}", no_file.stderr);
    let same = ada.ch(&["edit", "a.txt", "--old", "x", "--new", "x"]).await;
    assert_eq!(same.code, Some(2), "{}", same.stderr);

    // The control: with --all the same text is replaced everywhere, once nothing else was.
    ada.ok(&["edit", "a.txt", "--old", "x", "--new", "y", "--all"])
        .await;
    ada.ok(&["land", "-m", "all"]).await;
    assert_eq!(ada.ok(&["read", "a.txt"]).await, "y y\n");
}

#[tokio::test]
async fn refuses_edit_inside_a_view_with_exit_2() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    land(&ada, &[("a.txt", "x\n")]).await;
    let view = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(unique("edit-view"));
    ada.ok(&["open", view.to_str().unwrap()]).await;

    let mut command = ada.command(&["edit", "a.txt", "--old", "x", "--new", "y"]);
    command.current_dir(&view);
    let output = command.spawn().unwrap().wait_with_output().await.unwrap();
    assert_eq!(output.status.code(), Some(2));
    std::fs::remove_dir_all(&view).unwrap();
}

#[tokio::test]
async fn finds_only_the_paths_the_caller_may_read() {
    let server = serve().await;
    let ada = server.user("ada");
    let org = repository(&ada).await;
    land(&ada, &[("secret/b", "b\n"), ("src/a", "a\n")]).await;
    let bob = server.user("bob");
    server.grant("ada", &org, "bob", "src", Access::Read).await;
    bob.ok(&["use", &format!("{org}/app")]).await;

    assert_eq!(bob.ok(&["find"]).await, "src/a\n");
    assert_eq!(bob.ok(&["find", "b"]).await, "");
    // Control: a caller who may read it finds it.
    assert_eq!(ada.ok(&["find", "b"]).await, "secret/b\n");
}
