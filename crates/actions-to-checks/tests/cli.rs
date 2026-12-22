//! The built `actions-to-checks` on folders of workflows: what it prints, and how it exits.

#[cfg(test)]
mod cli {
    use std::path::PathBuf;
    use std::process::{Command, Output};
    use std::sync::atomic::{AtomicU32, Ordering};

    use app::domain::source::path::Prefix;
    use app::port::driven::checks::check_definitions::CheckDefinitions;

    static NEXT: AtomicU32 = AtomicU32::new(0);

    /// A folder of this test's own whose `.github/workflows` holds `files`.
    fn folder(files: &[(&str, &str)]) -> PathBuf {
        let folder = std::env::temp_dir().join(format!(
            "actions-to-checks-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        if folder.exists() {
            std::fs::remove_dir_all(&folder).unwrap();
        }
        let workflows = folder.join(".github/workflows");
        std::fs::create_dir_all(&workflows).unwrap();
        for (name, text) in files {
            std::fs::write(workflows.join(name), text).unwrap();
        }
        folder
    }

    fn run(arguments: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_actions-to-checks"))
            .args(arguments)
            .output()
            .unwrap()
    }

    fn text(bytes: &[u8]) -> String {
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    const CI: &str = "on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n\
        \x20     - uses: actions/checkout@v4\n      - run: make test\n\
        \x20 web:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/setup-node@v4\n\
        \x20     - run: npm test\n";

    #[test]
    fn prints_a_file_that_reads_back_and_reports_what_it_left_out() {
        let folder = folder(&[
            ("ci.yml", CI),
            (
                "nightly.yaml",
                "on:\n  schedule:\n    - cron: '0 0 * * *'\njobs: {}\n",
            ),
            ("notes.txt", "not a workflow"),
        ]);
        let output = run(&[folder.to_str().unwrap()]);
        assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
        let file = text(&output.stdout);
        let read = adapter_toml::TomlCheckDefinitions::new()
            .unwrap()
            .parse(&Prefix::whole(), file.as_bytes())
            .unwrap();
        let names: Vec<&str> = read.iter().map(|check| check.name.as_str()).collect();
        assert_eq!(names, ["ci-test"]);
        assert!(file.contains("# From ci.yml, job web. Not converted:\n# - uses `actions/setup-node@v4`\n# [[check]]"), "{file}");
        let report = text(&output.stderr);
        assert!(
            report.contains("1 checks carried, 1 written commented out"),
            "{report}"
        );
        assert!(
            report
                .contains("not converted: ci-web (ci.yml, job web): uses `actions/setup-node@v4`"),
            "{report}"
        );
        assert!(
            report.contains("skipped: nightly.yaml: it runs on schedule only"),
            "{report}"
        );
        assert!(
            report.contains("runners offering ubuntu-latest;"),
            "{report}"
        );
        assert!(
            report.contains("note: checks run after a change lands on main"),
            "{report}"
        );
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn json_holds_the_file_and_the_report_in_one_document() {
        let folder = folder(&[("ci.yml", CI)]);
        let output = run(&["--json", folder.to_str().unwrap()]);
        assert_eq!(output.status.code(), Some(0));
        assert!(output.stderr.is_empty(), "{}", text(&output.stderr));
        let document: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(
            document["file"]
                .as_str()
                .unwrap()
                .starts_with("# Carried over")
        );
        assert_eq!(document["checks"][0]["name"], "ci-test");
        assert_eq!(document["checks"][0]["carried"], true);
        assert_eq!(document["checks"][1]["carried"], false);
        assert_eq!(
            document["checks"][1]["reasons"][0],
            "uses `actions/setup-node@v4`"
        );
        assert_eq!(document["labels"], serde_json::json!(["ubuntu-latest"]));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_workflow_that_cannot_be_parsed_exits_1_naming_it() {
        let folder = folder(&[("ci.yml", CI), ("broken.yml", "jobs: [")]);
        let output = run(&[folder.to_str().unwrap()]);
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        assert!(
            text(&output.stderr).contains(".github/workflows/broken.yml: "),
            "{}",
            text(&output.stderr)
        );
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_folder_without_workflows_exits_1() {
        let output = run(&["/nonexistent-actions-to-checks"]);
        assert_eq!(output.status.code(), Some(1));
        assert!(text(&output.stderr).contains(".github/workflows"));
    }

    #[test]
    fn a_usage_error_exits_2_and_help_exits_0() {
        assert_eq!(run(&["--no-such-flag"]).status.code(), Some(2));
        assert_eq!(run(&["a", "b"]).status.code(), Some(2));
        let help = run(&["--help"]);
        assert_eq!(help.status.code(), Some(0));
        assert!(text(&help.stdout).contains("--json"));
    }
}
