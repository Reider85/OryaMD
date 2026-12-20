//! Smoke tests for the OryaMD CLI.

use assert_cmd::Command;
use predicates::str::contains;

#[test]
fn help_is_printed() {
    let bin = assert_cmd::cargo_bin!("oryamd");
    Command::new(bin)
        .arg("--help")
        .assert()
        .success()
        .stdout(contains("oryamd"));
}
