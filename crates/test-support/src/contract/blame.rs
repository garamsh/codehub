//! Reading a file's blame.

use std::sync::Arc;

use crate::contract::merged::{append, merged};
use crate::contract::recorded_derived::RecordedDerived;
use crate::contract::{Deployment, draft};
use app::domain::store::address::Address;
use app::port::driving::workspaces::source_control::{FileBlame, SourceControl};
use app::use_case::workspaces::source_control::{SourceControlAdapters, SourceControlService};

/// The changeset of each line of a text file's blame.
fn changesets(blame: &FileBlame) -> Vec<Address> {
    match blame {
        FileBlame::Lines(lines) => lines.iter().map(|line| line.changeset).collect(),
        FileBlame::Binary => panic!("blamed as binary"),
    }
}

/// The blame of a linear history names, per line, the changeset that introduced it.
pub async fn a_blame_of_a_linear_history_names_each_lines_changeset<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let mut landed = Vec::new();
    for (message, content) in [("1", "a\nb\nc\n"), ("2", "a\nB\nc\n"), ("3", "z\na\nB\n")] {
        let draft = draft(message);
        repo.stage(&ada, &draft, &[("f", content)]).await;
        landed.push(repo.land(&ada, &draft, message).await.unwrap());
    }

    let blame = harness
        .source_control()
        .blame(&ada, repo.id, landed[2], &"f".parse().unwrap())
        .await
        .unwrap();

    assert_eq!(changesets(&blame), [landed[2], landed[0], landed[1]]);
}

/// The blame of a merge takes the lines its second parent introduced from that parent's side.
pub async fn a_blame_of_a_merge_takes_lines_from_its_second_parent<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let history = merged(&repo, 20, 30).await;

    let blame = harness
        .source_control()
        .blame(&ada, repo.id, history.merge, &"f".parse().unwrap())
        .await
        .unwrap();

    assert_eq!(
        changesets(&blame),
        [history.left, history.base, history.right, history.merge]
    );
    let FileBlame::Lines(lines) = blame else {
        panic!("blamed as binary");
    };
    assert_eq!(lines[2].author, "right");
    assert_eq!(lines[2].timestamp, 30);
}

/// A binary file is answered as binary.
pub async fn a_blame_of_a_binary_file_answers_binary<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let text = append(&repo, &[], "ada", 1, &[("f", "ab\n")]).await;
    let binary = append(&repo, &[text], "ada", 2, &[("f", "a\0b\n")]).await;
    let path = "f".parse().unwrap();
    let source_control = harness.source_control();

    assert_eq!(
        source_control.blame(&ada, repo.id, binary, &path).await,
        Ok(FileBlame::Binary)
    );
    // Control: the version before it is text and has lines.
    let before = source_control
        .blame(&ada, repo.id, text, &path)
        .await
        .unwrap();
    assert_eq!(changesets(&before), [text]);
}

/// A second blame query stores no blame it did not have to compute.
pub async fn a_second_blame_query_computes_nothing_new<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let history = merged(&repo, 20, 30).await;
    let recorded = Arc::new(RecordedDerived::new(harness.derived().clone()));
    let assembly = harness.assembly();
    let source_control = SourceControlService::new(
        SourceControlAdapters {
            objects: assembly.objects,
            incoming: assembly.incoming,
            holds: assembly.holds,
            log: assembly.log,
            derived: recorded.clone(),
            commits: assembly.commits,
            landings: assembly.landings,
            drafts: assembly.drafts,
            cache_refs: assembly.cache_refs,
            queue: assembly.queue,
            releases: assembly.releases,
            directory: assembly.directory,
            authorisation: assembly.authorisation,
            definitions: assembly.definitions.clone(),
        },
        assembly.max_upload_size,
    );
    let path = "f".parse().unwrap();

    let first = source_control
        .blame(&ada, repo.id, history.merge, &path)
        .await
        .unwrap();
    // One blame for each of the four versions.
    let computed = recorded.blames_put.lock().unwrap().len();
    assert_eq!(computed, 4);
    let second = source_control
        .blame(&ada, repo.id, history.merge, &path)
        .await
        .unwrap();

    assert_eq!(second, first);
    assert_eq!(recorded.blames_put.lock().unwrap().len(), computed);
}
