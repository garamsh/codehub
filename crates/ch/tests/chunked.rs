//! A file above 8 MiB through the built `ch` against the HTTP API served in process: opened into a
//! view, changed in the middle and landed, with only the chunks that differ uploaded (ADR 0082);
//! and edited by `ch edit`, whose precondition names the chunked file it read (ADR 0103).

#[cfg(test)]
pub mod common;

use std::collections::BTreeSet;
use std::path::PathBuf;

use app::domain::source::address::Address;
use chunking::ChunkList;
use common::{file, repository, serve, unique};

/// `length` bytes of the xorshift64 stream (13, 7, 17), so that the content has boundaries.
#[cfg(test)]
fn pseudo_random(length: usize) -> Vec<u8> {
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    let mut bytes = Vec::with_capacity(length + 8);
    while bytes.len() < length {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        bytes.extend_from_slice(&state.to_le_bytes());
    }
    bytes.truncate(length);
    bytes
}

/// The addresses of the chunks of `bytes`, and of the list that names them.
#[cfg(test)]
fn chunks(bytes: &[u8]) -> (BTreeSet<String>, String) {
    let list = ChunkList::of(bytes).unwrap();
    let chunks = list
        .chunks()
        .iter()
        .map(|chunk| Address::from_digest(chunk.digest).to_string())
        .collect();
    (chunks, Address::of(&list.encode()).to_string())
}

#[tokio::test]
async fn lands_a_change_to_a_large_file_by_uploading_the_chunks_that_differ() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    let mut bytes = pseudo_random(20 * 1024 * 1024);
    let (before, list_before) = chunks(&bytes);
    ada.ok(&["put", "big.bin", &file(&bytes), "--draft", "default"])
        .await;
    ada.ok(&["land", "-m", "base"]).await;
    // The chunks are uploaded, and the list is not: the server writes it once it has named the
    // file (ADR 0126).
    let uploaded: BTreeSet<String> = server.take_uploads().into_iter().collect();
    assert_eq!(uploaded, before);
    assert!(!uploaded.contains(&list_before));
    // The chunks the registration misses are accepted as soon as they are uploaded, so that a file
    // uploaded more slowly than a grant stands is resumed from what was held (ADR 0126).
    let requests = server.take_requests();
    let registered = requests
        .iter()
        .position(|seen| seen == "POST /uploads/files")
        .unwrap();
    assert_eq!(
        requests[registered..registered + 4],
        [
            "POST /uploads/files",
            "POST /uploads",
            "POST /uploads/accept",
            "POST /uploads/files",
        ],
        "{requests:?}"
    );

    let view = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(unique("chunked"));
    ada.ok(&["open", view.to_str().unwrap()]).await;
    assert_eq!(std::fs::read(view.join("big.bin")).unwrap(), bytes);

    let middle = bytes.len() / 2;
    bytes[middle] ^= 0xff;
    std::fs::write(view.join("big.bin"), &bytes).unwrap();
    let (after, list_after) = chunks(&bytes);
    let mut command = ada.command(&["land", "-m", "edit"]);
    command.current_dir(&view);
    let output = command.spawn().unwrap().wait_with_output().await.unwrap();
    assert!(output.status.success(), "{output:?}");

    let expected: BTreeSet<String> = after.difference(&before).cloned().collect();
    assert!(expected.len() < after.len(), "no chunk is shared");
    assert!(!expected.contains(&list_after));
    let uploaded = server.take_uploads();
    assert_eq!(uploaded.len(), expected.len(), "{uploaded:?}");
    assert_eq!(uploaded.into_iter().collect::<BTreeSet<_>>(), expected);
    std::fs::remove_dir_all(view).unwrap();
}

#[tokio::test]
async fn edits_a_large_text_file_of_the_base_and_then_the_drafts_own_change() {
    let server = serve().await;
    let ada = server.user("ada");
    repository(&ada).await;
    let line: String = pseudo_random(48)
        .iter()
        .map(|byte| char::from(b'a' + byte % 26))
        .collect();
    let half = format!("{line}\n").repeat(100_000);
    let text = format!("{half}one\n{half}two\n");
    assert!(text.len() as u64 > chunking::WHOLE_FILE_MAX);
    ada.ok(&[
        "put",
        "big.txt",
        &file(text.as_bytes()),
        "--draft",
        "default",
    ])
    .await;
    ada.ok(&["land", "-m", "base"]).await;

    ada.ok(&["edit", "big.txt", "--old", "one", "--new", "1"])
        .await;
    ada.ok(&["edit", "big.txt", "--old", "two", "--new", "2"])
        .await;
    ada.ok(&["land", "-m", "edited"]).await;
    let read = ada.ok(&["read", "big.txt"]).await;
    assert!(
        read == format!("{half}1\n{half}2\n"),
        "the landed file differs"
    );
}
