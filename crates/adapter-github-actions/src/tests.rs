use adapter_toml::{TomlCheckDefinitions, WrittenCheck, write_checks};
use app::domain::checks::check::CheckDefinition;
use app::domain::source::path::Prefix;
use app::port::driven::checks::check_definitions::CheckDefinitions;

use super::*;

fn converted(files: &[(&str, &str)]) -> Conversion {
    let workflows: Vec<Workflow<'_>> = files
        .iter()
        .map(|(file, text)| Workflow { file, text })
        .collect();
    convert(&workflows).unwrap()
}

fn one(text: &str) -> Conversion {
    converted(&[("ci.yml", text)])
}

fn check<'c>(conversion: &'c Conversion, name: &str) -> &'c ConvertedCheck {
    conversion
        .checks
        .iter()
        .find(|check| check.definition.name.as_str() == name)
        .unwrap_or_else(|| panic!("no check {name} in {:?}", conversion.checks))
}

/// The file the binary writes: carried checks live, the rest commented out.
fn written(conversion: &Conversion) -> String {
    let checks: Vec<WrittenCheck> = conversion
        .checks
        .iter()
        .map(|check| WrittenCheck {
            definition: check.definition.clone(),
            comments: check.left_out.clone(),
            commented_out: !check.carried(),
        })
        .collect();
    write_checks(&[], &checks)
}

fn read_back(text: &str) -> Vec<CheckDefinition> {
    TomlCheckDefinitions::new()
        .unwrap()
        .parse(&Prefix::whole(), text.as_bytes())
        .unwrap_or_else(|error| panic!("{error:?}\n{text}"))
}

/// Every carried check, as the file the conversion writes reads back.
fn assert_round_trip(conversion: &Conversion) {
    let carried: Vec<CheckDefinition> = conversion
        .checks
        .iter()
        .filter(|check| check.carried())
        .map(|check| check.definition.clone())
        .collect();
    assert_eq!(read_back(&written(conversion)), carried);
}

const RUST: &str = "\
name: CI
on:
  push:
    branches: [main]
    paths: ['src/**', Cargo.toml]
  pull_request:
    paths: ['src/**', Cargo.lock]
env:
  CARGO_TERM_COLOR: always
jobs:
  lint:
    runs-on: [self-hosted, Linux]
    timeout-minutes: 15
    steps:
      - uses: actions/checkout@v4
      - run: cargo fmt --check
      - name: clippy
        run: |
          cargo clippy --all-targets
          echo done
        env:
          RUSTFLAGS: -D warnings
        working-directory: crates
  test:
    needs: lint
    runs-on: ubuntu-latest
    continue-on-error: true
    steps:
      - uses: actions/cache@v4
        with:
          path: |
            target
            .cache/tool
          key: x
      - run: cargo test
      - uses: actions/upload-artifact@v4
        with:
          name: report
          path: target/report
  publish:
    needs: [test]
    runs-on: ubuntu-latest
    steps:
      - uses: actions/download-artifact@v4
        with:
          name: report
      - run: ls target/report
";

#[test]
fn a_job_of_shell_steps_carries_over_with_its_order_env_and_directories() {
    let conversion = one(RUST);
    let lint = check(&conversion, "ci-lint");
    assert!(lint.carried(), "{:?}", lint.left_out);
    assert_eq!(
        lint.definition.command.as_str(),
        "set -e\nexport CARGO_TERM_COLOR='always'\ncargo fmt --check\n(\n\
         export RUSTFLAGS='-D warnings'\ncd 'crates'\ncargo clippy --all-targets\necho done\n)\n"
    );
    let labels: Vec<String> = lint
        .definition
        .labels
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(labels, ["linux", "self-hosted"]);
    assert_eq!(lint.definition.timeout.seconds(), 900);
    assert!(lint.definition.blocking);
    let inputs: Vec<String> = lint
        .definition
        .inputs
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(inputs, ["src/**", "Cargo.toml", "Cargo.lock"]);
    assert_eq!(
        (lint.workflow.as_str(), lint.job.as_str()),
        ("ci.yml", "lint")
    );
}

#[test]
fn needs_caches_artefacts_and_continue_on_error_carry_over() {
    let conversion = one(RUST);
    let test = check(&conversion, "ci-test");
    assert!(test.carried(), "{:?}", test.left_out);
    assert!(!test.definition.blocking);
    assert_eq!(
        test.definition.needs,
        vec![Need::Sibling("ci-lint".parse().unwrap())]
    );
    let caches: Vec<String> = test
        .definition
        .caches
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(caches, ["target", ".cache/tool"]);
    let outputs: Vec<String> = test
        .definition
        .outputs
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(outputs, ["target/report"]);
    let publish = check(&conversion, "ci-publish");
    assert!(publish.carried(), "{:?}", publish.left_out);
    assert_eq!(
        publish.definition.command.as_str(),
        "set -e\nexport CARGO_TERM_COLOR='always'\nls target/report\n"
    );
    assert_round_trip(&conversion);
    assert_eq!(
        conversion
            .labels()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["linux", "self-hosted", "ubuntu-latest"]
    );
}

#[test]
fn a_job_with_an_unconverted_step_and_every_job_that_needs_it_are_left_out() {
    let conversion = one("on: push\njobs:\n  build:\n    runs-on: x\n    steps:\n\
         \x20     - uses: actions/setup-node@v4\n      - run: npm ci\n\
         \x20 test:\n    needs: build\n    runs-on: x\n    steps:\n      - run: npm test\n\
         \x20 deploy:\n    needs: test\n    runs-on: x\n    steps:\n      - run: echo\n\
         \x20 other:\n    runs-on: x\n    steps:\n      - run: echo other\n");
    let build = check(&conversion, "ci-build");
    assert_eq!(build.left_out, ["uses `actions/setup-node@v4`"]);
    assert!(
        build
            .definition
            .command
            .as_str()
            .contains("# uses: actions/setup-node@v4\nnpm ci")
    );
    assert_eq!(
        check(&conversion, "ci-test").left_out,
        ["needs `ci-build`, which is not converted"]
    );
    assert_eq!(
        check(&conversion, "ci-deploy").left_out,
        ["needs `ci-test`, which is not converted"]
    );
    assert!(check(&conversion, "ci-other").carried());
    assert_round_trip(&conversion);
    let text = written(&conversion);
    assert!(
        text.contains("# uses `actions/setup-node@v4`\n# [[check]]\n# name = \"ci-build\""),
        "{text}"
    );
}

#[test]
fn each_unconverted_part_is_named() {
    let cases = [
        (
            "    if: github.ref == 'x'\n",
            "runs only `if: github.ref == 'x'`",
        ),
        (
            "    services:\n      db: {image: postgres}\n",
            "runs service containers (`services`)",
        ),
        (
            "    container: node:20\n",
            "runs in a container (`container`)",
        ),
        ("    permissions: read-all\n", "the job sets `permissions`"),
        ("    concurrency: x\n", "the job sets `concurrency`"),
        ("    outputs:\n      a: b\n", "the job sets `outputs`"),
        (
            "    env:\n      TOKEN: ${{ secrets.TOKEN }}\n",
            "the job's `env.TOKEN` holds the expression `${{ secrets.TOKEN }}`",
        ),
        (
            "    env:\n      NAME: ${{ vars.NAME }}\n",
            "the job's `env.NAME` holds the expression `${{ vars.NAME }}`",
        ),
        (
            "    defaults:\n      run:\n        shell: pwsh\n",
            "the job's `defaults.run.shell` is `pwsh`, not sh or bash",
        ),
        (
            "    timeout-minutes: 2000\n",
            "`timeout-minutes: 2000` is not 1 to 1440 whole minutes",
        ),
    ];
    for (extra, reason) in cases {
        let text = format!(
            "on: push\njobs:\n  a:\n    runs-on: x\n{extra}    steps:\n      - run: echo\n"
        );
        let conversion = one(&text);
        assert_eq!(check(&conversion, "ci-a").left_out, [reason], "{text}");
    }
    let steps = [
        (
            "      - run: echo ${{ github.sha }}\n",
            "step 1 holds the expression `${{ github.sha }}`",
        ),
        (
            "      - run: echo\n        if: failure()\n",
            "step 1 has `if: failure()`",
        ),
        (
            "      - run: echo\n        shell: python\n",
            "step 1 `shell` is `python`, not sh or bash",
        ),
        ("      - uses: ./local\n", "uses `./local`"),
        (
            "      - uses: actions/cache@v4\n        with:\n          path: ~/.cargo\n",
            "`actions/cache` names `~/.cargo`, which is not a path in the repository",
        ),
    ];
    for (step, reason) in steps {
        let text = format!("on: push\njobs:\n  a:\n    runs-on: x\n    steps:\n{step}");
        let conversion = one(&text);
        assert_eq!(check(&conversion, "ci-a").left_out, [reason], "{text}");
    }
    let reusable = one("on: push\njobs:\n  a:\n    uses: org/repo/.github/workflows/x.yml@v1\n");
    assert!(
        check(&reusable, "ci-a").left_out.contains(
            &"calls the reusable workflow `org/repo/.github/workflows/x.yml@v1`".to_owned()
        )
    );
}

#[test]
fn a_matrix_expands_to_a_check_per_combination_with_its_values_put_in() {
    let conversion = one(
        "on: [push]\njobs:\n  test:\n    runs-on: ${{ matrix.os }}\n    strategy:\n\
         \x20     fail-fast: false\n      matrix:\n        os: [ubuntu-24.04, macos-14]\n\
         \x20       rust: [stable]\n    steps:\n      - run: cargo +${{ matrix.rust }} test\n\
         \x20 after:\n    needs: test\n    runs-on: x\n    steps:\n      - run: echo\n",
    );
    let names: Vec<&str> = conversion
        .checks
        .iter()
        .map(|check| check.definition.name.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "ci-test-ubuntu-24-04-stable",
            "ci-test-macos-14-stable",
            "ci-after"
        ]
    );
    let ubuntu = check(&conversion, "ci-test-ubuntu-24-04-stable");
    assert!(ubuntu.carried(), "{:?}", ubuntu.left_out);
    assert_eq!(
        ubuntu.definition.command.as_str(),
        "set -e\ncargo +stable test\n"
    );
    assert_eq!(
        ubuntu
            .definition
            .labels
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["ubuntu-24-04"]
    );
    assert_eq!(
        ubuntu.matrix,
        [
            ("os".to_owned(), "ubuntu-24.04".to_owned()),
            ("rust".to_owned(), "stable".to_owned())
        ]
    );
    assert_eq!(check(&conversion, "ci-after").definition.needs.len(), 2);
    assert_round_trip(&conversion);
}

#[test]
fn a_workflow_on_other_events_only_is_skipped() {
    let conversion = converted(&[
        (
            "nightly.yml",
            "on:\n  schedule:\n    - cron: '0 0 * * *'\n  workflow_dispatch:\njobs:\n  a:\n    runs-on: x\n    steps:\n      - run: echo\n",
        ),
        (
            "release.yml",
            "on:\n  push:\n    tags: ['v*']\njobs:\n  a:\n    runs-on: x\n    steps:\n      - run: echo\n",
        ),
    ]);
    assert!(conversion.checks.is_empty());
    assert_eq!(
        conversion.skipped,
        [
            SkippedWorkflow {
                workflow: "nightly.yml".to_owned(),
                reason:
                    "it runs on schedule, workflow_dispatch only, and a check runs after a landing"
                        .to_owned(),
            },
            SkippedWorkflow {
                workflow: "release.yml".to_owned(),
                reason: "it runs on push only, and a check runs after a landing".to_owned(),
            },
        ]
    );
}

#[test]
fn a_path_filter_a_pattern_cannot_express_leaves_the_inputs_whole_and_is_reported() {
    let conversion = one(
        "on:\n  push:\n    paths: ['**.rs', 'docs/*.md']\njobs:\n  a:\n    runs-on: x\n    steps:\n      - run: echo\n",
    );
    assert_eq!(
        check(&conversion, "ci-a").definition.inputs,
        vec![Pattern::whole_folder()]
    );
    assert_eq!(conversion.inputs_left_out.len(), 1);
    assert_eq!(conversion.inputs_left_out[0].pattern, "**.rs");

    let ignored = one(
        "on:\n  pull_request:\n    paths-ignore: [docs/**]\njobs:\n  a:\n    runs-on: x\n    steps:\n      - run: echo\n",
    );
    assert_eq!(
        ignored.inputs_left_out[0].pattern,
        "on.pull_request.paths-ignore"
    );

    // One event with no filter runs on every change, so the checks read everything.
    let broad = one(
        "on:\n  push:\n  pull_request:\n    paths: [src/**]\njobs:\n  a:\n    runs-on: x\n    steps:\n      - run: echo\n",
    );
    assert_eq!(
        check(&broad, "ci-a").definition.inputs,
        vec![Pattern::whole_folder()]
    );
    assert!(broad.inputs_left_out.is_empty());
}

#[test]
fn same_named_jobs_of_two_workflows_get_names_that_tell_them_apart() {
    let job = "on: push\njobs:\n  test:\n    runs-on: x\n    steps:\n      - run: echo\n";
    let conversion = converted(&[("ci.yml", job), ("ci.yaml", job)]);
    let names: Vec<String> = conversion
        .checks
        .iter()
        .map(|check| check.definition.name.to_string())
        .collect();
    assert_ne!(names[0], names[1]);
    assert!(
        names.iter().all(|name| name.starts_with("ci-test-")),
        "{names:?}"
    );
    assert_round_trip(&conversion);
}

#[test]
fn a_download_with_no_upload_among_its_needs_is_left_out() {
    let conversion = one(
        "on: push\njobs:\n  a:\n    runs-on: x\n    steps:\n      - uses: actions/download-artifact@v4\n        with:\n          name: dist\n",
    );
    assert_eq!(
        check(&conversion, "ci-a").left_out,
        ["downloads the artefact `dist`, which no job it needs uploads"]
    );
}

#[test]
fn text_that_is_not_a_workflow_is_an_error_naming_the_file() {
    for text in ["jobs: [", "- a\n", "jobs: {}\n", "on: push\njobs: []\n"] {
        let error = convert(&[Workflow {
            file: "bad.yml",
            text,
        }])
        .unwrap_err();
        assert_eq!(error.file, "bad.yml", "{text}");
    }
}
