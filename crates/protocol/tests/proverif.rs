//! Extracts the protocol models from this crate with hax and checks every
//! analysis in `proverif/` with ProVerif (technology, section 6.2).
//!
//! Each analysis states its scenario in a line `(* SCENARIO: name *)` and its
//! expected verdicts, in query order, in a line `(* EXPECT: true false ... *)`.
//! ProVerif reports `true` when a property holds and `false` when it found an
//! attack trace; a reachability query written as `query event(E)` reports
//! `false` when E is reachable. The test fails on any verdict that differs, on
//! any query ProVerif cannot decide, and on an extraction that hax reports as
//! incomplete.
//!
//! The test needs hax and ProVerif, so it is ignored by default:
//!
//! ```text
//! cargo test -p refmd-protocol --test proverif -- --ignored
//! ```
//!
//! Environment: `REFMD_HAX` (default `cargo-hax` on `PATH`), `REFMD_PROVERIF`
//! (default `proverif` on `PATH`), `REFMD_PROVERIF_TIMEOUT` in seconds per
//! analysis (default 600), and `REFMD_PROVERIF_ONLY`, a comma-separated list
//! of analysis file names to check instead of all of them.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn tool(variable: &str, default: &str) -> String {
    std::env::var(variable).unwrap_or_else(|_| default.to_owned())
}

/// A command without the variables that Cargo and rustup set for this test,
/// so that hax builds with its own toolchain.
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

/// Extracts the models into `output/<scenario>/{lib,missingdecl}.pvl`.
///
/// hax builds with its own nightly toolchain, which is older than the
/// workspace's pinned release, so the crate is extracted from a copy outside
/// the repository whose manifests omit `rust-version`; nothing else changes.
fn extract(output: &Path) -> Vec<String> {
    let root = std::env::var_os("REFMD_WORKSPACE_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| crate_dir().join("../.."));
    let work = std::env::temp_dir().join(format!("refmd-proverif-{}", std::process::id()));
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
        .args(["hax", "extract", "protocol"])
        .current_dir(&protocol)
        .status()
        .expect("cargo-hax runs; set REFMD_HAX or put cargo-hax on PATH");
    assert!(status.success(), "hax extraction failed");

    let mut problems = Vec::new();
    let _ = fs::remove_dir_all(output);
    for scenario in fs::read_dir(protocol.join("proofs")).unwrap() {
        let scenario = scenario.unwrap();
        let name = scenario.file_name();
        let extracted = scenario.path().join("proverif/extraction");
        if !extracted.exists() {
            continue;
        }
        let target = output.join(&name);
        fs::create_dir_all(&target).unwrap();
        for file in ["lib.pvl", "missingdecl.pvl"] {
            fs::copy(extracted.join(file), target.join(file)).unwrap();
        }
        let lib = fs::read_to_string(target.join("lib.pvl")).unwrap();
        if lib.contains("INCOMPLETE MODEL") {
            problems.push(format!("incomplete extraction: {}", name.to_string_lossy()));
        }
    }
    let _ = fs::remove_dir_all(&work);
    problems
}

/// The symbols that `models.pvl` defines.
fn defined_symbols(models: &str) -> BTreeSet<String> {
    models
        .lines()
        .filter_map(|line| {
            let (keyword, rest) = line.split_once(' ')?;
            ["letfun", "fun", "const", "reduc"]
                .contains(&keyword)
                .then(|| {
                    rest.chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .collect::<String>()
                })
                .filter(|name| !name.is_empty())
        })
        .collect()
}

/// Removes from the abstract declarations hax emits the symbols that
/// `models.pvl` defines, and writes them as `missingdecl.model.pvl`.
fn write_model_declarations(scenario: &Path, defined: &BTreeSet<String>) {
    let declarations = fs::read_to_string(scenario.join("missingdecl.pvl")).unwrap();
    let kept: Vec<&str> = declarations
        .lines()
        .filter(|line| {
            let Some((keyword, rest)) = line.split_once(' ') else {
                return true;
            };
            if keyword != "fun" && keyword != "const" {
                return true;
            }
            let name: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            let follows = rest[name.len()..].chars().next();
            !(defined.contains(&name) && matches!(follows, Some('(' | ':' | ' ')))
        })
        .collect();
    fs::write(
        scenario.join("missingdecl.model.pvl"),
        kept.join("\n") + "\n",
    )
    .unwrap();
}

/// The value of a line `(* KEY: value *)`.
fn header(text: &str, key: &str) -> Option<String> {
    let prefix = format!("(* {key}: ");
    text.lines().find_map(|line| {
        line.strip_prefix(&prefix)?
            .strip_suffix(" *)")
            .map(|value| value.split_whitespace().collect::<Vec<_>>().join(" "))
    })
}

/// The verdicts of ProVerif's output, in query order. A failed injective
/// query is followed by `RESULT (but ...)`, the verdict of its non-injective
/// form, which is not a query of its own.
fn verdicts(output: &str) -> Vec<&'static str> {
    output
        .lines()
        .filter(|line| line.starts_with("RESULT") && !line.starts_with("RESULT (but "))
        .filter_map(|line| {
            if line.contains(" is true") {
                Some("true")
            } else if line.contains(" is false") {
                Some("false")
            } else if line.contains(" cannot be proved") {
                Some("unknown")
            } else {
                None
            }
        })
        .collect()
}

/// Runs ProVerif with a time limit and returns its output, or why it failed.
fn run_proverif(arguments: &[String], timeout: Duration) -> Result<String, String> {
    let mut child = command(&tool("REFMD_PROVERIF", "proverif"))
        .args(arguments)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("proverif does not run ({error}); set REFMD_PROVERIF"))?;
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
            return Err(format!("timed out after {timeout:?}"));
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let output = stdout.join().unwrap() + &stderr.join().unwrap();
    if status.success() {
        Ok(output)
    } else {
        let tail: Vec<&str> = output.lines().rev().take(20).collect();
        Err(tail.into_iter().rev().collect::<Vec<_>>().join("\n"))
    }
}

#[test]
#[ignore = "needs hax and ProVerif"]
fn protocol_models_satisfy_their_claims() {
    let models = crate_dir().join("proverif");
    let extraction =
        std::env::temp_dir().join(format!("refmd-proverif-extraction-{}", std::process::id()));
    let mut problems = extract(&extraction);

    let defined = defined_symbols(&fs::read_to_string(models.join("models.pvl")).unwrap());
    for scenario in fs::read_dir(&extraction).unwrap() {
        write_model_declarations(&scenario.unwrap().path(), &defined);
    }

    let only: Option<BTreeSet<String>> = std::env::var("REFMD_PROVERIF_ONLY")
        .ok()
        .map(|list| list.split(',').map(|name| name.trim().to_owned()).collect());
    let timeout = Duration::from_secs(
        std::env::var("REFMD_PROVERIF_TIMEOUT")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(600),
    );
    let mut analyses: Vec<PathBuf> = fs::read_dir(&models)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "pv"))
        .filter(|path| {
            only.as_ref().is_none_or(|only| {
                only.contains(path.file_name().unwrap().to_string_lossy().as_ref())
            })
        })
        .collect();
    analyses.sort();
    assert!(!analyses.is_empty(), "no analyses to check");

    let library = |path: PathBuf| path.to_string_lossy().into_owned();
    for analysis in &analyses {
        let name = analysis.file_name().unwrap().to_string_lossy().into_owned();
        let text = fs::read_to_string(analysis).unwrap();
        let (Some(scenario), Some(expected)) = (header(&text, "SCENARIO"), header(&text, "EXPECT"))
        else {
            problems.push(format!("{name}: missing SCENARIO or EXPECT line"));
            continue;
        };
        let scenario_dir = extraction.join(&scenario);
        let mut arguments = Vec::new();
        for lib in [
            library(models.join("lib/primitives")),
            library(models.join("lib/result")),
            library(models.join("lib/cryptolib")),
            library(models.join("models")),
            library(scenario_dir.join("missingdecl.model")),
            library(scenario_dir.join("lib")),
        ] {
            arguments.push("-lib".to_owned());
            arguments.push(lib);
        }
        arguments.push(analysis.to_string_lossy().into_owned());

        let started = Instant::now();
        match run_proverif(&arguments, timeout) {
            Ok(output) => {
                let got = verdicts(&output).join(" ");
                eprintln!("{name}: {got} ({:?})", started.elapsed());
                if got != expected {
                    problems.push(format!("{name}: expected {expected}, got {got}"));
                }
            }
            Err(error) => problems.push(format!("{name}: ProVerif failed:\n{error}")),
        }
    }
    let _ = fs::remove_dir_all(&extraction);
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn verdicts_skip_the_supplementary_line_of_injective_queries() {
    let output = "RESULT not event(E) is false.\n\
                  RESULT inj-event(A) ==> inj-event(B) is false.\n\
                  RESULT (but event(A) ==> event(B) is true.)\n\
                  RESULT event(C) ==> event(D) cannot be proved.\n";
    assert_eq!(verdicts(output), ["false", "false", "unknown"]);
    assert_eq!(
        header("(* EXPECT: true  false *)\n", "EXPECT").as_deref(),
        Some("true false")
    );
    let defined =
        defined_symbols("letfun crypto__sign(a) =\nfun refmd__labeled(bitstring): bitstring.\n");
    assert!(defined.contains("crypto__sign") && defined.contains("refmd__labeled"));
}
