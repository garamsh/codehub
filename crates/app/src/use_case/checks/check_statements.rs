//! States in the ledger what each check concluded (ADR 0118, ADR 0129).
//!
//! A job that ends with a conclusion becomes one statement of the checks system on the version
//! its changeset landed as. The statement's id is made from the job, so a conclusion stated again,
//! where marking the job failed or another worker was quicker, is refused as taken and adds
//! nothing. A changeset that `main` moved to without a record has no version, and its jobs are
//! marked with nothing said.

use std::sync::Arc;
use std::time::Duration;

use ledger::domain::digest::CommitName;
use ledger::domain::field::{Count, Id, Spelled, Text, Time};
use ledger::domain::record::{
    About, Commit, Conclusion, Content, Header, Kind, NewStatement, Recorded, StatementRecord,
};
use ledger::domain::who::{CHECKS, Who};
use ledger::port::driven::landings::Landings;
use ledger::port::driven::ledger::{ChangeHistory, Ledger, LedgerError};

use crate::domain::checks::check::CheckKey;
use crate::domain::checks::job::{Job, JobState};
use crate::domain::store::address::Address;
use crate::port::driven::checks::unstated_jobs::UnstatedJobs;
use crate::use_case::environment::BackgroundEnvironment;
use crate::use_case::organisation::relay::IDLE_WAIT;

/// How long [`CheckStatements::run`] waits after a pass that could not state a job.
pub const RETRY_WAIT: Duration = Duration::from_secs(60);

/// How many jobs are read at a time.
const PAGE: usize = 64;

/// States the conclusions of jobs that have ended.
pub struct CheckStatements<E> {
    jobs: Arc<dyn UnstatedJobs>,
    landings: Arc<dyn Landings>,
    ledger: Arc<dyn Ledger>,
    environment: Arc<E>,
}

/// Whether `job` stands for definitions that could not be read, rather than for a check. A check
/// is keyed before it is queued, so one that failed has a key, and only such a job fails with none.
/// Its name does not tell: a check may be given any name.
fn defines_no_check(job: &Job) -> bool {
    job.state == JobState::Failed && job.key.is_none()
}

/// What `job` concluded; none for a job with no conclusion. A job that failed without its command
/// exiting with another code than 0 ran no check to an answer.
fn conclusion(job: &Job) -> Option<Conclusion> {
    match job.state {
        JobState::Passed | JobState::Cached => Some(Conclusion::Passed),
        JobState::Failed => Some(match job.exit_code {
            Some(code) if code != 0 => Conclusion::Failed,
            _ => Conclusion::CouldNotRun,
        }),
        JobState::TimedOut => Some(Conclusion::TimedOut),
        JobState::Cancelled => Some(Conclusion::Cancelled),
        JobState::Waiting | JobState::Queued | JobState::Running { .. } | JobState::Skipped => None,
    }
}

/// `address`'s digest as the digest named `form`.
fn digest(form: &str, address: Address) -> Text {
    let hex: String = address
        .digest()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Text::new(format!("{form}:{hex}").into_bytes())
}

/// What a statement of `job`'s conclusion says. Definitions that could not be read are no check,
/// so only their folder is named.
fn content(job: &Job, conclusion: Conclusion) -> Content {
    let folder = job.check.folder.components();
    let path = (!folder.is_empty()).then(|| {
        let folder: Vec<&[u8]> = folder
            .iter()
            .map(|component| component.as_bytes())
            .collect();
        Text::new(folder.join(&b'/'))
    });
    let read = !defines_no_check(job);
    Content {
        conclusion: Some(Spelled::from(conclusion)),
        check: read.then(|| Text::new(job.check.name.to_string().into_bytes())),
        path,
        definition: read.then(|| {
            digest(
                "definition-v1",
                CheckKey::new(&job.check, &[], &[]).address(),
            )
        }),
        key: job.key.map(|key| digest("key-v1", key.address())),
        report: (!job.output.is_empty()).then(|| digest("report-v1", Address::of(&job.output))),
    }
}

/// The id of the statement of `job`'s conclusion: the same each time the job is stated.
fn statement_id(job: &Job) -> Id {
    let named = format!(
        "check-statement:{}:{}:{}:{}",
        job.repository,
        job.id,
        job.changeset,
        job.check.id()
    );
    let mut random = [0; 10];
    for (slot, byte) in random
        .iter_mut()
        .zip(Address::of(named.as_bytes()).digest())
    {
        *slot = *byte;
    }
    Id::new_v7(0, random)
}

/// The latest statement of the checks system in `history` about `version` and the check `said`
/// names, which the next one replaces.
fn replaced(history: &ChangeHistory, version: Count, said: &Content) -> Option<Id> {
    history
        .statements
        .iter()
        .map(|Recorded { record, .. }| record)
        .filter(|StatementRecord { given, .. }| {
            given.header.who.principal == CHECKS
                && given.kind == Kind::Check
                && matches!(given.about, About::Version { version: about, .. } if about == version)
                && given.content.check == said.check
                && given.content.path == said.path
        })
        .max_by_key(|record| record.generation)
        .map(|record| record.given.id)
}

impl<E> CheckStatements<E>
where
    E: BackgroundEnvironment + Send + Sync,
{
    /// Statements of the jobs of `jobs`, in `ledger`, on the versions `landings` says each
    /// changeset arrived as.
    pub fn new(
        jobs: Arc<dyn UnstatedJobs>,
        landings: Arc<dyn Landings>,
        ledger: Arc<dyn Ledger>,
        environment: Arc<E>,
    ) -> Self {
        Self {
            jobs,
            landings,
            ledger,
            environment,
        }
    }

    /// States what ends until the future is dropped.
    pub async fn run(&self) {
        loop {
            let wait = if self.pass().await {
                IDLE_WAIT
            } else {
                RETRY_WAIT
            };
            self.environment.sleep(wait).await;
        }
    }

    /// States every job that has ended and is not stated, and returns whether all of them were.
    /// One that cannot be stated is logged and left, and the others go on.
    pub async fn pass(&self) -> bool {
        let mut all = true;
        let mut after = None;
        loop {
            let jobs = match self.jobs.unstated(after, PAGE).await {
                Ok(jobs) => jobs,
                Err(error) => {
                    self.environment.log(&format!("{error}"));
                    return false;
                }
            };
            after = jobs.last().map(|job| job.id);
            let last = jobs.len() < PAGE;
            for job in jobs {
                if let Err(error) = self.state(&job).await {
                    self.environment.log(&format!(
                        "job {}: its conclusion is not stated: {error}",
                        job.id
                    ));
                    all = false;
                }
            }
            if last {
                return all;
            }
        }
    }

    async fn state(&self, job: &Job) -> Result<(), String> {
        if let Some(conclusion) = conclusion(job) {
            match self.add(job, conclusion).await {
                Ok(()) | Err(LedgerError::Taken) => {}
                Err(error) => return Err(error.to_string()),
            }
        }
        self.jobs
            .stated(job.id)
            .await
            .map_err(|error| error.to_string())
    }

    /// Adds the statement of `job`'s conclusion, where its changeset has a version.
    async fn add(&self, job: &Job, conclusion: Conclusion) -> Result<(), LedgerError> {
        let repository = Count::new(job.repository.value()).map_err(unreadable)?;
        let name = CommitName::Stored(*job.changeset.digest());
        let Some(position) = self.landings.arrived_at(repository, &name).await? else {
            return Ok(());
        };
        let Some(movement) = self
            .ledger
            .move_at(repository, &Text::from("main"), position)
            .await?
        else {
            return Ok(());
        };
        for arrived in movement.record.given.arrived {
            let Some(history) = self.ledger.change(repository, arrived.change).await? else {
                continue;
            };
            let Some(version) = history.versions.iter().find(|version| {
                version.record.version == arrived.version && version.record.given.name == name
            }) else {
                continue;
            };
            let said = content(job, conclusion);
            let at = Time::from_unix_micros(self.environment.now().saturating_mul(1_000_000))
                .map_err(unreadable)?;
            let statement = NewStatement {
                header: Header {
                    repository,
                    at,
                    who: Who::principal(CHECKS),
                },
                id: statement_id(job),
                change: arrived.change,
                about: About::Version {
                    version: arrived.version,
                    commit: Commit {
                        name,
                        digest: version.record.given.digest,
                    },
                },
                kind: Kind::Check,
                replaces: replaced(&history, arrived.version, &said),
                content: said,
                body: None,
                used: None,
                signature: None,
                timestamp: None,
            };
            self.ledger
                .add_statement(None, statement, Vec::new())
                .await?;
            return Ok(());
        }
        Ok(())
    }
}

/// A value of codehub's that the ledger has no way to write.
fn unreadable(error: impl ToString) -> LedgerError {
    LedgerError::Backend(error.to_string())
}

#[cfg(test)]
mod tests {
    use ledger::domain::digest::{ContentDigest, RecordDigest};

    use super::*;
    use crate::domain::checks::check::CheckDefinition;
    use crate::domain::checks::job::{JobId, JobTimes};
    use crate::domain::organisation::repository::RepositoryId;
    use crate::domain::store::path::Prefix;

    fn job(state: JobState, exit_code: Option<i32>) -> Job {
        let mut check = CheckDefinition::unreadable(&Prefix::whole(), &"checks".parse().unwrap());
        check.name = "unit".parse().unwrap();
        Job {
            id: JobId::new(1),
            organisation: "acme".parse().unwrap(),
            repository: RepositoryId::new(1),
            changeset: Address::of(b"changeset"),
            check,
            state,
            key: Some(CheckKey::new(
                &CheckDefinition::unreadable(&Prefix::whole(), &"checks".parse().unwrap()),
                &[],
                &[],
            )),
            output_tree: None,
            runner: None,
            exit_code,
            output: Vec::new(),
            revert: None,
            times: JobTimes::default(),
        }
    }

    #[test]
    fn a_check_that_ran_to_no_answer_could_not_run() {
        let concluded = |state, exit_code| conclusion(&job(state, exit_code));
        assert_eq!(concluded(JobState::Cached, None), Some(Conclusion::Passed));
        assert_eq!(
            concluded(JobState::Failed, Some(2)),
            Some(Conclusion::Failed)
        );
        for unanswered in [None, Some(0)] {
            assert_eq!(
                concluded(JobState::Failed, unanswered),
                Some(Conclusion::CouldNotRun),
                "{unanswered:?}"
            );
        }
        assert_eq!(
            concluded(JobState::TimedOut, None),
            Some(Conclusion::TimedOut)
        );
        assert_eq!(
            concluded(JobState::Cancelled, None),
            Some(Conclusion::Cancelled)
        );
        assert_eq!(concluded(JobState::Skipped, None), None);
    }

    fn statement(number: u8, generation: u64, check: &str) -> Recorded<StatementRecord> {
        let mut said = content(&job(JobState::Cached, None), Conclusion::Passed);
        said.check = Some(Text::from(check));
        let given = NewStatement {
            header: Header {
                repository: Count::ONE,
                at: Time::from_unix_micros(0).unwrap(),
                who: Who::principal(CHECKS),
            },
            id: Id::new_v7(0, [number; 10]),
            change: Count::ONE,
            about: About::Version {
                version: Count::ONE,
                commit: Commit {
                    name: CommitName::Stored([0; 32]),
                    digest: ContentDigest::Stored([0; 32]),
                },
            },
            kind: Kind::Check,
            content: said,
            replaces: None,
            body: None,
            used: None,
            signature: None,
            timestamp: None,
        };
        Recorded {
            record: StatementRecord {
                term: Count::ONE,
                generation: Count::new(generation).unwrap(),
                given,
            },
            digest: RecordDigest::from_bytes([0; 32]),
        }
    }

    #[test]
    fn a_later_conclusion_replaces_the_latest_of_the_same_check() {
        let history = |statements| ChangeHistory {
            change: Recorded {
                record: ledger::domain::record::ChangeRecord {
                    term: Count::ONE,
                    change: Count::ONE,
                    given: ledger::domain::record::NewChange {
                        header: statement(0, 1, "unit").record.given.header,
                        owner: CHECKS,
                    },
                },
                digest: RecordDigest::from_bytes([0; 32]),
            },
            versions: Vec::new(),
            statements,
        };
        let held = history(vec![
            statement(1, 2, "unit"),
            statement(2, 3, "unit"),
            statement(3, 4, "lint"),
        ]);
        let said = content(&job(JobState::Cached, None), Conclusion::Passed);

        assert_eq!(
            replaced(&held, Count::ONE, &said),
            Some(Id::new_v7(0, [2; 10]))
        );
        assert_eq!(replaced(&held, Count::new(2).unwrap(), &said), None);
    }
}
