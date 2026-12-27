//! What the replay did, one JSON line per event in a file that only grows: what a later run
//! resumes from, and what the report is computed from.

use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::Stop;
use crate::targets::Absent;

/// One event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "lowercase")]
pub enum Event {
    /// The first line: what the replay seeded from and the paths codehub holds besides Git's.
    Start {
        /// The seeded commit.
        from: String,
        /// The paths of `--extra`.
        extra: Vec<String>,
        /// The commit the codehub replayed into was built from; none where not told.
        #[serde(default)]
        server: Option<String>,
    },
    /// A commit landed.
    Landed {
        /// The commit.
        commit: String,
        /// The changeset it landed as.
        changeset: String,
        /// When the replay began on it, in milliseconds since 1970.
        asked_ms: u64,
        /// When the landing was answered.
        landed_ms: u64,
        /// The paths the commit changes.
        paths: Vec<String>,
        /// Whether codehub's folder has the name Git gives the commit's.
        same: bool,
        /// The paths that differ where it has not.
        differs: Vec<String>,
    },
    /// A commit codehub did not take.
    Refused {
        /// The commit.
        commit: String,
        /// Why.
        reason: String,
        /// The paths the reason is about.
        paths: Vec<String>,
        /// The paths the commit changes.
        changes: Vec<String>,
        /// The earlier commits not landed that change one of those paths.
        held_by: Vec<String>,
    },
    /// The targets the checks of a commit's landing could not run, the commit lacking them;
    /// written before its landing.
    Absent {
        /// The commit.
        commit: String,
        /// The checks that lacked one.
        checks: Vec<Absent>,
    },
    /// codehub did not answer, or answered that it could not.
    Unavailable {
        /// When.
        at_ms: u64,
        /// What happened.
        detail: String,
    },
    /// What became of the checks of a landing, as the replay saw them by polling.
    Checked {
        /// The commit.
        commit: String,
        /// How long after the landing they were first seen all ended; none where the replay
        /// stopped waiting first.
        after_ms: Option<u64>,
        /// How long after the landing codehub first said it had planned them; none from a server
        /// that does not say.
        #[serde(default)]
        planned_after_ms: Option<u64>,
        /// The checks, as last read.
        checks: Vec<CheckRun>,
        /// Whether a failing check reverted the landing.
        reverted: bool,
    },
}

/// One check of a landing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckRun {
    /// The check's id.
    pub name: String,
    /// Its state, as the API names it.
    pub state: String,
    /// How long after the landing it was first seen running; none where no look saw it run.
    pub started_after_ms: Option<u64>,
    /// How long from then until it was first seen ended.
    pub ran_ms: Option<u64>,
    /// What the command exited with.
    pub exit_code: Option<i64>,
    /// The end of what it printed, where it did not pass.
    pub tail: String,
    /// Whether its failure reverts the landing.
    #[serde(default = "blocks")]
    pub blocking: bool,
}

/// Records from before the field was kept are of blocking checks.
fn blocks() -> bool {
    true
}

/// The record of one replay.
pub struct Record {
    file: File,
    events: Vec<Event>,
}

/// The events of the record at `path`; none where there is no file.
///
/// # Errors
///
/// Fails where the file cannot be read or a whole line of it is not an event.
pub fn read(path: &Path) -> Result<Vec<Event>, Stop> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error.into()),
    };
    // A line a kill cut short has no newline: its event was not recorded.
    text.split_inclusive('\n')
        .filter(|line| line.ends_with('\n'))
        .map(|line| {
            serde_json::from_str(line)
                .map_err(|error| Stop::Failed(format!("{}: {error}", path.display())))
        })
        .collect()
}

impl Record {
    /// Opens the record at `path`, making it where there is none.
    ///
    /// # Errors
    ///
    /// Fails where [`read`] does or the file cannot be written.
    pub fn open(path: &Path) -> Result<Self, Stop> {
        let events = read(path)?;
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        // Drops what a kill cut short, so the next line starts at a line's start.
        let whole = std::fs::read(path)?
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |last| last + 1);
        file.set_len(u64::try_from(whole).map_err(|error| Stop::Failed(error.to_string()))?)?;
        Ok(Self { file, events })
    }

    /// The events so far.
    pub fn events(&self) -> &[Event] {
        &self.events
    }

    /// Appends `event` and has it on disk before answering.
    ///
    /// # Errors
    ///
    /// Fails where the file cannot be written.
    pub fn add(&mut self, event: Event) -> Result<(), Stop> {
        let mut line =
            serde_json::to_string(&event).map_err(|error| Stop::Failed(error.to_string()))?;
        line.push('\n');
        self.file.write_all(line.as_bytes())?;
        self.file.sync_data()?;
        self.events.push(event);
        Ok(())
    }

    /// The commits that landed or were refused, which a later run does not take again.
    pub fn done(&self) -> BTreeSet<&str> {
        self.events
            .iter()
            .filter_map(|event| match event {
                Event::Landed { commit, .. } | Event::Refused { commit, .. } => {
                    Some(commit.as_str())
                }
                Event::Start { .. }
                | Event::Absent { .. }
                | Event::Unavailable { .. }
                | Event::Checked { .. } => None,
            })
            .collect()
    }
}
