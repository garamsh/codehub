//! A landing that merges with what `main` gained keeps what only the landing changed, and stores
//! the merge as chunks where it outgrows one blob (ADR 0082).

pub mod common;

use app::domain::source::address::Address;
use app::domain::source::file::File;
use app::domain::source::path::Component;
use app::domain::source::tree::Entry;
use app::port::driven::source::changeset_log::{ChangesetLog, Ref};
use app::port::driven::source::derived_data::DerivedData;
use app::port::driven::source::object_store::ObjectStore;
use chunking::{ChunkList, WHOLE_FILE_MAX};
use common::Harness;
use test_support::contract::{Deployment, Repo, draft};

#[tokio::test]
async fn a_merged_landing_keeps_the_paths_only_it_changed() {
    let harness = Harness::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let seed = draft("seed");
    repo.stage(&ada, &seed, &[("f", "1\n2\n3\n"), ("kept", "x\n")])
        .await;
    repo.land(&ada, &seed, "seed").await.unwrap();
    let (first, second) = (draft("first"), draft("second"));
    repo.stage(&ada, &first, &[("f", "1\n2\nthree\n")]).await;
    repo.stage(&ada, &second, &[("f", "one\n2\n3\n"), ("new", "n\n")])
        .await;
    repo.land(&ada, &first, "first").await.unwrap();

    repo.land(&ada, &second, "second").await.unwrap();

    assert_eq!(repo.read("f").await.as_deref(), Some("one\n2\nthree\n"));
    assert_eq!(repo.read("new").await.as_deref(), Some("n\n"));
    // Control: a path neither side touched stays.
    assert_eq!(repo.read("kept").await.as_deref(), Some("x\n"));
}

#[tokio::test]
async fn a_merge_above_what_one_blob_holds_is_stored_as_chunks() {
    let harness = Harness::start().await;
    let whole_max = usize::try_from(WHOLE_FILE_MAX).unwrap();
    let merged = merge_of_length(&harness, "above", whole_max + GROWTH).await;

    assert!(merged.file.chunked);
    assert_eq!(merged.bytes, merged.expected);
    // Control: a merge of exactly what one blob holds stays one blob.
    let whole = merge_of_length(&harness, "at", whole_max).await;
    assert!(!whole.file.chunked);
    assert_eq!(whole.bytes, whole.expected);
}

/// How many bytes each side adds to the file the merge test lands.
const GROWTH: usize = 16;

/// What `main` holds at the merged path after a merge, beside what the merge should hold.
struct Merged {
    file: File,
    bytes: Vec<u8>,
    expected: Vec<u8>,
}

/// Lands, in a repository `name` of its own, a text whose first line one draft lengthens and whose
/// last line another lengthens, each by [`GROWTH`] bytes, so that the merge is `length` bytes long
/// and each side `GROWTH` bytes shorter.
#[cfg(test)]
async fn merge_of_length(harness: &Harness, name: &str, length: usize) -> Merged {
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, name).await;
    let (head, tail) = ("first\n", "last\n");
    let middle = filler(length - 2 * GROWTH - head.len() - tail.len());
    let longer =
        |line: &str, by: char| format!("{}{}\n", line.trim_end(), by.to_string().repeat(GROWTH));
    let (long_head, long_tail) = (longer(head, 'x'), longer(tail, 'y'));
    let seed = draft("seed");
    repo.stage(&ada, &seed, &[("f", &format!("{head}{middle}{tail}"))])
        .await;
    repo.land(&ada, &seed, "seed").await.unwrap();
    let (first, second) = (draft("first"), draft("second"));
    repo.stage(
        &ada,
        &first,
        &[("f", &format!("{long_head}{middle}{tail}"))],
    )
    .await;
    repo.stage(
        &ada,
        &second,
        &[("f", &format!("{head}{middle}{long_tail}"))],
    )
    .await;
    repo.land(&ada, &first, "first").await.unwrap();

    repo.land(&ada, &second, "second").await.unwrap();

    let expected = format!("{long_head}{middle}{long_tail}").into_bytes();
    assert_eq!(expected.len(), length);
    let file = file_on_main(&repo, "f").await;
    let bytes = content(&repo, &file).await;
    Merged {
        file,
        bytes,
        expected,
    }
}

/// `length` bytes of text lines.
fn filler(length: usize) -> String {
    let line = format!("{}\n", "f".repeat(1023));
    let mut text = line.repeat(length / line.len());
    let rest = length % line.len();
    if rest > 0 {
        text.push_str(&"g".repeat(rest - 1));
        text.push('\n');
    }
    text
}

/// The file at the top-level path `name` of `main`'s tree.
#[cfg(test)]
async fn file_on_main(repo: &Repo<'_, Harness>, name: &str) -> File {
    let derived = repo.harness.derived();
    let main = repo
        .harness
        .log()
        .read_ref(repo.id, Ref::Main)
        .await
        .unwrap()
        .unwrap();
    let root = derived.root(repo.id, main).await.unwrap();
    let tree = derived.tree(repo.id, root).await.unwrap();
    match tree
        .entries
        .get(&Component::new(name.as_bytes().to_vec()).unwrap())
    {
        Some(Entry::File(file)) => *file,
        Some(Entry::Directory(_)) | None => panic!("no file {name} on main"),
    }
}

/// The bytes `file` holds, its chunks joined where it is chunked.
#[cfg(test)]
async fn content(repo: &Repo<'_, Harness>, file: &File) -> Vec<u8> {
    let objects = repo.harness.objects();
    let stored = objects.get(repo.id, file.content).await.unwrap();
    if !file.chunked {
        return stored;
    }
    let mut bytes = Vec::new();
    for chunk in ChunkList::decode(&stored).unwrap().chunks() {
        let address = Address::from_digest(chunk.digest);
        bytes.extend(objects.get(repo.id, address).await.unwrap());
    }
    bytes
}
