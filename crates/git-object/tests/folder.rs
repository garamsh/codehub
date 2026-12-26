//! Editing a folder keeps the bytes of the entries it does not edit (ADR 0112, §Receiving,
//! recording, reading and laying out).

use git_object::{Entry, EntryKind, Folder, FolderError, Mode, ObjectName};

#[cfg(test)]
fn entry(mode: &[u8], name: &[u8], byte: u8) -> Entry {
    Entry::new(Mode::new(mode).unwrap(), name, ObjectName::Sha1([byte; 20])).unwrap()
}

#[cfg(test)]
fn listed(folder: &Folder) -> Vec<(Vec<u8>, Vec<u8>, u8)> {
    folder
        .entries()
        .iter()
        .map(|entry| {
            (
                entry.mode().as_bytes().to_vec(),
                entry.name().to_vec(),
                entry.object().as_bytes()[0],
            )
        })
        .collect()
}

#[cfg(test)]
fn row(mode: &[u8], name: &[u8], byte: u8) -> (Vec<u8>, Vec<u8>, u8) {
    (mode.to_vec(), name.to_vec(), byte)
}

#[test]
fn a_change_to_a_name_held_twice_goes_to_the_last_and_the_others_go() {
    let mut folder = Folder::new(vec![
        entry(b"100644", b"a", 1),
        entry(b"040000", b"odd", 2),
        entry(b"100664", b"a", 3),
        entry(b"100644", b"b", 4),
    ])
    .unwrap();
    folder.set(entry(b"100755", b"a", 9)).unwrap();
    assert_eq!(
        listed(&folder),
        [
            row(b"040000", b"odd", 2),
            row(b"100755", b"a", 9),
            row(b"100644", b"b", 4)
        ]
    );
}

#[test]
fn a_new_entry_goes_before_the_first_that_git_orders_after_it_and_the_rest_stay() {
    // Out of Git's order: `b` before `a`.
    let mut folder = Folder::new(vec![
        entry(b"100664", b"b", 1),
        entry(b"100644", b"a", 2),
        entry(b"100644", b"d.x", 3),
    ])
    .unwrap();
    folder.set(entry(b"100644", b"c", 4)).unwrap();
    assert_eq!(
        listed(&folder),
        [
            row(b"100664", b"b", 1),
            row(b"100644", b"a", 2),
            row(b"100644", b"c", 4),
            row(b"100644", b"d.x", 3)
        ]
    );
    // A file `d` goes before the file `d.x`, and a folder `d`, which Git orders as `d/`, after it.
    let mut with_file = folder.clone();
    with_file.set(entry(b"100644", b"d", 5)).unwrap();
    assert_eq!(with_file.entries()[3].name(), b"d");
    folder
        .set(Entry::new(Mode::of(EntryKind::Folder), b"d", ObjectName::Sha1([5; 20])).unwrap())
        .unwrap();
    assert_eq!(folder.entries()[4].name(), b"d");
}

#[test]
fn a_deletion_removes_every_entry_of_the_name() {
    let mut folder = Folder::new(vec![
        entry(b"100644", b"a", 1),
        entry(b"100664", b"b", 2),
        entry(b"100644", b"a", 3),
    ])
    .unwrap();
    assert!(folder.remove(b"a"));
    assert_eq!(listed(&folder), [row(b"100664", b"b", 2)]);
    assert!(!folder.remove(b"a"));
}

#[test]
fn refuses_an_entry_of_another_format() {
    let mut folder = Folder::new(vec![entry(b"100644", b"a", 1)]).unwrap();
    let other = Entry::new(
        Mode::of(EntryKind::Regular),
        b"b",
        ObjectName::Sha256([1; 32]),
    )
    .unwrap();
    assert_eq!(folder.set(other.clone()), Err(FolderError::MixedFormats));
    assert_eq!(
        Folder::new(vec![entry(b"100644", b"a", 1), other]),
        Err(FolderError::MixedFormats)
    );
    // Control: an entry of the folder's format is set.
    assert!(folder.set(entry(b"100644", b"b", 2)).is_ok());
}
