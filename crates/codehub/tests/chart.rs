//! The Helm chart (`deploy/helm/codehub`) rendered by `helm template` for its `ci/garam.yaml`
//! values, and what the render must hold: where each public path goes, which pods mount the
//! AuthZEN and job identity token keys, how the registry runs, and what the chart refuses to
//! render. `make helm-check` runs them.

use std::process::Command;

use serde::Deserialize;
use serde_norway::Value;

/// The chart's directory.
#[cfg(test)]
const CHART: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../deploy/helm/codehub");

/// The values the chart is rendered with, as garam's cluster sets them.
#[cfg(test)]
const GARAM: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../deploy/helm/codehub/ci/garam.yaml"
);

/// The text `helm template codehub` prints for `GARAM` and then `extra` arguments, or what it
/// printed to stderr where it failed.
#[cfg(test)]
fn helm(extra: &[&str]) -> Result<String, String> {
    let output = Command::new("helm")
        .args(["template", "codehub", CHART, "-f", GARAM])
        .args(extra)
        .output()
        .unwrap();
    if output.status.success() {
        Ok(String::from_utf8(output.stdout).unwrap())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).into_owned())
    }
}

/// The objects of a render.
#[cfg(test)]
fn render(extra: &[&str]) -> Vec<Value> {
    let text = helm(extra).unwrap();
    serde_norway::Deserializer::from_str(&text)
        .map(|document| Value::deserialize(document).unwrap())
        .filter(|object| !object.is_null())
        .collect()
}

/// The object of `kind` named `name`.
#[cfg(test)]
fn object<'a>(objects: &'a [Value], kind: &str, name: &str) -> &'a Value {
    objects
        .iter()
        .find(|o| o["kind"] == kind && o["metadata"]["name"] == name)
        .unwrap_or_else(|| panic!("no {kind} named {name}"))
}

/// The pod spec of the Deployment or Job `name`.
#[cfg(test)]
fn pod<'a>(objects: &'a [Value], kind: &str, name: &str) -> &'a Value {
    &object(objects, kind, name)["spec"]["template"]["spec"]
}

/// The `(path, backend Service, port)` of each rule of the HTTPRoute `name`: a prefix, or an exact
/// path where it is one of `EXACT`.
#[cfg(test)]
fn backends(objects: &[Value], name: &str) -> Vec<(String, String, u64)> {
    let rules = object(objects, "HTTPRoute", name)["spec"]["rules"]
        .as_sequence()
        .unwrap();
    rules
        .iter()
        .map(|rule| {
            let path = &rule["matches"][0]["path"];
            let kind = if EXACT.iter().any(|exact| path["value"] == *exact) {
                "Exact"
            } else {
                "PathPrefix"
            };
            assert_eq!(path["type"], kind, "{path:?}");
            let backend = &rule["backendRefs"][0];
            (
                path["value"].as_str().unwrap().to_owned(),
                backend["name"].as_str().unwrap().to_owned(),
                backend["port"].as_u64().unwrap(),
            )
        })
        .collect()
}

/// The port of the Service `name`.
#[cfg(test)]
fn service_port(objects: &[Value], name: &str) -> u64 {
    object(objects, "Service", name)["spec"]["ports"][0]["port"]
        .as_u64()
        .unwrap()
}

/// The public keys' path, outside `/v1/` and `/v2/` (ADR 0068).
#[cfg(test)]
const JWKS: &str = "/.well-known/jwks.json";

/// The job identity token's keys, public where job identity tokens are on (ADR 0122).
#[cfg(test)]
const JOB_JWKS: &str = "/.well-known/job-jwks.json";

/// The job identity token issuer's discovery document, public where job identity tokens are on
/// (ADR 0122).
#[cfg(test)]
const DISCOVERY: &str = "/.well-known/openid-configuration";

/// The paths routed exactly rather than as a prefix.
#[cfg(test)]
const EXACT: [&str; 3] = [JWKS, JOB_JWKS, DISCOVERY];

#[test]
fn routes_each_public_path_to_its_backend_on_the_port_of_its_service() {
    let objects = render(&[]);

    let api = backends(&objects, "codehub");
    assert_eq!(
        api,
        [
            (
                "/v1/runner/".to_owned(),
                "codehub-runner-api".to_owned(),
                service_port(&objects, "codehub-runner-api")
            ),
            (
                "/v1/job/".to_owned(),
                "codehub-runner-api".to_owned(),
                service_port(&objects, "codehub-runner-api")
            ),
            (
                JWKS.to_owned(),
                "codehub-api".to_owned(),
                service_port(&objects, "codehub-api")
            ),
            (
                "/v1/".to_owned(),
                "codehub-api".to_owned(),
                service_port(&objects, "codehub-api")
            ),
        ]
    );
    assert_eq!(
        backends(&objects, "codehub-registry"),
        [(
            "/v2/".to_owned(),
            "codehub-registry".to_owned(),
            service_port(&objects, "codehub-registry")
        )]
    );
}

/// The paths the routes of a render match, those of `Ingress` rules and of `HTTPRoute` rules
/// alike, each with whether it is a prefix rather than an exact path.
#[cfg(test)]
fn routed_paths(objects: &[Value]) -> Vec<(bool, String)> {
    let mut prefixes = Vec::new();
    for object in objects {
        match object["kind"].as_str() {
            Some("HTTPRoute") => {
                for rule in object["spec"]["rules"].as_sequence().unwrap() {
                    for m in rule["matches"].as_sequence().unwrap() {
                        let prefix = match m["path"]["type"].as_str() {
                            Some("PathPrefix") => true,
                            Some("Exact") => false,
                            other => panic!("{other:?}: {m:?}"),
                        };
                        prefixes.push((prefix, m["path"]["value"].as_str().unwrap().to_owned()));
                    }
                }
            }
            Some("Ingress") => {
                for rule in object["spec"]["rules"].as_sequence().unwrap() {
                    for path in rule["http"]["paths"].as_sequence().unwrap() {
                        let prefix = match path["pathType"].as_str() {
                            Some("Prefix") => true,
                            Some("Exact") => false,
                            other => panic!("{other:?}: {path:?}"),
                        };
                        prefixes.push((prefix, path["path"].as_str().unwrap().to_owned()));
                    }
                }
            }
            _ => {}
        }
    }
    prefixes
}

#[test]
fn routes_nothing_that_reaches_the_unauthenticated_paths_of_the_server() {
    let ingress = [
        "--set",
        "ingress.enabled=true",
        "--set",
        "ingress.host=a.example",
    ];
    for (what, extra) in [("httpRoute", &[][..]), ("ingress", &ingress[..])] {
        let routed = routed_paths(&render(extra));
        // The control: the render has routes, and the public ones are among them.
        assert!(
            routed.contains(&(true, "/v1/".to_owned())),
            "{what}: {routed:?}"
        );
        assert!(
            routed.contains(&(false, JWKS.to_owned())),
            "{what}: {routed:?}"
        );
        for path in ["/metrics", "/healthz", "/readyz", JOB_JWKS, DISCOVERY] {
            // A prefix of a path covers it, `/` and `/m` included; an exact path covers itself.
            let covering: Vec<_> = routed
                .iter()
                .filter(|(prefix, routed)| {
                    if *prefix {
                        path.starts_with(routed.as_str())
                    } else {
                        path == routed
                    }
                })
                .collect();
            assert!(covering.is_empty(), "{what} routes {path} by {covering:?}");
        }
    }
}

/// The names of the volumes mounted by the first container of `pod`, with whether each is
/// read-only and where it is mounted.
#[cfg(test)]
fn mounts(pod: &Value) -> Vec<(String, bool, String)> {
    let mounts = pod["containers"][0]["volumeMounts"].as_sequence();
    mounts
        .into_iter()
        .flatten()
        .map(|mount| {
            (
                mount["name"].as_str().unwrap().to_owned(),
                mount["readOnly"] == true,
                mount["mountPath"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

#[test]
fn mounts_the_authzen_key_read_only_where_it_is_read_and_nowhere_else() {
    let objects = render(&[]);
    let config = &object(&objects, "ConfigMap", "codehub")["data"];
    assert_eq!(
        config["CODEHUB_AUTHZEN_KEY_FILE"], "/etc/codehub/authzen/key.pem",
        "{config:?}"
    );

    for role in ["api", "runner-api", "worker"] {
        let pod = pod(&objects, "Deployment", &format!("codehub-{role}"));
        assert_eq!(
            mounts(pod)
                .into_iter()
                .filter(|(name, _, _)| name == "authzen-key")
                .collect::<Vec<_>>(),
            [(
                "authzen-key".to_owned(),
                true,
                "/etc/codehub/authzen".to_owned()
            )],
            "{role}"
        );
        let volume = pod["volumes"]
            .as_sequence()
            .unwrap()
            .iter()
            .find(|volume| volume["name"] == "authzen-key")
            .unwrap_or_else(|| panic!("{role} has no authzen-key volume"));
        assert_eq!(
            volume["secret"]["secretName"], "codehub-authzen-key",
            "{role}"
        );
    }

    let migrate = pod(&objects, "Job", "codehub-migrate");
    assert!(
        mounts(migrate)
            .iter()
            .all(|(name, _, _)| name != "authzen-key"),
        "migrate mounts the key"
    );
    assert!(
        migrate["volumes"]
            .as_sequence()
            .into_iter()
            .flatten()
            .all(|volume| volume["name"] != "authzen-key"),
        "migrate has the key volume"
    );
}

#[test]
fn sets_every_setting_the_grn_profile_with_private_key_jwt_requires() {
    let objects = render(&[]);
    let config = &object(&objects, "ConfigMap", "codehub")["data"];
    for setting in [
        "CODEHUB_AUTHZEN_URL",
        "CODEHUB_AUTHZEN_TOKEN_ENDPOINT",
        "CODEHUB_AUTHZEN_ISSUER",
        "CODEHUB_AUTHZEN_KEY_ID",
        "CODEHUB_AUTHZEN_KEY_FILE",
        "CODEHUB_DIRECTORY_GARAM_URL",
    ] {
        assert!(
            config[setting]
                .as_str()
                .is_some_and(|value| !value.is_empty()),
            "{setting} is not set: {config:?}"
        );
    }
    // ADR 0070: under the grn profile the client id defaults in codehub, so the chart leaves it out.
    assert!(
        config.get("CODEHUB_AUTHZEN_CLIENT_ID").is_none(),
        "{config:?}"
    );
}

#[test]
fn collects_by_default_and_stops_where_collection_is_off() {
    let objects = render(&[]);
    let config = &object(&objects, "ConfigMap", "codehub")["data"];
    assert_eq!(config["CODEHUB_COLLECTION_ENABLED"], "true");

    let objects = render(&["--set", "collection.enabled=false"]);
    let config = &object(&objects, "ConfigMap", "codehub")["data"];
    assert_eq!(config["CODEHUB_COLLECTION_ENABLED"], "false");
}

#[test]
fn limits_the_decision_points_answers_only_where_told() {
    let limit = |extra: &[&str]| {
        let objects = render(extra);
        let config = &object(&objects, "ConfigMap", "codehub")["data"];
        config.get("CODEHUB_AUTHZEN_ANSWER_LIMIT_SECONDS").cloned()
    };
    assert_eq!(limit(&[]), None);
    let set = limit(&["--set", "authzen.answerLimitSeconds=120"]);
    assert_eq!(set, Some(Value::from("120")));
}

#[test]
fn serves_the_npm_registries_where_the_public_url_is_given() {
    let objects = render(&[]);
    let config = &object(&objects, "ConfigMap", "codehub")["data"];
    assert_eq!(config["CODEHUB_PUBLIC_URL"], "https://codehub.garam.sh");
    assert_eq!(config["CODEHUB_NPM_PUBLISH_LIMIT"], "67108864");
    assert_eq!(config["CODEHUB_NPM_PUBLISH_CONCURRENCY"], "2");

    let objects = render(&["--set", "npm.publicUrl="]);
    let config = &object(&objects, "ConfigMap", "codehub")["data"];
    assert!(config.get("CODEHUB_PUBLIC_URL").is_none(), "{config:?}");
    assert!(
        config.get("CODEHUB_NPM_PUBLISH_LIMIT").is_none(),
        "{config:?}"
    );
    assert!(
        config.get("CODEHUB_NPM_PUBLISH_CONCURRENCY").is_none(),
        "{config:?}"
    );
}

#[test]
fn refuses_the_runners_client_credentials_values_by_name_and_a_runner_without_an_svid() {
    // The control: a runner naming itself by its SVID renders.
    assert!(helm(&["-f", RUNNER_SPIFFE]).is_ok());
    for (set, what) in [
        (
            "runner.tokenEndpoint=\"https://idp.example.com/token\"",
            "runner.tokenEndpoint is no longer a value",
        ),
        (
            "runner.clientId=\"runner\"",
            "runner.clientId is no longer a value",
        ),
        (
            "runner.clientSecretSecret={\"name\":\"runner\"}",
            "runner.clientSecretSecret is no longer a value",
        ),
        (
            "runner.spiffe.enabled=false",
            "runner.spiffe.enabled is required",
        ),
    ] {
        let refusal = helm(&["-f", RUNNER_SPIFFE, "--set-json", set]).unwrap_err();
        assert!(refusal.contains(what), "{set}: {refusal}");
    }
}

#[test]
fn refuses_to_render_a_route_without_parent_refs_or_hostnames() {
    // The control: the values render.
    assert!(helm(&[]).is_ok());
    for (set, what) in [
        (
            "httpRoute.parentRefs=[]",
            "httpRoute.parentRefs is required",
        ),
        ("httpRoute.hostnames=[]", "httpRoute.hostnames is required"),
        (
            "registry.httpRoute.hostnames=[]",
            "registry.httpRoute.hostnames is required",
        ),
    ] {
        let refusal = helm(&["--set-json", set]).unwrap_err();
        assert!(refusal.contains(what), "{set}: {refusal}");
    }
}

/// The values that render the runner Deployment and its KEDA scaler for the pool `builders` of
/// `acme`, with runners of four jobs each naming themselves by their SVIDs.
#[cfg(test)]
const KEDA: [&str; 28] = [
    "--set",
    "runner.enabled=true",
    "--set",
    "runnerApi.mtls.enabled=true",
    "--set",
    "runnerApi.mtls.trustDomain=example.org",
    "--set",
    "runnerApi.mtls.svidSecret.name=runner-api-svid",
    "--set",
    "runnerApi.mtls.bundleConfigMap.name=spiffe-bundle",
    "--set",
    "runner.spiffe.enabled=true",
    "--set",
    "runner.spiffe.svidSecret.name=runner-svid",
    "--set",
    "runner.spiffe.bundleConfigMap.name=spiffe-bundle",
    "--set",
    "runner.spiffe.serverSpiffeId=spiffe://example.org/codehub/runner-api",
    "--set",
    "runner.maxJobs=4",
    "--set",
    "keda.enabled=true",
    "--set",
    "keda.prometheus.serverAddress=http://prometheus:9090",
    "--set",
    "keda.pool.organisation=acme",
    "--set",
    "keda.pool.name=builders",
];

#[test]
fn scales_the_runner_deployment_on_its_pools_queued_and_held_jobs() {
    let objects = render(&KEDA);

    let scaler = &object(&objects, "ScaledObject", "codehub-runner")["spec"];
    // It scales the runner Deployment the chart renders.
    assert_eq!(scaler["scaleTargetRef"]["name"], "codehub-runner");
    object(&objects, "Deployment", "codehub-runner");
    let trigger = &scaler["triggers"][0]["metadata"];
    assert_eq!(
        trigger["query"],
        "max(codehub_runner_pool_jobs_queued{organisation=\"acme\",pool=\"builders\"}) \
         + max(codehub_runner_pool_jobs_held{organisation=\"acme\",pool=\"builders\"})"
    );
    // A replica is meant to have as many jobs as it runs at once.
    assert_eq!(trigger["threshold"], "4");
    // An empty result is an error, not 0: the default query has a value for every pool, so an
    // empty one says the reading is missing, and taking it as 0 would scale away runners that
    // hold jobs.
    assert_eq!(trigger["ignoreNullValues"], "false");

    // A query and a threshold given are taken as they are.
    let mut args = KEDA.to_vec();
    args.extend([
        "--set",
        "keda.prometheus.query=sum(up)",
        "--set",
        "keda.prometheus.threshold=7",
    ]);
    let objects = render(&args);
    let trigger =
        &object(&objects, "ScaledObject", "codehub-runner")["spec"]["triggers"][0]["metadata"];
    assert_eq!(trigger["query"], "sum(up)");
    assert_eq!(trigger["threshold"], "7");
    // A query given keeps KEDA's own handling of an empty result.
    assert!(trigger.get("ignoreNullValues").is_none(), "{trigger:?}");
}

#[test]
fn refuses_a_scaler_without_its_pool_or_with_a_pool_that_is_not_a_name() {
    // The control: the values render.
    assert!(helm(&KEDA).is_ok());
    for (set, what) in [
        (
            "keda.pool.organisation=",
            "keda.pool.organisation is required",
        ),
        ("keda.pool.name=", "keda.pool.name is required"),
        (
            "keda.pool.name=x\"} or vector(100)",
            "is not an organisation or pool name",
        ),
    ] {
        let mut args = KEDA.to_vec();
        args.extend(["--set", set]);
        let refusal = helm(&args).unwrap_err();
        assert!(refusal.contains(what), "{set}: {refusal}");
    }
}

/// The values that sign the AuthZEN assertions in OpenBao Transit rather than with a key file.
#[cfg(test)]
const TRANSIT: [&str; 12] = [
    "--set",
    "authzen.keySecret.name=",
    "--set",
    "authzen.signer=transit",
    "--set",
    "authzen.transitKey=codehub-authzen",
    "--set",
    "transit.addr=https://openbao.openbao:8200",
    "--set",
    "transit.role=codehub-transit",
    "--set",
    "transit.caSecret.name=openbao-ca",
];

#[test]
fn signs_in_transit_under_the_service_account_with_no_key_mounted() {
    let objects = render(&TRANSIT);
    let config = &object(&objects, "ConfigMap", "codehub")["data"];
    for (setting, value) in [
        ("CODEHUB_AUTHZEN_SIGNER", "transit"),
        ("CODEHUB_AUTHZEN_TRANSIT_KEY", "codehub-authzen"),
        ("CODEHUB_TRANSIT_ADDR", "https://openbao.openbao:8200"),
        ("CODEHUB_TRANSIT_MOUNT", "transit"),
        ("CODEHUB_TRANSIT_AUTH_PATH", "kubernetes"),
        ("CODEHUB_TRANSIT_ROLE", "codehub-transit"),
        ("CODEHUB_TRANSIT_CA_FILE", "/etc/codehub/transit-ca/ca.crt"),
    ] {
        assert_eq!(config[setting], value, "{setting}: {config:?}");
    }
    assert!(
        config.get("CODEHUB_AUTHZEN_KEY_FILE").is_none(),
        "{config:?}"
    );
    let account = object(&objects, "ServiceAccount", "codehub-api");
    assert_eq!(account["automountServiceAccountToken"], false);

    for role in ["api", "runner-api", "worker"] {
        let pod = pod(&objects, "Deployment", &format!("codehub-{role}"));
        assert_eq!(pod["serviceAccountName"], "codehub-api", "{role}");
        assert_eq!(pod["automountServiceAccountToken"], true, "{role}");
        let mounted: Vec<_> = mounts(pod).into_iter().map(|(name, _, _)| name).collect();
        assert!(
            mounted.contains(&"transit-ca".to_owned()),
            "{role}: {mounted:?}"
        );
        assert!(
            !mounted.contains(&"authzen-key".to_owned()),
            "{role}: {mounted:?}"
        );
    }
}

#[test]
fn mounts_no_service_account_token_where_a_key_file_signs() {
    let objects = render(&[]);
    // The control: the same roles run under the ServiceAccount.
    assert!(object(&objects, "ServiceAccount", "codehub-api").is_mapping());
    for role in ["api", "runner-api", "worker"] {
        let pod = pod(&objects, "Deployment", &format!("codehub-{role}"));
        assert_eq!(pod["serviceAccountName"], "codehub-api", "{role}");
        assert_eq!(pod["automountServiceAccountToken"], false, "{role}");
        assert!(
            mounts(pod).iter().all(|(name, _, _)| name != "transit-ca"),
            "{role}"
        );
    }
}

#[test]
fn refuses_a_transit_signer_beside_a_key_or_without_its_settings() {
    // The control: the Transit values render.
    assert!(helm(&TRANSIT).is_ok());
    for (set, what) in [
        (
            "authzen.keySecret.name=codehub-authzen-key",
            "authzen.keySecret goes with authzen.signer=file, not transit",
        ),
        ("authzen.transitKey=", "authzen.transitKey is required"),
        ("transit.addr=", "transit.addr is required"),
        ("transit.role=", "transit.role is required"),
        (
            "authzen.signer=vault",
            "authzen.signer is file or transit, not vault",
        ),
    ] {
        let mut args = TRANSIT.to_vec();
        args.extend(["--set", set]);
        let refusal = helm(&args).unwrap_err();
        assert!(refusal.contains(what), "{set}: {refusal}");
    }
}

/// The values that turn check jobs' identity tokens on, signed with a key file (ADR 0122).
#[cfg(test)]
const JOB_TOKENS: [&str; 8] = [
    "--set",
    "jobToken.issuer=https://codehub.garam.sh",
    "--set",
    "jobToken.audience=sts.example",
    "--set",
    "jobToken.lifetimeSeconds=600",
    "--set",
    "jobToken.keySecret.name=codehub-job-token-key",
];

/// The values that turn check jobs' identity tokens on, signed in OpenBao Transit.
#[cfg(test)]
const JOB_TOKENS_IN_TRANSIT: [&str; 12] = [
    "--set",
    "jobToken.issuer=https://codehub.garam.sh",
    "--set",
    "jobToken.audience=sts.example",
    "--set",
    "jobToken.signer=transit",
    "--set",
    "transit.addr=https://openbao.openbao:8200",
    "--set",
    "transit.role=codehub-transit",
    "--set",
    "transit.caSecret.name=openbao-ca",
];

/// The `(exact, backend Service)` of each rule of a render's `Ingress` and `HTTPRoute` objects
/// that matches `path`, whether exactly or as a prefix.
#[cfg(test)]
fn routes_of(objects: &[Value], path: &str) -> Vec<(bool, String)> {
    let mut routes = Vec::new();
    for object in objects {
        match object["kind"].as_str() {
            Some("HTTPRoute") => {
                for rule in object["spec"]["rules"].as_sequence().unwrap() {
                    for m in rule["matches"].as_sequence().unwrap() {
                        if m["path"]["value"] == path {
                            routes.push((
                                m["path"]["type"] == "Exact",
                                rule["backendRefs"][0]["name"].as_str().unwrap().to_owned(),
                            ));
                        }
                    }
                }
            }
            Some("Ingress") => {
                for rule in object["spec"]["rules"].as_sequence().unwrap() {
                    for p in rule["http"]["paths"].as_sequence().unwrap() {
                        if p["path"] == path {
                            routes.push((
                                p["pathType"] == "Exact",
                                p["backend"]["service"]["name"].as_str().unwrap().to_owned(),
                            ));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    routes
}

#[test]
fn routes_the_job_identity_paths_exactly_to_api_only_where_job_tokens_are_on() {
    let ingress = [
        "--set",
        "ingress.enabled=true",
        "--set",
        "ingress.host=a.example",
    ];
    // The garam values enable the HTTPRoute, so the second render has both routes.
    for (what, extra, routes) in [("httpRoute", &[][..], 1), ("ingress", &ingress[..], 2)] {
        let mut on = JOB_TOKENS.to_vec();
        on.extend(extra);
        let on = render(&on);
        let off = render(extra);
        for path in [JOB_JWKS, DISCOVERY] {
            assert_eq!(
                routes_of(&on, path),
                vec![(true, "codehub-api".to_owned()); routes],
                "{what} {path}"
            );
            assert_eq!(routes_of(&off, path), [], "{what} {path}");
        }
        // Turning them on adds these two paths and changes no other route.
        let mut added = routed_paths(&on);
        for path in routed_paths(&off) {
            let at = added.iter().position(|routed| *routed == path).unwrap();
            added.remove(at);
        }
        added.sort();
        let mut expected = [JOB_JWKS, DISCOVERY].repeat(routes);
        expected.sort_unstable();
        let expected: Vec<_> = expected
            .into_iter()
            .map(|path| (false, path.to_owned()))
            .collect();
        assert_eq!(added, expected, "{what}");
    }
}

/// Whether `pod` has a volume named `name`.
#[cfg(test)]
fn has_volume(pod: &Value, name: &str) -> bool {
    pod["volumes"]
        .as_sequence()
        .into_iter()
        .flatten()
        .any(|volume| volume["name"] == name)
}

#[test]
fn mounts_the_job_token_key_owner_only_into_api_and_runner_api_alone() {
    let objects = render(&JOB_TOKENS);
    let config = &object(&objects, "ConfigMap", "codehub")["data"];
    for (setting, value) in [
        ("CODEHUB_JOB_TOKEN_ISSUER", "https://codehub.garam.sh"),
        ("CODEHUB_JOB_TOKEN_AUDIENCE", "sts.example"),
        ("CODEHUB_JOB_TOKEN_LIFETIME_SECONDS", "600"),
        ("CODEHUB_JOB_TOKEN_SIGNER", "file"),
        (
            "CODEHUB_JOB_TOKEN_KEY_FILE",
            "/etc/codehub/job-token/key.pem",
        ),
    ] {
        assert_eq!(config[setting], value, "{setting}: {config:?}");
    }
    assert!(
        config.get("CODEHUB_JOB_TOKEN_TRANSIT_KEY").is_none(),
        "{config:?}"
    );

    for role in ["api", "runner-api"] {
        let pod = pod(&objects, "Deployment", &format!("codehub-{role}"));
        assert_eq!(
            mounts(pod)
                .into_iter()
                .filter(|(name, _, _)| name == "job-token-key")
                .collect::<Vec<_>>(),
            [(
                "job-token-key".to_owned(),
                true,
                "/etc/codehub/job-token".to_owned()
            )],
            "{role}"
        );
        let volume = pod["volumes"]
            .as_sequence()
            .unwrap()
            .iter()
            .find(|volume| volume["name"] == "job-token-key")
            .unwrap_or_else(|| panic!("{role} has no job-token-key volume"));
        assert_eq!(
            volume["secret"]["secretName"], "codehub-job-token-key",
            "{role}"
        );
        let items = volume["secret"]["items"].as_sequence().unwrap();
        assert_eq!(items.len(), 1, "{role}: {items:?}");
        assert_eq!(items[0]["key"], "key.pem", "{role}");
        assert_eq!(items[0]["path"], "key.pem", "{role}");
        assert_eq!(items[0]["mode"].as_u64(), Some(0o400), "{role}");
        // The kubelet gives the pod's fsGroup read on the file, and the server runs as it.
        assert_eq!(pod["securityContext"]["fsGroup"].as_u64(), Some(10001));
        assert_eq!(pod["securityContext"]["runAsUser"].as_u64(), Some(10001));
        assert_eq!(pod["automountServiceAccountToken"], false, "{role}");
    }
    let worker = pod(&objects, "Deployment", "codehub-worker");
    let migrate = pod(&objects, "Job", "codehub-migrate");
    for (what, pod) in [("worker", worker), ("migrate", migrate)] {
        assert!(
            mounts(pod)
                .iter()
                .all(|(name, _, _)| name != "job-token-key"),
            "{what} mounts the key"
        );
        assert!(!has_volume(pod, "job-token-key"), "{what}");
    }
    assert!(worker["securityContext"].get("fsGroup").is_none());

    let off = render(&[]);
    let config = &object(&off, "ConfigMap", "codehub")["data"];
    assert!(
        config
            .as_mapping()
            .unwrap()
            .keys()
            .all(|key| !key.as_str().unwrap().starts_with("CODEHUB_JOB_TOKEN_")),
        "{config:?}"
    );
    for role in ["api", "runner-api", "worker"] {
        let pod = pod(&off, "Deployment", &format!("codehub-{role}"));
        assert!(!has_volume(pod, "job-token-key"), "{role}");
        assert!(pod["securityContext"].get("fsGroup").is_none(), "{role}");
    }
}

#[test]
fn signs_job_tokens_in_transit_under_the_service_account_of_api_and_runner_api_alone() {
    let objects = render(&JOB_TOKENS_IN_TRANSIT);
    let config = &object(&objects, "ConfigMap", "codehub")["data"];
    for (setting, value) in [
        ("CODEHUB_JOB_TOKEN_SIGNER", "transit"),
        ("CODEHUB_JOB_TOKEN_TRANSIT_KEY", "codehub-job"),
        ("CODEHUB_TRANSIT_ADDR", "https://openbao.openbao:8200"),
        ("CODEHUB_TRANSIT_MOUNT", "transit"),
        ("CODEHUB_TRANSIT_AUTH_PATH", "kubernetes"),
        ("CODEHUB_TRANSIT_ROLE", "codehub-transit"),
        ("CODEHUB_TRANSIT_CA_FILE", "/etc/codehub/transit-ca/ca.crt"),
    ] {
        assert_eq!(config[setting], value, "{setting}: {config:?}");
    }
    // The AuthZEN client still signs with its key file.
    assert!(config.get("CODEHUB_AUTHZEN_SIGNER").is_none(), "{config:?}");
    assert!(
        config.get("CODEHUB_JOB_TOKEN_KEY_FILE").is_none(),
        "{config:?}"
    );

    for role in ["api", "runner-api"] {
        let pod = pod(&objects, "Deployment", &format!("codehub-{role}"));
        assert_eq!(pod["automountServiceAccountToken"], true, "{role}");
        let mounted: Vec<_> = mounts(pod).into_iter().map(|(name, _, _)| name).collect();
        assert!(
            mounted.contains(&"transit-ca".to_owned()),
            "{role}: {mounted:?}"
        );
        assert!(!has_volume(pod, "job-token-key"), "{role}");
    }
    // The worker issues no identity token, so it holds no Kubernetes credential for one.
    let worker = pod(&objects, "Deployment", "codehub-worker");
    assert_eq!(worker["automountServiceAccountToken"], false);
    assert!(!has_volume(worker, "transit-ca"));
}

#[test]
fn refuses_the_job_token_values_the_server_refuses() {
    // The controls: both signers' values render.
    assert!(helm(&JOB_TOKENS).is_ok());
    assert!(helm(&JOB_TOKENS_IN_TRANSIT).is_ok());
    for (base, set, what) in [
        (
            &JOB_TOKENS[..],
            "jobToken.audience=",
            "jobToken.audience is required",
        ),
        (
            &JOB_TOKENS[..],
            "jobToken.keySecret.name=",
            "jobToken.keySecret.name is required where jobToken.signer is file",
        ),
        (
            &JOB_TOKENS[..],
            "jobToken.signer=vault",
            "jobToken.signer is file or transit, not vault",
        ),
        (
            &JOB_TOKENS[..],
            "jobToken.issuer=",
            "jobToken.audience and jobToken.keySecret go with jobToken.issuer",
        ),
        (
            &JOB_TOKENS_IN_TRANSIT[..],
            "jobToken.keySecret.name=codehub-job-token-key",
            "jobToken.keySecret goes with jobToken.signer=file, not transit",
        ),
        (
            &JOB_TOKENS_IN_TRANSIT[..],
            "jobToken.transitKey=",
            "jobToken.transitKey is required",
        ),
        (
            &JOB_TOKENS_IN_TRANSIT[..],
            "transit.addr=",
            "transit.addr is required",
        ),
        (
            &JOB_TOKENS_IN_TRANSIT[..],
            "transit.role=",
            "transit.role is required",
        ),
    ] {
        let mut args = base.to_vec();
        args.extend(["--set", set]);
        let refusal = helm(&args).unwrap_err();
        assert!(refusal.contains(what), "{set}: {refusal}");
    }
}

#[test]
fn refuses_the_values_of_the_registry_before_zot() {
    // The control: the values render without them.
    assert!(helm(&[]).is_ok());
    for (set, what) in [
        (
            "registry.storage.s3.bucket=images",
            "registry.storage is no longer a value",
        ),
        (
            "registry.httpSecret.name=codehub-registry-http",
            "registry.httpSecret is no longer a value",
        ),
        (
            "registry.replicas=2",
            "registry.replicas is no longer a value",
        ),
    ] {
        let refusal = helm(&["--set", set]).unwrap_err();
        assert!(refusal.contains(what), "{set}: {refusal}");
    }
}

#[test]
fn renders_zot_in_the_source_bucket_without_a_cache_database_as_one_pod_and_no_collection_job() {
    let objects = render(&[]);

    let config = object(&objects, "ConfigMap", "codehub-registry")["data"]["config.json"]
        .as_str()
        .unwrap();
    let config: Value = serde_norway::from_str(config).unwrap();
    let storage = &config["storage"];
    assert_eq!(storage["dedupe"], Value::Bool(false));
    assert_eq!(storage["remoteCache"], Value::Bool(false));
    assert_eq!(storage["gc"], Value::Bool(true));
    assert!(storage.get("cacheDriver").is_none(), "{storage:?}");
    let driver = &storage["storageDriver"];
    assert_eq!(driver["name"], "s3");
    assert_eq!(driver["rootdirectory"], "/oci");
    assert_eq!(driver["bucket"], "codehub");
    assert_eq!(driver["regionendpoint"], "https://s3.example.com");
    assert_eq!(driver["secure"], Value::Bool(true));
    assert_eq!(
        config["http"]["compat"],
        serde_norway::from_str::<Value>("[docker2s2]").unwrap()
    );
    let bearer = &config["http"]["auth"]["bearer"];
    assert_eq!(
        bearer["realm"],
        "https://codehub.garam.sh/v1/registry/token"
    );
    assert_eq!(bearer["service"], "codehub-registry");
    assert_eq!(bearer["issuer"], "codehub");
    assert_eq!(bearer["cert"], "/etc/registry/key/jwks.json");

    let deployment = &object(&objects, "Deployment", "codehub-registry")["spec"];
    assert_eq!(deployment["replicas"].as_u64(), Some(1));
    assert_eq!(deployment["strategy"]["type"], "Recreate");
    let container = &pod(&objects, "Deployment", "codehub-registry")["containers"][0];
    let secret = container["env"]
        .as_sequence()
        .unwrap()
        .iter()
        .find(|variable| variable["name"] == "AWS_SECRET_ACCESS_KEY")
        .unwrap();
    assert_eq!(secret["valueFrom"]["secretKeyRef"]["name"], "codehub-s3");
    assert!(!objects.iter().any(|o| o["kind"] == "CronJob"));
}

#[test]
fn logs_zot_from_warn_so_that_no_request_and_its_headers_are_logged() {
    let (config, _) = registry_config(&[]);
    assert_eq!(config["log"]["level"], "warn", "{:?}", config["log"]);
}

/// zot's configuration and the checksum of it on the registry's pod, rendered with `extra`.
#[cfg(test)]
fn registry_config(extra: &[&str]) -> (Value, Value) {
    let objects = render(extra);
    let config = object(&objects, "ConfigMap", "codehub-registry")["data"]["config.json"]
        .as_str()
        .unwrap();
    let checksum = object(&objects, "Deployment", "codehub-registry")["spec"]["template"]
        ["metadata"]["annotations"]["checksum/config"]
        .clone();
    (serde_norway::from_str(config).unwrap(), checksum)
}

#[test]
fn gives_zot_an_hour_for_a_request_and_its_answer_and_restarts_it_when_its_configuration_changes() {
    let (config, checksum) = registry_config(&[]);
    assert_eq!(config["http"]["readTimeout"], "3600s");
    assert_eq!(config["http"]["writeTimeout"], "3600s");
    assert_eq!(registry_config(&[]).1, checksum);

    let (changed, changed_checksum) = registry_config(&["--set", "registry.gc.delay=2h"]);
    assert_eq!(changed["storage"]["gcDelay"], "2h");
    assert_ne!(changed["storage"]["gcDelay"], config["storage"]["gcDelay"]);
    assert!(checksum.is_string(), "{checksum:?}");
    assert_ne!(changed_checksum, checksum);
}

/// The values of a runner on the kubernetes driver, rendered after `GARAM`.
#[cfg(test)]
const RUNNER_KUBERNETES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../deploy/helm/codehub/ci/runner-kubernetes.yaml"
);

/// The strings of the sequence `value`.
#[cfg(test)]
fn strings(value: &Value) -> Vec<&str> {
    value
        .as_sequence()
        .unwrap()
        .iter()
        .map(|item| item.as_str().unwrap())
        .collect()
}

#[test]
fn the_runners_role_is_in_the_job_namespace_alone_with_no_exec_attach_or_log() {
    let objects = render(&["-f", RUNNER_KUBERNETES]);
    for kind in ["ClusterRole", "ClusterRoleBinding"] {
        assert!(
            !objects.iter().any(|o| o["kind"] == kind),
            "nothing cluster-wide: {kind}"
        );
    }
    let role = object(&objects, "Role", "codehub-runner");
    assert_eq!(role["metadata"]["namespace"], "codehub-jobs");
    let mut granted = Vec::new();
    for rule in role["rules"].as_sequence().unwrap() {
        let verbs = strings(&rule["verbs"]);
        assert!(!verbs.contains(&"*"), "{rule:?}");
        for resource in strings(&rule["resources"]) {
            // A subresource (pods/exec, pods/attach, pods/log) or every resource is never granted.
            assert!(
                !resource.contains('/') && resource != "*",
                "{resource} is granted"
            );
            for verb in &verbs {
                granted.push(format!("{resource}:{verb}"));
            }
        }
        assert!(!strings(&rule["apiGroups"]).contains(&"*"), "{rule:?}");
    }
    // The control: what the driver needs is granted, and nothing more.
    granted.sort();
    assert_eq!(
        granted,
        [
            "pods:list",
            "pods:watch",
            "sandboxes:create",
            "sandboxes:delete",
            "sandboxes:list",
            "secrets:create",
            "secrets:delete",
            "secrets:list",
        ]
    );
    let binding = object(&objects, "RoleBinding", "codehub-runner");
    assert_eq!(binding["metadata"]["namespace"], "codehub-jobs");
    assert_eq!(binding["roleRef"]["kind"], "Role");
    assert_eq!(binding["subjects"][0]["name"], "codehub-runner");
    let runner = pod(&objects, "Deployment", "codehub-runner");
    assert_eq!(runner["serviceAccountName"], "codehub-runner");
    assert_eq!(runner["automountServiceAccountToken"], true);
}

#[test]
fn the_job_namespace_enforces_the_restricted_level_and_a_quota() {
    let objects = render(&["-f", RUNNER_KUBERNETES]);
    let namespace = object(&objects, "Namespace", "codehub-jobs");
    assert_eq!(
        namespace["metadata"]["labels"]["pod-security.kubernetes.io/enforce"],
        "restricted"
    );
    let quota = object(&objects, "ResourceQuota", "codehub-runner-jobs");
    assert_eq!(quota["metadata"]["namespace"], "codehub-jobs");
    let hard = &quota["spec"]["hard"];
    for key in [
        "pods",
        "requests.cpu",
        "limits.cpu",
        "requests.memory",
        "limits.memory",
        "requests.ephemeral-storage",
        "limits.ephemeral-storage",
    ] {
        assert!(hard[key].is_string(), "{key}: {hard:?}");
    }
}

#[test]
fn the_runner_gives_each_job_its_pool_image_resources_and_the_servers_cluster_address() {
    let objects = render(&["-f", RUNNER_KUBERNETES]);
    let runner = pod(&objects, "Deployment", "codehub-runner");
    let env: Vec<(String, String)> = runner["containers"][0]["env"]
        .as_sequence()
        .unwrap()
        .iter()
        .filter_map(|var| {
            Some((
                var["name"].as_str()?.to_owned(),
                var["value"].as_str()?.to_owned(),
            ))
        })
        .collect();
    let value = |name: &str| {
        env.iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
            .unwrap_or_else(|| panic!("{name} is not set"))
    };
    assert_eq!(value("CODEHUB_RUNNER_EXECUTOR"), "kubernetes");
    assert_eq!(value("CODEHUB_RUNNER_KUBERNETES_NAMESPACE"), "codehub-jobs");
    assert_eq!(value("CODEHUB_RUNNER_KUBERNETES_POOL"), "main");
    assert_eq!(value("CODEHUB_RUNNER_KUBERNETES_RUNTIME_CLASS"), "gvisor");
    assert_eq!(value("CODEHUB_RUNNER_KUBERNETES_MEMORY"), "2Gi");
    assert_eq!(
        value("CODEHUB_RUNNER_JOB_AGENT_IMAGE"),
        runner["containers"][0]["image"].as_str().unwrap(),
        "the runner image holds the job agent"
    );
    assert_eq!(
        value("CODEHUB_RUNNER_JOB_SERVER_URL"),
        "http://codehub-runner-api.default.svc:8080"
    );
}

#[test]
fn the_runner_gives_each_job_the_placement_and_size_limits_given_and_none_where_none_is() {
    let placed = render(&[
        "-f",
        RUNNER_KUBERNETES,
        "--set-json",
        r#"runner.kubernetes.nodeSelector={"pool":"jobs"}"#,
        "--set-json",
        r#"runner.kubernetes.tolerations=[{"key":"jobs","operator":"Exists","effect":"NoSchedule"}]"#,
        "--set",
        "runner.kubernetes.priorityClassName=codehub-jobs",
        "--set",
        "runner.kubernetes.volumes.work=5Gi",
        "--set",
        "runner.kubernetes.volumes.cache=2Gi",
        "--set-json",
        r#"runner.kubernetes.affinity={"podAntiAffinity":{"requiredDuringSchedulingIgnoredDuringExecution":[{"labelSelector":{"matchLabels":{"codehub.garam.sh/pool":"main"}},"topologyKey":"kubernetes.io/hostname"}]}}"#,
    ]);
    let runner = pod(&placed, "Deployment", "codehub-runner");
    let json = |name: &str| -> serde_json::Value {
        serde_json::from_str(variable(runner, name).unwrap()).unwrap()
    };
    assert_eq!(
        json("CODEHUB_RUNNER_KUBERNETES_NODE_SELECTOR"),
        serde_json::json!({"pool": "jobs"})
    );
    assert_eq!(
        json("CODEHUB_RUNNER_KUBERNETES_TOLERATIONS"),
        serde_json::json!([{"key": "jobs", "operator": "Exists", "effect": "NoSchedule"}])
    );
    assert_eq!(
        json("CODEHUB_RUNNER_KUBERNETES_AFFINITY"),
        serde_json::json!({"podAntiAffinity": {"requiredDuringSchedulingIgnoredDuringExecution": [{
            "labelSelector": {"matchLabels": {"codehub.garam.sh/pool": "main"}},
            "topologyKey": "kubernetes.io/hostname",
        }]}})
    );
    for (name, given) in [
        (
            "CODEHUB_RUNNER_KUBERNETES_PRIORITY_CLASS_NAME",
            "codehub-jobs",
        ),
        ("CODEHUB_RUNNER_KUBERNETES_WORK_SIZE_LIMIT", "5Gi"),
        ("CODEHUB_RUNNER_KUBERNETES_CACHE_SIZE_LIMIT", "2Gi"),
    ] {
        assert_eq!(variable(runner, name), Some(given), "{name}");
    }
    // The runner's own pod is not placed by its jobs' values.
    for key in ["nodeSelector", "tolerations", "affinity"] {
        assert!(runner.get(key).is_none(), "{key}");
    }
    let unplaced = render(&["-f", RUNNER_KUBERNETES]);
    let runner = pod(&unplaced, "Deployment", "codehub-runner");
    assert_eq!(
        variable(runner, "CODEHUB_RUNNER_KUBERNETES_POOL"),
        Some("main")
    );
    for name in [
        "CODEHUB_RUNNER_KUBERNETES_NODE_SELECTOR",
        "CODEHUB_RUNNER_KUBERNETES_TOLERATIONS",
        "CODEHUB_RUNNER_KUBERNETES_PRIORITY_CLASS_NAME",
        "CODEHUB_RUNNER_KUBERNETES_WORK_SIZE_LIMIT",
        "CODEHUB_RUNNER_KUBERNETES_CACHE_SIZE_LIMIT",
        "CODEHUB_RUNNER_KUBERNETES_AFFINITY",
    ] {
        assert_eq!(variable(runner, name), None, "{name}");
    }
}

#[test]
fn the_job_network_policy_admits_no_ingress_and_no_egress_to_the_runner_or_the_api_server() {
    let objects = render(&["-f", RUNNER_KUBERNETES]);
    let policy = object(&objects, "NetworkPolicy", "codehub-runner-jobs");
    assert_eq!(policy["metadata"]["namespace"], "codehub-jobs");
    let spec = &policy["spec"];
    assert_eq!(
        spec["podSelector"]
            .as_mapping()
            .map(serde_norway::Mapping::len),
        Some(0),
        "every Pod of the namespace"
    );
    assert_eq!(strings(&spec["policyTypes"]), ["Ingress", "Egress"]);
    assert_eq!(spec["ingress"].as_sequence().map(Vec::len), Some(0));
    let runner_labels =
        &object(&objects, "Deployment", "codehub-runner")["spec"]["template"]["metadata"]["labels"];
    let mut destinations = Vec::new();
    for rule in spec["egress"].as_sequence().unwrap() {
        let peers = rule["to"].as_sequence().unwrap();
        assert!(!peers.is_empty(), "a rule with no peer admits everything");
        for peer in peers {
            if let Some(cidr) = peer["ipBlock"]["cidr"].as_str() {
                assert!(!cidr.ends_with("/0"), "{cidr} is every address");
                destinations.push(cidr.to_owned());
                continue;
            }
            let selected = peer["podSelector"]["matchLabels"].as_mapping().unwrap();
            assert!(!selected.is_empty(), "{peer:?} selects every Pod");
            // The runner's Pod carries every label a peer selecting it would name.
            let selects_runner = selected
                .iter()
                .all(|(key, value)| runner_labels[key.as_str().unwrap()] == *value);
            assert!(!selects_runner, "{peer:?} selects the runner");
            destinations.push(
                selected
                    .get("app.kubernetes.io/component")
                    .or_else(|| selected.get("k8s-app"))
                    .and_then(Value::as_str)
                    .unwrap()
                    .to_owned(),
            );
        }
    }
    // The rule to the runner API opens its serving port alone, not the port that serves
    // `/metrics`.
    let server_rule = spec["egress"]
        .as_sequence()
        .unwrap()
        .iter()
        .find(|rule| {
            rule["to"][0]["podSelector"]["matchLabels"]["app.kubernetes.io/component"]
                == "runnerApi"
        })
        .unwrap();
    let ports: Vec<u64> = server_rule["ports"]
        .as_sequence()
        .unwrap()
        .iter()
        .map(|port| port["port"].as_u64().unwrap())
        .collect();
    let runner_api = pod(&objects, "Deployment", "codehub-runner-api");
    let (http, metrics) = (
        container_port(runner_api, "http").unwrap(),
        container_port(runner_api, "metrics").unwrap(),
    );
    assert_eq!(ports, [http]);
    assert_ne!(metrics, http);
    // DNS, the server's runner API, and the object store and the destination listed: no address
    // range beyond those, so the API server and the runner are not reached.
    destinations.sort();
    assert_eq!(
        destinations,
        ["10.20.0.5/32", "192.0.2.0/24", "kube-dns", "runnerApi"]
    );
}

#[test]
fn refuses_job_egress_to_every_address_or_to_whole_namespaces() {
    // The control: the values render.
    assert!(helm(&["-f", RUNNER_KUBERNETES]).is_ok());
    for (set, what) in [
        (
            r#"runner.kubernetes.destinations=[{"to":[{"ipBlock":{"cidr":"0.0.0.0/0"}}]}]"#,
            "every address",
        ),
        (
            r#"runner.kubernetes.destinations=[{"to":[{"ipBlock":{"cidr":"1.2.3.4/0"}}]}]"#,
            "every address",
        ),
        (
            r#"runner.kubernetes.destinations=[{"to":[{"ipBlock":{"cidr":"0:0::/0"}}]}]"#,
            "every address",
        ),
        (
            r#"runner.kubernetes.destinations=[{"to":[{"ipBlock":{"cidr":"192.0.2.0/24"},"podSelector":{"matchLabels":{"a":"b"}}}]}]"#,
            "an ipBlock and a selector",
        ),
        (
            r#"runner.kubernetes.destinations=[{"to":[{"podSelector":{"matchLabels":{}},"namespaceSelector":{"matchLabels":{"a":"b"}}}]}]"#,
            "selector is empty",
        ),
        (
            r#"runner.kubernetes.destinations=[{"to":[{"podSelector":{"matchLabels":{"a":"b"}},"namespaceSelector":{"matchLabels":{}}}]}]"#,
            "selector is empty",
        ),
        (
            r#"runner.kubernetes.destinations=[{"ports":[{"port":443}]}]"#,
            "names no destination",
        ),
        (
            r#"runner.kubernetes.destinations=[{"to":[{"namespaceSelector":{}}]}]"#,
            "whole namespaces",
        ),
        (
            r#"runner.kubernetes.destinations=[{"to":[{"podSelector":{"matchLabels":{"a":"b"}}}]}]"#,
            "other jobs",
        ),
        (
            "runner.kubernetes.objectStore=[]",
            "runner.kubernetes.objectStore is required",
        ),
    ] {
        let refusal = helm(&["-f", RUNNER_KUBERNETES, "--set-json", set]).unwrap_err();
        assert!(refusal.contains(what), "{set}: {refusal}");
    }
}

#[test]
fn refuses_the_releases_namespace_as_the_job_namespace() {
    // `helm template` renders into the namespace `default`.
    for create in ["true", "false"] {
        let set = format!(r#"runner.kubernetes.namespace={{"name":"default","create":{create}}}"#);
        let refusal = helm(&["-f", RUNNER_KUBERNETES, "--set-json", &set]).unwrap_err();
        assert!(
            refusal.contains("the release's namespace"),
            "{set}: {refusal}"
        );
    }
    // The control: another namespace that the operator made renders.
    assert!(
        helm(&[
            "-f",
            RUNNER_KUBERNETES,
            "--set-json",
            r#"runner.kubernetes.namespace={"name":"jobs","create":false}"#,
        ])
        .is_ok()
    );
}

#[test]
fn a_host_runner_has_no_job_namespace_role_or_service_account_token_of_its_own() {
    let objects = render(&["-f", RUNNER_KUBERNETES, "--set", "runner.executor=host"]);
    for kind in [
        "Role",
        "RoleBinding",
        "NetworkPolicy",
        "ResourceQuota",
        "ServiceAccount",
        "Namespace",
    ] {
        let runners = objects.iter().any(|o| {
            o["kind"] == kind
                && o["metadata"]["name"].as_str().is_some_and(|name| {
                    name.starts_with("codehub-runner") || name == "codehub-jobs"
                })
        });
        assert!(!runners, "{kind}");
    }
    // The control: the runner itself is rendered.
    assert_eq!(
        pod(&objects, "Deployment", "codehub-runner")["containers"][0]["name"],
        "runner"
    );
    let runner = pod(&objects, "Deployment", "codehub-runner");
    assert!(runner["serviceAccountName"].is_null());
}

/// The values that turn the login role on.
#[cfg(test)]
const LOGIN: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../deploy/helm/codehub/ci/login.yaml"
);

/// The `env` entries of the first container of `pod`, by name.
#[cfg(test)]
fn env<'a>(pod: &'a Value, name: &str) -> Option<&'a Value> {
    pod["containers"][0]["env"]
        .as_sequence()
        .into_iter()
        .flatten()
        .find(|entry| entry["name"] == name)
}

#[test]
fn runs_the_login_role_only_where_it_is_on_with_its_own_key_and_database_user() {
    let off = render(&[]);
    assert!(
        off.iter().all(|o| o["metadata"]["name"] != "codehub-login"),
        "the login role renders while it is off"
    );
    assert_eq!(
        env(pod(&off, "Job", "codehub-migrate"), "CODEHUB_LOGIN_ISSUER"),
        None
    );

    let objects = render(&["-f", LOGIN]);
    let login = pod(&objects, "Deployment", "codehub-login");
    let container = &login["containers"][0];
    assert_eq!(container["args"][0], "login");
    assert!(
        container["envFrom"].is_null(),
        "the login role reads the core's configuration"
    );
    assert_eq!(
        env(login, "CODEHUB_LOGIN_ISSUER").and_then(|entry| entry["value"].as_str()),
        Some("https://login.example.com")
    );
    assert_eq!(
        env(login, "CODEHUB_LOGIN_POSTGRES_URL")
            .and_then(|entry| entry["valueFrom"]["secretKeyRef"]["name"].as_str()),
        Some("login-pg")
    );
    assert_eq!(env(login, "CODEHUB_POSTGRES_URL"), None);
    assert_eq!(container["readinessProbe"]["httpGet"]["path"], "/readyz");
    assert!(
        mounts(login).contains(&(
            "login-key".to_owned(),
            true,
            "/etc/codehub/login".to_owned()
        )),
        "{:?}",
        mounts(login)
    );
    assert_eq!(service_port(&objects, "codehub-login"), 8090);
    for role in ["api", "runner-api", "worker"] {
        let pod = pod(&objects, "Deployment", &format!("codehub-{role}"));
        assert!(
            mounts(pod).iter().all(|(name, _, _)| name != "login-key"),
            "{role} mounts the login key"
        );
    }
    assert_eq!(
        env(
            pod(&objects, "Job", "codehub-migrate"),
            "CODEHUB_LOGIN_ISSUER"
        )
        .and_then(|entry| entry["value"].as_str()),
        Some("https://login.example.com")
    );
}

/// Runner-api's mTLS port and a host runner presenting its SVID (ADR 0093).
#[cfg(test)]
const RUNNER_SPIFFE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../deploy/helm/codehub/ci/runner-spiffe.yaml"
);

#[test]
fn serves_runners_over_spiffe_mtls_on_a_port_of_its_own_with_the_svids_mounted() {
    let objects = render(&["-f", RUNNER_SPIFFE]);

    let runner_api = pod(&objects, "Deployment", "codehub-runner-api");
    let env = runner_api;
    assert_eq!(
        variable(env, "CODEHUB_RUNNER_MTLS_LISTEN"),
        Some("0.0.0.0:8443")
    );
    // The SPIFFE IDs each organisation may register reach the api role, which registers runners,
    // and no other.
    assert_eq!(variable(env, "CODEHUB_RUNNER_SPIFFE_ORGS"), None);
    assert_eq!(
        variable(
            pod(&objects, "Deployment", "codehub-api"),
            "CODEHUB_RUNNER_SPIFFE_ORGS"
        ),
        Some("spiffe://example.org/runner/=acme,spiffe://example.org/shared=globex")
    );
    assert_eq!(variable(env, "CODEHUB_RUNNER_MTLS_ONLY"), Some("true"));
    assert_eq!(
        variable(env, "CODEHUB_SPIFFE_TRUST_DOMAIN"),
        Some("example.org")
    );
    for (name, path) in [
        (
            "CODEHUB_SPIFFE_CERTIFICATE",
            "/etc/codehub/spiffe/svid/svid.pem",
        ),
        ("CODEHUB_SPIFFE_KEY", "/etc/codehub/spiffe/svid/key.pem"),
        (
            "CODEHUB_SPIFFE_BUNDLE",
            "/etc/codehub/spiffe/bundle/bundle.pem",
        ),
    ] {
        assert_eq!(variable(env, name), Some(path), "{name}");
    }
    let mounted = mounts(runner_api);
    for (name, path) in [
        ("spiffe-svid", "/etc/codehub/spiffe/svid"),
        ("spiffe-bundle", "/etc/codehub/spiffe/bundle"),
    ] {
        assert!(
            mounted.contains(&(name.to_owned(), true, path.to_owned())),
            "{mounted:?}"
        );
    }
    let volumes = runner_api["volumes"].as_sequence().unwrap();
    let svid = volumes
        .iter()
        .find(|volume| volume["name"] == "spiffe-svid")
        .unwrap();
    assert_eq!(svid["secret"]["secretName"], "runner-api-svid");
    let bundle = volumes
        .iter()
        .find(|volume| volume["name"] == "spiffe-bundle")
        .unwrap();
    assert_eq!(bundle["configMap"]["name"], "spiffe-bundle");
    let ports = object(&objects, "Service", "codehub-runner-api")["spec"]["ports"]
        .as_sequence()
        .unwrap();
    assert!(
        ports.iter().any(|port| port["name"] == "mtls"
            && port["port"] == 8443
            && port["targetPort"] == "mtls"),
        "{ports:?}"
    );

    // The control: the user API serves no mTLS and mounts no SVID.
    let api = pod(&objects, "Deployment", "codehub-api");
    assert_eq!(variable(api, "CODEHUB_RUNNER_MTLS_LISTEN"), None);
    assert!(
        !mounts(api)
            .iter()
            .any(|(name, ..)| name.starts_with("spiffe-")),
        "{:?}",
        mounts(api)
    );

    let runner = pod(&objects, "Deployment", "codehub-runner");
    let env = runner;
    assert_eq!(
        variable(env, "CODEHUB_RUNNER_SERVER"),
        Some("https://codehub-runner-api:8443")
    );
    assert_eq!(
        variable(env, "CODEHUB_RUNNER_SERVER_SPIFFE_ID"),
        Some("spiffe://example.org/codehub/runner-api")
    );
    assert_eq!(
        variable(env, "CODEHUB_RUNNER_JOB_SERVER_URL"),
        Some("http://codehub-runner-api:8080")
    );
    assert_eq!(
        variable(env, "CODEHUB_RUNNER_SPIFFE_CERTIFICATE"),
        Some("/etc/codehub/spiffe/svid/svid.pem")
    );
    assert!(
        mounts(runner).contains(&(
            "spiffe-svid".to_owned(),
            true,
            "/etc/codehub/spiffe/svid".to_owned()
        )),
        "{:?}",
        mounts(runner)
    );
}

#[test]
fn refuses_the_login_role_without_its_issuer() {
    assert!(helm(&["-f", LOGIN]).is_ok());

    let refused = helm(&["-f", LOGIN, "--set", "login.issuer="]).unwrap_err();

    assert!(refused.contains("login.issuer is required"), "{refused}");
}

#[test]
fn refuses_a_login_issuer_that_is_more_than_an_https_origin() {
    for issuer in [
        "https://login.example.com/codehub",
        "https://login.example.com/",
        "https://login.example.com?tenant=a",
        "http://login.example.com",
    ] {
        let set = format!("login.issuer={issuer}");
        let refused = helm(&["-f", LOGIN, "--set", &set]).unwrap_err();
        assert!(
            refused.contains("login.issuer is") && refused.contains(issuer),
            "{issuer}: {refused}"
        );
    }
    // The control: an origin with a port renders.
    assert!(
        helm(&[
            "-f",
            LOGIN,
            "--set",
            "login.issuer=https://login.example.com:8443"
        ])
        .is_ok()
    );
}

#[test]
fn gives_the_login_role_its_trusted_proxies_and_the_web_clients_redirect_uris_where_listed() {
    let value = |objects: &[Value], name: &str| {
        env(pod(objects, "Deployment", "codehub-login"), name)
            .and_then(|entry| entry["value"].as_str())
            .map(str::to_owned)
    };
    let none = render(&["-f", LOGIN]);
    assert_eq!(value(&none, "CODEHUB_LOGIN_TRUSTED_PROXIES"), None);
    assert_eq!(value(&none, "CODEHUB_LOGIN_WEB_REDIRECT_URIS"), None);

    let listed = render(&[
        "-f",
        LOGIN,
        "--set",
        "login.trustedProxies={10.0.0.0/8,2001:db8::1}",
        "--set",
        "login.webRedirectUris={https://codehub.example.com/auth/callback}",
    ]);
    assert_eq!(
        value(&listed, "CODEHUB_LOGIN_TRUSTED_PROXIES").as_deref(),
        Some("10.0.0.0/8,2001:db8::1")
    );
    assert_eq!(
        value(&listed, "CODEHUB_LOGIN_WEB_REDIRECT_URIS").as_deref(),
        Some("https://codehub.example.com/auth/callback")
    );
}

#[test]
fn refuses_a_spiffe_runner_without_runner_apis_mtls_or_the_servers_spiffe_id() {
    for (set, refusal) in [
        (
            "runnerApi.mtls.enabled=false",
            "runner.spiffe needs runnerApi.mtls.enabled",
        ),
        (
            "runner.spiffe.serverSpiffeId=",
            "runner.spiffe.serverSpiffeId is required",
        ),
        (
            "runner.spiffe.svidSecret.name=",
            "runner.spiffe.svidSecret.name is required",
        ),
        (
            "runnerApi.mtls.trustDomain=",
            "runnerApi.mtls.trustDomain is required",
        ),
    ] {
        let error = helm(&["-f", RUNNER_SPIFFE, "--set", set]).unwrap_err();
        assert!(error.contains(refusal), "{set}: {error}");
    }
    // The control: the values as they are render.
    assert!(helm(&["-f", RUNNER_SPIFFE]).is_ok());
}

/// The values that route runners outside the cluster to runner-api's mTLS port.
#[cfg(test)]
const TLS_ROUTE: [&str; 6] = [
    "--set",
    "runnerApi.mtls.tlsRoute.enabled=true",
    "--set",
    "runnerApi.mtls.tlsRoute.hostnames[0]=runners.example.org",
    "--set",
    "runnerApi.mtls.tlsRoute.parentRefs[0].name=public",
];

#[test]
fn passes_runners_tls_through_the_gateway_to_runner_apis_mtls_port() {
    let mut arguments = vec!["-f", RUNNER_SPIFFE];
    arguments.extend(TLS_ROUTE);
    let objects = render(&arguments);
    let route = object(&objects, "TLSRoute", "codehub-runner-mtls");
    assert_eq!(route["apiVersion"], "gateway.networking.k8s.io/v1alpha2");
    assert_eq!(route["spec"]["hostnames"][0], "runners.example.org");
    assert_eq!(route["spec"]["parentRefs"][0]["name"], "public");
    let backend = &route["spec"]["rules"][0]["backendRefs"][0];
    assert_eq!(backend["name"], "codehub-runner-api");
    assert_eq!(backend["port"], 8443);

    // The control: without the switch there is no TLSRoute.
    let objects = render(&["-f", RUNNER_SPIFFE]);
    assert!(!objects.iter().any(|o| o["kind"] == "TLSRoute"));
}

#[test]
fn refuses_a_tls_route_without_runner_apis_mtls_or_its_hosts_and_parents() {
    for (set, refusal) in [
        (
            "runnerApi.mtls.enabled=false",
            "runnerApi.mtls.tlsRoute needs runnerApi.mtls.enabled",
        ),
        (
            "runnerApi.mtls.tlsRoute.hostnames=null",
            "runnerApi.mtls.tlsRoute.hostnames is required",
        ),
        (
            "runnerApi.mtls.tlsRoute.parentRefs=null",
            "runnerApi.mtls.tlsRoute.parentRefs is required",
        ),
    ] {
        let mut arguments = vec!["-f", RUNNER_SPIFFE];
        arguments.extend(TLS_ROUTE);
        arguments.extend(["--set", set]);
        let error = helm(&arguments).unwrap_err();
        assert!(error.contains(refusal), "{set}: {error}");
    }
}

/// The value the first container of `pod` gives the variable `name`, none where it sets none.
#[cfg(test)]
fn variable<'a>(pod: &'a Value, name: &str) -> Option<&'a str> {
    pod["containers"][0]["env"]
        .as_sequence()
        .unwrap()
        .iter()
        .find(|var| var["name"] == name)
        .and_then(|var| var["value"].as_str())
}

#[test]
fn gives_the_public_endpoint_of_the_object_store_to_the_api_alone() {
    let objects = render(&["--set", "s3.publicEndpoint=https://objects.example.org"]);
    assert_eq!(
        variable(
            pod(&objects, "Deployment", "codehub-api"),
            "CODEHUB_S3_PUBLIC_ENDPOINT"
        ),
        Some("https://objects.example.org")
    );
    for role in ["runner-api", "worker"] {
        let pod = pod(&objects, "Deployment", &format!("codehub-{role}"));
        assert_eq!(variable(pod, "CODEHUB_S3_PUBLIC_ENDPOINT"), None, "{role}");
    }
    assert!(
        object(&objects, "ConfigMap", "codehub")["data"]
            .get("CODEHUB_S3_PUBLIC_ENDPOINT")
            .is_none()
    );

    // The control: unset, the api signs every grant for the endpoint.
    let objects = render(&[]);
    assert_eq!(
        variable(
            pod(&objects, "Deployment", "codehub-api"),
            "CODEHUB_S3_PUBLIC_ENDPOINT"
        ),
        None
    );
}

/// The Secret and key the first container of `pod` takes the variable `name` from, none where it
/// takes it from none.
#[cfg(test)]
fn secret_variable<'a>(pod: &'a Value, name: &str) -> Option<(&'a str, &'a str)> {
    let reference = &pod["containers"][0]["env"]
        .as_sequence()
        .unwrap()
        .iter()
        .find(|var| var["name"] == name)?["valueFrom"]["secretKeyRef"];
    Some((reference["name"].as_str()?, reference["key"].as_str()?))
}

/// The values of a public endpoint with keys of its own (issue #606).
#[cfg(test)]
const PUBLIC_KEYS: [&str; 6] = [
    "--set",
    "s3.publicEndpoint=https://objects.example.org",
    "--set",
    "s3.publicAccessKey=codehub-outside",
    "--set",
    "s3.publicSecretKeySecret.name=codehub-s3-outside",
];

#[test]
fn gives_the_public_keys_of_the_object_store_to_the_api_alone() {
    let objects = render(&PUBLIC_KEYS);
    let api = pod(&objects, "Deployment", "codehub-api");
    assert_eq!(
        variable(api, "CODEHUB_S3_PUBLIC_ACCESS_KEY"),
        Some("codehub-outside")
    );
    assert_eq!(
        secret_variable(api, "CODEHUB_S3_PUBLIC_SECRET_KEY"),
        Some(("codehub-s3-outside", "secret-key"))
    );
    for role in ["runner-api", "worker"] {
        let pod = pod(&objects, "Deployment", &format!("codehub-{role}"));
        for name in [
            "CODEHUB_S3_PUBLIC_ACCESS_KEY",
            "CODEHUB_S3_PUBLIC_SECRET_KEY",
        ] {
            assert!(
                pod["containers"][0]["env"]
                    .as_sequence()
                    .unwrap()
                    .iter()
                    .all(|var| var["name"] != name),
                "{role}: {name}"
            );
        }
    }
    let config = &object(&objects, "ConfigMap", "codehub")["data"];
    assert!(config.get("CODEHUB_S3_PUBLIC_ACCESS_KEY").is_none());
    assert!(config.get("CODEHUB_S3_PUBLIC_SECRET_KEY").is_none());

    // The control: with the endpoint alone, the api signs with the server's keys.
    let objects = render(&["--set", "s3.publicEndpoint=https://objects.example.org"]);
    let api = pod(&objects, "Deployment", "codehub-api");
    assert_eq!(variable(api, "CODEHUB_S3_PUBLIC_ACCESS_KEY"), None);
    assert_eq!(secret_variable(api, "CODEHUB_S3_PUBLIC_SECRET_KEY"), None);
}

#[test]
fn refuses_one_public_key_without_the_other_and_the_keys_without_the_public_endpoint() {
    // The control: both keys with the endpoint render.
    assert!(helm(&PUBLIC_KEYS).is_ok());
    let apart = "s3.publicAccessKey and s3.publicSecretKeySecret are given together or not at all";
    let alone = "s3.publicAccessKey and s3.publicSecretKeySecret sign only the grants for \
                 s3.publicEndpoint, which is empty";
    for (set, what) in [
        ("s3.publicAccessKey=", apart),
        ("s3.publicSecretKeySecret.name=", apart),
        ("s3.publicEndpoint=", alone),
    ] {
        let mut args = PUBLIC_KEYS.to_vec();
        args.extend(["--set", set]);
        let refusal = helm(&args).unwrap_err();
        assert!(refusal.contains(what), "{set}: {refusal}");
    }
}

/// The port named `name` of the first container of `pod`, none where it has none.
#[cfg(test)]
fn container_port(pod: &Value, name: &str) -> Option<u64> {
    pod["containers"][0]["ports"]
        .as_sequence()
        .unwrap()
        .iter()
        .find(|port| port["name"] == name)
        .and_then(|port| port["containerPort"].as_u64())
}

/// The port named `name` of the Service `service`, none where it has none.
#[cfg(test)]
fn named_service_port(objects: &[Value], service: &str, name: &str) -> Option<u64> {
    object(objects, "Service", service)["spec"]["ports"]
        .as_sequence()
        .unwrap()
        .iter()
        .find(|port| port["name"] == name)
        .and_then(|port| port["port"].as_u64())
}

#[test]
fn serves_metrics_on_a_port_of_its_own_named_by_the_scrape_annotations_and_the_services() {
    let apart = render(&[]);
    for role in ["codehub-api", "codehub-runner-api", "codehub-worker"] {
        let deployment = object(&apart, "Deployment", role);
        let pod = &deployment["spec"]["template"]["spec"];
        assert_eq!(
            variable(pod, "CODEHUB_METRICS_LISTEN"),
            Some("0.0.0.0:9090"),
            "{role}"
        );
        assert_eq!(container_port(pod, "metrics"), Some(9090), "{role}");
        assert_eq!(container_port(pod, "http"), Some(8080), "{role}");
        let annotations = &deployment["spec"]["template"]["metadata"]["annotations"];
        assert_eq!(annotations["prometheus.io/port"], "9090", "{role}");
        assert_eq!(annotations["prometheus.io/path"], "/metrics", "{role}");
    }
    for service in ["codehub-api", "codehub-runner-api"] {
        assert_eq!(
            named_service_port(&apart, service, "metrics"),
            Some(9090),
            "{service}"
        );
        assert_eq!(
            named_service_port(&apart, service, "http"),
            Some(8080),
            "{service}"
        );
    }
    // The control: with no metrics port, the serving port serves the scrape, as before.
    let together = render(&["--set", "metrics.port="]);
    for role in ["codehub-api", "codehub-runner-api", "codehub-worker"] {
        let deployment = object(&together, "Deployment", role);
        let pod = &deployment["spec"]["template"]["spec"];
        assert_eq!(variable(pod, "CODEHUB_METRICS_LISTEN"), None, "{role}");
        assert_eq!(container_port(pod, "metrics"), None, "{role}");
        assert_eq!(
            deployment["spec"]["template"]["metadata"]["annotations"]["prometheus.io/port"], "8080",
            "{role}"
        );
    }
    assert_eq!(
        named_service_port(&together, "codehub-api", "metrics"),
        None
    );
}

#[test]
fn refuses_a_metrics_port_that_the_role_already_serves_on() {
    for (set, role) in [
        ("metrics.port=8080", "api"),
        ("metrics.port=8443", "runnerApi"),
    ] {
        let error = helm(&["-f", RUNNER_SPIFFE, "--set", set]).unwrap_err();
        assert!(
            error.contains(&format!("{role}: metrics.port")),
            "{set}: {error}"
        );
    }
    // The control: a port of its own renders, beside the mTLS port.
    assert!(helm(&["-f", RUNNER_SPIFFE, "--set", "metrics.port=9100"]).is_ok());
}

/// The web role on, sealing with a key file (ADR 0127).
#[cfg(test)]
const WEB: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../deploy/helm/codehub/ci/web.yaml"
);

/// The paths the HTTPRoute sends to the web role (ADR 0127).
#[cfg(test)]
const WEB_PATHS: [&str; 4] = ["/", "/assets", "/auth", "/web/api"];

#[test]
fn runs_the_web_role_only_where_it_is_on_with_its_probes_on_the_metrics_port_and_its_routes() {
    let off = render(&[]);
    assert!(
        off.iter().all(|o| o["metadata"]["name"] != "codehub-web"),
        "the web role renders while it is off"
    );
    assert!(
        backends(&off, "codehub")
            .iter()
            .all(|(_, backend, _)| backend != "codehub-web")
    );

    let objects = render(&["-f", WEB]);
    let web = pod(&objects, "Deployment", "codehub-web");
    let container = &web["containers"][0];
    assert_eq!(container["args"][0], "web");
    assert!(
        container["envFrom"].is_null(),
        "the web role reads the core's configuration"
    );
    let value = |name: &str| env(web, name).and_then(|entry| entry["value"].as_str());
    assert_eq!(
        value("CODEHUB_WEB_API_URL"),
        Some(
            format!(
                "http://codehub-api:{}",
                service_port(&objects, "codehub-api")
            )
            .as_str()
        )
    );
    assert_eq!(value("CODEHUB_METRICS_LISTEN"), Some("0.0.0.0:9090"));
    assert_eq!(value("CODEHUB_WEB_KEY_FILE"), Some("/etc/codehub/web/key"));
    assert_eq!(env(web, "CODEHUB_POSTGRES_URL"), None);
    for probe in ["startupProbe", "livenessProbe", "readinessProbe"] {
        assert_eq!(container[probe]["httpGet"]["port"], "metrics", "{probe}");
    }
    assert!(
        mounts(web).contains(&("web-key".to_owned(), true, "/etc/codehub/web".to_owned())),
        "{:?}",
        mounts(web)
    );
    assert_eq!(web["automountServiceAccountToken"], false);
    assert_eq!(service_port(&objects, "codehub-web"), 8070);

    let routed = backends(&objects, "codehub");
    for path in WEB_PATHS {
        assert!(
            routed.contains(&(path.to_owned(), "codehub-web".to_owned(), 8070)),
            "{path}: {routed:?}"
        );
    }
    // The control: the API's routes stay where they were.
    assert!(routed.contains(&(
        "/v1/".to_owned(),
        "codehub-api".to_owned(),
        service_port(&objects, "codehub-api")
    )));
}

#[test]
fn refuses_the_web_role_without_a_metrics_port_or_with_a_key_beside_transit() {
    assert!(helm(&["-f", WEB]).is_ok());

    let refused = helm(&["-f", WEB, "--set", "metrics.port="]).unwrap_err();
    assert!(
        refused.contains("web: metrics.port is required"),
        "{refused}"
    );
    let refused = helm(&["-f", WEB, "--set", "web.sealer=transit"]).unwrap_err();
    assert!(
        refused.contains("web.keySecret goes with web.sealer=file"),
        "{refused}"
    );
    // Without the web role, an empty metrics.port renders.
    assert!(helm(&["--set", "metrics.port="]).is_ok());
}

#[test]
fn seals_the_web_session_in_transit_under_the_service_account_with_no_key_mounted() {
    let objects = render(&[
        "-f",
        WEB,
        "--set",
        "web.sealer=transit",
        "--set",
        "web.keySecret.name=",
        "--set",
        "web.transitRole=codehub-web",
        "--set",
        "transit.addr=https://openbao.example.com",
    ]);
    let web = pod(&objects, "Deployment", "codehub-web");
    let value = |name: &str| env(web, name).and_then(|entry| entry["value"].as_str());
    assert_eq!(value("CODEHUB_WEB_SEALER"), Some("transit"));
    assert_eq!(value("CODEHUB_WEB_TRANSIT_KEY"), Some("codehub-web"));
    assert_eq!(value("CODEHUB_TRANSIT_ROLE"), Some("codehub-web"));
    assert_eq!(value("CODEHUB_WEB_KEY_FILE"), None);
    assert_eq!(web["automountServiceAccountToken"], true);
    assert_eq!(web["serviceAccountName"], "codehub-api");
    assert!(
        mounts(web).iter().all(|(name, _, _)| name != "web-key"),
        "{:?}",
        mounts(web)
    );
}

#[test]
fn gives_the_web_role_its_client_authentication_only_where_it_is_set() {
    let public = render(&["-f", WEB]);
    let web = pod(&public, "Deployment", "codehub-web");
    for name in [
        "CODEHUB_WEB_CLIENT_AUTH",
        "CODEHUB_WEB_CLIENT_SIGNER",
        "CODEHUB_WEB_CLIENT_KEY_FILE",
        "CODEHUB_WEB_CLIENT_KEY_ID",
        "CODEHUB_WEB_CLIENT_TRANSIT_KEY",
    ] {
        assert_eq!(env(web, name), None, "{name}");
    }

    let objects = render(&[
        "-f",
        WEB,
        "--set",
        "web.clientAuth=private-key-jwt",
        "--set",
        "web.clientSigner=file",
        "--set",
        "web.clientKeySecret.name=web-client",
        "--set",
        "web.clientKeyId=web-1",
    ]);
    let web = pod(&objects, "Deployment", "codehub-web");
    assert_eq!(
        variable(web, "CODEHUB_WEB_CLIENT_AUTH"),
        Some("private-key-jwt")
    );
    assert_eq!(variable(web, "CODEHUB_WEB_CLIENT_SIGNER"), Some("file"));
    assert_eq!(
        variable(web, "CODEHUB_WEB_CLIENT_KEY_FILE"),
        Some("/etc/codehub/web-client/key.pem")
    );
    assert_eq!(variable(web, "CODEHUB_WEB_CLIENT_KEY_ID"), Some("web-1"));
    assert!(
        mounts(web).contains(&(
            "web-client-key".to_owned(),
            true,
            "/etc/codehub/web-client".to_owned()
        )),
        "{:?}",
        mounts(web)
    );
    assert_eq!(web["automountServiceAccountToken"], false);

    // Signing in Transit logs in there, while the sealer stays a key file.
    let objects = render(&[
        "-f",
        WEB,
        "--set",
        "web.clientAuth=private-key-jwt",
        "--set",
        "web.clientSigner=transit",
        "--set",
        "web.clientTransitKey=web-signing",
        "--set",
        "web.transitRole=codehub-web",
        "--set",
        "transit.addr=https://openbao.example.com",
    ]);
    let web = pod(&objects, "Deployment", "codehub-web");
    assert_eq!(
        variable(web, "CODEHUB_WEB_CLIENT_TRANSIT_KEY"),
        Some("web-signing")
    );
    assert_eq!(variable(web, "CODEHUB_TRANSIT_ROLE"), Some("codehub-web"));
    assert_eq!(
        variable(web, "CODEHUB_WEB_KEY_FILE"),
        Some("/etc/codehub/web/key")
    );
    assert_eq!(web["automountServiceAccountToken"], true);
    assert_eq!(web["serviceAccountName"], "codehub-api");

    let refused = helm(&["-f", WEB, "--set", "web.clientKeySecret.name=web-client"]).unwrap_err();
    assert!(
        refused.contains("web.clientKeySecret goes with web.clientSigner=file"),
        "{refused}"
    );
    let refused = helm(&["-f", WEB, "--set", "web.clientSigner=file"]).unwrap_err();
    assert!(
        refused.contains("web.clientKeySecret names no Secret"),
        "{refused}"
    );
}
