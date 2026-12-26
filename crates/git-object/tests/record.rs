//! What a caller may record (ADR 0112), each refused entry checked against what `git fsck` of
//! the `git` on the path says of the same folder, where Git checks it. Git is the program whose
//! verdict the rules follow, so it runs as a fixture (`docs/convention/testing.md`, §Three
//! layers).

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use git_object::{
    Entry, EntryKind, Folder, MAX_ATTRIBUTES_LINE, MAX_FOLDER, MAX_GIT_FILE, MAX_NAME, MAX_PATH,
    Mode, ObjectFormat, ObjectKind, ObjectName, RecordError, check_folder, check_record,
    name_object,
};

/// A Git repository in a directory removed when it is dropped.
struct Repository(PathBuf);

impl Drop for Repository {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Repository {
    #[cfg(test)]
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "git-object-record-{label}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        let repository = Self(path);
        let status = repository
            .git(&["init", "-q", "--object-format=sha1"])
            .status()
            .unwrap();
        assert!(status.success());
        repository
    }

    #[cfg(test)]
    fn git(&self, args: &[&str]) -> Command {
        let mut command = Command::new("git");
        command
            .current_dir(&self.0)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1");
        command
    }

    /// Writes `bytes` as an object of `kind` as they are, and checks that Git named it as this
    /// crate does.
    #[cfg(test)]
    fn write(&self, kind: ObjectKind, bytes: &[u8]) -> ObjectName {
        let mut child = self
            .git(&[
                "hash-object",
                "-w",
                "--literally",
                "--stdin",
                "-t",
                kind.git_word(),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(bytes).unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        let name = name_object(ObjectFormat::Sha1, kind, bytes).unwrap();
        assert_eq!(
            String::from_utf8(output.stdout).unwrap().trim(),
            name.to_hex()
        );
        name
    }

    /// Writes a folder of `entries`, in the order given, each a kind, a name and the object it
    /// names.
    #[cfg(test)]
    fn folder(&self, entries: &[(EntryKind, &[u8], ObjectName)]) -> ObjectName {
        let entries = entries
            .iter()
            .map(|(kind, name, object)| Entry::new(Mode::of(*kind), name, *object).unwrap())
            .collect();
        self.write(
            ObjectKind::Folder,
            &Folder::new(entries).unwrap().to_bytes(),
        )
    }

    /// Writes a folder holding one entry of `kind` named `name`, of `content`, or for a folder
    /// a folder holding one file.
    #[cfg(test)]
    fn folder_of(&self, kind: EntryKind, name: &[u8], content: &[u8]) -> ObjectName {
        let object = if kind == EntryKind::Folder {
            let file = self.write(ObjectKind::File, content);
            self.folder(&[(EntryKind::Regular, b"a", file)])
        } else {
            self.write(ObjectKind::File, content)
        };
        self.folder(&[(kind, name, object)])
    }

    /// The lines of `git fsck` that report an error or a warning.
    #[cfg(test)]
    fn fsck(&self) -> Vec<String> {
        let output = self
            .git(&["fsck", "--no-dangling", "--no-progress"])
            .output()
            .unwrap();
        [output.stdout, output.stderr]
            .iter()
            .flat_map(|text| {
                String::from_utf8_lossy(text)
                    .lines()
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .filter(|line| line.starts_with("error") || line.starts_with("warning"))
            .collect()
    }
}

/// What `git fsck` reports of a folder holding one entry of `kind` named `name`, of `content`.
#[cfg(test)]
fn fsck_of(kind: EntryKind, name: &[u8], content: &[u8]) -> Vec<String> {
    let repository = Repository::new("one");
    repository.folder_of(kind, name, content);
    repository.fsck()
}

/// Whether some line of `report` names `message`.
#[cfg(test)]
fn reports(report: &[String], message: &str) -> bool {
    report.iter().any(|line| line.contains(message))
}

#[test]
fn refuses_the_names_git_fsck_reads_as_dot_git() {
    for name in [
        &b".git"[..],
        b".GIT",
        b".git. ",
        b"git~1",
        ".g\u{200c}it".as_bytes(),
        b"a\\.git",
    ] {
        assert_eq!(
            check_record(&[name], EntryKind::Regular, b"x"),
            Err(RecordError::DotGit),
            "{name:?}"
        );
        assert!(
            reports(&fsck_of(EntryKind::Regular, name, b"x"), "hasDotgit"),
            "{name:?}"
        );
        assert_eq!(
            check_record(&[name, b"a"], EntryKind::Regular, b"x"),
            Err(RecordError::DotGit),
            "a folder {name:?}"
        );
    }
    // Control: names close to `.git` are recorded, and Git reports nothing of them.
    for name in [&b".gitx"[..], b"git~2", b"x.git", b"git"] {
        assert_eq!(check_record(&[name], EntryKind::Regular, b"x"), Ok(()));
        assert_eq!(
            fsck_of(EntryKind::Regular, name, b"x"),
            Vec::<String>::new()
        );
    }
}

#[test]
fn refuses_dot_dot_dot_an_empty_name_and_a_slash_which_git_fsck_reports() {
    for (name, message) in [
        (&b"."[..], "hasDot"),
        (b"..", "hasDotdot"),
        (b"a/b", "fullPathname"),
    ] {
        let refused = check_record(&[name], EntryKind::Regular, b"x");
        assert!(
            matches!(
                refused,
                Err(RecordError::DotOrEmpty | RecordError::Separator)
            ),
            "{name:?}"
        );
        assert!(
            reports(&fsck_of(EntryKind::Regular, name, b"x"), message),
            "{name:?}"
        );
    }
    assert_eq!(
        check_record(&[b""], EntryKind::Regular, b"x"),
        Err(RecordError::DotOrEmpty)
    );
    // Git 2.43.0 cannot read the folder; later releases may name the message `emptyName`.
    let empty = fsck_of(EntryKind::Regular, b"", b"x");
    assert!(reports(&empty, "empty filename") || reports(&empty, "emptyName"));
    assert_eq!(
        check_record(&[b"a\0b"], EntryKind::Regular, b"x"),
        Err(RecordError::Separator)
    );
    assert_eq!(
        check_record(&[], EntryKind::Regular, b"x"),
        Err(RecordError::NoName)
    );
    // Control: a name with dots and one in a folder.
    assert_eq!(check_record(&[b"a.b"], EntryKind::Regular, b"x"), Ok(()));
    assert_eq!(
        check_record(&[b"a", b"b"], EntryKind::Regular, b"x"),
        Ok(())
    );
    assert_eq!(
        fsck_of(EntryKind::Regular, b"a.b", b"x"),
        Vec::<String>::new()
    );
}

#[test]
fn refuses_a_name_not_in_utf8_and_names_and_paths_too_long_where_git_checks_less() {
    assert_eq!(
        check_record(&[b"\xff\xfe"], EntryKind::Regular, b"x"),
        Err(RecordError::NotUtf8)
    );
    let longest = vec![b'n'; MAX_NAME];
    let longer = vec![b'n'; MAX_NAME + 1];
    assert_eq!(check_record(&[&longest], EntryKind::Regular, b"x"), Ok(()));
    assert_eq!(
        check_record(&[&longer], EntryKind::Regular, b"x"),
        Err(RecordError::NameTooLong)
    );
    // Forty folders of 100 bytes and their forty `/` make 4,040; the file's own name makes the
    // path 4,095 bytes or one more.
    let folder = vec![b'd'; 100];
    let folders: Vec<&[u8]> = vec![&folder; 40];
    let at_limit = MAX_PATH - 40 * 101;
    let name = vec![b'f'; at_limit];
    let path: Vec<&[u8]> = folders.iter().copied().chain([&name[..]]).collect();
    assert_eq!(path.iter().map(|n| n.len()).sum::<usize>() + 40, MAX_PATH);
    assert_eq!(check_record(&path, EntryKind::Regular, b"x"), Ok(()));
    let name = vec![b'f'; at_limit + 1];
    let path: Vec<&[u8]> = folders.iter().copied().chain([&name[..]]).collect();
    assert_eq!(
        check_record(&path, EntryKind::Regular, b"x"),
        Err(RecordError::PathTooLong)
    );
    // Control: a name in UTF-8 beyond ASCII, and names equal but for case, are recorded.
    assert_eq!(
        check_record(&["é".as_bytes()], EntryKind::Regular, b"x"),
        Ok(())
    );
    assert_eq!(check_record(&[b"README"], EntryKind::Regular, b"x"), Ok(()));
    assert_eq!(check_record(&[b"readme"], EntryKind::Regular, b"x"), Ok(()));
}

#[test]
fn refuses_a_link_whose_target_breaks_the_rule_of_adr_0107() {
    assert_eq!(
        check_record(&[b"l"], EntryKind::Symlink, b"../x"),
        Err(RecordError::Link(link_target::TargetError::Escapes))
    );
    assert_eq!(
        check_record(&[b"l"], EntryKind::Symlink, b"/etc"),
        Err(RecordError::Link(link_target::TargetError::Absolute))
    );
    // Control: the same target from a folder one below the root stays inside the repository.
    assert_eq!(
        check_record(&[b"a", b"l"], EntryKind::Symlink, b"../x"),
        Ok(())
    );
    // The same bytes as a file are no target.
    assert_eq!(check_record(&[b"l"], EntryKind::Regular, b"../x"), Ok(()));
}

#[test]
fn refuses_dot_gitmodules_as_a_link_or_a_folder_as_git_fsck_does() {
    let modules = b"[submodule \"a\"]\n\tpath = a\n\turl = ../a\n";
    for name in [&b".gitmodules"[..], b"gitmod~1"] {
        assert_eq!(
            check_record(&[name], EntryKind::Symlink, b"a"),
            Err(RecordError::GitmodulesNotFile),
            "{name:?}"
        );
        assert!(reports(
            &fsck_of(EntryKind::Symlink, name, b"a"),
            "gitmodulesSymlink"
        ));
    }
    assert_eq!(
        check_record(&[b".gitmodules", b"a"], EntryKind::Regular, modules),
        Err(RecordError::GitmodulesNotFile)
    );
    assert!(reports(
        &fsck_of(EntryKind::Folder, b".gitmodules", modules),
        "gitmodulesBlob"
    ));
    // Control: `.gitmodules` as a file is recorded, and Git reports nothing of it.
    assert_eq!(
        check_record(&[b".gitmodules"], EntryKind::Regular, modules),
        Ok(())
    );
    assert_eq!(
        fsck_of(EntryKind::Regular, b".gitmodules", modules),
        Vec::<String>::new()
    );
}

#[test]
fn refuses_dot_gitattributes_as_a_folder_or_with_a_line_git_fsck_refuses() {
    assert_eq!(
        check_record(&[b".gitattributes", b"a"], EntryKind::Regular, b"x"),
        Err(RecordError::GitattributesFolder)
    );
    assert!(reports(
        &fsck_of(EntryKind::Folder, b".gitattributes", b"x"),
        "gitattributesBlob"
    ));
    let line = |len: usize| [&b"* text\n"[..], &vec![b'a'; len], b"\n"].concat();
    let refused = line(MAX_ATTRIBUTES_LINE);
    assert_eq!(
        check_record(&[b".gitattributes"], EntryKind::Regular, &refused),
        Err(RecordError::GitattributesLine)
    );
    assert!(reports(
        &fsck_of(EntryKind::Regular, b".gitattributes", &refused),
        "gitattributesLineLength"
    ));
    // The last line, without a newline, is a line too.
    let last = vec![b'a'; MAX_ATTRIBUTES_LINE];
    assert_eq!(
        check_record(&[b"a", b".gitattributes"], EntryKind::Executable, &last),
        Err(RecordError::GitattributesLine)
    );
    // Control: one byte shorter is recorded and Git reports nothing; the long line in another
    // file is no attribute.
    let taken = line(MAX_ATTRIBUTES_LINE - 1);
    assert_eq!(
        check_record(&[b".gitattributes"], EntryKind::Regular, &taken),
        Ok(())
    );
    assert_eq!(
        fsck_of(EntryKind::Regular, b".gitattributes", &taken),
        Vec::<String>::new()
    );
    assert_eq!(
        check_record(&[b"attributes"], EntryKind::Regular, &refused),
        Ok(())
    );
}

#[test]
fn refuses_dot_gitmodules_and_dot_gitattributes_above_8_mib() {
    let lines = |len: usize| b"a\n".repeat(len / 2);
    for name in [&b".gitmodules"[..], b".gitattributes"] {
        let largest = lines(MAX_GIT_FILE);
        assert_eq!(largest.len(), MAX_GIT_FILE);
        assert_eq!(check_record(&[name], EntryKind::Regular, &largest), Ok(()));
        let larger = [&largest[..], b"a"].concat();
        assert_eq!(
            check_record(&[name], EntryKind::Regular, &larger),
            Err(RecordError::GitFileTooLarge),
            "{name:?}"
        );
        // Control: the size of another file is not this rule's.
        assert_eq!(
            check_record(&[b"other"], EntryKind::Regular, &larger),
            Ok(())
        );
    }
}

#[test]
fn refuses_a_submodule_and_a_folder_and_records_files_and_links_with_modes_git_fsck_takes() {
    let commit = ObjectName::Sha1([1; 20]);
    assert_eq!(
        check_record(&[b"m"], EntryKind::Submodule, commit.as_bytes()),
        Err(RecordError::Submodule)
    );
    assert_eq!(
        check_record(&[b"d"], EntryKind::Folder, b""),
        Err(RecordError::Folder)
    );
    // Control: what a caller may record takes the modes Git writes today, never an old one.
    let repository = Repository::new("modes");
    let file = repository.write(ObjectKind::File, b"x");
    let target = repository.write(ObjectKind::File, b"f");
    for (kind, mode) in [
        (EntryKind::Regular, &b"100644"[..]),
        (EntryKind::Executable, b"100755"),
        (EntryKind::Symlink, b"120000"),
    ] {
        assert_eq!(check_record(&[b"f"], kind, b"f"), Ok(()));
        assert_eq!(Mode::of(kind).as_bytes(), mode);
    }
    repository.folder(&[
        (EntryKind::Executable, b"e", file),
        (EntryKind::Regular, b"f", file),
        (EntryKind::Symlink, b"l", target),
    ]);
    assert_eq!(repository.fsck(), Vec::<String>::new());
}

#[test]
fn refuses_a_folder_above_32_mib() {
    let entry = Entry::new(
        Mode::of(EntryKind::Regular),
        &[b'n'; MAX_NAME],
        ObjectName::Sha1([0; 20]),
    )
    .unwrap();
    let entry_len = 6 + 1 + MAX_NAME + 1 + 20;
    let count = MAX_FOLDER / entry_len;
    let largest = Folder::new(vec![entry.clone(); count]).unwrap();
    assert!(largest.to_bytes().len() <= MAX_FOLDER);
    assert_eq!(largest.to_bytes().len(), count * entry_len);
    assert_eq!(check_folder(&largest), Ok(()));
    let larger = Folder::new(vec![entry; count + 1]).unwrap();
    assert!(larger.to_bytes().len() > MAX_FOLDER);
    assert_eq!(check_folder(&larger), Err(RecordError::FolderTooLarge));
}
