//! What Git's own parser refuses is refused, and what it takes is kept.

use git_object::{Commit, Folder, Object, ObjectFormat, ObjectKind, ParseError, Tag};

const HELLO: &str = "ce013625030ba8dba906f756967f9e9ca394464a";

#[cfg(test)]
fn name_bytes() -> Vec<u8> {
    (0..HELLO.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&HELLO[at..at + 2], 16).unwrap())
        .collect()
}

#[test]
fn refuses_a_folder_entry_without_a_mode_a_nul_or_a_whole_name() {
    let entry =
        |mode: &[u8], name: &[u8], object: &[u8]| [mode, b" ", name, b"\0", object].concat();
    let good = entry(b"100644", b"a", &name_bytes());
    // Control: the well-formed entry is taken, and so is a second one after it.
    assert!(Folder::parse(ObjectFormat::Sha1, &[good.clone(), good.clone()].concat()).is_ok());
    let second = |bad: Vec<u8>| Folder::parse(ObjectFormat::Sha1, &[good.clone(), bad].concat());
    let at = Err(ParseError::FolderEntry { offset: good.len() });
    assert_eq!(second(entry(b"", b"a", &name_bytes())), at);
    assert_eq!(second(entry(b"10064x", b"a", &name_bytes())), at);
    assert_eq!(second(entry(b"100644", b"a", &name_bytes()[..19])), at);
    assert_eq!(second(b"100644 a".to_vec()), at);
    // A name of the other format is not as long.
    assert_eq!(
        Folder::parse(ObjectFormat::Sha256, &good),
        Err(ParseError::FolderEntry { offset: 0 })
    );
}

#[test]
fn keeps_folder_names_git_can_store_whatever_a_caller_may_record() {
    for name in [&b".git"[..], b"..", b".", b"", b"a/b", b"\xff\xfe"] {
        let bytes = [&b"100644 "[..], name, b"\0", &name_bytes()].concat();
        let folder = Folder::parse(ObjectFormat::Sha1, &bytes).unwrap();
        assert_eq!(folder.entries()[0].name(), name);
        assert_eq!(folder.to_bytes(), bytes);
    }
}

#[test]
fn refuses_a_commit_without_its_tree_or_with_a_malformed_parent() {
    let tree = format!("tree {HELLO}\n");
    let parent = format!("parent {HELLO}\n");
    let parse = |text: String| Commit::parse(ObjectFormat::Sha1, text.into_bytes());
    // Control: a commit of a tree and a parent alone is taken, as Git's parser takes it.
    let commit = parse(format!("{tree}{parent}")).unwrap();
    assert_eq!(commit.parents().len(), 1);
    assert_eq!(commit.message(), None);
    assert_eq!(
        parse(format!("{parent}{tree}")),
        Err(ParseError::CommitTree)
    );
    assert_eq!(
        parse(format!("tree {}\n", &HELLO[..39])),
        Err(ParseError::CommitTree)
    );
    assert_eq!(
        parse(format!("{tree}{parent}parent {}x\n", &HELLO[..39])),
        Err(ParseError::CommitParent { index: 1 })
    );
    // A `parent` after another header is a header like any other, as Git reads it.
    let late = parse(format!("{tree}author A\n{parent}\nmessage\n")).unwrap();
    assert!(late.parents().is_empty());
    assert_eq!(late.header(b"parent").unwrap().value(), HELLO.as_bytes());
}

#[test]
fn refuses_a_tag_without_its_object_or_a_known_type() {
    let object = format!("object {HELLO}\n");
    let parse = |text: String| Tag::parse(ObjectFormat::Sha1, text.into_bytes());
    // Control: a tag of an object and a type alone is taken.
    assert_eq!(
        parse(format!("{object}type blob\n")).unwrap().target(),
        ObjectKind::File
    );
    assert_eq!(parse("type blob\n".to_owned()), Err(ParseError::TagObject));
    assert_eq!(
        parse(format!("{object}type blob")),
        Err(ParseError::TagType)
    );
    assert_eq!(
        parse(format!("{object}type file\n")),
        Err(ParseError::TagType)
    );
    assert_eq!(parse(object.clone()), Err(ParseError::TagType));
}

#[test]
fn a_file_is_any_bytes() {
    let object = Object::parse(ObjectFormat::Sha1, ObjectKind::File, b"\0\xff".to_vec()).unwrap();
    assert_eq!(object.kind(), ObjectKind::File);
    assert_eq!(object.to_bytes(), &b"\0\xff"[..]);
}
