//! Packs Git wrote are read, and Git takes the packs this crate writes, in both formats.

pub mod common;

use std::collections::HashSet;

use adapter_git::{PackError, read_pack, write_pack};
use common::{TempDir, git, git_bytes, git_format, make_repository, store_of};
use git_object::{ObjectFormat, ObjectName};

const FORMATS: [ObjectFormat; 2] = [ObjectFormat::Sha1, ObjectFormat::Sha256];

/// How many entries `git verify-pack -v` reports as deltas in the pack at `path`.
#[cfg(test)]
fn deltas(dir: &std::path::Path, path: &str) -> usize {
    git(dir, &["verify-pack", "-v", path])
        .lines()
        .filter(|line| line.split_whitespace().count() == 7)
        .count()
}

#[test]
fn reads_every_object_of_a_pack_git_wrote_with_deltas() {
    for format in FORMATS {
        let repository = TempDir::new(&format!("read-{format}"));
        make_repository(&repository.0, format);
        let store = store_of(&repository.0, format);
        let objects = git(&repository.0, &["rev-list", "--objects", "--all"]);
        let pack = git_bytes(
            &repository.0,
            &["pack-objects", "--stdout"],
            objects.as_bytes(),
        );
        // The setup holds deltas, or the test reads only whole entries.
        std::fs::write(repository.0.join("all.pack"), &pack).unwrap();
        git_bytes(&repository.0, &["index-pack", "all.pack"], &[]);
        assert!(deltas(&repository.0, "all.pack") > 0, "{format}");

        let packed = read_pack(format, &pack, |_| None).unwrap();
        let read: HashSet<ObjectName> = packed.iter().map(|entry| entry.name).collect();
        let stored: HashSet<ObjectName> = store.keys().copied().collect();
        assert_eq!(read, stored, "{format}");
        for entry in &packed {
            assert_eq!(&entry.object, &store[&entry.name], "{format}");
        }
    }
}

#[test]
fn reads_a_thin_pack_with_its_bases_given_and_refuses_it_without() {
    for format in FORMATS {
        let repository = TempDir::new(&format!("thin-{format}"));
        make_repository(&repository.0, format);
        let store = store_of(&repository.0, format);
        let pack = git_bytes(
            &repository.0,
            &["pack-objects", "--revs", "--thin", "--stdout"],
            b"main~2\n^main~4\n",
        );
        let base = |name: &ObjectName| {
            store
                .get(name)
                .map(|object| (object.kind(), object.to_bytes().into_owned()))
        };
        let packed = read_pack(format, &pack, base).unwrap();
        let wanted: HashSet<ObjectName> =
            git(&repository.0, &["rev-list", "--objects", "main~4..main~2"])
                .lines()
                .map(|line| {
                    ObjectName::from_hex(format, line.split(' ').next().unwrap().as_bytes())
                        .unwrap()
                })
                .collect();
        let read: HashSet<ObjectName> = packed.iter().map(|entry| entry.name).collect();
        assert_eq!(read, wanted, "{format}");
        // Without its bases the same pack is refused, so it was thin.
        assert!(matches!(
            read_pack(format, &pack, |_| None),
            Err(PackError::MissingBase(Some(_)))
        ));
    }
}

#[test]
fn git_indexes_a_pack_written_here_and_finds_every_object_in_it() {
    for format in FORMATS {
        let repository = TempDir::new(&format!("write-{format}"));
        make_repository(&repository.0, format);
        let store = store_of(&repository.0, format);
        let pack = write_pack(format, store.values()).unwrap();
        // Read back here first, then by Git in an empty repository of the same format.
        let read: HashSet<ObjectName> = read_pack(format, &pack, |_| None)
            .unwrap()
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        assert_eq!(read.len(), store.len());

        let empty = TempDir::new(&format!("write-empty-{format}"));
        git(
            &empty.0,
            &[
                "init",
                "-q",
                "--bare",
                "--object-format",
                git_format(format),
            ],
        );
        git_bytes(&empty.0, &["index-pack", "--stdin", "--strict"], &pack);
        let found: HashSet<ObjectName> = git(
            &empty.0,
            &[
                "cat-file",
                "--batch-all-objects",
                "--batch-check=%(objectname)",
            ],
        )
        .lines()
        .map(|line| ObjectName::from_hex(format, line.as_bytes()).unwrap())
        .collect();
        let stored: HashSet<ObjectName> = store.keys().copied().collect();
        assert_eq!(found, stored, "{format}");
    }
}

#[test]
fn refuses_a_pack_whose_checksum_or_entries_do_not_match() {
    let repository = TempDir::new("refuse");
    make_repository(&repository.0, ObjectFormat::Sha1);
    let store = store_of(&repository.0, ObjectFormat::Sha1);
    let pack = write_pack(ObjectFormat::Sha1, store.values()).unwrap();
    // Control: the pack as written is read.
    assert!(read_pack(ObjectFormat::Sha1, &pack, |_| None).is_ok());

    let mut flipped = pack.clone();
    let last = flipped.len() - 1;
    flipped[last] ^= 1;
    assert_eq!(
        read_pack(ObjectFormat::Sha1, &flipped, |_| None),
        Err(PackError::Checksum)
    );

    // A pack of another format has another checksum length and is refused.
    assert!(read_pack(ObjectFormat::Sha256, &pack, |_| None).is_err());

    // A byte changed inside the first entry's data, with the checksum written again.
    let mut changed = pack[..pack.len() - 20].to_vec();
    changed[14] ^= 0xff;
    let trailer = {
        let mut hasher = sha1_checked::Sha1::new();
        sha1_checked::Digest::update(&mut hasher, &changed);
        hasher.try_finalize().hash().to_vec()
    };
    changed.extend_from_slice(&trailer);
    assert!(matches!(
        read_pack(ObjectFormat::Sha1, &changed, |_| None),
        Err(PackError::Inflate(12))
    ));
}
