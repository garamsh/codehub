//! Tests of the objects an environment is made into.

use std::path::PathBuf;

use runner::driver::EnvironmentFile;

use super::*;

fn template() -> Template {
    Template {
        namespace: "jobs".into(),
        pool: "main".into(),
        runtime_class: None,
        user: 10001,
        resources: Resources {
            cpu: "2".into(),
            memory: "4Gi".into(),
            ephemeral_storage: "20Gi".into(),
        },
        volumes: VolumeLimits::default(),
        placement: Placement::default(),
    }
}

fn environment() -> Environment {
    Environment {
        name: "job-7".into(),
        image: Some("registry.example/agent@sha256:01".into()),
        command: vec!["job-agent".into()],
        variables: vec![("CODEHUB_JOB".into(), "7".into())],
        files: vec![EnvironmentFile {
            path: PathBuf::from("/run/codehub/job-token"),
            bytes: b"secret".to_vec(),
            mode: 0o600,
        }],
        deadline: Some(std::time::Duration::from_secs(660)),
    }
}

#[test]
fn an_environment_name_is_a_short_dns_label() {
    for name in ["job-7", "check-executor", "a"] {
        assert!(valid_name(name), "{name}");
    }
    for name in ["", "Job-7", "job_7", "-job", "job-", &"a".repeat(49)] {
        assert!(!valid_name(name), "{name}");
    }
    assert!(valid_name(&"a".repeat(48)));
}

#[test]
fn a_label_value_is_what_kubernetes_takes() {
    for value in ["main", "pool.a_b-1", &"a".repeat(63)] {
        assert!(valid_label_value(value), "{value}");
    }
    for value in ["", "-a", "a-", "a b", "a/b", &"a".repeat(64)] {
        assert!(!valid_label_value(value), "{value}");
    }
}

#[test]
fn the_secret_holds_each_file_under_a_key_of_its_own_with_the_labels() {
    let secret = secret(&template(), "codehub-job-7-abcde", None, &environment()).unwrap();
    assert_eq!(secret["metadata"]["name"], "codehub-job-7-abcde");
    assert_eq!(secret["metadata"]["namespace"], "jobs");
    assert_eq!(secret["metadata"]["labels"][POOL_LABEL], "main");
    assert_eq!(secret["metadata"]["labels"][ENVIRONMENT_LABEL], "job-7");
    assert_eq!(secret["data"]["file-0"], STANDARD.encode(b"secret"));
    assert_eq!(secret["immutable"], true);
    assert_eq!(secret["metadata"].get("ownerReferences"), None);
}

#[test]
fn a_secret_given_its_sandboxs_uid_is_owned_by_the_sandbox() {
    let secret = secret(
        &template(),
        "codehub-job-7-abcde",
        Some("0b5e-uid"),
        &environment(),
    )
    .unwrap();
    assert_eq!(
        secret["metadata"]["ownerReferences"],
        json!([{
            "apiVersion": SANDBOX_API_VERSION,
            "kind": "Sandbox",
            "name": "codehub-job-7-abcde",
            "uid": "0b5e-uid",
        }])
    );
}

#[test]
fn an_environment_without_files_has_no_secret() {
    let none = Environment {
        files: Vec::new(),
        ..environment()
    };
    assert_eq!(
        secret(&template(), "codehub-job-7-abcde", None, &none),
        None
    );
}

#[test]
fn the_sandboxs_pod_runs_the_program_with_its_variables_files_and_cache_volume() {
    let sandbox = sandbox(&template(), "codehub-job-7-abcde", &environment()).unwrap();
    assert_eq!(sandbox["apiVersion"], "agents.x-k8s.io/v1beta1");
    assert_eq!(sandbox["kind"], "Sandbox");
    let pod = &sandbox["spec"]["podTemplate"];
    assert_eq!(pod["metadata"]["labels"][POOL_LABEL], "main");
    let spec = &pod["spec"];
    assert_eq!(spec["restartPolicy"], "Never");
    assert!(spec.get("runtimeClassName").is_none());
    let container = &spec["containers"][0];
    assert_eq!(container["image"], "registry.example/agent@sha256:01");
    assert_eq!(container["command"], json!(["job-agent"]));
    assert_eq!(container["workingDir"], WORK_DIR);
    assert_eq!(
        container["env"],
        json!([
            {"name": "CODEHUB_JOB", "value": "7"},
            {"name": "CODEHUB_CACHE_DIR", "value": CACHE_DIR},
        ])
    );
    let mount = container["volumeMounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|mount| mount["mountPath"] == "/run/codehub")
        .unwrap();
    assert_eq!(mount["readOnly"], true);
    let volume = spec["volumes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|volume| volume["name"] == mount["name"])
        .unwrap();
    assert_eq!(
        volume["secret"],
        json!({
            "secretName": "codehub-job-7-abcde",
            "items": [{"key": "file-0", "path": "job-token", "mode": 0o600}],
        })
    );
    let cache = spec["volumes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|volume| volume["name"] == "cache")
        .unwrap();
    assert_eq!(cache["emptyDir"], json!({}));
}

#[test]
fn the_pod_asks_for_its_limits_and_ends_at_the_deadline() {
    let bounded = sandbox(&template(), "o", &environment()).unwrap();
    let spec = &bounded["spec"]["podTemplate"]["spec"];
    let resources = &spec["containers"][0]["resources"];
    let expected = json!({"cpu": "2", "memory": "4Gi", "ephemeral-storage": "20Gi"});
    assert_eq!(resources["requests"], expected);
    assert_eq!(resources["limits"], expected);
    assert_eq!(spec["activeDeadlineSeconds"], 660);
    // An environment with no deadline gets none.
    let unbounded = Environment {
        deadline: None,
        ..environment()
    };
    let unbounded = sandbox(&template(), "o", &unbounded).unwrap();
    assert!(
        unbounded["spec"]["podTemplate"]["spec"]
            .get("activeDeadlineSeconds")
            .is_none()
    );
}

#[test]
fn the_pod_runs_as_the_user_with_no_token_no_capability_and_the_default_seccomp_profile() {
    let sandbox = sandbox(&template(), "o", &environment()).unwrap();
    let spec = &sandbox["spec"]["podTemplate"]["spec"];
    assert_eq!(spec["automountServiceAccountToken"], false);
    assert_eq!(spec["enableServiceLinks"], false);
    assert_eq!(
        spec["securityContext"],
        json!({
            "runAsNonRoot": true,
            "runAsUser": 10001,
            "runAsGroup": 10001,
            "fsGroup": 10001,
            "seccompProfile": {"type": "RuntimeDefault"},
        })
    );
    assert_eq!(
        spec["containers"][0]["securityContext"],
        json!({
            "runAsNonRoot": true,
            "allowPrivilegeEscalation": false,
            "capabilities": {"drop": ["ALL"]},
        })
    );
}

#[test]
fn a_quantity_is_a_number_with_an_optional_suffix() {
    for quantity in ["1", "500m", "2Gi", "0.5", "10G", "1.5Ki"] {
        assert!(valid_quantity(quantity), "{quantity}");
    }
    for quantity in ["", "Gi", "2 Gi", "2GB", "-1", "1.", ".5", "1e3"] {
        assert!(!valid_quantity(quantity), "{quantity}");
    }
}

#[test]
fn files_of_one_directory_share_one_volume() {
    let mut two = environment();
    two.files.push(EnvironmentFile {
        path: PathBuf::from("/run/codehub/job.json"),
        bytes: b"{}".to_vec(),
        mode: 0o644,
    });
    let sandbox = sandbox(&template(), "o", &two).unwrap();
    let volumes = sandbox["spec"]["podTemplate"]["spec"]["volumes"]
        .as_array()
        .unwrap()
        .clone();
    let secrets: Vec<&Value> = volumes
        .iter()
        .filter(|v| v.get("secret").is_some())
        .collect();
    assert_eq!(secrets.len(), 1);
    assert_eq!(secrets[0]["secret"]["items"].as_array().unwrap().len(), 2);
}

#[test]
fn the_configured_runtime_class_is_named() {
    let template = Template {
        runtime_class: Some("kata".into()),
        ..template()
    };
    let sandbox = sandbox(&template, "o", &environment()).unwrap();
    assert_eq!(
        sandbox["spec"]["podTemplate"]["spec"]["runtimeClassName"],
        "kata"
    );
}

#[test]
fn an_environment_with_no_image_or_a_file_at_the_root_is_unfit() {
    let no_image = Environment {
        image: None,
        ..environment()
    };
    assert!(sandbox(&template(), "o", &no_image).is_err());
    let at_root = Environment {
        files: vec![EnvironmentFile {
            path: PathBuf::from("/token"),
            bytes: Vec::new(),
            mode: 0o600,
        }],
        ..environment()
    };
    assert!(sandbox(&template(), "o", &at_root).is_err());
    // The control: the same environment with its file under a directory is fit.
    assert!(sandbox(&template(), "o", &environment()).is_ok());
}

#[test]
fn the_placement_given_is_on_the_pod_and_none_leaves_the_pod_as_it_was() {
    let unplaced = sandbox(&template(), "o", &environment()).unwrap();
    let spec = &unplaced["spec"]["podTemplate"]["spec"];
    for key in [
        "nodeSelector",
        "tolerations",
        "priorityClassName",
        "affinity",
    ] {
        assert!(spec.get(key).is_none(), "{key}: {spec}");
    }
    let template = Template {
        placement: Placement {
            node_selector: r#"{"codehub.garam.sh/jobs": "true"}"#.parse().unwrap(),
            tolerations: r#"[{"key": "jobs", "operator": "Exists", "effect": "NoSchedule"}]"#
                .parse()
                .unwrap(),
            priority_class_name: Some("codehub-jobs".into()),
            affinity: ANTI_AFFINITY.parse().unwrap(),
        },
        ..template()
    };
    let placed = sandbox(&template, "o", &environment()).unwrap();
    let spec = &placed["spec"]["podTemplate"]["spec"];
    assert_eq!(
        spec["nodeSelector"],
        json!({"codehub.garam.sh/jobs": "true"})
    );
    assert_eq!(
        spec["tolerations"],
        json!([{"key": "jobs", "operator": "Exists", "effect": "NoSchedule"}])
    );
    assert_eq!(spec["priorityClassName"], "codehub-jobs");
    assert_eq!(
        spec["affinity"],
        serde_json::from_str::<Value>(ANTI_AFFINITY).unwrap()
    );
    // The pool's label, which the anti-affinity selects, is on the Pod.
    assert_eq!(
        placed["spec"]["podTemplate"]["metadata"]["labels"][POOL_LABEL],
        "main"
    );
}

/// An anti-affinity that keeps each of the pool's jobs on a node of its own.
const ANTI_AFFINITY: &str = r#"{"podAntiAffinity": {"requiredDuringSchedulingIgnoredDuringExecution": [{
    "labelSelector": {"matchLabels": {"codehub.garam.sh/pool": "main"}},
    "topologyKey": "kubernetes.io/hostname"
}]}}"#;

#[test]
fn an_affinity_holds_only_its_three_kinds_and_leaves_what_they_hold_to_the_api_server() {
    let affinity: Affinity = ANTI_AFFINITY.parse().unwrap();
    assert_eq!(
        json!(affinity),
        serde_json::from_str::<Value>(ANTI_AFFINITY).unwrap()
    );
    let kinds: Affinity =
        r#"{"nodeAffinity": {"any": 1}, "podAffinity": [], "podAntiAffinity": {}}"#
            .parse()
            .unwrap();
    assert!(kinds.node_affinity.is_some() && kinds.pod_affinity.is_some());
    assert!(!kinds.is_empty());
    assert!("{}".parse::<Affinity>().unwrap().is_empty());
    // A name outside the three is refused rather than dropped, which would leave the Pod unplaced;
    // so is anything but an object, which a struct would otherwise take field by field.
    for text in [
        r#"{"podAntiAfinity": {}}"#,
        r#"{"podAntiAffinity": {}, "topologySpreadConstraints": []}"#,
        r#"[{"requiredDuringSchedulingIgnoredDuringExecution": []}]"#,
        r#""podAntiAffinity""#,
        "podAntiAffinity=x",
    ] {
        assert!(text.parse::<Affinity>().is_err(), "{text}");
    }
}

#[test]
fn a_size_limit_bounds_its_empty_directory_and_none_leaves_it_to_the_pods_storage() {
    let template = Template {
        volumes: VolumeLimits {
            work: Some("5Gi".into()),
            cache: None,
        },
        ..template()
    };
    let sandbox = sandbox(&template, "o", &environment()).unwrap();
    let volumes = sandbox["spec"]["podTemplate"]["spec"]["volumes"]
        .as_array()
        .unwrap()
        .clone();
    let empty_dir = |name: &str| {
        volumes
            .iter()
            .find(|volume| volume["name"] == name)
            .unwrap()["emptyDir"]
            .clone()
    };
    assert_eq!(empty_dir("work"), json!({"sizeLimit": "5Gi"}));
    assert_eq!(empty_dir("cache"), json!({}));
}

#[test]
fn a_node_selector_is_an_object_of_strings_and_a_toleration_has_only_its_own_fields() {
    let selector: NodeSelector = r#"{"pool": "jobs"}"#.parse().unwrap();
    assert_eq!(selector.0.get("pool").map(String::as_str), Some("jobs"));
    for text in [r#"{"pool": 1}"#, r#"["pool"]"#, "pool=jobs"] {
        assert!(text.parse::<NodeSelector>().is_err(), "{text}");
    }
    let tolerations: Tolerations =
        r#"[{"key": "jobs", "value": "true", "effect": "NoExecute", "tolerationSeconds": 60}]"#
            .parse()
            .unwrap();
    assert_eq!(
        json!(tolerations),
        json!([{"key": "jobs", "value": "true", "effect": "NoExecute", "tolerationSeconds": 60}])
    );
    // A misspelt field is refused rather than dropped, which would tolerate every taint's key.
    for text in [r#"[{"keys": "jobs"}]"#, r#"{"key": "jobs"}"#] {
        assert!(text.parse::<Tolerations>().is_err(), "{text}");
    }
}
