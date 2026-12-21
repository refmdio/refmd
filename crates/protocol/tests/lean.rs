//! Extracts the pure security-invariant and codec models from this crate with
//! hax (`charon` + `aeneas`) and machine-checks every proof in `lean/` with
//! Lean 4 (`lake build`) (technology, section 6.2).
//!
//! Every run extracts fresh Lean 4 definitions directly from the live Rust
//! sources into a cacheable build directory (default `target/hax-lean/invariants`)
//! so `.lake` dependencies are reused across runs while stale extraction or
//! proof files are always wiped first. The test fails if any proof uses
//! `sorry`, `admit`, or custom `axiom` declarations, or if `lake build` fails.
//!
//! The full extraction + Lean check needs hax and Lean 4 (`elan`/`lake`), so it
//! is ignored by default:
//!
//! ```text
//! cargo test -p refmd-protocol --test lean -- --ignored
//! ```
//!
//! Environment: `REFMD_HAX` (default `cargo-hax` on `PATH`), `REFMD_LAKE`
//! (default `lake` on `PATH`), and `REFMD_LEAN_DIR` (default
//! `<workspace>/target/hax-lean/invariants`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn workspace_root() -> PathBuf {
    std::env::var_os("REFMD_WORKSPACE_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| crate_dir().join("../.."))
}

fn tool(variable: &str, default: &str) -> String {
    std::env::var(variable).unwrap_or_else(|_| default.to_owned())
}

/// A command without the variables that Cargo and rustup set for this test,
/// so that hax and Lake run with their own toolchains.
fn command(program: &str) -> Command {
    let mut command = Command::new(program);
    for (name, _) in std::env::vars_os() {
        let name = name.to_string_lossy();
        let set_by_cargo = (name.starts_with("CARGO") && name != "CARGO_HOME")
            || name.starts_with("RUSTC")
            || name == "RUSTUP_TOOLCHAIN"
            || name == "RUSTDOC"
            || name == "RUSTFLAGS";
        if set_by_cargo {
            command.env_remove(name.as_ref());
        }
    }
    command
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// Rewrites a file line by line: `edit` returns each line's replacement, or
/// `None` to drop it.
fn rewrite(path: &Path, edit: impl Fn(&str) -> Option<String>) {
    let text = fs::read_to_string(path).unwrap();
    let lines: Vec<String> = text.lines().filter_map(&edit).collect();
    fs::write(path, lines.join("\n") + "\n").unwrap();
}

/// Strips Lean 4 line comments (`-- ...`) and block comments (`/- ... -/`,
/// supporting nesting) so static checks only inspect executable proof text.
fn strip_lean_comments(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    let mut i = 0;
    let mut block_depth: usize = 0;
    while i < bytes.len() {
        if block_depth > 0 {
            if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'-' {
                block_depth += 1;
                i += 2;
            } else if i + 1 < bytes.len() && bytes[i] == b'-' && bytes[i + 1] == b'/' {
                block_depth -= 1;
                i += 2;
            } else {
                if bytes[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'-' {
            block_depth = 1;
            i += 2;
        } else if i + 1 < bytes.len() && bytes[i] == b'-' && bytes[i + 1] == b'-' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    out
}

/// Checks that a Lean 4 proof source contains no forbidden escape hatches
/// (`sorry`, `admit`, custom `axiom`, or `implemented_by`).
fn check_no_proof_escapes(name: &str, source: &str) -> Vec<String> {
    let stripped = strip_lean_comments(source);
    let mut problems = Vec::new();
    for (line_no, line) in stripped.lines().enumerate() {
        for token in line.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
            if matches!(token, "sorry" | "admit" | "axiom" | "implemented_by") {
                problems.push(format!(
                    "{name}:{}: forbidden Lean proof escape `{token}`",
                    line_no + 1
                ));
            }
        }
    }
    problems
}

/// Extracts `[scenario.invariants]` into `lean_dir`, preserving `.lake` and
/// `lake-manifest.json` while replacing all generated and verification `.lean`
/// files cleanly.
fn extract_into_lean_project(lean_dir: &Path) {
    let root = workspace_root();
    let work = std::env::temp_dir().join(format!("refmd-lean-{}", std::process::id()));
    let _ = fs::remove_dir_all(&work);
    let protocol = work.join("crates/protocol");
    fs::create_dir_all(&protocol).unwrap();
    for file in ["Cargo.toml", "Cargo.lock"] {
        fs::copy(root.join(file), work.join(file)).unwrap();
    }
    rewrite(&work.join("Cargo.toml"), |line| {
        if line.starts_with("rust-version = ") {
            None
        } else if line.starts_with("members = ") {
            Some(r#"members = ["crates/protocol"]"#.to_owned())
        } else {
            Some(line.to_owned())
        }
    });
    for file in ["Cargo.toml", "build.rs", "hax.toml"] {
        fs::copy(crate_dir().join(file), protocol.join(file)).unwrap();
    }
    copy_dir(&crate_dir().join("src"), &protocol.join("src"));
    rewrite(&protocol.join("Cargo.toml"), |line| {
        (line != "rust-version.workspace = true").then(|| line.to_owned())
    });

    let status = command(&tool("REFMD_HAX", "cargo-hax"))
        .args(["hax", "extract", "invariants"])
        .current_dir(&protocol)
        .status()
        .expect("cargo-hax runs; set REFMD_HAX or put cargo-hax on PATH");
    assert!(status.success(), "hax Lean extraction failed");

    let extracted = protocol.join("proofs/invariants/lean");
    fs::create_dir_all(lean_dir).unwrap();
    for file in ["lakefile.toml", "lean-toolchain", "Invariants.lean"] {
        fs::copy(extracted.join(file), lean_dir.join(file)).unwrap();
    }
    let inv_dst = lean_dir.join("Invariants");
    let _ = fs::remove_dir_all(&inv_dst);
    copy_dir(&extracted.join("Invariants"), &inv_dst);

    let verification_dst = inv_dst.join("Verification");
    let _ = fs::remove_dir_all(&verification_dst);
    copy_dir(&crate_dir().join("lean"), &verification_dst);

    let _ = fs::remove_dir_all(&work);
}

/// Extracts all `import Invariants.Verification.<Module>` names from
/// `ProofObligations.lean` (ignoring comments).
fn extract_imported_verification_modules(source: &str) -> Vec<String> {
    let stripped = strip_lean_comments(source);
    let prefix = "Invariants.Verification.";
    let mut modules = Vec::new();
    for line in stripped.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("import ") {
            let target = rest.trim();
            if let Some(module) = target.strip_prefix(prefix)
                && !module.is_empty()
            {
                modules.push(module.to_owned());
            }
        }
    }
    modules
}

/// Checks that every `.lean` proof module in `proof_dir` (except
/// `ProofObligations.lean`) is imported by `ProofObligations.lean`.
fn check_all_proof_modules_imported(proof_dir: &Path) -> Vec<String> {
    let root_path = proof_dir.join("ProofObligations.lean");
    let root_source = fs::read_to_string(&root_path)
        .expect("crates/protocol/lean/ProofObligations.lean must exist");
    let imported = extract_imported_verification_modules(&root_source);
    let mut missing = Vec::new();
    for entry in fs::read_dir(proof_dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|ext| ext == "lean") {
            let stem = path.file_stem().unwrap().to_string_lossy();
            if stem == "ProofObligations" {
                continue;
            }
            if !imported.iter().any(|m| m == stem.as_ref()) {
                missing.push(format!(
                    "ProofObligations.lean does not import `Invariants.Verification.{stem}`"
                ));
            }
        }
    }
    missing.sort();
    missing
}

fn run_lake_build(lean_dir: &Path, timeout: Duration) -> Result<String, String> {
    let mut child = command(&tool("REFMD_LAKE", "lake"))
        .args(["build", "Invariants.Verification.ProofObligations"])
        .current_dir(lean_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("lake does not run ({error}); set REFMD_LAKE"))?;
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let read = |mut pipe: Box<dyn std::io::Read + Send>| {
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = pipe.read_to_string(&mut text);
            text
        })
    };
    let (stdout, stderr) = (read(Box::new(stdout)), read(Box::new(stderr)));
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if started.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("lake build timed out after {timeout:?}"));
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    let stdout_text = stdout.join().unwrap();
    let stderr_text = stderr.join().unwrap();
    if status.success() {
        Ok(stdout_text + &stderr_text)
    } else {
        let stdout_tail: Vec<&str> = stdout_text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .rev()
            .take(60)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let stderr_tail: Vec<&str> = stderr_text
            .lines()
            .filter(|line| {
                let trimmed = line.trim();
                !trimmed.is_empty() && !trimmed.starts_with("Downloaded:")
            })
            .rev()
            .take(30)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let mut msg = String::new();
        if !stdout_tail.is_empty() {
            msg.push_str("--- lake stdout ---\n");
            msg.push_str(&stdout_tail.join("\n"));
        }
        if !stderr_tail.is_empty() {
            if !msg.is_empty() {
                msg.push('\n');
            }
            msg.push_str("--- lake stderr ---\n");
            msg.push_str(&stderr_tail.join("\n"));
        }
        Err(msg)
    }
}

#[test]
#[ignore = "needs hax and Lean 4"]
fn protocol_invariants_are_proved_in_lean() {
    let proof_dir = crate_dir().join("lean");
    let mut problems = Vec::new();
    let mut count = 0usize;
    for entry in fs::read_dir(&proof_dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|ext| ext == "lean") {
            count += 1;
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let source = fs::read_to_string(&path).unwrap();
            problems.extend(check_no_proof_escapes(&name, &source));
        }
    }
    assert!(count > 0, "no Lean 4 proof files found in lean/");
    assert!(problems.is_empty(), "{}", problems.join("\n"));

    let lean_dir = std::env::var_os("REFMD_LEAN_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_root().join("target/hax-lean/invariants"));
    extract_into_lean_project(&lean_dir);

    let timeout = Duration::from_secs(
        std::env::var("REFMD_LEAN_TIMEOUT")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(900),
    );
    let started = Instant::now();
    let output = run_lake_build(&lean_dir, timeout).unwrap_or_else(|error| {
        panic!("Lean 4 verification failed:\n{error}");
    });
    eprintln!("Lean 4 proofs checked ({:?})", started.elapsed());
    assert!(
        !output.contains("declaration uses 'sorry'"),
        "Lean 4 build reported `sorry` usage:\n{output}"
    );
}

#[test]
fn proof_sources_forbid_sorry_and_custom_axioms() {
    let proof_dir = crate_dir().join("lean");
    let mut problems = Vec::new();
    let mut count = 0usize;
    for entry in fs::read_dir(&proof_dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|ext| ext == "lean") {
            count += 1;
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let source = fs::read_to_string(&path).unwrap();
            problems.extend(check_no_proof_escapes(&name, &source));
        }
    }
    assert!(count > 0, "no Lean 4 proof files found in lean/");
    assert!(problems.is_empty(), "{}", problems.join("\n"));

    assert!(
        !check_no_proof_escapes("sample.lean", "theorem foo : True := sorry").is_empty(),
        "detector catches sorry"
    );
    assert!(
        check_no_proof_escapes(
            "sample.lean",
            "/- sorry -/\n-- axiom foo\ntheorem t : True := trivial"
        )
        .is_empty(),
        "detector ignores comments"
    );
}

#[test]
fn proof_obligations_imports_all_lean_modules() {
    let proof_dir = crate_dir().join("lean");
    let missing = check_all_proof_modules_imported(&proof_dir);
    assert!(
        missing.is_empty(),
        "Orphaned Lean 4 proof modules detected:\n{}",
        missing.join("\n")
    );
}
