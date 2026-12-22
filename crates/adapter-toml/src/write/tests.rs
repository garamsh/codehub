use std::collections::BTreeSet;

use app::domain::checks::check::{CheckDefinition, Command, Need, Pattern, Timeout};
use app::domain::source::path::Prefix;
use app::port::driven::checks::check_definitions::CheckDefinitions;

use super::{WrittenCheck, write_checks};
use crate::TomlCheckDefinitions;

fn read(text: &str) -> Vec<CheckDefinition> {
    TomlCheckDefinitions::new()
        .unwrap()
        .parse(&Prefix::whole(), text.as_bytes())
        .unwrap_or_else(|error| panic!("{error:?}\n{text}"))
}

fn check(name: &str, command: &str) -> CheckDefinition {
    CheckDefinition::new(
        name.parse().unwrap(),
        Command::new(command).unwrap(),
        BTreeSet::new(),
        true,
        Timeout::default_timeout(),
    )
}

fn live(definition: CheckDefinition) -> WrittenCheck {
    WrittenCheck {
        definition,
        comments: Vec::new(),
        commented_out: false,
    }
}

/// A check that sets every field away from what the reader takes where it is absent.
fn every_field() -> CheckDefinition {
    let mut definition = check("unit", "cargo test");
    definition.labels = ["linux".parse().unwrap(), "gpu".parse().unwrap()].into();
    definition.blocking = false;
    definition.timeout = Timeout::new(30).unwrap();
    definition.inputs = vec!["src/**".parse().unwrap(), "//Cargo.lock".parse().unwrap()];
    definition.needs = vec![
        Need::Sibling("lint".parse().unwrap()),
        "//lib:build".parse().unwrap(),
    ];
    definition.outputs = vec!["target/bin".parse().unwrap()];
    definition.caches = vec!["target".parse().unwrap()];
    definition
}

#[test]
fn a_written_file_reads_back_to_the_same_definitions() {
    let checks = vec![every_field(), check("lint", "make lint")];
    let written: Vec<WrittenCheck> = checks.iter().cloned().map(live).collect();
    assert_eq!(read(&write_checks(&[], &written)), checks);
}

#[test]
fn leaves_out_each_field_that_holds_its_default() {
    let text = write_checks(&[], &[live(check("lint", "make lint"))]);
    assert_eq!(
        text,
        "version = 1\n\n[[check]]\nname = \"lint\"\ncommand = \"make lint\"\n"
    );
}

#[test]
fn a_command_of_several_lines_is_written_as_lines_and_reads_back() {
    for command in [
        "set -e\ncargo build\ncargo test\n",
        "echo 'a'\necho \"b\"\n",
        "printf '%s\\n' x",
        "ends with a quote'",
        "line\n'''\nthree quotes",
        "tab\there\nand a \\ backslash",
        "a carriage\r\nreturn",
        "bell \u{7}",
    ] {
        let definition = check("unit", command);
        let text = write_checks(&[], &[live(definition.clone())]);
        assert_eq!(read(&text), vec![definition], "{text}");
    }
    let text = write_checks(&[], &[live(check("unit", "a\nb\n"))]);
    assert!(text.contains("command = '''\na\nb\n'''"), "{text}");
}

#[test]
fn a_commented_out_check_and_the_comments_are_left_out_on_reading() {
    let header = vec!["Written by a test.".to_owned(), "Two\nlines".to_owned()];
    let written = vec![
        WrittenCheck {
            definition: check("off", "a\n\nb"),
            comments: vec!["off is not converted:".to_owned(), "- uses x".to_owned()],
            commented_out: true,
        },
        WrittenCheck {
            definition: check("on", "true"),
            comments: vec!["ci.yml, job on".to_owned()],
            commented_out: false,
        },
    ];
    let text = write_checks(&header, &written);
    assert!(
        text.starts_with("# Written by a test.\n# Two\n# lines\nversion = 1\n"),
        "{text}"
    );
    assert!(
        text.contains("# off is not converted:\n# - uses x\n# [[check]]\n# name = \"off\"\n"),
        "{text}"
    );
    assert!(text.contains("# command = '''\n# a\n#\n# b'''\n"), "{text}");
    assert_eq!(read(&text), vec![check("on", "true")]);
}

#[test]
fn inputs_of_the_whole_folder_are_left_out_and_any_other_is_written() {
    let mut definition = check("unit", "true");
    definition.inputs = vec![Pattern::whole_folder(), "//x".parse().unwrap()];
    let text = write_checks(&[], &[live(definition.clone())]);
    assert!(text.contains("inputs = [\"**\", \"//x\"]"), "{text}");
    assert_eq!(read(&text), vec![definition]);
}
