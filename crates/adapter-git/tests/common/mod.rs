//! Repositories made with the `git` on the path, which the tests also run as the client, a
//! store of their objects read with `git-object`, and an HTTP server in the test's process that
//! answers Git's smart HTTP with `adapter-git`. Git is the program this crate exists to talk to,
//! so it runs as a fixture (`docs/convention/testing.md`, §Three layers).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use adapter_git::{
    ADVERTISEMENT_TYPE, RESULT_TYPE, Served, ServedRef, Version, advertise, upload_pack,
};
use git_object::{Object, ObjectFormat, ObjectKind, ObjectName};

/// A directory removed when it is dropped.
pub struct TempDir(pub PathBuf);

impl TempDir {
    /// A new empty directory named for `label`.
    ///
    /// # Panics
    ///
    /// Panics when the directory cannot be made.
    #[cfg(test)]
    pub fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "adapter-git-{label}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A `git` command in `dir` that reads no configuration of the machine and fixes the author.
#[cfg(test)]
pub fn git_command(dir: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_AUTHOR_NAME", "A")
        .env("GIT_AUTHOR_EMAIL", "a@example.invalid")
        .env("GIT_COMMITTER_NAME", "A")
        .env("GIT_COMMITTER_EMAIL", "a@example.invalid")
        .env("GIT_AUTHOR_DATE", "1700000000 +0900")
        .env("GIT_COMMITTER_DATE", "1700000000 +0900");
    for name in [
        "http_proxy",
        "HTTP_PROXY",
        "https_proxy",
        "HTTPS_PROXY",
        "all_proxy",
        "ALL_PROXY",
    ] {
        command.env_remove(name);
    }
    command
}

/// Runs `git` with `args` in `dir` and returns what it printed.
///
/// # Panics
///
/// Panics when `git` fails.
#[cfg(test)]
pub fn git(dir: &Path, args: &[&str]) -> String {
    git_with_input(dir, args, &[])
}

/// Runs `git` with `args` in `dir`, `input` on its standard input, and returns what it printed.
///
/// # Panics
///
/// Panics when `git` fails.
#[cfg(test)]
pub fn git_with_input(dir: &Path, args: &[&str], input: &[u8]) -> String {
    String::from_utf8(git_bytes(dir, args, input)).unwrap()
}

/// Runs `git` with `args` in `dir`, `input` on its standard input, and returns its output bytes.
///
/// # Panics
///
/// Panics when `git` fails.
#[cfg(test)]
pub fn git_bytes(dir: &Path, args: &[&str], input: &[u8]) -> Vec<u8> {
    let mut child = git_command(dir)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let input = input.to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let output = child.wait_with_output().unwrap();
    writer.join().unwrap().unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

/// The format's name as `git init --object-format` takes it.
#[must_use]
pub fn git_format(format: ObjectFormat) -> &'static str {
    match format {
        ObjectFormat::Sha1 => "sha1",
        ObjectFormat::Sha256 => "sha256",
    }
}

/// A repository of `format` in `dir`: a history on `main` whose files change a little in each
/// commit, so that a pack holds deltas; an executable, a link to `../../outside`, which climbs
/// above the repository, and a submodule; a branch `side` merged into `main`; an annotated tag
/// `v1`; and a commit on `hidden` that is not merged.
///
/// # Panics
///
/// Panics when `git` fails.
#[cfg(test)]
pub fn make_repository(dir: &Path, format: ObjectFormat) {
    git(
        dir,
        &[
            "init",
            "-q",
            "-b",
            "main",
            "--object-format",
            git_format(format),
        ],
    );
    let text: String = (0..200)
        .map(|line| format!("line {line} of a long file\n"))
        .collect();
    std::fs::write(dir.join("long.txt"), &text).unwrap();
    std::fs::write(dir.join("run.sh"), "#!/bin/sh\n").unwrap();
    git(dir, &["update-index", "--add", "--chmod=+x", "run.sh"]);
    std::os::unix::fs::symlink("../../outside", dir.join("link")).unwrap();
    git(dir, &["add", "long.txt", "link"]);
    let pinned = "1".repeat(format.name_len() * 2);
    git(
        dir,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{pinned},module"),
        ],
    );
    git(dir, &["commit", "-q", "-m", "first"]);
    for round in 0..6 {
        std::fs::write(dir.join("long.txt"), format!("{text}round {round}\n")).unwrap();
        git(
            dir,
            &["commit", "-q", "-a", "-m", &format!("round {round}")],
        );
    }
    git(dir, &["tag", "-a", "-m", "the first release", "v1"]);
    git(dir, &["checkout", "-q", "-b", "side"]);
    std::fs::write(dir.join("side.txt"), "side\n").unwrap();
    git(dir, &["add", "side.txt"]);
    git(dir, &["commit", "-q", "-m", "side"]);
    git(dir, &["checkout", "-q", "main"]);
    git(dir, &["merge", "-q", "--no-ff", "-m", "merge side", "side"]);
    git(dir, &["checkout", "-q", "-b", "hidden"]);
    std::fs::write(dir.join("hidden.txt"), "not served\n").unwrap();
    git(dir, &["add", "hidden.txt"]);
    git(dir, &["commit", "-q", "-m", "hidden"]);
    git(dir, &["checkout", "-q", "main"]);
}

/// Every object of the repository in `dir`, read with `git-object` from what
/// `git cat-file --batch-all-objects --batch` prints.
///
/// # Panics
///
/// Panics when `git` fails or an object does not parse.
#[cfg(test)]
pub fn store_of(dir: &Path, format: ObjectFormat) -> HashMap<ObjectName, Object> {
    let output = git_bytes(
        dir,
        &["cat-file", "--batch-all-objects", "--batch", "--unordered"],
        &[],
    );
    let mut store = HashMap::new();
    let mut rest = &output[..];
    while !rest.is_empty() {
        let end = rest.iter().position(|byte| *byte == b'\n').unwrap();
        let header = std::str::from_utf8(&rest[..end]).unwrap();
        let mut words = header.split(' ');
        let name = ObjectName::from_hex(format, words.next().unwrap().as_bytes()).unwrap();
        let kind = ObjectKind::from_git_word(words.next().unwrap().as_bytes()).unwrap();
        let size: usize = words.next().unwrap().parse().unwrap();
        let bytes = rest[end + 1..end + 1 + size].to_vec();
        rest = &rest[end + 2 + size..];
        let object = Object::parse(format, kind, bytes).unwrap();
        assert_eq!(object.name(format).unwrap(), name);
        store.insert(name, object);
    }
    store
}

/// The name `revision` has in the repository in `dir`.
///
/// # Panics
///
/// Panics when `git` fails or prints no name.
#[cfg(test)]
pub fn rev_parse(dir: &Path, format: ObjectFormat, revision: &str) -> ObjectName {
    let hex = git(dir, &["rev-parse", revision]);
    ObjectName::from_hex(format, hex.trim().as_bytes()).unwrap()
}

/// What the test server serves.
pub struct Repository {
    /// The repository's format.
    pub format: ObjectFormat,
    /// Its objects.
    pub store: HashMap<ObjectName, Object>,
    /// The served refs.
    pub refs: Vec<ServedRef>,
    /// The ref `HEAD` points at.
    pub head: Vec<u8>,
}

/// Each request the test server answered: its path, the version it spoke and the body it sent.
pub type Log = Arc<Mutex<Vec<(String, Version, Vec<u8>)>>>;

/// Serves `repository` over smart HTTP at `http://127.0.0.1:<port>/repo.git` until the test's
/// process ends, and returns the address and the log of what it answered.
///
/// # Panics
///
/// Panics when no port can be bound.
#[cfg(test)]
pub fn serve(repository: Arc<Mutex<Repository>>) -> (String, Log) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}/repo.git", listener.local_addr().unwrap());
    let log: Log = Arc::default();
    let thread_log = Arc::clone(&log);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let repository = Arc::clone(&repository);
            let log = Arc::clone(&thread_log);
            std::thread::spawn(move || connection(stream, &repository, &log));
        }
    });
    (address, log)
}

#[cfg(test)]
fn connection(stream: TcpStream, repository: &Mutex<Repository>, log: &Log) {
    let mut writer = stream.try_clone().unwrap();
    let mut reader = BufReader::new(stream);
    loop {
        let mut request_line = String::new();
        if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
            return;
        }
        let mut headers = HashMap::new();
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            let (name, value) = line.split_once(':').unwrap();
            headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
        }
        let mut body = Vec::new();
        if let Some(length) = headers.get("content-length") {
            body.resize(length.parse().unwrap(), 0);
            reader.read_exact(&mut body).unwrap();
        } else if headers.get("transfer-encoding").map(String::as_str) == Some("chunked") {
            loop {
                let mut size = String::new();
                reader.read_line(&mut size).unwrap();
                let size = usize::from_str_radix(size.trim(), 16).unwrap();
                let mut chunk = vec![0; size + 2];
                reader.read_exact(&mut chunk).unwrap();
                if size == 0 {
                    break;
                }
                body.extend_from_slice(&chunk[..size]);
            }
        }
        if headers.get("content-encoding").map(String::as_str) == Some("gzip") {
            let mut inflated = Vec::new();
            flate2::read::GzDecoder::new(&body[..])
                .read_to_end(&mut inflated)
                .unwrap();
            body = inflated;
        }
        let version = Version::requested(headers.get("git-protocol").map(String::as_bytes));
        let path = request_line.split(' ').nth(1).unwrap_or("").to_owned();
        let repository = repository.lock().unwrap();
        let served = Served {
            format: repository.format,
            refs: &repository.refs,
            head: Some(&repository.head),
        };
        let lookup = |name: &ObjectName| Ok::<_, String>(repository.store.get(name).cloned());
        let (status, content_type, answer) =
            if path == "/repo.git/info/refs?service=git-upload-pack" {
                match advertise(version, served, lookup) {
                    Ok(answer) => ("200 OK", ADVERTISEMENT_TYPE, answer),
                    Err(error) => (
                        "500 Internal Server Error",
                        "text/plain",
                        error.to_string().into_bytes(),
                    ),
                }
            } else if path == "/repo.git/git-upload-pack" {
                match upload_pack(version, served, &body, lookup) {
                    Ok(answer) => ("200 OK", RESULT_TYPE, answer),
                    Err(error) => (
                        "500 Internal Server Error",
                        "text/plain",
                        error.to_string().into_bytes(),
                    ),
                }
            } else {
                ("404 Not Found", "text/plain", Vec::new())
            };
        drop(repository);
        log.lock().unwrap().push((path, version, answer.clone()));
        let head = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-cache\r\n\r\n",
            answer.len()
        );
        if writer.write_all(head.as_bytes()).is_err() || writer.write_all(&answer).is_err() {
            return;
        }
    }
}
