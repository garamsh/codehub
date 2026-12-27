//! The GitHub side's history, read from a local clone with the `git` command.

use std::collections::BTreeMap;
use std::path::PathBuf;

use tokio::process::Command;

use crate::Stop;

/// A file as a commit holds it: its mode (`100644`, `100755`, `120000`) and its blob's name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEntry {
    /// The mode in Git's digits.
    pub mode: String,
    /// The blob's name in hex.
    pub blob: String,
}

/// What a commit does to one path: the file before and after, `None` where there is none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    /// The file at the first parent.
    pub before: Option<FileEntry>,
    /// The file at the commit.
    pub after: Option<FileEntry>,
}

/// A local clone.
pub struct Repository(PathBuf);

impl Repository {
    /// The clone at `path`.
    pub const fn new(path: PathBuf) -> Self {
        Self(path)
    }

    async fn run(&self, arguments: &[&str]) -> Result<Vec<u8>, Stop> {
        let output = Command::new("git")
            .arg("-C")
            .arg(&self.0)
            .args(arguments)
            .output()
            .await?;
        if !output.status.success() {
            return Err(Stop::Failed(format!(
                "git {}: {}",
                arguments.join(" "),
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(output.stdout)
    }

    async fn line(&self, arguments: &[&str]) -> Result<String, Stop> {
        Ok(String::from_utf8_lossy(&self.run(arguments).await?)
            .trim()
            .to_owned())
    }

    /// Fetches the remote `remote`.
    ///
    /// # Errors
    ///
    /// Fails where `git fetch` does.
    pub async fn fetch(&self, remote: &str) -> Result<(), Stop> {
        self.run(&["fetch", "--quiet", remote]).await.map(drop)
    }

    /// The commits from `from` to `to` along first parents, oldest first, `from` included.
    ///
    /// # Errors
    ///
    /// Fails where `from` is not on the first-parent line of `to`.
    pub async fn first_parents(&self, from: &str, to: &str) -> Result<Vec<String>, Stop> {
        let from = self
            .line(&["rev-parse", "--verify", &format!("{from}^{{commit}}")])
            .await?;
        let all = self.line(&["rev-list", "--first-parent", to]).await?;
        let mut commits = Vec::new();
        for commit in all.lines() {
            commits.push(commit.to_owned());
            if commit == from {
                commits.reverse();
                return Ok(commits);
            }
        }
        Err(Stop::Failed(format!(
            "{from} is not on the first-parent line of {to}"
        )))
    }

    /// The commit's subject line.
    ///
    /// # Errors
    ///
    /// Fails where there is no such commit.
    pub async fn subject(&self, commit: &str) -> Result<String, Stop> {
        self.line(&["show", "--no-patch", "--format=%s", commit])
            .await
    }

    /// The name of the commit's root folder.
    ///
    /// # Errors
    ///
    /// Fails where there is no such commit.
    pub async fn folder(&self, commit: &str) -> Result<String, Stop> {
        self.line(&["rev-parse", &format!("{commit}^{{tree}}")])
            .await
    }

    /// Every file of the commit, by path.
    ///
    /// # Errors
    ///
    /// Fails where there is no such commit or a path is not UTF-8.
    pub async fn files(&self, commit: &str) -> Result<BTreeMap<String, FileEntry>, Stop> {
        let listed = self.run(&["ls-tree", "-r", "-z", commit]).await?;
        let mut files = BTreeMap::new();
        for record in records(&listed) {
            // `<mode> <type> <name>\t<path>`
            let (entry, path) = text(record)?
                .split_once('\t')
                .ok_or_else(|| Stop::Failed("git ls-tree answered no path".to_owned()))?;
            let mut fields = entry.split(' ');
            if let (Some(mode), Some(_), Some(blob)) = (fields.next(), fields.next(), fields.next())
            {
                files.insert(
                    path.to_owned(),
                    FileEntry {
                        mode: mode.to_owned(),
                        blob: blob.to_owned(),
                    },
                );
            }
        }
        Ok(files)
    }

    /// What the commit changes against its first parent, by path; a rename is a deletion and an
    /// addition.
    ///
    /// # Errors
    ///
    /// Fails where the commit has no parent or a path is not UTF-8.
    pub async fn changes(&self, commit: &str) -> Result<BTreeMap<String, Change>, Stop> {
        let listed = self
            .run(&[
                "diff-tree",
                "-r",
                "-z",
                "--no-renames",
                &format!("{commit}^1"),
                commit,
            ])
            .await?;
        let mut records = records(&listed);
        let mut changes = BTreeMap::new();
        // `:<mode> <mode> <name> <name> <status>`, then the path.
        while let (Some(entry), Some(path)) = (records.next(), records.next()) {
            let mut fields = text(entry)?.trim_start_matches(':').split(' ');
            let (Some(old_mode), Some(new_mode), Some(old), Some(new)) =
                (fields.next(), fields.next(), fields.next(), fields.next())
            else {
                return Err(Stop::Failed("git diff-tree answered no entry".to_owned()));
            };
            let side = |mode: &str, blob: &str| {
                (mode != "000000").then(|| FileEntry {
                    mode: mode.to_owned(),
                    blob: blob.to_owned(),
                })
            };
            changes.insert(
                text(path)?.to_owned(),
                Change {
                    before: side(old_mode, old),
                    after: side(new_mode, new),
                },
            );
        }
        Ok(changes)
    }

    /// The bytes of the blob `name`.
    ///
    /// # Errors
    ///
    /// Fails where there is no such blob.
    pub async fn blob(&self, name: &str) -> Result<Vec<u8>, Stop> {
        self.run(&["cat-file", "blob", name]).await
    }
}

fn records(listed: &[u8]) -> impl Iterator<Item = &[u8]> {
    listed
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
}

fn text(bytes: &[u8]) -> Result<&str, Stop> {
    std::str::from_utf8(bytes).map_err(|_| Stop::Failed("a path is not UTF-8".to_owned()))
}
