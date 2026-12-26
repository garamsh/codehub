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

    /// The line Git names where it cannot read `content` as a config file (`git config --blob`,
    /// read as `fsck` reads a `.gitmodules`), or `None` where it reads it.
    #[cfg(test)]
    fn config_line(&self, content: &[u8]) -> Option<usize> {
        let blob = self.write(ObjectKind::File, content).to_hex();
        let output = self
            .git(&["config", "--blob", &blob, "--list"])
            .env("LC_ALL", "C")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        let line = stderr
            .lines()
            .find_map(|line| line.strip_prefix("error: bad config line "))
            .and_then(|rest| rest.split(' ').next())
            .map(|number| number.parse().unwrap());
        assert_eq!(line.is_some(), !output.status.success(), "{stderr}");
        line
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
        Err(RecordError::Link(layout_rule::link::TargetError::Escapes))
    );
    assert_eq!(
        check_record(&[b"l"], EntryKind::Symlink, b"/etc"),
        Err(RecordError::Link(layout_rule::link::TargetError::Absolute))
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

/// A `.gitmodules` of one submodule `a` at path `a`, with `line` after its path.
#[cfg(test)]
fn modules(line: &[u8]) -> Vec<u8> {
    [&b"[submodule \"a\"]\n\tpath = a\n\t"[..], line, b"\n"].concat()
}

/// Asserts that `.gitmodules` of `content` is refused with `error`, and that `git fsck` reports
/// `message` of it.
#[cfg(test)]
fn assert_refused_as_git_fsck(content: &[u8], error: RecordError, message: &str) {
    let shown = String::from_utf8_lossy(content);
    assert_eq!(
        check_record(&[b".gitmodules"], EntryKind::Regular, content),
        Err(error),
        "{shown:?}"
    );
    let report = fsck_of(EntryKind::Regular, b".gitmodules", content);
    assert!(reports(&report, message), "{shown:?}: {report:?}");
}

/// Asserts that `.gitmodules` of `content` is recorded, and that `git fsck` reports nothing of
/// it.
#[cfg(test)]
fn assert_taken_as_git_fsck(content: &[u8]) {
    let shown = String::from_utf8_lossy(content);
    assert_eq!(
        check_record(&[b".gitmodules"], EntryKind::Regular, content),
        Ok(()),
        "{shown:?}"
    );
    assert_eq!(
        fsck_of(EntryKind::Regular, b".gitmodules", content),
        Vec::<String>::new(),
        "{shown:?}"
    );
}

/// Whether the `git` on the path checks a URL `git-remote-curl` would take with
/// `url_normalize`, as Git 2.44.0 and later do, rather than with `credential_from_url_gently`.
#[cfg(test)]
fn git_normalizes_urls() -> bool {
    let output = Command::new("git").arg("--version").output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    let mut numbers = text
        .trim()
        .strip_prefix("git version ")
        .unwrap()
        .split('.')
        .map(|part| part.parse::<u32>().unwrap_or(0));
    (numbers.next().unwrap(), numbers.next().unwrap()) >= (2, 44)
}

#[test]
fn takes_a_plain_dot_gitmodules_as_git_fsck_does() {
    let plain = b"# Submodules\n\
        [submodule \"lib/one\"]\n\
        \tpath = lib/one\n\
        \turl = ../one.git\n\
        \tupdate = rebase\n\
        [submodule \"two\"]\n\
        \tpath = two ; a comment\n\
        \turl = \"https://example.com/two.git\"\r\n\
        \tbranch = main\n\
        \tshallow\n\
        [submodule.three]\n\
        \tURL = git@example.com:three.git\n\
        \tupdate = merge\n";
    assert_taken_as_git_fsck(plain);
    // The same file that the parser checks in another folder.
    assert_eq!(
        check_record(&[b"a", b".gitmodules"], EntryKind::Regular, plain),
        Ok(())
    );
}

#[test]
fn refuses_a_submodule_name_git_fsck_disallows() {
    for name in [
        &b""[..],
        b"..",
        b"../a",
        b"a/..",
        b"a/../b",
        b"a\\\\..",
        b"..\\\\a",
    ] {
        let content = [&b"[submodule \""[..], name, b"\"]\n\tpath = a\n"].concat();
        assert_refused_as_git_fsck(&content, RecordError::GitmodulesName, "gitmodulesName");
    }
    // Any key names the submodule, one with no value included; the name comes before the URL.
    assert_refused_as_git_fsck(
        b"[submodule \"..\"]\n\tshallow\n",
        RecordError::GitmodulesName,
        "gitmodulesName",
    );
    assert_refused_as_git_fsck(
        b"[submodule \"..\"]\n\turl = -x\n",
        RecordError::GitmodulesName,
        "gitmodulesName",
    );
    // A `.gitmodules` in a folder is checked too.
    assert_eq!(
        check_record(
            &[b"a", b".gitmodules"],
            EntryKind::Executable,
            b"[submodule \"..\"]\n\tpath = a\n"
        ),
        Err(RecordError::GitmodulesName)
    );
    // Control: names with dots that are no part `..`, and a variable of no submodule.
    for name in [&b"."[..], b"..a", b"a..", b"a/..b", b"...", b"a.b"] {
        let content = [&b"[submodule \""[..], name, b"\"]\n\tpath = a\n"].concat();
        assert_taken_as_git_fsck(&content);
    }
    assert_taken_as_git_fsck(b"[submodule]\n\tpath = -a\n[other \"..\"]\n\tpath = -a\n");
    // Git reads a variable's name up to a NUL, so this one names no submodule.
    assert_taken_as_git_fsck(b"[submodule \"a\0b\"]\n\tpath = -a\n");
    // The same name in another file is no submodule's.
    assert_eq!(
        check_record(
            &[b"modules"],
            EntryKind::Regular,
            b"[submodule \"..\"]\n\tpath = a\n"
        ),
        Ok(())
    );
}

#[test]
fn refuses_a_submodule_url_git_fsck_disallows() {
    for url in [
        &b"-x"[..],
        b"--upload-pack=x",
        // A newline once decoded, in a relative URL or a `git://` one.
        b"./a%0ab",
        b"../a%0A",
        b"git://example.com/%0a",
        b"./a\\nb",
        // `../` that reach past the root to a `:` or a `/`.
        b"../:x",
        b"..//x",
        b"./../../:x",
        b"..\\\\/x",
        // A URL `git-remote-curl` would take, with no host or a newline.
        b"https:///example.com/a",
        b"http::https:///a",
        b"https://example.com/%0a",
        b"https://a%0a@example.com/",
        // The value ends at a NUL, and the host with it.
        b"http://\0@example.com/",
    ] {
        assert_refused_as_git_fsck(
            &modules(&[b"url = ", url].concat()),
            RecordError::GitmodulesUrl,
            "gitmodulesUrl",
        );
    }
    // Keys are read without case, quotes, escapes and continued lines are read, and a section of
    // the old form names a submodule.
    for content in [
        &b"[Submodule \"a\"]\n\tURL = -x\n"[..],
        b"[submodule \"a\"]\n\turl = \"-x\"\n",
        b"[submodule.a]\n\turl = -x\n",
        b"[submodule \"a\"]\n\turl = ./a\\\n%0a\n",
    ] {
        assert_refused_as_git_fsck(content, RecordError::GitmodulesUrl, "gitmodulesUrl");
    }
    // Control: relative URLs whose `../` stay below the root, or that only start with `./`, and
    // URLs of the forms Git takes, and a dash after an escaped quote.
    for url in [
        &b"../a"[..],
        b"../../a/b",
        b"./:x",
        b"../a:b",
        b"a-",
        b"%0a",
        b"ssh://example.com/%0a",
        b"git://example.com/a",
        b"https://example.com/a.git",
        b"https://user:pass@example.com:8443/a?b#c",
        b"http::https://example.com/a",
        b"ftp://example.com/a",
        b"\\\"-x",
    ] {
        assert_taken_as_git_fsck(&modules(&[b"url = ", url].concat()));
    }
}

#[test]
fn refuses_a_curl_url_that_either_git_2_43_or_git_2_56_disallows() {
    // Git 2.44.0 and later refuse what `url_normalize` does not take; Git 2.43.0 took these.
    for url in [
        &b"https://exa mple.com/"[..],
        b"https://example.com:99999/",
        b"https://example.com:0/",
        b"https://example.com/%zz",
        b"https://example.com/../a",
        // Git 2.43.0 decodes a part only after its first `:`.
        b"https://example.com/a%0a:b",
    ] {
        let content = modules(&[b"url = ", url].concat());
        assert_eq!(
            check_record(&[b".gitmodules"], EntryKind::Regular, &content),
            Err(RecordError::GitmodulesUrl),
            "{url:?}"
        );
        let report = fsck_of(EntryKind::Regular, b".gitmodules", &content);
        assert_eq!(
            reports(&report, "gitmodulesUrl"),
            git_normalizes_urls(),
            "{url:?}"
        );
    }
    // Git 2.43.0 refuses, where `credential_from_url_gently` reads the URL, an empty host and a
    // newline that a later `..` takes away; Git 2.44.0 and later take them.
    for url in [&b"http::file:///a"[..], b"https://example.com/%0a/.."] {
        let content = modules(&[b"url = ", url].concat());
        assert_eq!(
            check_record(&[b".gitmodules"], EntryKind::Regular, &content),
            Err(RecordError::GitmodulesUrl),
            "{url:?}"
        );
        let report = fsck_of(EntryKind::Regular, b".gitmodules", &content);
        assert_eq!(
            reports(&report, "gitmodulesUrl"),
            !git_normalizes_urls(),
            "{url:?}"
        );
    }
    // Control: what both take, escapes and dot segments included.
    for url in [
        &b"https://EXAMPLE.com:443/a/./b/../c"[..],
        b"https://example.com:00080/%41",
        b"https://[::1]:8080/a",
        b"http::http://example.com/a%20b",
    ] {
        assert_taken_as_git_fsck(&modules(&[b"url = ", url].concat()));
    }
}

#[test]
fn refuses_a_submodule_path_starting_with_a_dash_as_git_fsck_does() {
    assert_refused_as_git_fsck(
        b"[submodule \"a\"]\n\tpath = -a\n",
        RecordError::GitmodulesPath,
        "gitmodulesPath",
    );
    assert_refused_as_git_fsck(
        b"[submodule \"a\"]\n\tpath =   \"-a\"  \n",
        RecordError::GitmodulesPath,
        "gitmodulesPath",
    );
    // Control: a dash further on, and a path with no value.
    assert_taken_as_git_fsck(b"[submodule \"a\"]\n\tpath = a-\n");
    assert_taken_as_git_fsck(b"[submodule \"a\"]\n\tpath\n");
}

#[test]
fn refuses_a_submodule_update_command_as_git_fsck_does() {
    for setting in [&b"!sh -c x"[..], b"!", b"\"!x\""] {
        assert_refused_as_git_fsck(
            &modules(&[b"update = ", setting].concat()),
            RecordError::GitmodulesUpdate,
            "gitmodulesUpdate",
        );
    }
    // Control: the settings Git takes, a `!` further on, and an update with no value.
    for setting in [
        &b"update = checkout"[..],
        b"update = rebase",
        b"update = merge",
        b"update = none",
        b"update = x!",
        b"update",
    ] {
        assert_taken_as_git_fsck(&modules(setting));
    }
}

#[test]
fn refuses_a_dot_gitmodules_git_cannot_read_at_the_line_git_could_not_read() {
    let repository = Repository::new("config");
    // Each case with the line refused at and the line `git config` names, one more where the
    // section header is not closed at its newline or at the end.
    for (content, line, git_line) in [
        (&b"[submodule \"a\"\n\tpath = a\n"[..], 1, 2),
        (b"[submodule \"a]\n", 1, 1),
        (b"[submodule \"a\"]\n\tpath = \"a\n", 2, 2),
        (b"[submodule \"a\"]\n\tpath = \\q\n", 2, 2),
        (b"[submodule \"a\"]\n\t1path = a\n", 2, 2),
        (b"[submodule \"a\"]\n\tpath a\n", 2, 2),
        (b"[]\n", 1, 1),
        (b"[submodule \"a\"]\n\tpath = a\n[", 3, 4),
        (
            b"[submodule \"a\"]\r\n\tpath = a\r\n\n\t1path = a\r\n",
            4,
            4,
        ),
        // Where `char` is signed, Git does not skip a byte order mark.
        (b"\xef\xbb\xbf[submodule \"a\"]\n\tpath = a\n", 1, 1),
    ] {
        let shown = String::from_utf8_lossy(content);
        let refused = check_record(&[b".gitmodules"], EntryKind::Regular, content);
        assert_eq!(
            refused,
            Err(RecordError::GitmodulesParse { line }),
            "{shown:?}"
        );
        assert!(
            refused
                .unwrap_err()
                .to_string()
                .ends_with(&format!(": line {line}")),
            "{shown:?}"
        );
        let report = fsck_of(EntryKind::Regular, b".gitmodules", content);
        if cfg!(target_arch = "x86_64") || !content.starts_with(b"\xef") {
            assert!(reports(&report, "gitmodulesParse"), "{shown:?}: {report:?}");
            assert_eq!(repository.config_line(content), Some(git_line), "{shown:?}");
        }
    }
    // Where `char` is signed, Git reads the byte 0xff as the end, so Gits read it differently;
    // the line is the one that holds it.
    assert_eq!(
        check_record(
            &[b".gitmodules"],
            EntryKind::Regular,
            &modules(b"url = ../\xff")
        ),
        Err(RecordError::GitmodulesParse { line: 3 })
    );
    // What breaks a rule before Git stops reading is that rule's.
    assert_refused_as_git_fsck(
        b"[submodule \"a\"]\n\turl = -x\n[broken\n",
        RecordError::GitmodulesUrl,
        "gitmodulesUrl",
    );
    // Control: an empty file, one of comments, a value continued over two lines, and bytes
    // beyond ASCII in a value.
    for content in [
        &b""[..],
        b"; only\n# comments",
        b"[submodule \"a\"]\n\tpath = a\\\nb\n",
        b"[submodule \"a\"]\n\tpath = \xc3\xa9\n",
    ] {
        assert_taken_as_git_fsck(content);
    }
}
