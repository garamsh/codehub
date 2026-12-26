//! `git clone` and `git fetch` over smart HTTP, protocol versions 0 and 2, against a server in
//! the test's process that answers with `adapter-git`, in both formats; and what is served and
//! acknowledged is only what the served refs reach.

pub mod common;

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use adapter_git::{Served, ServedRef, UploadPackError, Version, upload_pack};
use common::{Repository, TempDir, git, git_format, make_repository, rev_parse, serve, store_of};
use git_object::{ObjectFormat, ObjectName};

const FORMATS: [ObjectFormat; 2] = [ObjectFormat::Sha1, ObjectFormat::Sha256];
const VERSIONS: [(Version, &str); 2] = [(Version::V0, "0"), (Version::V2, "2")];

/// The served refs of the repository in `dir`: `main`, `side` and the tag `v1`, but not
/// `hidden`.
#[cfg(test)]
fn served_refs(dir: &std::path::Path, format: ObjectFormat, main: &str) -> Vec<ServedRef> {
    [
        ("refs/heads/main", main),
        ("refs/heads/side", "side"),
        ("refs/tags/v1", "v1"),
    ]
    .into_iter()
    .map(|(name, revision)| ServedRef {
        name: name.as_bytes().to_vec(),
        target: rev_parse(dir, format, revision),
    })
    .collect()
}

/// The names of every object in the repository at `dir`.
#[cfg(test)]
fn objects_of(dir: &std::path::Path, format: ObjectFormat) -> HashSet<ObjectName> {
    git(
        dir,
        &[
            "cat-file",
            "--batch-all-objects",
            "--batch-check=%(objectname)",
        ],
    )
    .lines()
    .map(|line| ObjectName::from_hex(format, line.as_bytes()).unwrap())
    .collect()
}

/// The names of every object reachable from `main`, `side` and `v1` in the repository at `dir`.
#[cfg(test)]
fn reachable(dir: &std::path::Path, format: ObjectFormat, main: &str) -> HashSet<ObjectName> {
    git(dir, &["rev-list", "--objects", main, "side", "v1"])
        .lines()
        .chain(std::iter::once(git(dir, &["rev-parse", "v1"]).trim()))
        .map(|line| {
            ObjectName::from_hex(format, line.split(' ').next().unwrap().as_bytes()).unwrap()
        })
        .collect()
}

#[test]
fn git_clones_and_fetches_what_is_served_and_nothing_else() {
    for format in FORMATS {
        for (version, setting) in VERSIONS {
            let label = format!("clone-{format}-{setting}");
            let source = TempDir::new(&label);
            make_repository(&source.0, format);
            let repository = Arc::new(Mutex::new(Repository {
                format,
                store: store_of(&source.0, format),
                refs: served_refs(&source.0, format, "main~1"),
                head: b"refs/heads/main".to_vec(),
            }));
            let (address, log) = serve(Arc::clone(&repository));

            let target = TempDir::new(&format!("{label}-clone"));
            git(
                &target.0,
                &[
                    "-c",
                    &format!("protocol.version={setting}"),
                    "clone",
                    "-q",
                    &address,
                    "clone",
                ],
            );
            let clone = target.0.join("clone");
            assert_eq!(
                git(&clone, &["rev-parse", "--show-object-format"]).trim(),
                git_format(format)
            );
            assert_eq!(
                rev_parse(&clone, format, "HEAD"),
                rev_parse(&source.0, format, "main~1")
            );
            assert_eq!(
                rev_parse(&clone, format, "origin/side"),
                rev_parse(&source.0, format, "side")
            );
            assert_eq!(
                rev_parse(&clone, format, "v1"),
                rev_parse(&source.0, format, "v1")
            );
            assert_eq!(
                objects_of(&clone, format),
                reachable(&source.0, format, "main~1"),
                "{label}"
            );
            git(&clone, &["fsck", "--no-dangling"]);
            // The version asked for is the one answered.
            assert!(
                log.lock()
                    .unwrap()
                    .iter()
                    .all(|(_, spoken, _)| *spoken == version)
            );

            // `main` moves on to the merge; a fetch negotiates from what the clone has.
            repository.lock().unwrap().refs = served_refs(&source.0, format, "main");
            log.lock().unwrap().clear();
            git(
                &clone,
                &[
                    "-c",
                    &format!("protocol.version={setting}"),
                    "fetch",
                    "-q",
                    "origin",
                ],
            );
            assert_eq!(
                rev_parse(&clone, format, "origin/main"),
                rev_parse(&source.0, format, "main")
            );
            assert_eq!(
                objects_of(&clone, format),
                reachable(&source.0, format, "main"),
                "{label}"
            );
            git(&clone, &["fsck", "--no-dangling"]);
            let acknowledged = log.lock().unwrap().iter().any(|(path, _, answer)| {
                path.ends_with("git-upload-pack")
                    && answer.windows(4).any(|window| window == b"ACK ")
            });
            assert!(
                acknowledged,
                "{label}: the fetch acknowledged no common commit"
            );
        }
    }
}

#[test]
fn refuses_a_want_that_no_served_ref_reaches() {
    let source = TempDir::new("want");
    let format = ObjectFormat::Sha1;
    make_repository(&source.0, format);
    let store = store_of(&source.0, format);
    let refs = served_refs(&source.0, format, "main");
    let served = Served {
        format,
        refs: &refs,
        head: Some(b"refs/heads/main"),
    };
    let lookup = |name: &ObjectName| Ok::<_, String>(store.get(name).cloned());
    let fetch = |want: ObjectName| {
        let mut body = b"0012command=fetch\n0001".to_vec();
        for line in [format!("want {}\n", want.to_hex()), "done\n".to_owned()] {
            body.extend_from_slice(format!("{:04x}{line}", line.len() + 4).as_bytes());
        }
        body.extend_from_slice(b"0000");
        upload_pack(Version::V2, served, &body, lookup)
    };
    let hidden = rev_parse(&source.0, format, "hidden");
    // The commit is stored, so the refusal is the rule's and not a missing object.
    assert!(store.contains_key(&hidden));
    assert_eq!(fetch(hidden), Err(UploadPackError::NotServed(hidden)));
    // Control: a commit that a served ref reaches, though no ref points at it, is served.
    assert!(fetch(rev_parse(&source.0, format, "main~3")).is_ok());
}

#[test]
fn acknowledges_a_have_only_where_a_served_ref_reaches_it() {
    let source = TempDir::new("have");
    let format = ObjectFormat::Sha1;
    make_repository(&source.0, format);
    let store = store_of(&source.0, format);
    let refs = served_refs(&source.0, format, "main");
    let served = Served {
        format,
        refs: &refs,
        head: Some(b"refs/heads/main"),
    };
    let lookup = |name: &ObjectName| Ok::<_, String>(store.get(name).cloned());
    let negotiate = |have: ObjectName| {
        let mut body = Vec::new();
        body.extend_from_slice(b"0012command=fetch\n0001");
        let want = rev_parse(&source.0, format, "main");
        for line in [
            format!("want {}\n", want.to_hex()),
            format!("have {}\n", have.to_hex()),
        ] {
            body.extend_from_slice(format!("{:04x}{line}", line.len() + 4).as_bytes());
        }
        body.extend_from_slice(b"0000");
        String::from_utf8_lossy(&upload_pack(Version::V2, served, &body, lookup).unwrap())
            .into_owned()
    };
    let hidden = rev_parse(&source.0, format, "hidden");
    assert!(store.contains_key(&hidden));
    let answer = negotiate(hidden);
    assert!(answer.contains("NAK"), "{answer}");
    assert!(!answer.contains(&hidden.to_hex()));
    // Control: a served commit is acknowledged.
    let served_commit = rev_parse(&source.0, format, "main~2");
    let answer = negotiate(served_commit);
    assert!(
        answer.contains(&format!("ACK {}", served_commit.to_hex())),
        "{answer}"
    );
}

/// The pack in the `packfile` section of a version 2 answer: band 1 of the pkt-lines after it.
#[cfg(test)]
fn pack_of(answer: &[u8]) -> Vec<u8> {
    let mut rest = answer;
    let mut pack = Vec::new();
    let mut in_pack = false;
    while rest.len() >= 4 {
        let length = usize::from_str_radix(std::str::from_utf8(&rest[..4]).unwrap(), 16).unwrap();
        if length < 4 {
            rest = &rest[4..];
            continue;
        }
        let data = &rest[4..length];
        if in_pack && data[0] == 1 {
            pack.extend_from_slice(&data[1..]);
        }
        if data == b"packfile\n" {
            in_pack = true;
        }
        rest = &rest[length..];
    }
    pack
}

#[test]
fn sends_a_served_tag_whose_commit_it_sends_when_asked_to_include_tags() {
    let source = TempDir::new("include-tag");
    let format = ObjectFormat::Sha1;
    make_repository(&source.0, format);
    let store = store_of(&source.0, format);
    let refs = served_refs(&source.0, format, "main");
    let served = Served {
        format,
        refs: &refs,
        head: Some(b"refs/heads/main"),
    };
    let lookup = |name: &ObjectName| Ok::<_, String>(store.get(name).cloned());
    let tag = rev_parse(&source.0, format, "v1");
    let sent = |include_tag: bool| {
        let mut body = b"0012command=fetch\n0001".to_vec();
        let want = rev_parse(&source.0, format, "v1^{commit}");
        let mut lines = vec![format!("want {}\n", want.to_hex()), "done\n".to_owned()];
        if include_tag {
            lines.push("include-tag\n".to_owned());
        }
        for line in lines {
            body.extend_from_slice(format!("{:04x}{line}", line.len() + 4).as_bytes());
        }
        body.extend_from_slice(b"0000");
        let answer = upload_pack(Version::V2, served, &body, lookup).unwrap();
        adapter_git::read_pack(format, &pack_of(&answer), |_| None)
            .unwrap()
            .into_iter()
            .map(|entry| entry.name)
            .collect::<HashSet<_>>()
    };
    assert!(sent(true).contains(&tag));
    // Control: the same fetch without the argument leaves the tag out.
    let without = sent(false);
    assert!(!without.contains(&tag));
    assert!(without.contains(&rev_parse(&source.0, format, "v1^{commit}")));
}
