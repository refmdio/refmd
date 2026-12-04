//! Runs the `refmd` binary for what does not need a server: status, errors,
//! JSON output, and exit statuses (docs/cli.md, section 5).

use std::process::{Command, Output};

fn refmd(directory: &std::path::Path, arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_refmd"))
        .args(arguments)
        .env("REFMD_DATA_DIR", directory)
        .env_remove("REFMD_SERVER")
        .output()
        .unwrap()
}

#[test]
fn reports_not_being_signed_in() {
    let directory = tempfile::tempdir().unwrap();
    let status = refmd(directory.path(), &["status"]);
    assert_eq!(status.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&status.stdout), "Not signed in\n");

    let json = refmd(directory.path(), &["--json", "status"]);
    assert_eq!(
        String::from_utf8_lossy(&json.stdout).trim(),
        r#"{"profiles":[]}"#
    );

    let cat = refmd(directory.path(), &["--json", "cat", "Notes/Plan"]);
    assert_eq!(cat.status.code(), Some(3));
    let error: serde_json::Value = serde_json::from_slice(&cat.stderr).unwrap();
    assert_eq!(error["error"]["kind"], "signed_out");
    assert!(cat.stdout.is_empty());
}

#[test]
fn rejects_invalid_arguments() {
    let directory = tempfile::tempdir().unwrap();
    assert_eq!(
        refmd(directory.path(), &["frobnicate"]).status.code(),
        Some(2)
    );
    let login = refmd(directory.path(), &["login", "--no-browser"]);
    assert_eq!(login.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&login.stderr).contains("--server"));
    let insecure = refmd(
        directory.path(),
        &["--server", "http://refmd.example", "login"],
    );
    assert_eq!(insecure.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&insecure.stderr).contains("https"));
}

#[test]
fn mcp_needs_a_sign_in_and_keeps_standard_output_clean() {
    let directory = tempfile::tempdir().unwrap();
    let mcp = refmd(directory.path(), &["mcp", "--read-only"]);
    assert_eq!(mcp.status.code(), Some(3));
    assert!(mcp.stdout.is_empty());
    assert!(String::from_utf8_lossy(&mcp.stderr).contains("refmd login"));
}
