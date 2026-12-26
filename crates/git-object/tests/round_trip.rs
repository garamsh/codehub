//! Reading what Git wrote and writing it back gives the bytes and the name Git gave it, in both
//! formats.

pub mod common;

use common::{fixture, fixtures};
use git_object::{
    Commit, EntryKind, Folder, Mode, Object, ObjectFormat, ObjectKind, ObjectName, Tag,
};

const FORMATS: [ObjectFormat; 2] = [ObjectFormat::Sha1, ObjectFormat::Sha256];

#[cfg(test)]
fn headers(object: &[(Vec<u8>, Vec<u8>)]) -> Vec<(&[u8], &[u8])> {
    object
        .iter()
        .map(|(name, value)| (name.as_slice(), value.as_slice()))
        .collect()
}

#[cfg(test)]
fn owned<'a>(headers: impl Iterator<Item = git_object::Header<'a>>) -> Vec<(Vec<u8>, Vec<u8>)> {
    headers
        .map(|header| (header.name().to_vec(), header.value().to_vec()))
        .collect()
}

#[test]
fn every_object_git_wrote_reads_and_writes_back_to_its_name() {
    for format in FORMATS {
        let all = fixtures(format);
        assert_eq!(all.len(), 8, "{format}");
        for fixture in all {
            let object = Object::parse(format, fixture.kind, fixture.bytes.clone()).unwrap();
            assert_eq!(
                object.to_bytes(),
                fixture.bytes,
                "{format} {}",
                fixture.label
            );
            assert_eq!(
                object.name(format).unwrap(),
                fixture.name,
                "{format} {}",
                fixture.label
            );
        }
    }
}

#[test]
fn a_folder_rebuilt_from_its_entries_keeps_a_link_out_of_the_rules_and_a_submodule() {
    for format in FORMATS {
        let fixture = fixture(format, "merge-folder");
        let folder = Folder::parse(format, &fixture.bytes).unwrap();
        let kinds: Vec<(&[u8], EntryKind)> = folder
            .entries()
            .iter()
            .map(|entry| (entry.name(), entry.kind()))
            .collect();
        assert_eq!(
            kinds,
            [
                (&b"a.txt"[..], EntryKind::Regular),
                (b"link", EntryKind::Symlink),
                (b"main.txt", EntryKind::Regular),
                (b"module", EntryKind::Submodule),
                (b"side.txt", EntryKind::Regular),
                (b"src", EntryKind::Folder),
            ]
        );
        let rebuilt = Object::Folder(Folder::new(folder.entries().to_vec()).unwrap());
        assert_eq!(rebuilt.name(format).unwrap(), fixture.name, "{format}");
    }
}

#[test]
fn a_folder_with_modes_git_no_longer_writes_keeps_them() {
    for format in FORMATS {
        let fixture = fixture(format, "odd-folder");
        let folder = Folder::parse(format, &fixture.bytes).unwrap();
        let modes: Vec<(&[u8], EntryKind)> = folder
            .entries()
            .iter()
            .map(|entry| (entry.mode().as_bytes(), entry.kind()))
            .collect();
        assert_eq!(
            modes,
            [
                (&b"100664"[..], EntryKind::Regular),
                (b"040000", EntryKind::Folder)
            ]
        );
        let rebuilt = Object::Folder(Folder::new(folder.entries().to_vec()).unwrap());
        assert_eq!(rebuilt.name(format).unwrap(), fixture.name, "{format}");
        // Control: the same entries in the modes Git writes today make another folder.
        let today = folder
            .entries()
            .iter()
            .map(|entry| {
                git_object::Entry::new(Mode::of(entry.kind()), entry.name(), entry.object())
                    .unwrap()
            })
            .collect();
        let today = Object::Folder(Folder::new(today).unwrap());
        assert_ne!(today.name(format).unwrap(), fixture.name, "{format}");
    }
}

#[test]
fn a_signed_commit_rebuilt_from_its_parts_keeps_its_signature() {
    for format in FORMATS {
        let fixture = fixture(format, "first");
        let commit = Commit::parse(format, fixture.bytes.clone()).unwrap();
        assert_eq!(commit.tree(), self::fixture(format, "first-folder").name);
        assert!(commit.parents().is_empty());
        let signature_header: &[u8] = match format {
            ObjectFormat::Sha1 => b"gpgsig",
            ObjectFormat::Sha256 => b"gpgsig-sha256",
        };
        let signature = commit.header(signature_header).unwrap();
        assert!(
            signature
                .value()
                .starts_with(b"-----BEGIN PGP SIGNATURE-----\n\n")
        );
        assert!(signature.value().ends_with(b"-----END PGP SIGNATURE-----"));
        assert_eq!(
            commit.header(b"author").unwrap().value(),
            b"A <a@example.invalid> 1700000000 +0900"
        );
        assert_eq!(commit.message(), Some(&b"first, signed\n"[..]));

        let parts = owned(commit.headers());
        let rebuilt = Commit::new(
            commit.tree(),
            commit.parents(),
            &headers(&parts),
            commit.message().unwrap(),
        )
        .unwrap();
        assert_eq!(
            Object::Commit(rebuilt).name(format).unwrap(),
            fixture.name,
            "{format}"
        );
        // Control: without its signature the commit has another name.
        let unsigned: Vec<_> = headers(&parts)
            .into_iter()
            .filter(|(name, _)| *name != signature_header)
            .collect();
        let unsigned =
            Commit::new(commit.tree(), &[], &unsigned, commit.message().unwrap()).unwrap();
        assert_ne!(Object::Commit(unsigned).name(format).unwrap(), fixture.name);
    }
}

#[test]
fn a_merge_keeps_its_parents_in_order_and_its_mergetag_is_the_merged_tag() {
    for format in FORMATS {
        let fixture = fixture(format, "merge");
        let commit = Commit::parse(format, fixture.bytes.clone()).unwrap();
        assert_eq!(commit.parents().len(), 2);
        assert_eq!(
            commit.parents().get(1),
            Some(&self::fixture(format, "side").name)
        );
        let mut mergetag = commit.header(b"mergetag").unwrap().value().to_vec();
        mergetag.push(b'\n');
        let tag = Object::Tag(Tag::parse(format, mergetag).unwrap());
        assert_eq!(
            tag.name(format).unwrap(),
            self::fixture(format, "side-tag").name
        );

        let parts = owned(commit.headers());
        let rebuilt = Commit::new(
            commit.tree(),
            commit.parents(),
            &headers(&parts),
            commit.message().unwrap(),
        )
        .unwrap();
        assert_eq!(
            Object::Commit(rebuilt).name(format).unwrap(),
            fixture.name,
            "{format}"
        );
        // Control: the parents the other way round make another commit.
        let swapped: Vec<ObjectName> = commit.parents().iter().rev().copied().collect();
        let swapped = Commit::new(
            commit.tree(),
            &swapped,
            &headers(&parts),
            commit.message().unwrap(),
        )
        .unwrap();
        assert_ne!(Object::Commit(swapped).name(format).unwrap(), fixture.name);
    }
}

#[test]
fn a_signed_tag_rebuilt_from_its_parts_keeps_its_signature() {
    for format in FORMATS {
        let fixture = fixture(format, "first-tag");
        let tag = Tag::parse(format, fixture.bytes.clone()).unwrap();
        assert_eq!(tag.object(), self::fixture(format, "first").name);
        assert_eq!(tag.target(), ObjectKind::Commit);
        assert_eq!(tag.header(b"tag").unwrap().value(), b"v1");
        let message = tag.message().unwrap();
        assert!(message.starts_with(b"v1, signed\n-----BEGIN PGP SIGNATURE-----\n"));

        let parts = owned(tag.headers());
        let rebuilt = Tag::new(tag.object(), tag.target(), &headers(&parts), message).unwrap();
        assert_eq!(
            Object::Tag(rebuilt).name(format).unwrap(),
            fixture.name,
            "{format}"
        );
    }
}
