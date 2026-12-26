//! The published specification of codehub's HTTP APIs (ADR 0090): the one thing the server, the
//! runner and a job's agent share. Each API is an OpenAPI 3.1 document with a version of its own.

/// The OpenAPI 3.1 document of the codehub API, served at `/v1/openapi.json`: the user and agent
/// API, the runner API under `/v1/runner/`, the registry token endpoint, the probes, the metrics
/// and the published keys.
pub const OPENAPI: &str = include_str!("../openapi.json");

/// The OpenAPI 3.1 document of the job API under `/v1/job/`, which a job's agent calls with its
/// job token, versioned apart from [`OPENAPI`].
pub const JOB_OPENAPI: &str = include_str!("../job.json");

pub mod job;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn document(text: &str) -> Value {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn each_document_is_openapi_3_1_with_a_version_of_its_own() {
        let codehub = document(OPENAPI);
        let job = document(JOB_OPENAPI);
        for spec in [&codehub, &job] {
            assert_eq!(spec["openapi"], "3.1.0");
            assert!(spec["info"]["version"].is_string(), "{}", spec["info"]);
        }
        assert_ne!(codehub["info"]["title"], job["info"]["title"]);
    }

    #[test]
    fn the_job_api_is_under_v1_job_and_the_codehub_api_has_none_of_it() {
        let codehub = document(OPENAPI);
        let job = document(JOB_OPENAPI);
        let paths = |spec: &Value| -> Vec<String> {
            spec["paths"].as_object().unwrap().keys().cloned().collect()
        };
        let job_paths = paths(&job);
        assert_eq!(
            job_paths,
            [
                "/v1/job/{id}",
                "/v1/job/{id}/identity-token",
                "/v1/job/{id}/result",
                "/v1/job/{id}/secrets",
                "/v1/job/{id}/uploads",
                "/v1/job/{id}/uploads/accept",
                "/v1/job/{id}/uploads/files",
                "/v1/job/{id}/uploads/files/{file}"
            ]
        );
        let codehub_paths = paths(&codehub);
        assert!(
            codehub_paths
                .iter()
                .all(|path| !path.starts_with("/v1/job/") && !path.starts_with("/v1/runner/job/")),
            "{codehub_paths:?}"
        );
        // The control: the runner API stays in the codehub document.
        assert!(codehub_paths.contains(&"/v1/runner/jobs/claim".to_owned()));
    }

    #[test]
    fn a_schema_both_documents_hold_is_the_same_in_each() {
        let codehub = document(OPENAPI);
        let job = document(JOB_OPENAPI);
        let codehub_schemas = codehub["components"]["schemas"].as_object().unwrap();
        let mut shared = 0;
        for (name, schema) in job["components"]["schemas"].as_object().unwrap() {
            if let Some(same) = codehub_schemas.get(name) {
                shared += 1;
                assert_eq!(schema, same, "{name}");
            }
        }
        // The control: the documents do share schemas, the problem details among them.
        assert!(shared > 1);
        assert!(codehub_schemas.contains_key("Problem"));
    }

    #[test]
    fn every_reference_of_each_document_resolves_in_it() {
        for text in [OPENAPI, JOB_OPENAPI] {
            let mut references = Vec::new();
            collect(&document(text), &mut references);
            let spec = document(text);
            for reference in &references {
                let pointer = reference.trim_start_matches('#');
                assert!(spec.pointer(pointer).is_some(), "{reference}");
            }
            // The control: each document refers to its problem details.
            assert!(references.contains(&"#/components/schemas/Problem".to_owned()));
        }
    }

    /// Pushes every `$ref` under `value` onto `references`.
    fn collect(value: &Value, references: &mut Vec<String>) {
        match value {
            Value::Object(map) => {
                for (key, inner) in map {
                    if let (true, Some(reference)) = (key == "$ref", inner.as_str()) {
                        references.push(reference.to_owned());
                    } else {
                        collect(inner, references);
                    }
                }
            }
            Value::Array(items) => items.iter().for_each(|item| collect(item, references)),
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
        }
    }
}
