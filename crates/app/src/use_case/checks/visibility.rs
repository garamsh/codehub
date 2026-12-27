//! What a caller who may read part of a repository is shown of its checks (ADR 0112): a check
//! only where it may read the file that declares it, its output only where it may read the
//! check's whole scope, and of what is named with them only what it may read.

use std::collections::{BTreeMap, BTreeSet};

use crate::domain::checks::check::{CheckDefinition, CheckId, CheckScope};
use crate::domain::checks::job::Job;
use crate::domain::checks::revert::Revert;
use crate::domain::organisation::name::{OrganisationName, RepositoryName};
use crate::domain::organisation::principal::Caller;
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::path::{Path, Prefix};
use crate::port::driven::organisation::authorisation_decision::AuthorisationDecision;
use crate::port::driven::organisation::membership::Access;
use crate::port::driving::checks::{Plan, PlanOutcome, PlannedCheck, RunReason};
use crate::port::driving::organisation::AccessError;
use crate::port::driving::workspaces::source_control::{LandError, PathConflict};
use crate::use_case::organisation::allowed_paths;

/// The path of the file `file` in `folder`, which declares the checks of `folder`.
pub(crate) fn declaring_file(folder: &Prefix, file: &Path) -> Path {
    let components = folder
        .components()
        .iter()
        .chain(file.components())
        .cloned()
        .collect();
    // `file` has a component, so the path does too.
    Path::new(components).unwrap_or_else(|_| file.clone())
}

/// What one caller may read of one repository, asked once for every path a listing names.
pub(crate) struct Reader<'a> {
    authorisation: &'a dyn AuthorisationDecision,
    caller: &'a Caller,
    organisation: &'a OrganisationName,
    name: &'a RepositoryName,
    repository: RepositoryId,
}

/// The paths and prefixes of one listing the caller may read.
pub(crate) struct Readable {
    paths: BTreeSet<Path>,
    whole: bool,
}

impl Readable {
    /// Whether the caller may read `path`.
    pub(crate) fn path(&self, path: &Path) -> bool {
        self.paths.contains(path)
    }

    /// Whether the caller may read everything below `prefix`; the whole repository only where
    /// the listing's tree was given and the caller may read each of its paths.
    pub(crate) fn prefix(&self, prefix: &Prefix) -> bool {
        match Path::new(prefix.components().to_vec()) {
            Ok(path) => self.paths.contains(&path),
            Err(_) => self.whole,
        }
    }

    /// Whether the caller may read every prefix of `scope`.
    pub(crate) fn scope(&self, scope: &CheckScope) -> bool {
        scope.prefixes().all(|prefix| self.prefix(prefix))
    }
}

impl<'a> Reader<'a> {
    /// What `caller` may read of the repository `repository`, which `organisation` holds as
    /// `name`.
    pub(crate) const fn new(
        authorisation: &'a dyn AuthorisationDecision,
        caller: &'a Caller,
        organisation: &'a OrganisationName,
        name: &'a RepositoryName,
        repository: RepositoryId,
    ) -> Self {
        Self {
            authorisation,
            caller,
            organisation,
            name,
            repository,
        }
    }

    /// Which of `paths` and of `prefixes` the caller may read, in one decision. A prefix is read
    /// as its path; the whole repository, the empty prefix, is read where the caller may read
    /// each of `everything`, the paths of the tree the listing is of, and is never read where
    /// that is not given.
    pub(crate) async fn read(
        &self,
        paths: impl IntoIterator<Item = Path>,
        prefixes: impl IntoIterator<Item = Prefix>,
        everything: Option<&BTreeSet<Path>>,
    ) -> Result<Readable, AccessError> {
        let mut asked: BTreeSet<Path> = paths.into_iter().collect();
        let mut whole_asked = false;
        for prefix in prefixes {
            match Path::new(prefix.components().to_vec()) {
                Ok(path) => {
                    asked.insert(path);
                }
                Err(_) => whole_asked = true,
            }
        }
        let everything = everything.filter(|_| whole_asked);
        if let Some(everything) = everything {
            asked.extend(everything.iter().cloned());
        }
        let paths = if asked.is_empty() {
            BTreeSet::new()
        } else {
            allowed_paths(
                self.authorisation,
                self.caller,
                self.organisation,
                self.name,
                self.repository,
                Access::Read,
                &asked,
            )
            .await?
        };
        let whole = everything.is_some_and(|everything| everything.is_subset(&paths));
        Ok(Readable { paths, whole })
    }

    /// The refusal for `conflicts`, naming no path the caller may not read, and saying that there
    /// is one where there is (ADR 0115, "Answers").
    pub(crate) async fn conflicts(
        &self,
        mut conflicts: BTreeMap<Path, PathConflict>,
    ) -> Result<LandError, AccessError> {
        let readable = self.read(conflicts.keys().cloned(), [], None).await?;
        let all = conflicts.len();
        conflicts.retain(|path, _| readable.path(path));
        Ok(if conflicts.len() == all {
            LandError::Conflicts(conflicts)
        } else {
            LandError::UnreadableConflicts(conflicts)
        })
    }
}

/// Whether `prefixes` hold the whole repository, which is read file by file.
pub(crate) fn holds_whole<'p>(mut prefixes: impl Iterator<Item = &'p Prefix>) -> bool {
    prefixes.any(|prefix| prefix.components().is_empty())
}

/// `jobs` as the caller is shown them: a job only where it may read the file `file` of its
/// check's folder; its output tail and output tree only where it may read the check's scope,
/// which spans the checks of `jobs` it needs; the paths of a revert that conflicted only where it
/// may read them.
pub(crate) async fn visible_jobs(
    reader: &Reader<'_>,
    file: &Path,
    jobs: Vec<Job>,
    everything: Option<&BTreeSet<Path>>,
) -> Result<Vec<Job>, AccessError> {
    let definitions: Vec<CheckDefinition> = jobs.iter().map(|job| job.check.clone()).collect();
    let scopes: Vec<CheckScope> = jobs
        .iter()
        .map(|job| CheckScope::of(&job.check, &definitions))
        .collect();
    let mut paths: BTreeSet<Path> = jobs
        .iter()
        .map(|job| declaring_file(&job.check.folder, file))
        .collect();
    for job in &jobs {
        if let Some(Revert::Conflicted(conflicts)) = &job.revert {
            paths.extend(conflicts.iter().cloned());
        }
    }
    let prefixes: BTreeSet<Prefix> = scopes
        .iter()
        .flat_map(|scope| scope.prefixes().cloned())
        .collect();
    let readable = reader.read(paths, prefixes, everything).await?;
    Ok(jobs
        .into_iter()
        .zip(scopes)
        .filter(|(job, _)| readable.path(&declaring_file(&job.check.folder, file)))
        .map(|(mut job, scope)| {
            if !readable.scope(&scope) {
                job.output = Vec::new();
                job.output_tree = None;
            }
            if let Some(Revert::Conflicted(conflicts)) = &mut job.revert {
                conflicts.retain(|path| readable.path(path));
            }
            job
        })
        .collect())
}

/// `plan` as the caller is shown it: a check only where it may read the file `file` of its
/// folder, with the input patterns whose fixed part it may read and the needs whose file it may
/// read.
pub(crate) async fn visible_plan(
    reader: &Reader<'_>,
    file: &Path,
    plan: Plan,
    everything: Option<&BTreeSet<Path>>,
) -> Result<Plan, AccessError> {
    let declares = |check: &CheckId| declaring_file(&check.folder, file);
    let mut paths: BTreeSet<Path> = BTreeSet::new();
    let mut prefixes: BTreeSet<Prefix> = BTreeSet::new();
    for planned in &plan.checks {
        paths.insert(declares(&planned.check));
        prefixes.extend(
            planned
                .inputs
                .iter()
                .map(|pattern| pattern.fixed_part(&planned.check.folder)),
        );
        if let PlanOutcome::Run(reasons) = &planned.outcome {
            for reason in reasons {
                if let RunReason::NeedRuns(need) = reason {
                    paths.insert(declares(need));
                }
            }
        }
    }
    let readable = reader.read(paths, prefixes, everything).await?;
    let checks = plan
        .checks
        .into_iter()
        .filter(|planned| readable.path(&declares(&planned.check)))
        .map(|planned| {
            let folder = planned.check.folder.clone();
            PlannedCheck {
                inputs: planned
                    .inputs
                    .into_iter()
                    .filter(|pattern| readable.prefix(&pattern.fixed_part(&folder)))
                    .collect(),
                outcome: match planned.outcome {
                    PlanOutcome::Cached => PlanOutcome::Cached,
                    PlanOutcome::Withheld => PlanOutcome::Withheld,
                    PlanOutcome::Run(reasons) => PlanOutcome::Run(
                        reasons
                            .into_iter()
                            .filter(|reason| match reason {
                                RunReason::NeedRuns(need) => readable.path(&declares(need)),
                                RunReason::InputsChanged | RunReason::NoPassedRun => true,
                            })
                            .collect(),
                    ),
                },
                ..planned
            }
        })
        .collect();
    Ok(Plan { checks })
}

/// `plan` with what would become of a check left untold where the caller may not read the check's
/// whole scope, which spans the checks of `definitions` it needs, directly or through another: for
/// a plan of a change the caller may not have seen whole, whose outcome would otherwise say what
/// its inputs did (ADR 0112). A scope of the whole repository is read by who may read its whole
/// contents, and `reader` is not one.
pub(crate) async fn withhold_unread(
    reader: &Reader<'_>,
    plan: Plan,
    definitions: &[CheckDefinition],
) -> Result<Plan, AccessError> {
    let scopes: Vec<Option<CheckScope>> = plan
        .checks
        .iter()
        .map(|planned| {
            definitions
                .iter()
                .find(|definition| definition.id() == planned.check)
                .map(|definition| CheckScope::of(definition, definitions))
        })
        .collect();
    let prefixes: BTreeSet<Prefix> = scopes
        .iter()
        .flatten()
        .flat_map(|scope| scope.prefixes().cloned())
        .collect();
    let readable = reader.read([], prefixes, None).await?;
    let checks = plan
        .checks
        .into_iter()
        .zip(scopes)
        .map(|(mut planned, scope)| {
            if !scope.is_some_and(|scope| readable.scope(&scope)) {
                planned.outcome = PlanOutcome::Withheld;
            }
            planned
        })
        .collect();
    Ok(Plan { checks })
}
