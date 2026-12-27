//! The wire types of `ch` against the schemas of the codehub API document of `api-spec`.

use std::collections::BTreeSet;

use ch::wire::{
    Access, Actor, BlameLine, Check, CheckState, Created, File, Grant, Header, History, Kind,
    Landed, LandedWorkspace, Landing, Member, NewName, NewRunner, PathEntry, Precondition,
    Principal, Problem, Ref, Repository, Revert, Role, Runner, StagedFile, TransferGrant,
    TransferMethod, Upload, Version,
};
use serde::Serialize;
use serde_json::Value;

#[cfg(test)]
fn schemas() -> Value {
    let document: Value = serde_json::from_str(api_spec::OPENAPI).unwrap();
    document["components"]["schemas"].clone()
}

#[cfg(test)]
fn keys(object: &serde_json::Map<String, Value>) -> BTreeSet<String> {
    object.keys().cloned().collect()
}

/// Asserts that `value` serialises to exactly the properties of `schema`.
#[cfg(test)]
fn assert_fields<T: Serialize>(value: &T, schema: &Value, name: &str) {
    let serialised = serde_json::to_value(value).unwrap();
    let properties = schema["properties"].as_object().unwrap();
    assert_eq!(
        keys(serialised.as_object().unwrap()),
        keys(properties),
        "{name}"
    );
}

/// A bot acting for its principal, as the server answers it (ADR 0101).
#[cfg(test)]
fn actor() -> Actor {
    Actor {
        issuer: "https://id.test".to_owned(),
        subject: "grn:root/iam/bot/b".to_owned(),
    }
}

#[cfg(test)]
fn address() -> String {
    format!("sha256:{}", "0".repeat(64))
}

#[cfg(test)]
fn precondition() -> Precondition {
    Precondition::Path {
        path: "a".to_owned(),
        entry: Some(PathEntry {
            kind: Kind::Regular,
            chunked: false,
            content: address(),
        }),
    }
}

#[cfg(test)]
fn grant() -> TransferGrant {
    TransferGrant {
        url: "http://s".to_owned(),
        method: TransferMethod::Put,
        headers: vec![Header {
            name: "n".to_owned(),
            value: "v".to_owned(),
        }],
        expires_at: 1,
    }
}

#[test]
fn has_the_fields_of_every_schema() {
    let schemas = schemas();
    let id = "01234567-89ab-7def-8123-456789abcdef".to_owned();
    let attempt = id.clone();

    assert_fields(
        &NewName { name: "a".into() },
        &schemas["NewName"],
        "NewName",
    );
    assert_fields(
        &Created { name: "a".into() },
        &schemas["Created"],
        "Created",
    );
    assert_fields(
        &Repository {
            name: "a".into(),
            id: 7,
        },
        &schemas["Repository"],
        "Repository",
    );
    // Creating and undeleting a repository answer the same shape as finding one.
    assert_eq!(
        schemas["CreatedRepository"],
        serde_json::json!({"$ref": "#/components/schemas/Repository"})
    );
    assert_fields(
        &Principal {
            id: id.clone(),
            issuer: "https://id.test".to_owned(),
            subject: "ada".to_owned(),
            actor: Some(actor()),
        },
        &schemas["Principal"],
        "Principal",
    );
    assert_fields(&actor(), &schemas["Actor"], "Actor");
    assert_fields(
        &Member {
            principal: id.clone(),
            role: Role::Admin,
        },
        &schemas["Member"],
        "Member",
    );
    assert_fields(
        &Grant {
            principal: id,
            prefix: String::new(),
            access: Access::Write,
        },
        &schemas["Grant"],
        "Grant",
    );
    assert_fields(
        &Upload {
            address: address(),
            size: 1,
        },
        &schemas["Upload"],
        "Upload",
    );
    assert_fields(
        &ch::wire::FileChunk {
            address: address(),
            download: grant(),
        },
        &schemas["FileChunk"],
        "FileChunk",
    );
    assert_fields(
        &StagedFile {
            kind: Kind::Regular,
            chunked: false,
            content: address(),
            preconditions: vec![precondition()],
        },
        &schemas["StagedFile"],
        "StagedFile",
    );
    assert_fields(
        &Landing {
            message: "m".into(),
            attempt: attempt.clone(),
        },
        &schemas["Landing"],
        "Landing",
    );
    assert_fields(
        &Landed {
            changeset: address(),
            position: Some(1),
            change: Some(1),
            version: Some(1),
            attempt: Some(attempt.clone()),
            workspace: Some(LandedWorkspace {
                instance: 1,
                version: 1,
            }),
        },
        &schemas["Landed"],
        "Landed",
    );
    assert_fields(
        &LandedWorkspace {
            instance: 1,
            version: 1,
        },
        &schemas["Landed"]["properties"]["workspace"],
        "Landed.workspace",
    );
    assert_fields(
        &File {
            chunked: false,
            kind: Kind::Regular,
            download: grant(),
            chunks: Vec::new(),
        },
        &schemas["File"],
        "File",
    );
    assert_fields(
        &Version {
            changeset: address(),
            path: "a".into(),
            kind: Kind::Regular,
            chunked: false,
            content: address(),
            previous: vec![],
            author: "a".into(),
            timestamp: 1,
            message: "m".into(),
        },
        &schemas["Version"],
        "Version",
    );
    assert_fields(
        &BlameLine {
            changeset: address(),
            author: "a".into(),
            timestamp: 1,
        },
        &schemas["BlameLine"],
        "BlameLine",
    );
    assert_fields(
        &History { versions: vec![] },
        &schemas["History"],
        "History",
    );
    assert_fields(
        &Problem {
            kind: "about:blank".into(),
            title: "t".into(),
            status: 400,
            detail: "d".into(),
            paths: vec![],
            answer: Some("unknown".into()),
            attempt: Some(attempt),
        },
        &schemas["Problem"],
        "Problem",
    );
}

#[test]
fn has_the_fields_of_a_transfer_grant_and_its_headers() {
    let schemas = schemas();
    let schema = &schemas["TransferGrant"];
    assert_fields(&grant(), schema, "TransferGrant");
    let header = &schema["properties"]["headers"]["items"];
    assert_fields(&grant().headers[0], header, "Header");
}

#[cfg(test)]
fn allowed(schema: &Value) -> BTreeSet<String> {
    schema["enum"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap().to_owned())
        .collect()
}

#[cfg(test)]
fn written<T: Serialize>(values: &[T]) -> BTreeSet<String> {
    values
        .iter()
        .map(|value| {
            serde_json::to_value(value)
                .unwrap()
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect()
}

#[test]
fn has_the_values_of_the_enumerations() {
    let schemas = schemas();
    let kinds = [Kind::Regular, Kind::Executable, Kind::Symlink];
    assert_eq!(allowed(&schemas["Kind"]), written(&kinds));
    let roles = [Role::Admin, Role::Member];
    let role = &schemas["Member"]["properties"]["role"];
    assert_eq!(allowed(role), written(&roles));
    let accesses = [
        Access::Read,
        Access::Write,
        Access::Run,
        Access::ImagePull,
        Access::ImagePush,
        Access::Release,
        Access::Propose,
        Access::Secrets,
    ];
    let access = &schemas["Grant"]["properties"]["access"];
    assert_eq!(allowed(access), written(&accesses));
    let methods = [TransferMethod::Get, TransferMethod::Put];
    let method = &schemas["TransferGrant"]["properties"]["method"];
    assert_eq!(allowed(method), written(&methods));
}

#[test]
fn has_the_fields_of_the_runner_and_check_schemas() {
    let schemas = schemas();
    let principal = "01234567-89ab-7def-8123-456789abcdef".to_owned();
    // Each of the two is sent alone; together they name every property.
    let by_principal = serde_json::to_value(NewRunner {
        principal: Some(principal.clone()),
        spiffe_id: None,
        labels: vec![],
        repository: Some("app".into()),
        pool: Some("builders".into()),
    })
    .unwrap();
    let by_spiffe_id = serde_json::to_value(NewRunner {
        principal: None,
        spiffe_id: Some("spiffe://example.org/runner".into()),
        labels: vec![],
        repository: None,
        pool: None,
    })
    .unwrap();
    assert!(by_principal.get("spiffe_id").is_none());
    assert!(by_spiffe_id.get("principal").is_none());
    let mut both = by_principal.as_object().unwrap().clone();
    both.extend(by_spiffe_id.as_object().unwrap().clone());
    assert_fields(&both, &schemas["NewRunner"], "NewRunner");
    assert_fields(
        &Runner {
            id: 1,
            organisation: "acme".into(),
            pool: "default".into(),
            repository_id: None,
            principal,
            labels: vec![],
        },
        &schemas["Runner"],
        "Runner",
    );
    assert_fields(
        &Check {
            id: 1,
            name: "build".into(),
            blocking: true,
            labels: vec![],
            state: CheckState::Queued,
            exit_code: None,
            output_tail: String::new(),
            lease_expires_at: None,
            deadline: None,
            revert: None,
            queued_at: None,
            started_at: None,
            ended_at: None,
        },
        &schemas["Check"],
        "Check",
    );
    assert_fields(
        &Ref {
            name: "main".into(),
            changeset: address(),
        },
        &schemas["Ref"],
        "Ref",
    );
}

#[test]
fn has_the_fields_and_values_of_the_plan_schemas() {
    use ch::wire::{Plan, PlanOutcome, PlanReason, PlannedCheck, ReasonKind};

    let schemas = schemas();
    let reason = PlanReason {
        reason: ReasonKind::NeedRuns,
        check: Some("a:unit".into()),
    };
    let planned = PlannedCheck {
        name: "c:package".into(),
        blocking: true,
        inputs: vec!["**".into()],
        outcome: PlanOutcome::Run,
        reasons: vec![],
    };
    assert_fields(&reason, &schemas["PlanReason"], "PlanReason");
    assert_fields(&planned, &schemas["PlannedCheck"], "PlannedCheck");
    assert_fields(
        &Plan {
            checks: vec![planned],
        },
        &schemas["Plan"],
        "Plan",
    );
    assert_eq!(
        allowed(&schemas["PlannedCheck"]["properties"]["outcome"]),
        written(&[PlanOutcome::Run, PlanOutcome::Cached])
    );
    assert_eq!(
        allowed(&schemas["PlanReason"]["properties"]["reason"]),
        written(&[
            ReasonKind::InputsChanged,
            ReasonKind::NeedRuns,
            ReasonKind::NoPassedRun
        ])
    );
}

#[test]
fn has_the_states_and_revert_outcomes_of_the_check_schemas() {
    let schemas = schemas();
    let states = [
        CheckState::Waiting,
        CheckState::Queued,
        CheckState::Running,
        CheckState::Passed,
        CheckState::Failed,
        CheckState::TimedOut,
        CheckState::Cancelled,
        CheckState::Skipped,
        CheckState::Cached,
    ];
    let state = &schemas["Check"]["properties"]["state"];
    assert_eq!(allowed(state), written(&states));
    for state in states {
        assert_eq!(
            serde_json::to_value(state).unwrap(),
            Value::String(state.text().to_owned())
        );
    }

    let landed = serde_json::to_value(Revert::Landed {
        changeset: address(),
    })
    .unwrap();
    let conflicted = serde_json::to_value(Revert::Conflicted { paths: vec![] }).unwrap();
    let failed = serde_json::to_value(Revert::Failed {
        reason: String::new(),
    })
    .unwrap();
    let variants = schemas["Revert"]["oneOf"].as_array().unwrap();
    assert_eq!(variants.len(), 3);
    for (written, schema) in [landed, conflicted, failed].iter().zip(variants) {
        let mut properties = keys(schema["properties"].as_object().unwrap());
        assert!(properties.remove("outcome"));
        let outcome = written["outcome"].as_str().unwrap();
        assert_eq!(schema["properties"]["outcome"]["const"], outcome);
        let mut fields = keys(written.as_object().unwrap());
        fields.remove("outcome");
        assert_eq!(fields, properties, "{outcome}");
    }
}

#[test]
fn has_the_fields_of_the_workspace_schemas() {
    use ch::wire::{
        ChangedPath, Description, Diff, DiffContent, Files, KindChange, ListedFile, PathDiff,
        Snapshot, SnapshotChange, Status, Workspace,
    };
    let schemas = schemas();
    let changed = ChangedPath {
        path: "a".to_owned(),
        status: Status::Added,
        kind: Kind::Regular,
        content: Some(address()),
        download: Some(grant()),
        chunked: false,
        chunks: Vec::new(),
    };
    assert_fields(&changed, &schemas["ChangedPath"], "ChangedPath");
    let workspace = Workspace {
        instance: 1,
        version: 0,
        base: None,
        description: String::new(),
        recorded_at: 0,
        expires_at: None,
        changes: Vec::new(),
        actor: Some(actor()),
    };
    assert_fields(&workspace, &schemas["Workspace"], "Workspace");
    let description = Description {
        description: String::new(),
    };
    assert_fields(&description, &schemas["Description"], "Description");
    let snapshot = Snapshot {
        changes: Vec::new(),
        preconditions: vec![precondition()],
    };
    assert_fields(&snapshot, &schemas["Snapshot"], "Snapshot");
    let path_diff = PathDiff {
        path: "a".to_owned(),
        status: Status::Modified,
        diff: DiffContent::Kind,
        kind_change: Some(KindChange {
            before: Kind::Regular,
            after: Kind::Executable,
        }),
    };
    assert_fields(&path_diff, &schemas["PathDiff"], "PathDiff");
    assert_fields(&Diff { diffs: Vec::new() }, &schemas["Diff"], "Diff");
    let listed = ListedFile {
        path: "a".to_owned(),
        kind: Kind::Regular,
        content: address(),
        download: grant(),
        chunked: false,
        chunks: Vec::new(),
    };
    assert_fields(&listed, &schemas["ListedFile"], "ListedFile");
    assert_fields(&Files { files: Vec::new() }, &schemas["Files"], "Files");

    let statuses = [Status::Added, Status::Modified, Status::Deleted];
    assert_eq!(allowed(&schemas["Status"]), written(&statuses));

    // Each action of a snapshot change has the keys of one branch of the schema's `oneOf`.
    let branches: BTreeSet<BTreeSet<String>> = schemas["SnapshotChange"]["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .map(|branch| keys(branch["properties"].as_object().unwrap()))
        .collect();
    let changes = [
        SnapshotChange::File {
            path: "a".to_owned(),
            kind: Kind::Regular,
            chunked: false,
            content: address(),
        },
        SnapshotChange::Delete {
            path: "a".to_owned(),
        },
        SnapshotChange::Restore {
            path: "a".to_owned(),
        },
    ];
    let keys_written: BTreeSet<BTreeSet<String>> = changes
        .iter()
        .map(|change| keys(serde_json::to_value(change).unwrap().as_object().unwrap()))
        .collect();
    assert_eq!(keys_written, branches);
}

/// A precondition has the keys of the one branch of its schema, its entry those of `PathEntry`
/// and, where the draft holds nothing, `null`; a stage or a snapshot without one leaves `if` out
/// (ADR 0103).
#[test]
fn has_the_fields_of_the_precondition_schemas() {
    use ch::wire::Snapshot;
    let schemas = schemas();
    let branches: Vec<BTreeSet<String>> = schemas["Precondition"]["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .map(|branch| keys(branch["properties"].as_object().unwrap()))
        .collect();
    let written = serde_json::to_value(precondition()).unwrap();
    assert_eq!(branches, [keys(written.as_object().unwrap())]);
    assert_eq!(written["type"], "path");
    assert_fields(
        &PathEntry {
            kind: Kind::Executable,
            chunked: true,
            content: address(),
        },
        &schemas["PathEntry"],
        "PathEntry",
    );
    let nothing = serde_json::to_value(Precondition::Path {
        path: "a".to_owned(),
        entry: None,
    })
    .unwrap();
    assert_eq!(nothing["entry"], Value::Null);

    let plain = StagedFile {
        kind: Kind::Regular,
        chunked: false,
        content: address(),
        preconditions: Vec::new(),
    };
    assert!(serde_json::to_value(&plain).unwrap().get("if").is_none());
    let snapshot = Snapshot {
        changes: Vec::new(),
        preconditions: Vec::new(),
    };
    assert!(serde_json::to_value(&snapshot).unwrap().get("if").is_none());
}

#[test]
fn has_the_fields_and_values_of_the_run_schemas() {
    use ch::wire::{
        NotWrittenReason, ObjectCounts, Run, RunChange, RunChangeKind, RunFile, RunFiles,
        RunOutcome, RunResult, RunState, RunStreamRead, RunWriteBack, StartRun, WriteBackOutcome,
    };
    let schemas = schemas();
    let start = StartRun {
        command: "make".to_owned(),
        prefix: Some("src".to_owned()),
        add: Vec::new(),
        outputs: Vec::new(),
    };
    assert_fields(&start, &schemas["StartRun"], "StartRun");
    let stream = RunStreamRead {
        address: address(),
        cut: false,
        download: grant(),
    };
    assert_fields(&stream, &schemas["RunStreamRead"], "RunStreamRead");
    let counts = ObjectCounts {
        downloaded: 1,
        from_cache: 2,
    };
    assert_fields(&counts, &schemas["ObjectCounts"], "ObjectCounts");
    let change = RunChange {
        path: "a".to_owned(),
        kind: RunChangeKind::Regular,
        chunked: false,
        address: None,
    };
    assert_fields(&change, &schemas["RunChange"], "RunChange");
    let write_back = RunWriteBack {
        outcome: WriteBackOutcome::Written,
        reason: None,
        paths: Vec::new(),
    };
    assert_fields(&write_back, &schemas["RunWriteBack"], "RunWriteBack");
    let result = RunResult {
        outcome: RunOutcome::Exited,
        exit_code: Some(0),
        stdout: None,
        stderr: None,
        objects: counts,
        output_tree: None,
        changes: Vec::new(),
        refused: Vec::new(),
        write_back,
    };
    assert_fields(&result, &schemas["RunResult"], "RunResult");
    let run = Run {
        id: 1,
        draft: "default".to_owned(),
        instance: 1,
        version: 0,
        command: "make".to_owned(),
        prefix: String::new(),
        state: RunState::Ended,
        lease_expires_at: None,
        deadline: None,
        result: Some(result),
        actor: Some(actor()),
    };
    assert_fields(&run, &schemas["Run"], "Run");
    let file = RunFile {
        path: "a".to_owned(),
        address: address(),
        executable: false,
        download: grant(),
        chunked: false,
        chunks: Vec::new(),
    };
    assert_fields(&file, &schemas["RunFile"], "RunFile");
    assert_fields(
        &RunFiles { files: Vec::new() },
        &schemas["RunFiles"],
        "RunFiles",
    );

    let kinds = [
        RunChangeKind::Regular,
        RunChangeKind::Executable,
        RunChangeKind::Deleted,
    ];
    assert_eq!(
        allowed(&schemas["RunChange"]["properties"]["kind"]),
        written(&kinds)
    );
    let reasons = [
        NotWrittenReason::InstanceClosed,
        NotWrittenReason::WorkspaceMoved,
        NotWrittenReason::WriteDenied,
        NotWrittenReason::TimedOut,
        NotWrittenReason::Cancelled,
        NotWrittenReason::ExecutorFailed,
    ];
    let texts: BTreeSet<String> = reasons.iter().map(|r| r.text().to_owned()).collect();
    assert_eq!(texts, written(&reasons));
    let schema_reasons: BTreeSet<String> = schemas["RunWriteBack"]["properties"]["reason"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|reason| reason.as_str().map(str::to_owned))
        .collect();
    assert_eq!(schema_reasons, texts);
}
