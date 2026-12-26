//! Objects Git 2.43.0 wrote, in `tests/data/objects-<format>.txt`, one per line: a label, Git's
//! word for the type, the name Git gave it and its bytes in hexadecimal.
//!
//! The repository behind each file holds a commit signed with a throwaway OpenPGP key, whose
//! folder holds a file, an executable in a folder, a link to `../../outside/target`, which
//! climbs above the repository, and a submodule; a side branch with a signed tag, merged with
//! `git merge`, which writes a `mergetag` header; a signed tag of the first commit; and a folder
//! written with `git hash-object --literally` whose modes are `100664` and `040000`.

use git_object::{ObjectFormat, ObjectKind, ObjectName};

/// One object Git wrote.
pub struct Fixture {
    /// What the object is in the repository.
    pub label: String,
    /// Its type.
    pub kind: ObjectKind,
    /// The name Git gave it.
    pub name: ObjectName,
    /// Its bytes, without the Git header.
    pub bytes: Vec<u8>,
}

/// Every object of the repository of `format`.
///
/// # Panics
///
/// Panics when a line of the data file is malformed.
#[cfg(test)]
pub fn fixtures(format: ObjectFormat) -> Vec<Fixture> {
    let text = match format {
        ObjectFormat::Sha1 => include_str!("../data/objects-sha1.txt"),
        ObjectFormat::Sha256 => include_str!("../data/objects-sha256.txt"),
    };
    text.lines()
        .map(|line| {
            let fields: Vec<&str> = line.split(' ').collect();
            Fixture {
                label: fields[0].to_owned(),
                kind: ObjectKind::from_git_word(fields[1].as_bytes()).unwrap(),
                name: ObjectName::from_hex(format, fields[2].as_bytes()).unwrap(),
                bytes: bytes(fields[3]),
            }
        })
        .collect()
}

/// The object of the repository of `format` labelled `label`.
///
/// # Panics
///
/// Panics when no object has that label.
#[cfg(test)]
pub fn fixture(format: ObjectFormat, label: &str) -> Fixture {
    fixtures(format)
        .into_iter()
        .find(|fixture| fixture.label == label)
        .unwrap()
}

/// The bytes written in hexadecimal as `hex`.
///
/// # Panics
///
/// Panics when `hex` is not hexadecimal.
#[cfg(test)]
pub fn bytes(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
        .collect()
}
