//! The plan of a draft: what landing it now would do about each check, made from the same keys
//! the post-landing queueing computes and writing nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::domain::checks::check::{CheckDefinition, CheckId, CheckKey};
use crate::domain::checks::job::{Needs, Standing};
use crate::domain::ledger::changeset::Change;
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::domain::store::path::Path;
use crate::domain::workspaces::draft::DraftId;
use crate::port::driven::checks::check_definitions::CheckDefinitions;
use crate::port::driven::checks::check_planning::CheckPlanning;
use crate::port::driven::index::derived_data::DerivedData;
use crate::port::driven::ledger::changeset_log::{ChangesetLog, Ref};
use crate::port::driven::store::object_store::ObjectStore;
use crate::port::driven::workspaces::draft_store::DraftStore;
use crate::port::driving::checks::{Plan, PlanError, PlanOutcome, PlannedCheck, RunReason};
use crate::use_case::checks::tree_checks::{
    DefinitionsError, Files, Resolved, Unreadable, read_definitions, resolve, tree_files,
};
use crate::use_case::ledger::land::rebase;

/// The driven ports a plan is made over.
pub(crate) struct PlanPorts {
    pub planning: Arc<dyn CheckPlanning>,
    pub log: Arc<dyn ChangesetLog>,
    pub objects: Arc<dyn ObjectStore>,
    pub derived: Arc<dyn DerivedData>,
    pub definitions: Arc<dyn CheckDefinitions>,
    pub drafts: Arc<dyn DraftStore>,
}

/// What a check that is planned left for the checks that need it: its key and output tree where
/// it is cached.
type Cached = Option<(CheckKey, Address)>;

/// The plan of the draft `draft` of `repository`, as [`plan_of`] makes it.
pub(crate) async fn plan(
    ports: &PlanPorts,
    repository: RepositoryId,
    draft: &DraftId,
) -> Result<Plan, PlanError> {
    let staged = ports.drafts.get(repository, draft).await?;
    let (plan, _) = plan_of(ports, repository, staged.base, staged.changes).await?;
    Ok(plan)
}

/// The plan of `staged`'s changes on `base`: they are rebased onto `main` as landing would, the
/// definitions read from the resulting tree, and each check's key looked up.
///
/// A check whose needs all have keys has its own key computed from its input files and the keys
/// and outputs of its needs, as queueing a landing computes it. A check one of whose needs would
/// run has no key yet and would run.
pub(crate) async fn plan_of(
    ports: &PlanPorts,
    repository: RepositoryId,
    base: Option<Address>,
    staged: BTreeMap<Path, Change>,
) -> Result<(Plan, Vec<CheckDefinition>), PlanError> {
    let main = ports.log.read_ref(repository, Ref::Main).await?;
    let before = match main {
        Some(main) => {
            let root = ports.derived.root(repository, main).await?;
            tree_files(&*ports.derived, repository, root).await?
        }
        None => BTreeMap::new(),
    };
    let changes = rebase(
        &*ports.objects,
        &*ports.log,
        &*ports.derived,
        repository,
        base,
        main,
        staged,
    )
    .await?
    .changes;

    let mut after = before.clone();
    for (path, change) in changes {
        match change {
            Change::File(file) => after.insert(path, file),
            Change::Deletion => after.remove(&path),
        };
    }
    let changed: BTreeSet<&Path> = before
        .keys()
        .chain(after.keys())
        .filter(|path| {
            before.get(*path).map(|file| file.content) != after.get(*path).map(|file| file.content)
        })
        .collect();

    let definitions = read_definitions(&*ports.objects, &*ports.definitions, repository, &after)
        .await
        .map_err(|error| match error {
            DefinitionsError::Objects(error) => PlanError::Objects(error),
            DefinitionsError::Unreadable(Unreadable { folder, reason }) => PlanError::Definitions {
                file: CheckDefinition::unreadable(&folder, ports.definitions.file())
                    .command
                    .as_str()
                    .to_owned(),
                reason,
            },
        })?;
    let files = Files::Rebased(&after);
    let mut checks = Vec::new();
    let mut settled: BTreeMap<CheckId, Cached> = BTreeMap::new();
    let mut remaining: BTreeMap<CheckId, &CheckDefinition> = definitions
        .iter()
        .map(|definition| (definition.id(), definition))
        .collect();
    // A check is settled once every check it needs is, because a plan gives a reason for each need
    // that runs; a need that would run stands for a job that did not pass.
    loop {
        let mut ready = None;
        for (id, definition) in &remaining {
            if !definition.needed().all(|need| settled.contains_key(&need)) {
                continue;
            }
            let standing = |need: &CheckId| match settled.get(need) {
                None => Standing::Open,
                Some(Some((key, output))) => Standing::Passed(*key, *output),
                Some(None) => Standing::NotPassed,
            };
            let resolved = resolve(&files, definition, Needs::by(definition, standing)).await?;
            if !matches!(resolved, Resolved::Waiting) {
                ready = Some((id.clone(), *definition, resolved));
                break;
            }
        }
        let Some((id, definition, resolved)) = ready else {
            break;
        };
        remaining.remove(&id);
        let mut reasons = Vec::new();
        if changed.iter().any(|path| definition.reads(path)) {
            reasons.push(RunReason::InputsChanged);
        }
        for need in definition.needed() {
            if !matches!(settled.get(&need), Some(Some(_))) {
                reasons.push(RunReason::NeedRuns(need));
            }
        }
        let mut cached = None;
        if let Resolved::Ready(dependencies) = resolved {
            let key = dependencies.key(definition);
            cached = ports
                .planning
                .passed_with_key(repository, key)
                .await?
                .map(|output| (key, output));
            if cached.is_none() && reasons.is_empty() {
                reasons.push(RunReason::NoPassedRun);
            }
        }
        let outcome = if cached.is_some() {
            PlanOutcome::Cached
        } else {
            PlanOutcome::Run(reasons)
        };
        settled.insert(id.clone(), cached);
        checks.push(PlannedCheck {
            check: id,
            blocking: definition.blocking,
            inputs: definition.inputs.clone(),
            outcome,
        });
    }
    Ok((Plan { checks }, definitions))
}
