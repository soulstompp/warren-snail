//! The command's help: the whole of it, and each command's own part, asked by `--help` or `-h`.

use std::process::{Command, Output};

/// The commands the help names.
const COMMANDS: [&str; 14] = [
    "write",
    "exec",
    "replica",
    "read",
    "out",
    "blocks",
    "census",
    "recut",
    "catalog",
    "functions",
    "types",
    "operators",
    "opclasses",
    "hold",
];

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_warren-snail"))
        .args(args)
        .output()
        .unwrap()
}

fn printed(out: &Output) -> String {
    String::from_utf8(out.stdout.clone()).unwrap()
}

#[test]
fn the_whole_help_names_every_command() {
    let out = run(&["--help"]);
    assert!(out.status.success());
    let help = printed(&out);
    for c in COMMANDS {
        assert!(help.contains(&format!("warren-snail {c} ")), "{c}: {help}");
        assert!(help.contains(&format!("\n  {c} ")), "{c}: {help}");
    }
}

#[test]
fn each_command_prints_its_own_usage_and_no_other() {
    for c in COMMANDS {
        for asked in ["--help", "-h"] {
            let out = run(&[c, asked]);
            assert!(out.status.success(), "{c} {asked}: {out:?}");
            assert!(out.stderr.is_empty(), "{c} {asked}: {out:?}");
            let help = printed(&out);
            assert!(
                help.starts_with(&format!("usage: warren-snail {c} ")),
                "{c} {asked}: {help}"
            );
            assert!(help.contains(&format!("\n  {c} ")), "{c} {asked}: {help}");
            for other in COMMANDS.iter().filter(|&&o| o != c) {
                assert!(
                    !help.contains(&format!("warren-snail {other} ")),
                    "{c} {asked} names {other}: {help}"
                );
                assert!(
                    !help.contains(&format!("\n  {other} ")),
                    "{c} {asked} says what {other} does: {help}"
                );
            }
        }
    }
}

#[test]
fn help_after_other_arguments_is_still_the_command_s_help() {
    let out = run(&["read", "no.snail", "question.sql", "--help"]);
    assert!(out.status.success(), "{out:?}");
    assert!(printed(&out).starts_with("usage: warren-snail read "));
    let out = run(&[
        "read",
        "no.snail",
        "question.sql",
        "--out",
        "a.parquet",
        "--text",
        "-h",
    ]);
    assert!(out.status.success(), "{out:?}");
    assert!(printed(&out).starts_with("usage: warren-snail read "));
}

#[test]
fn help_as_the_value_of_a_flag_is_no_help() {
    // `--param --help` gives $1 the text `--help`: the command runs, and refuses the file it
    // cannot open, rather than printing help.
    let out = run(&[
        "read",
        "no-such.snail",
        "question.sql",
        "--out",
        "a.parquet",
        "--param",
        "--help",
    ]);
    assert!(!out.status.success(), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    let refused = String::from_utf8(out.stderr).unwrap();
    assert!(!refused.contains("usage:"), "{refused}");
}

/// Each flag a command's usage lines list, with whether it takes the argument after it: a flag
/// followed there by a `<…>` does.
fn listed_flags(c: &str) -> Vec<(String, bool)> {
    let help = printed(&run(&[c, "--help"]));
    let synopsis = help.split("\n\n").next().unwrap().to_string();
    let words: Vec<&str> = synopsis.split_whitespace().collect();
    words
        .iter()
        .enumerate()
        .filter_map(|(i, w)| {
            let w = w
                .trim_start_matches(['[', '('])
                .trim_end_matches([']', ')', '.']);
            w.starts_with("--").then(|| {
                let takes = words.get(i + 1).is_some_and(|n| n.starts_with('<'));
                (w.to_string(), takes)
            })
        })
        .collect()
}

#[test]
fn every_command_refuses_a_flag_it_does_not_know_by_name() {
    for c in COMMANDS {
        for unknown in ["--no-such-flag", "-x"] {
            let out = run(&[c, unknown]);
            assert_eq!(out.status.code(), Some(1), "{c} {unknown}: {out:?}");
            assert!(out.stdout.is_empty(), "{c} {unknown}: {out:?}");
            let refused = String::from_utf8(out.stderr).unwrap();
            assert!(
                refused.starts_with(&format!("{unknown} is no flag of {c}\n\nusage: warren-snail {c} ")),
                "{c} {unknown}: {refused}"
            );
        }
    }
}

#[test]
fn a_flag_misspelled_is_refused_before_the_command_runs() {
    // `--format 8` once wrote format 9 without a word, and `--rom` ran at the default room.
    let file = std::env::temp_dir().join(format!("o33-{}.snail", std::process::id()));
    let out = run(&[
        "write",
        file.to_str().unwrap(),
        "--ddl",
        "no-such.sql",
        "--format",
        "8",
    ]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(String::from_utf8(out.stderr)
        .unwrap()
        .starts_with("--format is no flag of write\n\n"));
    assert!(!file.exists());
    let out = run(&[
        "read", "no.snail", "q.sql", "--out", "a.parquet", "--rom", "32MB",
    ]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(String::from_utf8(out.stderr)
        .unwrap()
        .starts_with("--rom is no flag of read\n\n"));
}

#[test]
fn every_flag_a_usage_lists_is_known_and_help_after_it_still_asked() {
    let mut seen = 0;
    for c in COMMANDS {
        for (flag, takes) in listed_flags(c) {
            let mut args = vec![c, flag.as_str()];
            if takes {
                args.push("v");
            }
            args.push("--help");
            let out = run(&args);
            assert!(out.status.success(), "{args:?}: {out:?}");
            assert!(
                printed(&out).starts_with(&format!("usage: warren-snail {c} ")),
                "{args:?}: {out:?}"
            );
            seen += 1;
        }
    }
    // Every command's flags, the six that take no value among them.
    assert!(seen >= 40, "{seen}");
    let none: Vec<String> = COMMANDS
        .iter()
        .flat_map(|c| listed_flags(c))
        .filter(|(_, takes)| !takes)
        .map(|(f, _)| f)
        .collect();
    assert_eq!(
        none,
        ["--param-null", "--go-on", "--clear", "--param-null", "--handed", "--text"],
        "{none:?}"
    );
}

#[test]
fn a_value_spelled_as_a_flag_is_the_flag_s_value() {
    // $1 the text `--rom`, $2 the number -5: the command runs, and refuses the file it cannot open.
    let out = run(&[
        "read",
        "no-such.snail",
        "question.sql",
        "--out",
        "a.parquet",
        "--param",
        "--rom",
        "--param",
        "-5",
    ]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let refused = String::from_utf8(out.stderr).unwrap();
    assert!(!refused.contains("is no flag"), "{refused}");
    assert!(!refused.contains("usage:"), "{refused}");
}

#[test]
fn each_command_taking_a_release_names_16_to_19() {
    for c in ["write", "functions", "types", "operators", "opclasses"] {
        let help = printed(&run(&[c, "--help"]));
        assert!(help.contains("[--release <16..19>]"), "{c}: {help}");
    }
    let help = printed(&run(&["--help"]));
    assert_eq!(help.matches("[--release <16..19>]").count(), 5, "{help}");
    assert!(!help.contains("14") && !help.contains("15"), "{help}");
}
