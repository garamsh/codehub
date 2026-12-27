//! The Git names codehub's content has: what a folder of files would be called by Git.

use std::collections::BTreeMap;

use git_object::{
    Entry, EntryKind, Folder, Mode, Object, ObjectFormat, ObjectKind, ObjectName, name_object,
};

use crate::Stop;
use crate::git::FileEntry;

/// The hex name Git gives a file of `bytes`.
///
/// # Errors
///
/// Fails on a SHA-1 collision.
pub fn blob_name(bytes: &[u8]) -> Result<String, Stop> {
    name_object(ObjectFormat::Sha1, ObjectKind::File, bytes)
        .map(|name| name.to_hex())
        .map_err(|error| Stop::Failed(error.to_string()))
}

/// The hex name Git gives the folder that holds `files`, keyed by their paths.
///
/// # Errors
///
/// Fails where a mode or a blob's name is not one Git writes.
pub fn folder_name(files: &BTreeMap<String, FileEntry>) -> Result<String, Stop> {
    let entries: Vec<(&str, &FileEntry)> = files
        .iter()
        .map(|(path, file)| (path.as_str(), file))
        .collect();
    Ok(name_of(&entries)?.to_hex())
}

/// The name of the folder of `files`, whose paths are relative to it.
fn name_of(files: &[(&str, &FileEntry)]) -> Result<ObjectName, Stop> {
    let unreadable = |what: &str| Stop::Failed(format!("{what} is not one Git writes"));
    let mut folder = Folder::default();
    let mut folders: BTreeMap<&str, Vec<(&str, &FileEntry)>> = BTreeMap::new();
    let mut add = |mode: Mode, name: &str, object: ObjectName| {
        let entry =
            Entry::new(mode, name.as_bytes(), object).map_err(|_| unreadable("a file name"))?;
        folder.set(entry).map_err(|_| unreadable("a folder"))
    };
    for (path, file) in files {
        match path.split_once('/') {
            Some((head, rest)) => folders.entry(head).or_default().push((rest, file)),
            None => add(
                Mode::new(file.mode.as_bytes()).map_err(|_| unreadable("a mode"))?,
                path,
                ObjectName::from_hex(ObjectFormat::Sha1, file.blob.as_bytes())
                    .map_err(|_| unreadable("a blob name"))?,
            )?,
        }
    }
    for (name, inside) in folders {
        add(Mode::of(EntryKind::Folder), name, name_of(&inside)?)?;
    }
    Object::Folder(folder)
        .name(ObjectFormat::Sha1)
        .map_err(|error| Stop::Failed(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(mode: &str, bytes: &[u8]) -> FileEntry {
        FileEntry {
            mode: mode.to_owned(),
            blob: blob_name(bytes).unwrap(),
        }
    }

    #[test]
    fn names_a_folder_as_git_does() {
        // `git write-tree` over these files answers the same name: `a.txt` sorts before the folder
        // `a`, which Git orders as `a/`.
        let files = BTreeMap::from([
            ("a.txt".to_owned(), file("100644", b"hello\n")),
            ("a/run".to_owned(), file("100755", b"#!/bin/sh\n")),
        ]);
        assert_eq!(
            folder_name(&files).unwrap(),
            "0af4fcaeda5aa9761a841686d532094514d26c75"
        );
    }
}
