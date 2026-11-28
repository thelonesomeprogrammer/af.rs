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
