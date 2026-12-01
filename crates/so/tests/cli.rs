#![allow(clippy::unwrap_used)]

mod common;

use common::Env;
use predicates::prelude::*;

#[test]
fn version_prints_name_and_version() {
    let expected = format!("so {}", env!("CARGO_PKG_VERSION"));
    let e = Env::new();
    e.cmd()
        .arg("--version")
        .assert()
        .success()
        .stdout(predicate::str::contains(expected));
}

#[test]
fn legacy_alias_matches_version_and_is_silent_when_stderr_piped() {
    let so_out = std::process::Command::new(env!("CARGO_BIN_EXE_so"))
        .arg("--version")
        .output()
        .unwrap();
    let legacy_out = std::process::Command::new(env!("CARGO_BIN_EXE_superorchestrator"))
        .arg("--version")
        .output()
        .unwrap();
    assert!(so_out.status.success());
    assert!(legacy_out.status.success());
    assert_eq!(so_out.stdout, legacy_out.stdout);
    assert!(
        legacy_out.stderr.is_empty(),
        "expected no deprecation warning on piped stderr, got: {}",
        String::from_utf8_lossy(&legacy_out.stderr)
    );
}

#[test]
fn help_prints_about_text() {
    let e = Env::new();
    e.cmd()
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Delegate coding work across harnesses and accounts",
        ));
}
