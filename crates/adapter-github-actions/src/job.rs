//! One job of a workflow, for each combination of its matrix, as a check's parts (ADR 0104).

use std::collections::BTreeSet;

use app::domain::checks::check::{Pattern, Timeout};
use app::domain::organisation::name::Label;
use app::domain::store::path::Path;
use serde_norway::{Mapping, Value};

use crate::Shared;
use crate::matrix::{self, Combination};
use crate::name::normalise;

/// The keys of a job that carry over.
const JOB_KEYS: [&str; 9] = [
    "name",
    "runs-on",
    "needs",
    "timeout-minutes",
    "continue-on-error",
    "env",
    "defaults",
    "steps",
    "strategy",
];

/// The keys of a step that carry over.
const STEP_KEYS: [&str; 8] = [
    "name",
    "id",
    "run",
    "shell",
    "env",
    "working-directory",
    "uses",
    "with",
];

/// The shells a check's `/bin/sh -c` stands in for.
const SHELLS: [&str; 2] = ["sh", "bash"];

/// The name `upload-artifact` and `download-artifact` give an artefact that names none.
const DEFAULT_ARTEFACT: &str = "artifact";

/// The longest piece of a workflow a reason quotes, in characters.
const QUOTE: usize = 60;

/// What one job, in one combination of its matrix, makes of a check, before it is named.
pub(crate) struct Instance {
    pub(crate) workflow: String,
    pub(crate) job: String,
    pub(crate) matrix: Combination,
    /// The name it asks for: the workflow's stem, the job's id and the matrix values.
    pub(crate) wanted: String,
    /// What tells it apart from every other: the workflow's file, the job's id and the values.
    pub(crate) full: String,
    pub(crate) command: String,
    pub(crate) labels: BTreeSet<Label>,
    pub(crate) blocking: bool,
    pub(crate) timeout: Option<Timeout>,
    pub(crate) inputs: Option<Vec<Pattern>>,
    /// The ids of the jobs it needs, in its workflow.
    pub(crate) needs: Vec<String>,
    pub(crate) outputs: Vec<Path>,
    pub(crate) caches: Vec<Path>,
    /// The artefacts it uploads, by name.
    pub(crate) uploads: Vec<String>,
    /// The artefacts it downloads, by name; `None` for all of them.
    pub(crate) downloads: Vec<Option<String>>,
    pub(crate) reasons: Vec<String>,
}

/// `text` cut to [`QUOTE`] characters, on one line.
fn quote(text: &str) -> String {
    let line = text.replace(['\n', '\r'], " ");
    let mut cut: String = line.chars().take(QUOTE).collect();
    if line.chars().count() > QUOTE {
        cut.push('…');
    }
    cut
}

/// `text` quoted for `/bin/sh`.
fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// Whether `name` is a shell variable's name.
fn variable(name: &str) -> bool {
    let mut characters = name.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && characters.all(|character| character.is_ascii_alphanumeric() || character == '_')
}

/// `text` with each `${{ matrix.<key> }}` replaced by the key's value in `combination`.
fn substitute(text: &str, combination: &Combination) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("${{") {
        let (before, from) = rest.split_at(start);
        out.push_str(before);
        let Some(end) = from.find("}}") else {
            out.push_str(from);
            return out;
        };
        let (expression, after) = from.split_at(end + 2);
        let inner = expression
            .get(3..expression.len().saturating_sub(2))
            .unwrap_or_default()
            .trim();
        let value = inner.strip_prefix("matrix.").and_then(|key| {
            combination
                .iter()
                .find(|(held, _)| held == key)
                .map(|(_, value)| value)
        });
        match value {
            Some(value) => out.push_str(value),
            None => out.push_str(expression),
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// The first expression left in `text`, if any.
fn expression(text: &str) -> Option<&str> {
    let start = text.find("${{")?;
    let from = text.get(start..)?;
    Some(
        from.find("}}")
            .and_then(|end| from.get(..end + 2))
            .unwrap_or(from),
    )
}

/// `text` as a path in the repository, or `None` where it is absolute, under the home directory,
/// a glob or holds a variable.
fn repository_path(text: &str) -> Option<Path> {
    let text = text.trim().trim_end_matches('/');
    let text = text.strip_prefix("./").unwrap_or(text);
    if text.is_empty() || text.starts_with(['/', '~', '!']) || text.contains(['*', '?', '[', '$']) {
        return None;
    }
    text.parse().ok()
}

/// Builds one instance from a job and a combination.
struct Builder<'s> {
    combination: &'s Combination,
    lines: Vec<String>,
    reasons: Vec<String>,
    outputs: Vec<Path>,
    caches: Vec<Path>,
    uploads: Vec<String>,
    downloads: Vec<Option<String>>,
}

impl Builder<'_> {
    fn leave_out(&mut self, reason: String) {
        if !self.reasons.contains(&reason) {
            self.reasons.push(reason);
        }
    }

    /// The literal text of `value` at `place`, with matrix values put in; `None`, and a reason,
    /// where it is not a plain value or holds another expression.
    fn text(&mut self, value: &Value, place: &str) -> Option<String> {
        let Some(text) = literal(value) else {
            self.leave_out(format!("{place} is not a plain value"));
            return None;
        };
        let text = substitute(&text, self.combination);
        if let Some(found) = expression(&text) {
            self.leave_out(format!("{place} holds the expression `{}`", quote(found)));
            return None;
        }
        Some(text)
    }

    /// The `export` lines of the map `env` at `place`.
    fn exports(&mut self, env: Option<&Value>, place: &str) -> Vec<String> {
        let Some(env) = env else {
            return Vec::new();
        };
        let Value::Mapping(env) = env else {
            self.leave_out(format!("{place} `env` is not a map"));
            return Vec::new();
        };
        let mut lines = Vec::new();
        for (key, value) in env {
            let Some(key) = literal(key).filter(|key| variable(key)) else {
                self.leave_out(format!("{place} `env` names a variable a shell cannot set"));
                continue;
            };
            if let Some(value) = self.text(value, &format!("{place} `env.{key}`")) {
                lines.push(format!("export {key}={}", shell_quote(&value)));
            }
        }
        lines
    }

    /// Checks the shell `defaults.run` names, and gives its working directory.
    fn defaults(&mut self, holder: &Mapping, place: &str) -> Option<String> {
        let defaults = holder.get("defaults")?;
        let Some(run) = defaults.get("run") else {
            self.leave_out(format!("{place} `defaults` sets more than `run`"));
            return None;
        };
        if let Value::Mapping(run) = run {
            for (key, _) in run {
                let key = literal(key).unwrap_or_default();
                if key != "shell" && key != "working-directory" {
                    self.leave_out(format!("{place} `defaults.run.{key}`"));
                }
            }
        }
        if let Some(shell) = run.get("shell") {
            self.shell(shell, &format!("{place} `defaults.run.shell`"));
        }
        run.get("working-directory").and_then(|directory| {
            self.text(
                directory,
                &format!("{place} `defaults.run.working-directory`"),
            )
        })
    }

    fn shell(&mut self, shell: &Value, place: &str) {
        if let Some(shell) = self.text(shell, place)
            && !SHELLS.contains(&shell.as_str())
        {
            self.leave_out(format!("{place} is `{}`, not sh or bash", quote(&shell)));
        }
    }

    /// The paths, one a line, of the `path` an action is given.
    fn paths(&mut self, with: Option<&Mapping>, action: &str) -> Vec<Path> {
        let Some(path) = with.and_then(|with| with.get("path")) else {
            self.leave_out(format!("`{action}` without a `path`"));
            return Vec::new();
        };
        let Some(text) = self.text(path, &format!("the `path` of `{action}`")) else {
            return Vec::new();
        };
        let mut paths = Vec::new();
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            match repository_path(line) {
                Some(path) => paths.push(path),
                None => self.leave_out(format!(
                    "`{action}` names `{}`, which is not a path in the repository",
                    quote(line.trim())
                )),
            }
        }
        paths
    }

    /// Carries the step `uses`: drops a checkout, takes a cache's and an artefact's paths, and
    /// leaves out any other action.
    fn action(&mut self, uses: &str, with: Option<&Mapping>) {
        let action = uses.split_once('@').map_or(uses, |(action, _)| action);
        let name = |builder: &mut Self| {
            with.and_then(|with| with.get("name"))
                .and_then(|name| builder.text(name, &format!("the `name` of `{action}`")))
        };
        match action {
            "actions/checkout" => {
                if with.is_some_and(|with| with.contains_key("path")) {
                    self.leave_out(
                        "`actions/checkout` with a `path` other than the working directory"
                            .to_owned(),
                    );
                }
            }
            "actions/cache" => {
                let paths = self.paths(with, action);
                self.caches.extend(paths);
            }
            "actions/upload-artifact" => {
                let paths = self.paths(with, action);
                self.outputs.extend(paths);
                let artefact = name(self).unwrap_or_else(|| DEFAULT_ARTEFACT.to_owned());
                self.uploads.push(artefact);
            }
            "actions/download-artifact" => {
                if let Some(with) = with {
                    for (key, _) in with {
                        let key = literal(key).unwrap_or_default();
                        if key != "name" {
                            self.leave_out(format!("`{action}` with `{key}`"));
                        }
                    }
                }
                let artefact = name(self);
                self.downloads.push(artefact);
            }
            _ => {
                self.leave_out(format!("uses `{}`", quote(uses)));
                self.lines.push(format!("# uses: {}", quote(uses)));
            }
        }
    }

    /// Carries one step into the command.
    fn step(&mut self, step: &Value, number: usize) {
        let place = format!("step {number}");
        let Value::Mapping(step) = step else {
            self.leave_out(format!("{place} is not a map"));
            return;
        };
        for (key, value) in step {
            let key = literal(key).unwrap_or_default();
            if !STEP_KEYS.contains(&key.as_str()) {
                let shown = literal(value).map(|value| format!(": {}", quote(&value)));
                self.leave_out(format!("{place} has `{key}{}`", shown.unwrap_or_default()));
            }
        }
        if let Some(shell) = step.get("shell") {
            self.shell(shell, &format!("{place} `shell`"));
        }
        let with = step.get("with");
        let with = match with {
            Some(Value::Mapping(with)) => Some(with),
            Some(_) => {
                self.leave_out(format!("{place} `with` is not a map"));
                None
            }
            None => None,
        };
        match (step.get("run"), step.get("uses")) {
            (Some(run), None) => {
                let text = literal(run).map(|run| substitute(&run, self.combination));
                let Some(text) = text else {
                    self.leave_out(format!("{place} `run` is not text"));
                    return;
                };
                if let Some(found) = expression(&text) {
                    self.leave_out(format!("{place} holds the expression `{}`", quote(found)));
                }
                let exports = self.exports(step.get("env"), &place);
                let directory = step.get("working-directory").and_then(|directory| {
                    self.text(directory, &format!("{place} `working-directory`"))
                });
                let body = text.trim_end_matches('\n').to_owned();
                if exports.is_empty() && directory.is_none() {
                    self.lines.push(body);
                } else {
                    self.lines.push("(".to_owned());
                    self.lines.extend(exports);
                    if let Some(directory) = directory {
                        self.lines.push(format!("cd {}", shell_quote(&directory)));
                    }
                    self.lines.push(body);
                    self.lines.push(")".to_owned());
                }
            }
            (None, Some(uses)) => {
                if let Some(uses) = self.text(uses, &format!("{place} `uses`")) {
                    self.action(&uses, with);
                } else {
                    self.lines.push(format!("# {place}: uses an action"));
                }
            }
            (Some(_), Some(_)) => self.leave_out(format!("{place} has both `run` and `uses`")),
            (None, None) => self.leave_out(format!("{place} has neither `run` nor `uses`")),
        }
    }
}

/// The literal text of a plain value: a string, number or boolean.
fn literal(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(flag) => Some(flag.to_string()),
        Value::Null | Value::Sequence(_) | Value::Mapping(_) | Value::Tagged(_) => None,
    }
}

/// Why a key of a job that does not carry over leaves it out.
fn job_key_reason(key: &str, value: &Value) -> String {
    match key {
        "uses" => format!(
            "calls the reusable workflow `{}`",
            quote(&literal(value).unwrap_or_default())
        ),
        "if" => format!(
            "runs only `if: {}`",
            quote(&literal(value).unwrap_or_default())
        ),
        "services" => "runs service containers (`services`)".to_owned(),
        "container" => "runs in a container (`container`)".to_owned(),
        other => format!("the job sets `{other}`"),
    }
}

/// The ids a job's `needs` names.
fn needs(job: &Mapping) -> Result<Vec<String>, String> {
    match job.get("needs") {
        None => Ok(Vec::new()),
        Some(Value::Sequence(needs)) => needs
            .iter()
            .map(|need| literal(need).ok_or_else(|| "a need that is not a job's id".to_owned()))
            .collect(),
        Some(need) => literal(need)
            .map(|need| vec![need])
            .ok_or_else(|| "`needs` that is not a job's id or a list of them".to_owned()),
    }
}

/// The instance of `job`, with id `id`, for `combination`.
fn instance(
    shared: &Shared<'_>,
    id: &str,
    job: &Mapping,
    combination: &Combination,
    earlier: Vec<String>,
) -> Instance {
    let mut builder = Builder {
        combination,
        lines: vec!["set -e".to_owned()],
        reasons: earlier,
        outputs: Vec::new(),
        caches: Vec::new(),
        uploads: Vec::new(),
        downloads: Vec::new(),
    };
    for (key, value) in job {
        let key = literal(key).unwrap_or_default();
        if !JOB_KEYS.contains(&key.as_str()) {
            builder.leave_out(job_key_reason(&key, value));
        }
    }
    let workflow_exports = builder.exports(shared.workflow.get("env"), "the workflow's");
    let job_exports = builder.exports(job.get("env"), "the job's");
    builder.lines.extend(workflow_exports);
    builder.lines.extend(job_exports);
    let workflow_directory = builder.defaults(shared.workflow, "the workflow's");
    let directory = builder.defaults(job, "the job's").or(workflow_directory);
    if let Some(directory) = directory {
        builder
            .lines
            .push(format!("cd {}", shell_quote(&directory)));
    }
    match job.get("steps") {
        Some(Value::Sequence(steps)) => {
            for (index, step) in steps.iter().enumerate() {
                builder.step(step, index + 1);
            }
        }
        _ => builder.leave_out("the job has no list of `steps`".to_owned()),
    }

    let mut labels = BTreeSet::new();
    match job.get("runs-on") {
        Some(Value::Sequence(names)) => {
            for name in names {
                if let Some(name) = builder.text(name, "`runs-on`") {
                    labels.extend(label(&mut builder, &name));
                }
            }
        }
        Some(Value::Mapping(_)) => {
            builder.leave_out("`runs-on` names a runner group".to_owned());
        }
        Some(name) => {
            if let Some(name) = builder.text(name, "`runs-on`") {
                labels.extend(label(&mut builder, &name));
            }
        }
        None => builder.leave_out("the job has no `runs-on`".to_owned()),
    }

    let timeout = job.get("timeout-minutes").and_then(|minutes| {
        let seconds = minutes
            .as_u64()
            .and_then(|minutes| minutes.checked_mul(60))
            .and_then(|seconds| Timeout::new(seconds).ok());
        if seconds.is_none() {
            builder.leave_out(format!(
                "`timeout-minutes: {}` is not 1 to 1440 whole minutes",
                quote(&literal(minutes).unwrap_or_default())
            ));
        }
        seconds
    });
    let blocking = match job.get("continue-on-error") {
        None => true,
        Some(Value::Bool(continues)) => !continues,
        Some(other) => {
            builder.leave_out(format!(
                "`continue-on-error: {}` is not true or false",
                quote(&literal(other).unwrap_or_default())
            ));
            true
        }
    };
    let needs = needs(job).unwrap_or_else(|reason| {
        builder.leave_out(reason);
        Vec::new()
    });

    let values: Vec<&str> = combination
        .iter()
        .map(|(_, value)| value.as_str())
        .collect();
    let mut wanted = format!("{}-{id}", shared.stem);
    let mut full = format!("{}/{id}", shared.file);
    for value in &values {
        wanted.push('-');
        wanted.push_str(value);
        full.push('/');
        full.push_str(value);
    }
    let mut command = builder.lines.join("\n");
    command.push('\n');
    Instance {
        workflow: shared.file.to_owned(),
        job: id.to_owned(),
        matrix: combination.clone(),
        wanted,
        full,
        command,
        labels,
        blocking,
        timeout,
        inputs: shared.inputs.clone(),
        needs,
        outputs: builder.outputs,
        caches: builder.caches,
        uploads: builder.uploads,
        downloads: builder.downloads,
        reasons: builder.reasons,
    }
}

/// `name` as a label, normalised as a check name is.
fn label(builder: &mut Builder<'_>, name: &str) -> Option<Label> {
    let normalised = normalise(name);
    let parsed = normalised.parse::<Label>().ok();
    if parsed.is_none() {
        builder.leave_out(format!("`runs-on: {}` is not a label", quote(name)));
    }
    parsed
}

/// The instances of every job of the workflow `shared`, in order: one per combination of a job's
/// matrix, or one where it has none.
pub(crate) fn instances(shared: &Shared<'_>) -> Vec<Instance> {
    let Some(Value::Mapping(jobs)) = shared.workflow.get("jobs") else {
        return Vec::new();
    };
    let mut instances = Vec::new();
    for (id, job) in jobs {
        let id = literal(id).unwrap_or_default();
        let empty = Mapping::new();
        let (job, mut earlier) = job.as_mapping().map_or_else(
            || (&empty, vec!["the job is not a map".to_owned()]),
            |job| (job, Vec::new()),
        );
        let mut combinations = vec![Vec::new()];
        if let Some(strategy) = job.get("strategy") {
            match strategy.as_mapping() {
                Some(strategy) => {
                    for (key, _) in strategy {
                        let key = literal(key).unwrap_or_default();
                        if !matches!(key.as_str(), "matrix" | "fail-fast" | "max-parallel") {
                            earlier.push(format!("the job's `strategy.{key}`"));
                        }
                    }
                    if let Some(matrix) = strategy.get("matrix") {
                        match matrix::expand(matrix) {
                            Ok(expanded) => combinations = expanded,
                            Err(reason) => earlier.push(reason),
                        }
                    }
                }
                None => earlier.push("the job's `strategy` is not a map".to_owned()),
            }
        }
        if combinations.is_empty() {
            earlier.push("the matrix has no combination".to_owned());
            combinations.push(Vec::new());
        }
        for combination in &combinations {
            instances.push(instance(shared, &id, job, combination, earlier.clone()));
        }
    }
    instances
}
