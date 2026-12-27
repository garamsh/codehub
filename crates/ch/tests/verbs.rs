//! The verbs of `ch`, run as the built binary against the HTTP API served in process.

#[cfg(test)]
pub mod common;

use std::os::unix::fs::PermissionsExt;

use app::domain::store::address::Address;
use common::{User, env, file, put, repository, serve, serve_with_public_keys, unique};
use serde_json::{Value, json};

#[cfg(test)]
fn address(content: &str) -> String {
    Address::of(content.as_bytes()).to_string()
}

#[tokio::test]
async fn stages_lands_reads_and_logs_a_file() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;

    put(&ada, "default", "src/a.txt", "one\n").await;
    let first = ada.ok(&["land", "-m", "first"]).await.trim().to_owned();
    put(&ada, "default", "src/a.txt", "two\n").await;
    let second = ada
        .ok(&["land", "--message", "second"])
        .await
        .trim()
        .to_owned();
    assert_ne!(first, second);
    assert!(first.parse::<Address>().is_ok(), "{first}");

    assert_eq!(ada.ok(&["read", "src/a.txt"]).await, "two\n");
    let log = ada.ok(&["log", "src/a.txt"]).await;
    let expected = format!(
        "{second} {} second\n{first} {} first\n",
        address("two\n"),
        address("one\n")
    );
    assert_eq!(log, expected);
}

#[tokio::test]
async fn puts_and_reads_a_file_through_grants_signed_with_keys_that_only_get_and_put_uploads() {
    let server = serve_with_public_keys().await;
    let ada = server.user("ada");
    let org = repository(&ada).await;

    put(&ada, "default", "src/a.txt", "one\n").await;
    ada.ok(&["land", "-m", "first"]).await;
    assert_eq!(server.take_uploads(), [address("one\n")]);
    // A cache of its own, so that the read downloads the file.
    let reader = server.user_with_token(&server.token("ada"));
    reader.ok(&["use", &format!("{org}/app")]).await;
    assert_eq!(reader.ok(&["read", "src/a.txt"]).await, "one\n");

    // The grants were signed with the public keys.
    let file: Value = reqwest::Client::new()
        .get(format!(
            "{}/v1/orgs/{org}/repos/app/files/src/a.txt",
            server.url()
        ))
        .bearer_auth(server.token("ada"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let url = file["download"]["url"].as_str().unwrap();
    let credential = format!(
        "X-Amz-Credential={}%2F",
        env("CODEHUB_TEST_S3_PUBLIC_ACCESS_KEY")
    );
    assert!(url.contains(&credential), "{url}");
}

#[tokio::test]
async fn prints_the_first_line_of_the_landing_message_in_the_log() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    put(&ada, "default", "a.txt", "one\n").await;
    let landed = ada
        .ok(&["land", "-m", "subject line\n\nthe body"])
        .await
        .trim()
        .to_owned();

    let log = ada.ok(&["log", "a.txt"]).await;
    assert_eq!(log, format!("{landed} {} subject line\n", address("one\n")));
}

#[tokio::test]
async fn blames_each_line_on_the_landing_that_introduced_it() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    put(&ada, "default", "a.txt", "one\n").await;
    let first = ada.ok(&["land", "-m", "first"]).await.trim().to_owned();
    put(&ada, "default", "a.txt", "one\ntwo\n").await;
    let second = ada.ok(&["land", "-m", "second"]).await.trim().to_owned();

    let blame: Value = serde_json::from_str(&ada.ok(&["blame", "a.txt", "--json"]).await).unwrap();
    let changesets: Vec<&Value> = blame["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| &line["changeset"])
        .collect();
    assert_eq!(changesets, [&json!(first), &json!(second)]);
    let text = ada.ok(&["blame", "a.txt", "--at", &first]).await;
    assert!(text.starts_with(&format!("1 {first} ")), "{text}");
    assert_eq!(text.lines().count(), 1, "{text}");
    // A history with no merge lists the same either way.
    assert_eq!(
        ada.ok(&["log", "a.txt", "--first-parent"]).await,
        ada.ok(&["log", "a.txt"]).await
    );
}

#[tokio::test]
async fn stages_a_deletion_and_reads_nothing_after_it_lands() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    put(&ada, "default", "a.txt", "one\n").await;
    ada.ok(&["land", "-m", "add"]).await;
    assert_eq!(ada.ok(&["read", "a.txt"]).await, "one\n");

    ada.ok(&["put", "--delete", "a.txt"]).await;
    ada.ok(&["land", "-m", "delete"]).await;
    let gone = ada.ch(&["read", "a.txt"]).await;
    assert_eq!(gone.code, Some(5), "{}", gone.stderr);
}

#[tokio::test]
async fn names_the_path_of_a_conflicting_landing_and_exits_4() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    put(&ada, "base", "a.txt", "one\n").await;
    ada.ok(&["land", "-m", "base", "--draft", "base"]).await;

    // Both drafts start from the same head; one edits a.txt, the other a.txt and b.txt.
    put(&ada, "x", "a.txt", "two\n").await;
    put(&ada, "y", "a.txt", "three\n").await;
    put(&ada, "y", "b.txt", "other\n").await;
    ada.ok(&["land", "-m", "x", "--draft", "x"]).await;

    let conflict = ada.ch(&["land", "-m", "y", "--draft", "y"]).await;
    assert_eq!(conflict.code, Some(4), "{}", conflict.stderr);
    assert!(conflict.stderr.lines().any(|line| line == "a.txt"));
    assert!(!conflict.stderr.contains("b.txt"));
    assert!(conflict.stdout.is_empty());

    // The control: a draft on a path the head did not change lands.
    put(&ada, "z", "c.txt", "fresh\n").await;
    ada.ok(&["land", "-m", "z", "--draft", "z"]).await;
}

#[tokio::test]
async fn gives_a_member_the_run_grant_for_the_whole_repository() {
    let server = serve().await;
    let bob_id = server.principal_id("bob").await;
    let ada = server.user("ada");
    repository(&ada).await;
    ada.ok(&["member", "add", &bob_id, "--run"]).await;
    // The control: the same grant given again is not an error, and removing the member takes it.
    ada.ok(&["member", "add", &bob_id, "--run"]).await;
    ada.ok(&["member", "remove", &bob_id]).await;
}

#[tokio::test]
async fn gives_a_member_the_image_grants_for_the_whole_repository() {
    let server = serve().await;
    let bob_id = server.principal_id("bob").await;
    let ada = server.user("ada");
    repository(&ada).await;
    ada.ok(&["member", "add", &bob_id, "--image-pull", "--image-push"])
        .await;
    // The control: the grants given again are not an error, and removing the member takes them.
    ada.ok(&["member", "add", &bob_id, "--image-pull"]).await;
    ada.ok(&["member", "remove", &bob_id]).await;
}

#[tokio::test]
async fn names_the_path_of_a_landing_the_caller_may_no_longer_write_and_exits_4() {
    let server = serve().await;
    let bob_id = server.principal_id("bob").await;
    let ada = server.user("ada");
    let bob = server.user("bob");
    let org = repository(&ada).await;
    ada.ok(&["member", "add", &bob_id, "--write", ""]).await;
    bob.ok(&["use", &format!("{org}/app")]).await;

    // bob stages under docs and src while he may write everywhere, then may write src only.
    put(&bob, "work", "docs/x.txt", "x\n").await;
    put(&bob, "work", "src/y.txt", "y\n").await;
    put(&bob, "safe", "src/z.txt", "z\n").await;
    ada.ok(&["member", "remove", &bob_id, "--write", ""]).await;
    ada.ok(&["member", "add", &bob_id, "--write", "src"]).await;

    let denied = bob.ch(&["land", "-m", "work", "--draft", "work"]).await;
    assert_eq!(denied.code, Some(4), "{}", denied.stderr);
    assert!(denied.stderr.lines().any(|line| line == "docs/x.txt"));
    assert!(!denied.stderr.contains("src/y.txt"));

    // The control: a draft inside what he may still write lands.
    bob.ok(&["land", "-m", "safe", "--draft", "safe"]).await;
}

#[tokio::test]
async fn lets_a_member_with_a_write_grant_land_until_the_member_is_removed() {
    let server = serve().await;
    let bob_id = server.principal_id("bob").await;
    let ada = server.user("ada");
    let bob = server.user("bob");
    let org = repository(&ada).await;
    bob.ok(&["use", &format!("{org}/app")]).await;

    // Before `member add`, the repository is not bob's to see.
    let before = bob
        .ch(&["put", "src/x.txt", &file(b"x\n"), "--draft", "d"])
        .await;
    assert_eq!(before.code, Some(5), "{}", before.stderr);

    // The issuer defaults to the one in ada's token, which is bob's too.
    ada.ok(&["member", "add", &bob_id, "--write", "src"]).await;
    put(&bob, "d", "src/x.txt", "x\n").await;
    bob.ok(&["land", "-m", "bob lands", "--draft", "d"]).await;
    assert_eq!(bob.ok(&["read", "src/x.txt"]).await, "x\n");

    // A path outside the grant is refused, naming it.
    let outside = bob
        .ch(&["put", "docs/y.txt", &file(b"y\n"), "--draft", "e"])
        .await;
    assert_eq!(outside.code, Some(5), "{}", outside.stderr);
    assert!(outside.stderr.lines().any(|line| line == "docs/y.txt"));

    ada.ok(&["member", "remove", &bob_id]).await;
    let after = bob.ch(&["read", "src/x.txt"]).await;
    assert_eq!(after.code, Some(5), "{}", after.stderr);
}

#[tokio::test]
async fn prints_json_for_land_read_log_and_create() {
    let server = serve().await;
    let ada = server.user("ada");
    let org = unique("org");
    let created: Value =
        serde_json::from_str(&ada.ok(&["--json", "org", "create", &org]).await).unwrap();
    assert_eq!(created, json!({"name": org}));
    ada.ok(&["repo", "create", &format!("{org}/app"), "--json"])
        .await;
    ada.ok(&["use", &format!("{org}/app")]).await;

    ada.ok(&["put", "tool.sh", &file(b"#!/bin/sh\n"), "--executable"])
        .await;
    let landed: Value =
        serde_json::from_str(&ada.ok(&["land", "-m", "tool", "--json"]).await).unwrap();
    let changeset = landed["changeset"].as_str().unwrap().to_owned();
    assert!(changeset.parse::<Address>().is_ok(), "{changeset}");

    let read: Value = serde_json::from_str(&ada.ok(&["read", "tool.sh", "--json"]).await).unwrap();
    assert_eq!(
        read,
        json!({"path": "tool.sh", "kind": "executable", "content": "#!/bin/sh\n"})
    );

    let log: Value = serde_json::from_str(&ada.ok(&["log", "tool.sh", "--json"]).await).unwrap();
    // The landing's time is the server's clock.
    assert!(log[0]["timestamp"].as_i64().is_some_and(|time| time > 0));
    assert_eq!(
        log,
        json!([{
            "changeset": changeset,
            "path": "tool.sh",
            "kind": "executable",
            "chunked": false,
            "content": address("#!/bin/sh\n"),
            "previous": [],
            "author": "https://id.test ada",
            "timestamp": log[0]["timestamp"],
            "message": "tool",
        }])
    );
}

#[tokio::test]
async fn reads_bytes_that_are_not_utf8_as_base64_in_json_and_raw_otherwise() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    let bytes = [0xff, 0xfe, 0x00];
    ada.ok(&["put", "blob.bin", &file(&bytes)]).await;
    ada.ok(&["land", "-m", "blob"]).await;

    let read: Value = serde_json::from_str(&ada.ok(&["read", "blob.bin", "--json"]).await).unwrap();
    assert_eq!(
        read,
        json!({"path": "blob.bin", "kind": "regular", "content_base64": "//4A"})
    );
    let raw = ada.ch(&["read", "blob.bin"]).await;
    assert_eq!(raw.stdout, bytes);
}

#[tokio::test]
async fn exits_3_without_a_token_and_when_the_server_refuses_it() {
    let server = serve().await;

    let nobody = User::logged_out();
    let missing = nobody.ch(&["org", "create", &unique("org")]).await;
    assert_eq!(missing.code, Some(3), "{}", missing.stderr);
    assert!(missing.stderr.contains("ch login"));

    let stale = server.user_with_token("not-a-credential");
    let refused = stale.ch(&["org", "create", &unique("org")]).await;
    assert_eq!(refused.code, Some(3), "{}", refused.stderr);

    // The control: a credential the server knows makes the same request succeed.
    let ada = server.user("ada");
    ada.ok(&["org", "create", &unique("org")]).await;
}

#[tokio::test]
async fn prints_a_repositorys_identity_to_a_reader_and_hides_it_from_others() {
    let server = serve().await;
    let ada = server.user("ada");
    let bob = server.user("bob");
    let org = unique("org");
    let repo = format!("{org}/app");
    ada.ok(&["org", "create", &org]).await;
    let created = ada.ok(&["repo", "create", &repo]).await;
    let id = created
        .strip_prefix(&format!("created repository {repo}, id "))
        .and_then(|rest| rest.strip_suffix('\n'))
        .unwrap_or_else(|| panic!("{created}"));
    assert!(id.parse::<u64>().is_ok(), "{created}");

    assert_eq!(
        ada.ok(&["repo", "show", &repo]).await,
        format!("repository {repo}, id {id}\n")
    );
    let shown: Value =
        serde_json::from_str(&ada.ok(&["repo", "show", &repo, "--json"]).await).unwrap();
    assert_eq!(
        shown,
        json!({"name": "app", "id": id.parse::<u64>().unwrap()})
    );
    // A principal with no read finds it as it finds a repository that does not exist.
    let hidden = bob.ch(&["repo", "show", &repo]).await;
    let missing = bob.ch(&["repo", "show", &format!("{org}/ghost")]).await;
    assert_eq!(hidden.code, Some(5), "{}", hidden.stderr);
    assert_eq!(missing.code, Some(5), "{}", missing.stderr);
}

#[tokio::test]
async fn lists_every_repository_a_reader_may_read_across_pages() {
    let server = serve().await;
    let ada = server.user("ada");
    let bob = server.user("bob");
    let org = unique("org");
    ada.ok(&["org", "create", &org]).await;
    ada.ok(&["repo", "create", &format!("{org}/app")]).await;
    let more: Vec<String> = (0..120).map(|index| format!("r{index:03}")).collect();
    server.create_repositories(&org, &more).await;

    let listed = ada.ok(&["repo", "list", &org]).await;
    let json: Value =
        serde_json::from_str(&ada.ok(&["repo", "list", &org, "--json"]).await).unwrap();
    let hidden = bob.ok(&["repo", "list", &org]).await;

    let lines: Vec<&str> = listed.lines().collect();
    assert_eq!(lines.len(), 121, "{listed}");
    let first: Vec<&str> = lines.first().unwrap().split(' ').collect();
    assert_eq!(first.first().copied(), Some(format!("{org}/app").as_str()));
    assert_eq!(first.get(2..), Some(["private", "-"].as_slice()));
    assert!(lines.last().unwrap().starts_with(&format!("{org}/r119 ")));
    let names: Vec<&str> = json
        .as_array()
        .unwrap()
        .iter()
        .map(|repository| repository["name"].as_str().unwrap())
        .collect();
    assert_eq!(names.len(), 121);
    assert_eq!(names.get(1), Some(&"r000"));
    assert_eq!(hidden, "");
}

#[tokio::test]
async fn deletes_and_undeletes_a_repository_and_an_organisation() {
    let server = serve().await;
    let ada = server.user("ada");
    let org = unique("org");
    let repo = format!("{org}/app");
    ada.ok(&["org", "create", &org]).await;
    ada.ok(&["repo", "create", &repo]).await;

    let deleted: Value =
        serde_json::from_str(&ada.ok(&["repo", "delete", &repo, "--json"]).await).unwrap();
    assert!(deleted["purge_at"].is_string(), "{deleted}");
    let gone = ada.ch(&["repo", "delete", &repo]).await;
    assert_eq!(gone.code, Some(5), "{}", gone.stderr);
    let held = ada.ch(&["repo", "create", &repo]).await;
    assert_eq!(held.code, Some(1), "{}", held.stderr);
    assert!(held.stderr.contains("purge"), "{}", held.stderr);
    ada.ok(&["repo", "undelete", &repo]).await;

    ada.ok(&["org", "delete", &org]).await;
    let held = ada.ch(&["org", "create", &org]).await;
    assert_eq!(held.code, Some(1), "{}", held.stderr);
    ada.ok(&["org", "undelete", &org]).await;
    ada.ok(&["repo", "delete", &repo]).await;
}

#[tokio::test]
async fn keeps_the_state_private_and_to_three_items() {
    let server = serve().await;
    let ada = server.user("ada");
    ada.ok(&["use", "acme/app"]).await;

    let file = ada.state_file();
    let mode =
        |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&file), 0o600);
    let state: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let token = state["token"].as_str().unwrap();
    assert_eq!(
        state,
        json!({"server": server.url(), "token": token, "repository": "acme/app"})
    );
}

#[tokio::test]
async fn asks_for_a_selected_repository_before_acting_on_one() {
    let server = serve().await;
    let ada = server.user("ada");
    let run = ada.ch(&["put", "a.txt", &file(b"x\n")]).await;
    assert_eq!(run.code, Some(1), "{}", run.stderr);
    assert!(run.stderr.contains("ch use"));
}

#[tokio::test]
async fn says_what_of_a_landing_changes_nothing_and_exits_4() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    put(&ada, "default", "a.txt", "one\n").await;
    ada.ok(&["land", "-m", "add"]).await;

    // A file put and deleted again, which `main` never had.
    put(&ada, "never", "b.txt", "new\n").await;
    ada.ok(&["put", "--delete", "b.txt", "--draft", "never"])
        .await;
    let never = ada.ch(&["land", "-m", "never", "--draft", "never"]).await;
    assert_eq!(never.code, Some(4), "{}", never.stderr);
    assert_eq!(never.stderr, "ch: the draft changes nothing\n");

    // Two drafts of one change: the later finds it on `main`.
    put(&ada, "first", "a.txt", "two\n").await;
    put(&ada, "late", "a.txt", "two\n").await;
    ada.ok(&["land", "-m", "first", "--draft", "first"]).await;
    let late = ada.ch(&["land", "-m", "late", "--draft", "late"]).await;
    assert_eq!(late.code, Some(4), "{}", late.stderr);
    assert_eq!(late.stderr, "ch: main already has these changes\n");
    assert!(late.stdout.is_empty());
}
