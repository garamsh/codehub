//! Carries GitHub Actions workflows over to check definitions (ADR 0104).
//!
//! [`convert`] reads the text of the workflows under `.github/workflows/` and gives one check per
//! job, or per combination of a job's matrix, in the root folder. A job whose every part has an
//! exact meaning as a check is carried; any other is given with the reasons it is not, and so is
//! every job that needs it, so that the caller writes them commented out. A workflow that runs on
//! neither `push` nor `pull_request` gives no check and is reported as skipped.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use app::domain::checks::check::{CheckDefinition, Command, Need, Pattern, Timeout};
use app::domain::organisation::name::{CheckName, Label};
use serde_norway::{Mapping, Value};

mod job;
mod matrix;
mod name;

/// One workflow file: its name in `.github/workflows/`, such as `ci.yml`, and its text.
#[derive(Clone, Copy, Debug)]
pub struct Workflow<'t> {
    /// The file's name, with its extension.
    pub file: &'t str,
    /// The file's text.
    pub text: &'t str,
}

/// Why a workflow could not be read as one.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct WorkflowError {
    /// The file's name.
    pub file: String,
    /// What is wrong with it.
    pub reason: String,
}

impl fmt::Display for WorkflowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.file, self.reason)
    }
}

impl std::error::Error for WorkflowError {}

/// A check made from one job, or from one combination of its matrix.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ConvertedCheck {
    /// The check, at the root folder. Where it is not carried, what could be made of the job.
    pub definition: CheckDefinition,
    /// The file of the workflow the job is in.
    pub workflow: String,
    /// The job's id in that workflow.
    pub job: String,
    /// The combination of the job's matrix the check runs, each key with its value.
    pub matrix: Vec<(String, String)>,
    /// Why the job is not carried; empty where it is.
    pub left_out: Vec<String>,
}

impl ConvertedCheck {
    /// Whether every part of the job carried over, so the check is written to run.
    #[must_use]
    pub fn carried(&self) -> bool {
        self.left_out.is_empty()
    }
}

/// A workflow that gave no check.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SkippedWorkflow {
    /// The workflow's file.
    pub workflow: String,
    /// Why it gave none.
    pub reason: String,
}

/// A workflow's path filter that a check's `inputs` cannot express, so its checks read the whole
/// repository.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct InputsLeftOut {
    /// The workflow's file.
    pub workflow: String,
    /// The pattern, or the filter, as the workflow states it.
    pub pattern: String,
    /// Why no input pattern expresses it.
    pub reason: String,
}

/// What [`convert`] made of the workflows.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Conversion {
    /// A check per job or combination, in the order of the workflows given and of their jobs.
    pub checks: Vec<ConvertedCheck>,
    /// The workflows that gave none.
    pub skipped: Vec<SkippedWorkflow>,
    /// The path filters left out.
    pub inputs_left_out: Vec<InputsLeftOut>,
}

impl Conversion {
    /// The labels the carried checks ask a runner to offer.
    #[must_use]
    pub fn labels(&self) -> BTreeSet<Label> {
        self.checks
            .iter()
            .filter(|check| check.carried())
            .flat_map(|check| check.definition.labels.iter().cloned())
            .collect()
    }
}

/// The events a check stands in for: a push, and a pull request, whose changes land as pushes.
const CARRIED_EVENTS: [&str; 2] = ["push", "pull_request"];

/// The keys of a `push` filter that, alone, keep a workflow to tags.
const TAG_FILTERS: [&str; 2] = ["tags", "tags-ignore"];

/// The keys of a `push` filter that make it run on branches.
const BRANCH_FILTERS: [&str; 4] = ["branches", "branches-ignore", "paths", "paths-ignore"];

/// The workflow's `on`, which YAML 1.1 readers take as `true`.
fn triggers(workflow: &Mapping) -> Option<&Value> {
    workflow
        .get("on")
        .or_else(|| workflow.get(Value::Bool(true)))
}

/// The events of `on`, each with its filter where it has one.
fn events(on: &Value) -> Vec<(String, Option<&Mapping>)> {
    match on {
        Value::String(event) => vec![(event.clone(), None)],
        Value::Sequence(events) => events
            .iter()
            .filter_map(matrix::scalar)
            .map(|event| (event, None))
            .collect(),
        Value::Mapping(events) => events
            .iter()
            .filter_map(|(event, filter)| {
                let filter = match filter {
                    Value::Mapping(filter) => Some(filter),
                    Value::Null
                    | Value::Bool(_)
                    | Value::Number(_)
                    | Value::String(_)
                    | Value::Sequence(_)
                    | Value::Tagged(_) => None,
                };
                matrix::scalar(event).map(|event| (event, filter))
            })
            .collect(),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::Tagged(_) => Vec::new(),
    }
}

/// Whether a `push` with `filter` runs on branch pushes, and not on tags alone.
fn runs_on_branches(filter: Option<&Mapping>) -> bool {
    filter.is_none_or(|filter| {
        let tags = TAG_FILTERS.iter().any(|key| filter.contains_key(*key));
        let branches = BRANCH_FILTERS.iter().any(|key| filter.contains_key(*key));
        !tags || branches
    })
}

/// Whether a path filter's pattern holds what a check pattern cannot: GitHub's `?`, `[ ]`, `+` and
/// `!`, a `**` within a part, or an expression.
fn input_pattern(text: &str) -> Result<Pattern, String> {
    if text.starts_with('!') {
        return Err("a negated pattern".to_owned());
    }
    if text.contains("${{") {
        return Err("an expression".to_owned());
    }
    if let Some(character) = text.chars().find(|character| "?[]+".contains(*character)) {
        return Err(format!("the pattern character `{character}`"));
    }
    text.parse::<Pattern>().map_err(|error| error.to_string())
}

/// The inputs of the checks of a workflow run on `carried` events, `None` where they read the whole
/// repository; and the filters left out.
fn inputs(
    file: &str,
    carried: &[(String, Option<&Mapping>)],
) -> (Option<Vec<Pattern>>, Vec<InputsLeftOut>) {
    let mut patterns: Vec<Pattern> = Vec::new();
    let mut left_out = Vec::new();
    let mut whole = false;
    for (event, filter) in carried {
        let Some(filter) = filter else {
            whole = true;
            continue;
        };
        if filter.contains_key("paths-ignore") {
            left_out.push(InputsLeftOut {
                workflow: file.to_owned(),
                pattern: format!("on.{event}.paths-ignore"),
                reason: "a check's inputs name what it reads, not what it ignores".to_owned(),
            });
            whole = true;
        }
        let Some(paths) = filter.get("paths") else {
            whole = true;
            continue;
        };
        let Value::Sequence(paths) = paths else {
            left_out.push(InputsLeftOut {
                workflow: file.to_owned(),
                pattern: format!("on.{event}.paths"),
                reason: "it is not a list of patterns".to_owned(),
            });
            whole = true;
            continue;
        };
        for path in paths {
            let text = matrix::scalar(path).unwrap_or_default();
            match input_pattern(&text) {
                Ok(pattern) => {
                    if !patterns.contains(&pattern) {
                        patterns.push(pattern);
                    }
                }
                Err(reason) => {
                    left_out.push(InputsLeftOut {
                        workflow: file.to_owned(),
                        pattern: text,
                        reason: format!("a check pattern cannot hold {reason}"),
                    });
                    whole = true;
                }
            }
        }
    }
    (
        (!whole && !patterns.is_empty()).then_some(patterns),
        left_out,
    )
}

/// A workflow made ready for its jobs: what every job of it shares.
struct Shared<'w> {
    file: &'w str,
    stem: &'w str,
    workflow: &'w Mapping,
    inputs: Option<Vec<Pattern>>,
}

/// Reads `workflow` as a map, or says why it is not a workflow.
fn parse(workflow: &Workflow<'_>) -> Result<Mapping, WorkflowError> {
    let error = |reason: String| WorkflowError {
        file: workflow.file.to_owned(),
        reason,
    };
    let value: Value = serde_norway::from_str(workflow.text).map_err(|e| error(e.to_string()))?;
    let Value::Mapping(mapping) = value else {
        return Err(error("a workflow is a map".to_owned()));
    };
    if triggers(&mapping).is_none() {
        return Err(error("a workflow names its events in `on`".to_owned()));
    }
    match mapping.get("jobs") {
        Some(Value::Mapping(_)) => Ok(mapping),
        _ => Err(error("a workflow's `jobs` is a map".to_owned())),
    }
}

/// The checks of `workflows`, in order, and what was left out of them.
///
/// # Errors
///
/// [`WorkflowError`] for the first workflow that is not YAML, or not a map with `on` and a map of
/// `jobs`.
pub fn convert(workflows: &[Workflow<'_>]) -> Result<Conversion, WorkflowError> {
    let parsed = workflows.iter().map(parse).collect::<Result<Vec<_>, _>>()?;
    let mut conversion = Conversion::default();
    let mut instances = Vec::new();
    for (workflow, mapping) in workflows.iter().zip(&parsed) {
        let on = triggers(mapping).unwrap_or(&Value::Null);
        let all = events(on);
        let carried: Vec<(String, Option<&Mapping>)> = all
            .iter()
            .filter(|(event, filter)| {
                CARRIED_EVENTS.contains(&event.as_str())
                    && (event != "push" || runs_on_branches(*filter))
            })
            .cloned()
            .collect();
        if carried.is_empty() {
            let names: Vec<&str> = all.iter().map(|(event, _)| event.as_str()).collect();
            conversion.skipped.push(SkippedWorkflow {
                workflow: workflow.file.to_owned(),
                reason: format!(
                    "it runs on {} only, and a check runs after a landing",
                    if names.is_empty() {
                        "no event".to_owned()
                    } else {
                        names.join(", ")
                    }
                ),
            });
            continue;
        }
        let (inputs, left_out) = inputs(workflow.file, &carried);
        conversion.inputs_left_out.extend(left_out);
        let stem = workflow
            .file
            .rsplit_once('.')
            .map_or(workflow.file, |(stem, _)| stem);
        let shared = Shared {
            file: workflow.file,
            stem,
            workflow: mapping,
            inputs,
        };
        instances.extend(job::instances(&shared));
    }
    conversion.checks = finish(instances);
    Ok(conversion)
}

/// Names the instances, resolves their needs, settles which artefacts they download, and leaves
/// out each that needs one left out.
fn finish(mut instances: Vec<job::Instance>) -> Vec<ConvertedCheck> {
    let wanted: Vec<(String, String)> = instances
        .iter()
        .map(|instance| (instance.wanted.clone(), instance.full.clone()))
        .collect();
    let names = name::assign(&wanted);
    // The names of each workflow's job, by workflow and job id.
    let mut by_job: BTreeMap<(&str, &str), Vec<usize>> = BTreeMap::new();
    for (index, instance) in instances.iter().enumerate() {
        by_job
            .entry((instance.workflow.as_str(), instance.job.as_str()))
            .or_default()
            .push(index);
    }
    let mut needs: Vec<Vec<usize>> = Vec::new();
    let mut reasons: Vec<Vec<String>> = Vec::new();
    for instance in &instances {
        let mut needed = Vec::new();
        let mut own = instance.reasons.clone();
        for job in &instance.needs {
            match by_job.get(&(instance.workflow.as_str(), job.as_str())) {
                Some(indices) => needed.extend(indices.iter().copied()),
                None => own.push(format!("needs `{job}`, which the workflow does not define")),
            }
        }
        for download in &instance.downloads {
            let uploaded = needed.iter().any(|index| {
                instances.get(*index).is_some_and(|other| match download {
                    Some(artefact) => other.uploads.contains(artefact),
                    None => !other.uploads.is_empty(),
                })
            });
            if !uploaded {
                own.push(match download {
                    Some(artefact) => format!(
                        "downloads the artefact `{artefact}`, which no job it needs uploads"
                    ),
                    None => "downloads artefacts, and no job it needs uploads one".to_owned(),
                });
            }
        }
        needs.push(needed);
        reasons.push(own);
    }
    // A check that needs one left out is left out too, until no more are.
    loop {
        let mut changed = false;
        for index in 0..instances.len() {
            if !reasons.get(index).is_some_and(Vec::is_empty) {
                continue;
            }
            let off = needs.get(index).and_then(|needed| {
                needed
                    .iter()
                    .find(|other| !reasons.get(**other).is_some_and(Vec::is_empty))
            });
            if let (Some(other), Some(own)) = (off.copied(), reasons.get_mut(index)) {
                let name = names
                    .get(other)
                    .map(ToString::to_string)
                    .unwrap_or_default();
                own.push(format!("needs `{name}`, which is not converted"));
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    instances
        .iter_mut()
        .zip(names.iter())
        .zip(needs.iter().zip(reasons))
        .map(|((instance, name), (needed, left_out))| {
            let mut need_names: Vec<Need> = Vec::new();
            for other in needed {
                if let Some(other) = names.get(*other) {
                    let need = Need::Sibling(other.clone());
                    if !need_names.contains(&need) {
                        need_names.push(need);
                    }
                }
            }
            ConvertedCheck {
                definition: definition(instance, name.clone(), need_names),
                workflow: std::mem::take(&mut instance.workflow),
                job: std::mem::take(&mut instance.job),
                matrix: std::mem::take(&mut instance.matrix),
                left_out,
            }
        })
        .collect()
}

/// The check `instance` makes, named `name` and needing `needs`.
fn definition(instance: &job::Instance, name: CheckName, needs: Vec<Need>) -> CheckDefinition {
    let command = Command::new(&instance.command)
        .or_else(|_| Command::new("true"))
        .unwrap_or_else(|_| unreachable!("`true` is not blank"));
    let mut definition = CheckDefinition::new(
        name,
        command,
        instance.labels.clone(),
        instance.blocking,
        instance.timeout.unwrap_or_else(Timeout::default_timeout),
    );
    if let Some(inputs) = &instance.inputs {
        definition.inputs.clone_from(inputs);
    }
    definition.needs = needs;
    definition.outputs.clone_from(&instance.outputs);
    definition.caches.clone_from(&instance.caches);
    definition
}

#[cfg(test)]
mod tests;
