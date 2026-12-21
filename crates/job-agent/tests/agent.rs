//! Tests of the `job-agent` binary as a driver starts it: from its environment, with no server.

#[cfg(test)]
mod agent {
    use std::process::Command;

    /// A directory of this test's own.
    fn scratch(name: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("job-agent-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    /// A check's description that runs `command` with no files.
    fn description(command: &str) -> String {
        serde_json::json!({
            "kind": "check",
            "id": 1,
            "command": command,
            "timeout": 60,
            "env": {"CODEHUB_CHECK": "unit"},
            "outputs": [],
            "caches": [],
            "files": [],
        })
        .to_string()
    }

    #[test]
    fn with_no_server_it_runs_the_described_command_prints_its_output_and_exits_with_its_code() {
        let directory = scratch("from-file");
        let file = directory.join("job.json");
        std::fs::write(&file, description("echo \"[$CODEHUB_CHECK]\"; exit 3")).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_job-agent"))
            .current_dir(&directory)
            .env_remove("CODEHUB_SERVER")
            .env("CODEHUB_JOB", &file)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(3));
        assert_eq!(String::from_utf8_lossy(&output.stdout), "[unit]\n");
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn the_command_gets_the_jobs_codehub_variables_and_none_of_the_agents_own() {
        let directory = scratch("variables");
        let file = directory.join("job.json");
        std::fs::write(
            &file,
            description("echo \"[${CODEHUB_JOB_TOKEN-unset}][${CODEHUB_JOB-unset}][$CODEHUB_CHECK][${HOME:+home}]\""),
        )
        .unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_job-agent"))
            .current_dir(&directory)
            .env_remove("CODEHUB_SERVER")
            .env("CODEHUB_JOB", &file)
            .env("CODEHUB_JOB_TOKEN", "secret")
            .env("HOME", &directory)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0));
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "[unset][unset][unit][home]\n"
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn with_neither_a_server_nor_a_job_it_fails_naming_both() {
        let output = Command::new(env!("CARGO_BIN_EXE_job-agent"))
            .env_remove("CODEHUB_SERVER")
            .env_remove("CODEHUB_JOB")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("CODEHUB_SERVER") && stderr.contains("CODEHUB_JOB"),
            "{stderr}"
        );
    }
}
