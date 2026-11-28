//! End-to-end checks of the `afrs` binary.

use std::process::{Command, Output};

fn afrs(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_afrs"))
        .args(args)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        // Keep the host environment from leaking into the tests.
        .env_remove("AF_CONFIG")
        .env_remove("AF_INPUT")
        .env_remove("AF_OUTPUT")
        .env_remove("AF_ACTION")
        .output()
        .expect("run afrs")
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn check_config_valid() {
    let o = afrs(&["check-config", "-c", "tests/configs/valid.toml"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("config OK: 1 watch folder(s)"), "{out}");
    assert!(out.contains("action=test"), "{out}");
}

#[test]
fn check_config_invalid_lists_every_problem() {
    let o = afrs(&["check-config", "-c", "tests/configs/invalid.toml"]);
    assert!(!o.status.success());
    let e = stderr(&o);
    assert!(e.contains("input directory does not exist"), "{e}");
    assert!(e.contains("invalid `match` regex"), "{e}");
}

#[test]
fn check_config_unknown_action() {
    let o = afrs(&["check-config", "-c", "tests/configs/bad_action.toml"]);
    assert!(!o.status.success());
    let e = stderr(&o);
    assert!(
        e.contains("teleport") && e.contains("bad_action.toml"),
        "{e}"
    );
}

#[test]
fn check_config_missing_file() {
    let o = afrs(&["check-config", "-c", "tests/configs/nope.toml"]);
    assert!(!o.status.success());
    assert!(stderr(&o).contains("cannot read config file"));
}

#[test]
fn check_config_from_env_only() {
    let o = Command::new(env!("CARGO_BIN_EXE_afrs"))
        .arg("check-config")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env_remove("AF_CONFIG")
        .env("AF_INPUT", "tests/fixtures/inbox")
        .env("AF_OUTPUT", "target/env-library")
        .env("AF_KIND", "tv")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(String::from_utf8_lossy(&o.stdout).contains("kind=tv"));
}

#[test]
fn example_config_parses() {
    let text =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/af.toml")).unwrap();
    let cfg = afrs::config::Config::from_toml(&text).expect("examples/af.toml must stay valid");
    assert_eq!(cfg.watch.len(), 5);
    for w in &cfg.watch {
        if let Some(f) = &w.format {
            afrs::template::Template::parse(f).unwrap();
        }
    }
    // The commented-out formats in the example are the built-in defaults.
    for line in text
        .lines()
        .filter_map(|l| l.trim().strip_prefix("# format = "))
    {
        let f = line.trim_matches('"');
        afrs::template::Template::parse(f).unwrap();
        let defaults = [
            afrs::identify::TV_FORMAT,
            afrs::identify::MOVIE_FORMAT,
            afrs::identify::EBOOK_FORMAT,
            afrs::identify::AUDIOBOOK_FORMAT,
        ];
        assert!(
            defaults.contains(&f),
            "example format is not a default: {f}"
        );
    }
}
