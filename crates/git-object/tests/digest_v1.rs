//! The test vector of ADR 0112, §Integrity digests: each object's Git name, the SHA-256 of its
//! bytes and its digest.

pub mod common;

use std::collections::HashMap;

use common::bytes;
use git_object::{NamedKind, Object, ObjectFormat, ObjectKind, ObjectName, digest_v1};
use sha2::{Digest, Sha256};

const W: &str = "A <a@example.invalid> 1700000000 +0900";

#[cfg(test)]
fn name(hex: &str) -> ObjectName {
    ObjectName::from_hex(ObjectFormat::Sha1, hex.as_bytes()).unwrap()
}

/// One object of the vector: a label, its kind, its bytes, and the three values the ADR gives:
/// its Git name, the SHA-256 of its bytes and its digest.
struct Row {
    label: &'static str,
    kind: ObjectKind,
    bytes: Vec<u8>,
    git_name: &'static str,
    sha256: &'static str,
    digest: Option<&'static str>,
}

#[cfg(test)]
fn vector() -> Vec<Row> {
    let hello = "ce013625030ba8dba906f756967f9e9ca394464a";
    let target = "8d14cbf983b3fad683171c9418998d9f68340823";
    let src = "3440006aacc5bfcdb685a6cc558b1548abf45028";
    let root = "25ab75a16d2988b4faed108752922e1383184fab";
    let first = "4cc33c1390a183c17c19aa98ffeff39565bf3477";
    let second = "522f3f1af43f0f7bf104241c5b063b4db046ba94";
    let entry = |mode: &str, entry_name: &str, object: &[u8]| {
        [mode.as_bytes(), b" ", entry_name.as_bytes(), b"\0", object].concat()
    };
    vec![
        Row {
            label: "hello",
            kind: ObjectKind::File,
            bytes: b"hello\n".to_vec(),
            git_name: hello,
            sha256: "5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03",
            digest: None,
        },
        Row {
            label: "target",
            kind: ObjectKind::File,
            bytes: b"a.txt".to_vec(),
            git_name: target,
            sha256: "18b7cb099a9ea3f50ba899b5ba81e0d377a5f3b16f8f6eeb8b3e58cd4692b993",
            digest: None,
        },
        Row {
            label: "src",
            kind: ObjectKind::Folder,
            bytes: entry("100755", "run", &bytes(hello)),
            git_name: src,
            sha256: "af88713ecdf06c4d08128d136df462c86c3521fa50d62555fdc43341473ce0e6",
            digest: Some("d85bea46309a7e3d8a9e4c5dc64567080f50113badad3f1655331eba31a78b10"),
        },
        Row {
            label: "root",
            kind: ObjectKind::Folder,
            bytes: [
                entry("100644", "a.txt", &bytes(hello)),
                entry("100664", "a.txt", &bytes(target)),
                entry("120000", "link", &bytes(target)),
                entry("160000", "module", &[0x11; 20]),
                entry("644", "odd", &[0x22; 20]),
                entry("040000", "src", &bytes(src)),
            ]
            .concat(),
            git_name: root,
            sha256: "40c5d9f9d1cd427bd84805af1436f629bed8cda6043c7f4fcb2fda63f3cf0f44",
            digest: Some("61dc370c2ec53f4c37e56caafa7511ee9a48287a9909ffff4412d7869199254b"),
        },
        Row {
            label: "first",
            kind: ObjectKind::Commit,
            bytes: format!("tree {root}\nauthor {W}\ncommitter {W}\n\none\n").into_bytes(),
            git_name: first,
            sha256: "13bc260f542a6d34b8055e4dd052f39c45e02607f943373b65d12191a2796a69",
            digest: Some("e273445f8bc8dfc5cb66a62e42436d2a9b6d19905c55163473beafeadd3a335c"),
        },
        Row {
            label: "second",
            kind: ObjectKind::Commit,
            bytes: format!("tree {root}\nparent {first}\nauthor {W}\ncommitter {W}\n\ntwo\n")
                .into_bytes(),
            git_name: second,
            sha256: "7e92a97865830142fedab7bf5df35464a3b004e8a53011956f2bbcd18018d6cc",
            digest: Some("e051c8c5489d63e7082b19f8f534c40da254d0516da0405bb49aa6f1f48223eb"),
        },
        Row {
            label: "v1",
            kind: ObjectKind::Tag,
            bytes: format!("object {second}\ntype commit\ntag v1\ntagger {W}\n\nv1\n").into_bytes(),
            git_name: "0cae5126e1aa581bd2bd26dcb18e7619ecc50584",
            sha256: "d08dffd7de4ef79286ec0782195279f1a3a9832e9480096948dd3cb350f1cf7d",
            digest: Some("7d7e82e31a240a464bb61a4b692606b7c6b2e9dd5698882a516bfeb1cce77f02"),
        },
    ]
}

#[test]
fn gives_the_names_shas_and_digests_of_the_adr_vector() {
    let mut values: HashMap<ObjectName, [u8; 32]> = HashMap::new();
    for Row {
        label,
        kind,
        bytes: object_bytes,
        git_name,
        sha256,
        digest,
    } in vector()
    {
        let object = Object::parse(ObjectFormat::Sha1, kind, object_bytes.clone()).unwrap();
        assert_eq!(
            object.name(ObjectFormat::Sha1).unwrap(),
            name(git_name),
            "{label}"
        );
        let content: [u8; 32] = Sha256::digest(&object_bytes).into();
        assert_eq!(content.to_vec(), bytes(sha256), "{label}");
        let computed = digest_v1(&object, |_, named: &ObjectName| {
            values.get(named).copied().ok_or(*named)
        })
        .unwrap();
        assert_eq!(
            computed.map(|digest| digest.to_string()),
            digest.map(|hex| format!("digest-v1:{hex}")),
            "{label}"
        );
        let value = match computed {
            Some(digest) => *digest.as_bytes(),
            None => content,
        };
        values.insert(name(git_name), value);
    }
}

#[test]
fn asks_for_what_an_object_names_in_order_and_not_for_a_submodule() {
    let row = vector().swap_remove(3);
    assert_eq!(row.label, "root");
    let root = Object::parse(ObjectFormat::Sha1, row.kind, row.bytes).unwrap();
    let mut asked = Vec::new();
    let digest = digest_v1(&root, |named, object: &ObjectName| {
        asked.push((named, object.to_hex()));
        Ok::<_, ()>([0; 32])
    })
    .unwrap();
    assert!(digest.is_some());
    let hello = "ce013625030ba8dba906f756967f9e9ca394464a".to_owned();
    let target = "8d14cbf983b3fad683171c9418998d9f68340823".to_owned();
    assert_eq!(
        asked,
        [
            (NamedKind::File, hello),
            (NamedKind::File, target.clone()),
            (NamedKind::File, target),
            (
                NamedKind::Folder,
                "3440006aacc5bfcdb685a6cc558b1548abf45028".to_owned()
            ),
        ]
    );
    // A lookup that fails is the digest's failure.
    let missing = digest_v1(&root, |_, object: &ObjectName| Err::<[u8; 32], _>(*object));
    assert!(missing.is_err());
}
