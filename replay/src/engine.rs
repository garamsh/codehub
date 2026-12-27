//! The replay: each commit's changes landed on the base they were made on, and the folder
//! codehub then holds compared with Git's.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use loadtest::api::address;
use serde_json::{Value, json};

use crate::Stop;
use crate::codehub::{Caller, Check, Checks, Codehub, Listed, Refusal};
use crate::git::{Change, FileEntry, Repository};
use crate::record::{CheckRun, Event, Record};
use crate::targets;
use crate::token::Token;
use crate::tree::{blob_name, folder_name};

/// The tries a step gets before the replay stops, to be resumed later.
const TRIES: u32 = 8;

/// The longest wait between two tries.
const LONGEST_WAIT: Duration = Duration::from_secs(60);

/// The looks at a landing that lists no check before it is taken to have none.
const EMPTY_LOOKS: u32 = 3;

/// The looks a failed blocking check gets to show its revert.
const REVERT_LOOKS: u32 = 3;

/// What the answers about one landing's checks have told so far.
#[derive(Default)]
struct Looks {
    /// How long after the landing codehub first said it had planned the checks.
    planned_after_ms: Option<u64>,
    empty: u32,
    unreverted: u32,
}

impl Looks {
    /// Takes an answer read `after_ms` after the landing; true where it is how the checks ended.
    fn conclude(&mut self, answer: &Checks, after_ms: u64) -> bool {
        match answer.planned {
            Some(false) => return false,
            Some(true) => {
                self.planned_after_ms.get_or_insert(after_ms);
            }
            None => {}
        }
        if answer.checks.is_empty() {
            self.empty += 1;
            return answer.planned.is_some() || self.empty == EMPTY_LOOKS;
        }
        if !answer.checks.iter().all(Check::ended) {
            return false;
        }
        let owed = answer
            .checks
            .iter()
            .any(|check| check.blocking && check.state == "failed" && !reverted(check));
        self.unreverted += 1;
        !owed || self.unreverted == REVERT_LOOKS
    }
}

/// The most of a check's output the record keeps.
const TAIL: usize = 1000;

/// How the replay waits for the checks of a landing before it takes the next commit.
#[derive(Clone, Copy, Debug)]
pub struct Wait {
    /// The time between two looks.
    pub every: Duration,
    /// The longest one landing is waited for.
    pub limit: Duration,
}

/// The largest file the API takes whole (ADR 0082).
const WHOLE_FILE_MAX: usize = 8 * 1024 * 1024;

/// What the replay runs on.
pub struct Replay {
    /// The GitHub side's clone.
    pub git: Repository,
    /// The codehub side's repository.
    pub codehub: Codehub,
    /// Where the access token is read from before each step.
    pub token: Token,
    /// None where the replay does not wait for checks.
    pub wait: Option<Wait>,
    /// What was done so far.
    pub record: Record,
    /// Files codehub holds besides Git's, seeded with the first commit and left out of every
    /// comparison, by path.
    pub extra: BTreeMap<String, Vec<u8>>,
    /// The `Makefile` targets each check calls; empty where none are looked for.
    pub targets: BTreeMap<String, Vec<String>>,
    /// The commit codehub was built from, for the record; none where not told.
    pub server: Option<String>,
    /// The Git name of the content at each address read from codehub.
    names: HashMap<String, String>,
}

/// What a step ended with.
enum Outcome {
    Landed(String),
    Refused(String, Vec<String>),
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

fn kind_of(mode: &str) -> Option<&'static str> {
    match mode {
        "100644" => Some("regular"),
        "100755" => Some("executable"),
        "120000" => Some("symlink"),
        _ => None,
    }
}

fn mode_of(kind: &str) -> Result<&'static str, Stop> {
    match kind {
        "regular" => Ok("100644"),
        "executable" => Ok("100755"),
        "symlink" => Ok("120000"),
        other => Err(Stop::Failed(format!("codehub answered the kind {other}"))),
    }
}

impl Replay {
    /// A replay that has read nothing from codehub yet.
    pub fn new(
        git: Repository,
        codehub: Codehub,
        token: Token,
        wait: Option<Wait>,
        record: Record,
        extra: BTreeMap<String, Vec<u8>>,
    ) -> Self {
        Self {
            git,
            codehub,
            token,
            wait,
            record,
            extra,
            targets: BTreeMap::new(),
            server: None,
            names: HashMap::new(),
        }
    }

    /// Replays those of `commits` the record does not hold, in their order. The first commit of
    /// the record is seeded as a whole; every later one as its changes.
    ///
    /// # Errors
    ///
    /// Fails where codehub stays unavailable, the clone cannot be read or the record is of
    /// another replay.
    pub async fn run(&mut self, commits: &[String]) -> Result<(), Stop> {
        let Some(first) = commits.first() else {
            return Ok(());
        };
        self.start(first)?;
        self.codehub
            .caller(self.token.read().await?)
            .check_access()
            .await?;
        for commit in commits {
            if self.record.done().contains(commit.as_str()) {
                self.wait_for_checks(commit).await?;
                continue;
            }
            let seed = commit == first;
            let mut wait = Duration::from_secs(1);
            let mut tries = 1;
            while let Err(stop) = self.step(commit, seed).await {
                let Stop::Unavailable(detail) = &stop else {
                    return Err(stop);
                };
                self.record.add(Event::Unavailable {
                    at_ms: now_ms(),
                    detail: detail.clone(),
                })?;
                if tries == TRIES {
                    return Err(stop);
                }
                tries += 1;
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(LONGEST_WAIT);
            }
            self.wait_for_checks(commit).await?;
        }
        Ok(())
    }

    fn start(&mut self, from: &str) -> Result<(), Stop> {
        let asked = Event::Start {
            from: from.to_owned(),
            extra: self.extra.keys().cloned().collect(),
            server: self.server.clone(),
        };
        match self.record.events().first() {
            None => self.record.add(asked),
            Some(held) if *held == asked => Ok(()),
            Some(held) => Err(Stop::Failed(format!(
                "the record was started with {held:?}, not {asked:?}"
            ))),
        }
    }

    /// The changes of `commit`: all of its files where it seeds the repository.
    async fn changes(&self, commit: &str, seed: bool) -> Result<BTreeMap<String, Change>, Stop> {
        let mut changes = if seed {
            self.git
                .files(commit)
                .await?
                .into_iter()
                .map(|(path, after)| {
                    let change = Change {
                        before: None,
                        after: Some(after),
                    };
                    (path, change)
                })
                .collect()
        } else {
            self.git.changes(commit).await?
        };
        changes.retain(|path, _| !self.extra.contains_key(path));
        Ok(changes)
    }

    /// The files of `changeset` as Git would hold them, the extra ones left out.
    async fn held(
        &mut self,
        token: &str,
        changeset: &str,
        only: Option<&BTreeSet<&str>>,
    ) -> Result<BTreeMap<String, FileEntry>, Stop> {
        let caller = self.codehub.caller(token.to_owned());
        let listed: Vec<Listed> = caller
            .files(changeset)
            .await?
            .map_err(|refusal| Stop::Failed(refusal.detail))?;
        let mut held = BTreeMap::new();
        for file in listed {
            if self.extra.contains_key(&file.path)
                || only.is_some_and(|only| !only.contains(file.path.as_str()))
            {
                continue;
            }
            let blob = if let Some(name) = self.names.get(&file.content) {
                name.clone()
            } else {
                let name = blob_name(&caller.download(&file).await?)?;
                self.names.insert(file.content.clone(), name.clone());
                name
            };
            let mode = mode_of(&file.kind)?.to_owned();
            held.insert(file.path, FileEntry { mode, blob });
        }
        Ok(held)
    }

    /// Where the replay waits and `commit` landed without its checks recorded yet, waits until
    /// they have ended and records them.
    async fn wait_for_checks(&mut self, commit: &str) -> Result<(), Stop> {
        let Some(wait) = self.wait else {
            return Ok(());
        };
        let mut landing = None;
        for event in self.record.events() {
            match event {
                Event::Landed {
                    commit: of,
                    changeset,
                    landed_ms,
                    ..
                } if of == commit => landing = Some((changeset.clone(), *landed_ms)),
                Event::Checked { commit: of, .. } if of == commit => return Ok(()),
                Event::Start { .. }
                | Event::Landed { .. }
                | Event::Refused { .. }
                | Event::Absent { .. }
                | Event::Unavailable { .. }
                | Event::Checked { .. } => {}
            }
        }
        let Some((changeset, landed_ms)) = landing else {
            return Ok(());
        };
        let began = now_ms();
        let mut started: HashMap<String, u64> = HashMap::new();
        let mut ran: HashMap<String, u64> = HashMap::new();
        let mut last = Checks::default();
        let mut looks = Looks::default();
        let ended = loop {
            let caller = self.codehub.caller(self.token.read().await?);
            let answered = match caller.checks(&changeset).await {
                Ok(Ok(answer)) => {
                    last = answer;
                    true
                }
                Ok(Err(refusal)) => return Err(Stop::Failed(refusal.detail)),
                Err(Stop::Unavailable(detail)) => {
                    self.record.add(Event::Unavailable {
                        at_ms: now_ms(),
                        detail,
                    })?;
                    false
                }
                Err(stop) => return Err(stop),
            };
            let after = now_ms().saturating_sub(landed_ms);
            for check in &last.checks {
                if check.state == "running" {
                    started.entry(check.name.clone()).or_insert(after);
                } else if check.ended()
                    && let Some(start) = started.get(&check.name)
                {
                    ran.entry(check.name.clone())
                        .or_insert(after.saturating_sub(*start));
                }
            }
            if answered && looks.conclude(&last, after) {
                break Some(after);
            }
            if u128::from(now_ms().saturating_sub(began)) >= wait.limit.as_millis() {
                break None;
            }
            tokio::time::sleep(wait.every).await;
        };
        let reverted = last.checks.iter().any(reverted);
        let checks = last
            .checks
            .into_iter()
            .map(|check| CheckRun {
                started_after_ms: started.get(&check.name).copied(),
                ran_ms: ran.get(&check.name).copied(),
                exit_code: check.exit_code,
                tail: match check.output_tail {
                    Some(output) if check.state != "passed" => tail(&output),
                    _ => String::new(),
                },
                name: check.name,
                state: check.state,
                blocking: check.blocking,
            })
            .collect();
        self.record.add(Event::Checked {
            commit: commit.to_owned(),
            after_ms: ended,
            planned_after_ms: looks.planned_after_ms,
            checks,
            reverted,
        })
    }

    /// Replays one commit and records how it ended. Run again after a failure at any point, it
    /// lands the commit no second time: a base that already holds the commit's changes is
    /// recorded as that landing.
    async fn step(&mut self, commit: &str, seed: bool) -> Result<(), Stop> {
        let asked_ms = now_ms();
        let token = self.token.read().await?;
        let changes = self.changes(commit, seed).await?;
        let paths: Vec<String> = changes.keys().cloned().collect();
        let draft = format!("replay-{}", commit.get(..16).unwrap_or(commit));
        match self.land(&token, commit, &draft, seed, &changes).await? {
            Outcome::Landed(changeset) => {
                let landed_ms = now_ms();
                let held = self.held(&token, &changeset, None).await?;
                let same = folder_name(&held)? == self.expected(commit).await?;
                let differs = if same {
                    Vec::new()
                } else {
                    differing(&held, &self.git.files(commit).await?, &self.extra)
                };
                self.record_absent(commit).await?;
                self.record.add(Event::Landed {
                    commit: commit.to_owned(),
                    changeset,
                    asked_ms,
                    landed_ms,
                    paths,
                    same,
                    differs,
                })
            }
            Outcome::Refused(reason, about) => {
                let about = if about.is_empty() {
                    paths.clone()
                } else {
                    about
                };
                let held_by = self.holding(&about);
                self.record.add(Event::Refused {
                    commit: commit.to_owned(),
                    reason,
                    paths: about,
                    changes: paths,
                    held_by,
                })
            }
        }
    }

    /// Records the targets `commit` lacks of those the checks call.
    async fn record_absent(&mut self, commit: &str) -> Result<(), Stop> {
        if self.targets.is_empty() {
            return Ok(());
        }
        let Some(entry) = self.git.files(commit).await?.remove("Makefile") else {
            return Ok(());
        };
        let makefile = self.git.blob(&entry.blob).await?;
        let checks = targets::absent(&String::from_utf8_lossy(&makefile), &self.targets);
        if checks.is_empty() {
            return Ok(());
        }
        self.record.add(Event::Absent {
            commit: commit.to_owned(),
            checks,
        })
    }

    /// The name Git gives the folder codehub should hold after `commit`, the extra paths left
    /// out: the commit's own where there are none.
    async fn expected(&self, commit: &str) -> Result<String, Stop> {
        if self.extra.is_empty() {
            return self.git.folder(commit).await;
        }
        let mut files = self.git.files(commit).await?;
        files.retain(|path, _| !self.extra.contains_key(path));
        folder_name(&files)
    }

    /// The commits refused or reverted that change one of `paths`.
    fn holding(&self, paths: &[String]) -> Vec<String> {
        let mut landed: HashMap<&str, &[String]> = HashMap::new();
        let mut holding = Vec::new();
        for event in self.record.events() {
            let (commit, changes) = match event {
                Event::Landed { commit, paths, .. } => {
                    landed.insert(commit, paths);
                    continue;
                }
                Event::Refused {
                    commit, changes, ..
                } => (commit, changes.as_slice()),
                Event::Checked {
                    commit,
                    reverted: true,
                    ..
                } => (
                    commit,
                    landed.get(commit.as_str()).copied().unwrap_or_default(),
                ),
                Event::Start { .. }
                | Event::Absent { .. }
                | Event::Unavailable { .. }
                | Event::Checked { .. } => continue,
            };
            if changes.iter().any(|path| paths.contains(path)) {
                holding.push(commit.clone());
            }
        }
        holding
    }

    async fn land(
        &mut self,
        token: &str,
        commit: &str,
        draft: &str,
        seed: bool,
        changes: &BTreeMap<String, Change>,
    ) -> Result<Outcome, Stop> {
        let refused = |refusal: Refusal| Outcome::Refused(refusal.detail, refusal.paths);
        if changes.is_empty() {
            return Ok(Outcome::Refused(
                "the commit changes no file".to_owned(),
                Vec::new(),
            ));
        }
        let caller = self.codehub.caller(token.to_owned());
        // A draft an interrupted try left may be based on an older main.
        let mut workspace = match caller.open(draft).await? {
            Ok(workspace) => workspace,
            Err(refusal) => return Ok(refused(refusal)),
        };
        if workspace.version > 0 {
            if let Err(refusal) = caller.discard(draft, workspace.version).await? {
                return Ok(refused(refusal));
            }
            workspace = match caller.open(draft).await? {
                Ok(workspace) => workspace,
                Err(refusal) => return Ok(refused(refusal)),
            };
        }
        let only: BTreeSet<&str> = changes.keys().map(String::as_str).collect();
        let base = match &workspace.base {
            Some(changeset) => self.held(token, changeset, Some(&only)).await?,
            None => BTreeMap::new(),
        };
        let caller = self.codehub.caller(token.to_owned());
        let mark = format!("Replay-of: {commit}");
        if changes
            .iter()
            .all(|(path, change)| base.get(path) == change.after.as_ref())
        {
            return Ok(match already(&caller, changes, &mark).await? {
                Some(changeset) => Outcome::Landed(changeset),
                None => Outcome::Refused(
                    "main already holds these changes under no landing of this commit".to_owned(),
                    Vec::new(),
                ),
            });
        }
        let other: Vec<String> = changes
            .iter()
            .filter(|(path, change)| base.get(*path) != change.before.as_ref())
            .map(|(path, _)| path.clone())
            .collect();
        if !other.is_empty() {
            return Ok(Outcome::Refused(
                "codehub's base is not the commit's".to_owned(),
                other,
            ));
        }
        let mut recorded = Vec::new();
        let mut contents = Vec::new();
        for (path, change) in changes {
            let Some(after) = &change.after else {
                recorded.push(json!({ "path": path, "action": "delete" }));
                continue;
            };
            let Some(kind) = kind_of(&after.mode) else {
                return Ok(Outcome::Refused(
                    format!("mode {} is not a file codehub holds", after.mode),
                    vec![path.clone()],
                ));
            };
            let content = self.git.blob(&after.blob).await?;
            recorded.push(file_change(path, kind, &content));
            contents.push((path, content));
        }
        if seed {
            for (path, content) in &self.extra {
                recorded.push(file_change(path, "regular", content));
                contents.push((path, content.clone()));
            }
        }
        if let Some((path, _)) = contents
            .iter()
            .find(|(_, content)| content.len() > WHOLE_FILE_MAX)
        {
            return Ok(Outcome::Refused(
                "a file over 8 MiB, which the replay does not upload in chunks".to_owned(),
                vec![(*path).clone()],
            ));
        }
        let contents: Vec<Vec<u8>> = contents.into_iter().map(|(_, content)| content).collect();
        if let Err(refusal) = caller.upload(draft, &contents).await? {
            return Ok(refused(refusal));
        }
        if let Err(refusal) = caller.snapshot(draft, &recorded).await? {
            return Ok(refused(refusal));
        }
        let message = format!("{}\n\n{mark}", self.git.subject(commit).await?);
        Ok(match caller.land(draft, &message).await? {
            Ok(changeset) => Outcome::Landed(changeset),
            Err(refusal) => refused(refusal),
        })
    }
}

/// Whether the check's failure has reverted its landing.
fn reverted(check: &Check) -> bool {
    check
        .revert
        .as_ref()
        .and_then(|revert| revert.get("outcome")?.as_str())
        == Some("landed")
}

/// The last [`TAIL`] characters of `output`.
fn tail(output: &str) -> String {
    let skipped = output.chars().count().saturating_sub(TAIL);
    output.chars().skip(skipped).collect()
}

fn file_change(path: &str, kind: &str, content: &[u8]) -> Value {
    json!({ "path": path, "action": "file", "kind": kind, "content": address(content) })
}

/// The changeset an earlier try landed `changes` as, where `main` holds them.
async fn already(
    caller: &Caller<'_>,
    changes: &BTreeMap<String, Change>,
    mark: &str,
) -> Result<Option<String>, Stop> {
    for (path, change) in changes {
        if change.after.is_some() {
            return caller.landing_of(path, mark).await;
        }
    }
    // A commit that only deletes leaves no version to read its message from.
    Ok(caller.main().await?.ok())
}

/// The paths whose file differs between codehub and the commit, the extra ones left out.
fn differing(
    held: &BTreeMap<String, FileEntry>,
    git: &BTreeMap<String, FileEntry>,
    extra: &BTreeMap<String, Vec<u8>>,
) -> Vec<String> {
    let paths: BTreeSet<&String> = held.keys().chain(git.keys()).collect();
    paths
        .into_iter()
        .filter(|path| !extra.contains_key(*path) && held.get(*path) != git.get(*path))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(planned: Option<bool>, states: &[&str]) -> Checks {
        Checks {
            checks: states
                .iter()
                .map(|state| Check {
                    name: "test".to_owned(),
                    blocking: true,
                    exit_code: None,
                    output_tail: None,
                    state: (*state).to_owned(),
                    revert: None,
                })
                .collect(),
            planned,
        }
    }

    #[test]
    fn concludes_nothing_before_codehub_has_planned_the_checks() {
        let mut looks = Looks::default();
        for after in 0..EMPTY_LOOKS + 1 {
            assert!(!looks.conclude(&answer(Some(false), &[]), u64::from(after)));
        }
        assert!(!looks.conclude(&answer(Some(false), &["passed"]), 800));
        assert_eq!(looks.planned_after_ms, None);
        assert!(!looks.conclude(&answer(Some(true), &["running"]), 900));
        assert!(looks.conclude(&answer(Some(true), &["passed"]), 1500));
        assert_eq!(looks.planned_after_ms, Some(900));
        assert!(Looks::default().conclude(&answer(Some(true), &[]), 5));
    }

    #[test]
    fn takes_an_empty_list_for_none_after_a_few_looks_where_the_server_says_no_more() {
        let mut looks = Looks::default();
        let told: Vec<bool> = (0..EMPTY_LOOKS)
            .map(|_| looks.conclude(&answer(None, &[]), 0))
            .collect();
        assert_eq!(told, [false, false, true]);
    }
}
