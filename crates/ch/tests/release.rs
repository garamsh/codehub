//! `ch release` and `ch refs`, run as the built binary against the HTTP API served in process.

#[cfg(test)]
pub mod common;

use common::{Server, User, put, repository, serve};

/// A repository of `ada` with two landings, both passed, so that `last-green` is the second.
/// Returns both changesets.
#[cfg(test)]
async fn two_green(server: &Server, ada: &User) -> (String, String) {
    repository(ada).await;
    let runner_id = server.principal_id("runner").await;
    ada.ok(&["runner", "register", &runner_id]).await;
    let runner = server.token("runner");
    let mut landed = Vec::new();
    // Each landing defines its own check, so each queues a job to pass.
    for (content, check) in [("one\n", "first"), ("two\n", "second")] {
        put(ada, "default", "a.txt", content).await;
        let checks = server.checks_file(&[(check, true)]);
        put(ada, "default", ".codehub/checks.toml", &checks).await;
        landed.push(ada.ok(&["land", "-m", content]).await.trim().to_owned());
        server.finish_job(&runner, "passed", Some(0)).await;
    }
    (landed.remove(0), landed.remove(0))
}

#[tokio::test]
async fn creates_moves_and_deletes_a_release_ref() {
    let server = serve().await;
    let ada = server.user("ada");
    let (first, second) = two_green(&server, &ada).await;

    assert_eq!(
        ada.ok(&["release", "app/v1", &first]).await,
        format!("release/app/v1 {first}\n")
    );
    // With no changeset the ref moves to last-green.
    assert_eq!(
        ada.ok(&["release", "app/v1"]).await,
        format!("release/app/v1 {second}\n")
    );
    let listed = ada.ok(&["refs"]).await;
    assert!(
        listed.contains(&format!("release/app/v1 {second}\n")),
        "{listed}"
    );
    assert!(listed.contains(&format!("main {second}\n")), "{listed}");
    assert!(
        listed.contains(&format!("last-green {second}\n")),
        "{listed}"
    );

    ada.ok(&["release", "app/v1", "--delete"]).await;
    let listed = ada.ok(&["refs"]).await;
    assert!(!listed.contains("release/"), "{listed}");
}

#[tokio::test]
async fn refuses_to_move_a_release_ref_back() {
    let server = serve().await;
    let ada = server.user("ada");
    let (first, second) = two_green(&server, &ada).await;
    ada.ok(&["release", "v1", &second]).await;

    let run = ada.ch(&["release", "v1", &first]).await;

    assert_ne!(run.code, Some(0), "{}", run.out());
    let listed = ada.ok(&["refs"]).await;
    assert!(
        listed.contains(&format!("release/v1 {second}\n")),
        "{listed}"
    );
}
