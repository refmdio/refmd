//! Offline developer tooling for authoring, packing, and inspecting RefMD
//! WebAssembly plugins in any language (Rust, Go, TypeScript, AssemblyScript,
//! Zig, C/C++, and MoonBit).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use clap::{Subcommand, ValueEnum};
use refmd_plugins::manifest::Manifest;
use refmd_plugins::pack::{PackInput, inspect_module, pack_module};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha384};

use crate::commands::Report;
use crate::error::CliError;

const MANIFEST_SCHEMA: &str = include_str!("../../../docs/plugins/manifest.schema.json");
const EXAMPLE_RUST_CARGO: &str = include_str!("../../../examples/plugins/rust/Cargo.toml");
const EXAMPLE_RUST_LIB: &str = include_str!("../../../examples/plugins/rust/src/lib.rs");
const EXAMPLE_GO_MOD: &str = include_str!("../../../examples/plugins/go/go.mod");
const EXAMPLE_GO_MAIN: &str = include_str!("../../../examples/plugins/go/main.go");
const EXAMPLE_GO_PACK: &str = include_str!("../../../examples/plugins/go/cmd/pack/main.go");
const EXAMPLE_GO_README: &str = include_str!("../../../examples/plugins/go/README.md");
const EXAMPLE_TS_PACKAGE: &str = include_str!("../../../examples/plugins/ts/package.json");
const EXAMPLE_TS_CONFIG: &str = include_str!("../../../examples/plugins/ts/tsconfig.json");
const EXAMPLE_TS_INDEX: &str = include_str!("../../../examples/plugins/ts/src/index.ts");
const EXAMPLE_TS_README: &str = include_str!("../../../examples/plugins/ts/README.md");
const EXAMPLE_AS_PACKAGE: &str = include_str!("../../../examples/plugins/as/package.json");
const EXAMPLE_AS_CONFIG: &str = include_str!("../../../examples/plugins/as/asconfig.json");
const EXAMPLE_AS_INDEX: &str = include_str!("../../../examples/plugins/as/assembly/index.ts");
const EXAMPLE_ZIG_MAIN: &str = include_str!("../../../examples/plugins/zig/src/main.zig");
const EXAMPLE_ZIG_MAKEFILE: &str = include_str!("../../../examples/plugins/zig/Makefile");
const EXAMPLE_C_PLUGIN: &str = include_str!("../../../examples/plugins/c/src/plugin.c");
const EXAMPLE_C_MAKEFILE: &str = include_str!("../../../examples/plugins/c/Makefile");
const EXAMPLE_MOONBIT_MOD: &str = include_str!("../../../examples/plugins/moonbit/moon.mod.json");
const EXAMPLE_MOONBIT_PKG: &str =
    include_str!("../../../examples/plugins/moonbit/src/moon.pkg.json");
const EXAMPLE_MOONBIT_LIB: &str = include_str!("../../../examples/plugins/moonbit/src/lib.mbt");
const EXAMPLE_MOONBIT_MAKEFILE: &str = include_str!("../../../examples/plugins/moonbit/Makefile");

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum PluginLanguage {
    Rust,
    Go,
    Ts,
    #[value(name = "as", alias = "assemblyscript")]
    AssemblyScript,
    Zig,
    #[value(alias = "cpp")]
    C,
    #[value(name = "moonbit", alias = "mbt")]
    MoonBit,
}

#[derive(Subcommand)]
pub enum PluginCommand {
    /// Scaffolds a starter RefMD plugin project (Rust, Go, TypeScript, AssemblyScript, Zig, C/C++, or MoonBit).
    Init {
        /// Directory to create the starter plugin in.
        dir: PathBuf,
        /// Implementation language.
        #[arg(long, value_enum, default_value_t = PluginLanguage::Ts)]
        lang: PluginLanguage,
        /// Reverse-domain plugin identifier (e.g. `com.example.hello`).
        #[arg(long)]
        id: Option<String>,
        /// Human-readable plugin name.
        #[arg(long)]
        name: Option<String>,
    },
    /// Embeds `manifest.json`, templates, styles, locales, and optional script into any `.wasm` module.
    Pack {
        /// Input WebAssembly core module (`.wasm`).
        wasm: PathBuf,
        /// Path to `manifest.json`.
        #[arg(long, default_value = "manifest.json")]
        manifest: PathBuf,
        /// Optional directory of HTML templates (`*.html`).
        #[arg(long)]
        templates_dir: Option<PathBuf>,
        /// Optional CSS stylesheet file.
        #[arg(long)]
        style: Option<PathBuf>,
        /// Optional directory of locale catalogs (`<lang>.json`).
        #[arg(long)]
        locales_dir: Option<PathBuf>,
        /// Optional UTF-8 script source embedded into `refmd-script` (e.g. bundled JS for `refmd-js-runtime.wasm`).
        #[arg(long)]
        script: Option<PathBuf>,
        /// Output `.wasm` path for the packed plugin.
        #[arg(short, long)]
        output: PathBuf,
    },
    /// Validates and prints metadata, capabilities, and imports of a packed `.wasm` plugin.
    Inspect {
        /// Path to the `.wasm` plugin file.
        wasm: PathBuf,
    },
    /// Prints the JSON Schema for `manifest.json`.
    Schema,
}

pub fn run(command: PluginCommand) -> Result<Report, CliError> {
    match command {
        PluginCommand::Init {
            dir,
            lang,
            id,
            name,
        } => init_plugin(&dir, lang, id, name),
        PluginCommand::Pack {
            wasm,
            manifest,
            templates_dir,
            style,
            locales_dir,
            script,
            output,
        } => pack_plugin(
            &wasm,
            &manifest,
            templates_dir.as_deref(),
            style.as_deref(),
            locales_dir.as_deref(),
            script.as_deref(),
            &output,
        ),
        PluginCommand::Inspect { wasm } => inspect_plugin(&wasm),
        PluginCommand::Schema => Ok(Report {
            text: MANIFEST_SCHEMA.to_owned(),
            json: serde_json::from_str(MANIFEST_SCHEMA).unwrap_or(Value::Null),
            ..Report::default()
        }),
    }
}

fn pack_plugin(
    wasm_path: &Path,
    manifest_path: &Path,
    templates_dir: Option<&Path>,
    style_path: Option<&Path>,
    locales_dir: Option<&Path>,
    script_path: Option<&Path>,
    output_path: &Path,
) -> Result<Report, CliError> {
    let wasm = fs::read(wasm_path)
        .map_err(|e| CliError::failure(format!("could not read {}: {e}", wasm_path.display())))?;
    let manifest_json = fs::read_to_string(manifest_path).map_err(|e| {
        CliError::failure(format!("could not read {}: {e}", manifest_path.display()))
    })?;

    let mut templates = BTreeMap::new();
    if let Some(dir) = templates_dir {
        for entry in fs::read_dir(dir)
            .map_err(|e| CliError::failure(format!("could not read {}: {e}", dir.display())))?
        {
            let entry = entry.map_err(|e| CliError::failure(e.to_string()))?;
            let path = entry.path();
            if path.is_file()
                && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
            {
                let content = fs::read_to_string(&path).map_err(|e| {
                    CliError::failure(format!("could not read {}: {e}", path.display()))
                })?;
                templates.insert(stem.to_owned(), content);
            }
        }
    }

    let style =
        match style_path {
            Some(path) => Some(fs::read_to_string(path).map_err(|e| {
                CliError::failure(format!("could not read {}: {e}", path.display()))
            })?),
            None => None,
        };

    let mut locales = BTreeMap::new();
    if let Some(dir) = locales_dir {
        for entry in fs::read_dir(dir)
            .map_err(|e| CliError::failure(format!("could not read {}: {e}", dir.display())))?
        {
            let entry = entry.map_err(|e| CliError::failure(e.to_string()))?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json")
                && let Some(lang) = path.file_stem().and_then(|s| s.to_str())
            {
                let raw = fs::read_to_string(&path).map_err(|e| {
                    CliError::failure(format!("could not read {}: {e}", path.display()))
                })?;
                let parsed: Value = serde_json::from_str(&raw).map_err(|e| {
                    CliError::usage(format!("invalid JSON in {}: {e}", path.display()))
                })?;
                locales.insert(lang.to_owned(), parsed);
            }
        }
    }

    let script =
        match script_path {
            Some(path) => Some(fs::read_to_string(path).map_err(|e| {
                CliError::failure(format!("could not read {}: {e}", path.display()))
            })?),
            None => None,
        };

    let packed = pack_module(
        &wasm,
        &PackInput {
            manifest_json,
            templates,
            style,
            locales,
            script,
        },
    )
    .map_err(|e| CliError::usage(e.to_string()))?;

    if let Some(parent) = output_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| CliError::failure(e.to_string()))?;
    }
    fs::write(output_path, &packed).map_err(|e| {
        CliError::failure(format!("could not write {}: {e}", output_path.display()))
    })?;

    let sha384 = hex(&Sha384::digest(&packed));
    let manifest = Manifest::from_module(&packed).map_err(|e| CliError::usage(e.to_string()))?;
    Ok(Report {
        text: format!(
            "Packed {} ({}) -> {} ({} bytes, sha384:{})",
            manifest.id,
            manifest.version,
            output_path.display(),
            packed.len(),
            sha384
        ),
        json: json!({
            "id": manifest.id,
            "version": manifest.version,
            "output": output_path,
            "bytes": packed.len(),
            "sha384": sha384,
        }),
        ..Report::default()
    })
}

fn inspect_plugin(wasm_path: &Path) -> Result<Report, CliError> {
    let bytes = fs::read(wasm_path)
        .map_err(|e| CliError::usage(format!("could not read {}: {e}", wasm_path.display())))?;
    let manifest = Manifest::from_module(&bytes).map_err(|e| CliError::usage(e.to_string()))?;
    let sha384 = hex(&Sha384::digest(&bytes));

    let inspection = inspect_module(&bytes).map_err(|e| CliError::usage(e.to_string()))?;
    let uses_wasi = inspection.uses_micro_wasi;
    let has_reactor_init = inspection.has_reactor_initialize;
    let has_script = inspection.has_script;
    let import_list = inspection.import_modules;
    let caps: Vec<String> = manifest
        .capabilities
        .iter()
        .cloned()
        .map(String::from)
        .collect();

    let text = format!(
        "Plugin: {} ({})\nVersion: {}\nPublisher: {}\nSize: {} bytes\nSHA-384: {}\nMicro-WASI: {} (reactor _initialize: {})\nEmbedded Script: {}\nImports: {}\nCapabilities: {}\nTemplates: {}\nLocales: {}",
        manifest.id,
        manifest.name,
        manifest.version,
        manifest.publisher,
        bytes.len(),
        sha384,
        if uses_wasi { "yes" } else { "no" },
        if has_reactor_init { "yes" } else { "no" },
        if has_script { "yes" } else { "no" },
        if import_list.is_empty() {
            "(none)".to_owned()
        } else {
            import_list.join(", ")
        },
        if caps.is_empty() {
            "(none)".to_owned()
        } else {
            caps.join(", ")
        },
        manifest.templates.len(),
        manifest.messages.len(),
    );

    Ok(Report {
        text,
        json: json!({
            "id": manifest.id,
            "name": manifest.name,
            "version": manifest.version,
            "publisher": manifest.publisher,
            "bytes": bytes.len(),
            "sha384": sha384,
            "micro_wasi": uses_wasi,
            "reactor_initialize": has_reactor_init,
            "has_script": has_script,
            "imports": import_list,
            "capabilities": caps,
            "templates": manifest.templates.keys().collect::<Vec<_>>(),
            "locales": manifest.messages.keys().collect::<Vec<_>>(),
        }),
        ..Report::default()
    })
}

fn init_plugin(
    dir: &Path,
    lang: PluginLanguage,
    id: Option<String>,
    name: Option<String>,
) -> Result<Report, CliError> {
    if dir.exists()
        && fs::read_dir(dir)
            .map_err(|e| CliError::usage(e.to_string()))?
            .next()
            .is_some()
    {
        return Err(CliError::usage(format!(
            "{} already exists and is not empty",
            dir.display()
        )));
    }
    let folder = dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("my-plugin");
    let slug: String = folder
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .to_owned();
    let slug = if slug.is_empty() {
        "my-plugin".to_owned()
    } else {
        slug
    };
    let id = id.unwrap_or_else(|| format!("com.example.{slug}"));
    let name = name.unwrap_or_else(|| folder.to_owned());

    fs::create_dir_all(dir.join("locales")).map_err(|e| CliError::usage(e.to_string()))?;

    let manifest = serde_json::to_string_pretty(&json!({
        "$schema": "https://app.refmd.io/schemas/plugin-manifest-v1.json",
        "id": id,
        "name": "$manifest.name",
        "version": "0.1.0",
        "publisher": "Example",
        "description": "$manifest.description",
        "format": 1,
        "capabilities": ["notifications"],
        "contributes": {
            "commands": [
                { "id": "hello", "title": "$command.hello", "scope": "global" }
            ]
        }
    }))
    .unwrap();
    fs::write(dir.join("manifest.json"), format!("{manifest}\n"))
        .map_err(|e| CliError::usage(e.to_string()))?;
    fs::write(
        dir.join("locales/en.json"),
        serde_json::to_string_pretty(&json!({
            "manifest.name": name,
            "manifest.description": format!("{name} plugin for RefMD"),
            "command.hello": format!("Run {name}"),
        }))
        .unwrap()
            + "\n",
    )
    .map_err(|e| CliError::usage(e.to_string()))?;
    fs::write(
        dir.join("locales/ja.json"),
        serde_json::to_string_pretty(&json!({
            "manifest.name": name,
            "manifest.description": format!("RefMD 用 {name} プラグイン"),
            "command.hello": format!("{name} を実行"),
        }))
        .unwrap()
            + "\n",
    )
    .map_err(|e| CliError::usage(e.to_string()))?;

    let next_steps = match lang {
        PluginLanguage::Rust => {
            scaffold_rust(dir, &slug)?;
            "cargo build --target wasm32-wasip1 --release"
        }
        PluginLanguage::Go => {
            scaffold_go(dir, &slug)?;
            "go mod tidy && go generate ./..."
        }
        PluginLanguage::Ts => {
            scaffold_ts(dir, &slug)?;
            "npm install && npm run build"
        }
        PluginLanguage::AssemblyScript => {
            scaffold_assemblyscript(dir, &slug)?;
            "npm install && npm run build"
        }
        PluginLanguage::Zig => {
            scaffold_zig(dir, &slug)?;
            "make"
        }
        PluginLanguage::C => {
            scaffold_c(dir, &slug)?;
            "make"
        }
        PluginLanguage::MoonBit => {
            scaffold_moonbit(dir, &slug)?;
            "make"
        }
    };

    Ok(Report {
        text: format!(
            "Created {:?} RefMD plugin `{id}` in {}\nNext step:\n  cd {} && {next_steps}",
            lang,
            dir.display(),
            dir.display()
        ),
        json: json!({
            "id": id,
            "name": name,
            "dir": dir,
            "language": format!("{lang:?}").to_ascii_lowercase(),
            "next_step": next_steps,
        }),
        ..Report::default()
    })
}

fn write_file(path: &Path, content: &str) -> Result<(), CliError> {
    fs::write(path, content).map_err(|e| CliError::usage(e.to_string()))
}

fn scaffold_rust(dir: &Path, slug: &str) -> Result<(), CliError> {
    fs::create_dir_all(dir.join("src")).map_err(|e| CliError::usage(e.to_string()))?;
    let crate_name = slug.replace('-', "_");
    write_file(
        &dir.join("Cargo.toml"),
        &EXAMPLE_RUST_CARGO.replace("name = \"rust\"", &format!("name = \"{crate_name}\"")),
    )?;
    write_file(&dir.join("src/lib.rs"), EXAMPLE_RUST_LIB)
}

fn scaffold_go(dir: &Path, slug: &str) -> Result<(), CliError> {
    fs::create_dir_all(dir.join("cmd/pack")).map_err(|e| CliError::usage(e.to_string()))?;
    write_file(
        &dir.join("go.mod"),
        &EXAMPLE_GO_MOD.replace("example.com/go", &format!("example.com/{slug}")),
    )?;
    write_file(
        &dir.join("main.go"),
        &EXAMPLE_GO_MAIN.replace("dist/go.wasm", &format!("dist/{slug}.wasm")),
    )?;
    write_file(
        &dir.join("cmd/pack/main.go"),
        &EXAMPLE_GO_PACK.replace("dist/go.wasm", &format!("dist/{slug}.wasm")),
    )?;
    write_file(
        &dir.join("README.md"),
        &EXAMPLE_GO_README
            .replace("# go ", &format!("# {slug} "))
            .replace("dist/go.wasm", &format!("dist/{slug}.wasm")),
    )
}

fn scaffold_ts(dir: &Path, slug: &str) -> Result<(), CliError> {
    fs::create_dir_all(dir.join("src")).map_err(|e| CliError::usage(e.to_string()))?;
    write_file(
        &dir.join("package.json"),
        &EXAMPLE_TS_PACKAGE
            .replace("\"name\": \"ts\"", &format!("\"name\": \"{slug}\""))
            .replace("dist/ts.wasm", &format!("dist/{slug}.wasm")),
    )?;
    write_file(&dir.join("tsconfig.json"), EXAMPLE_TS_CONFIG)?;
    write_file(&dir.join("src/index.ts"), EXAMPLE_TS_INDEX)?;
    write_file(
        &dir.join("README.md"),
        &EXAMPLE_TS_README.replace("dist/ts.wasm", &format!("dist/{slug}.wasm")),
    )
}

fn scaffold_assemblyscript(dir: &Path, slug: &str) -> Result<(), CliError> {
    fs::create_dir_all(dir.join("assembly")).map_err(|e| CliError::usage(e.to_string()))?;
    write_file(
        &dir.join("package.json"),
        &EXAMPLE_AS_PACKAGE
            .replace("\"name\": \"as\"", &format!("\"name\": \"{slug}\""))
            .replace("dist/as.wasm", &format!("dist/{slug}.wasm")),
    )?;
    write_file(&dir.join("asconfig.json"), EXAMPLE_AS_CONFIG)?;
    write_file(&dir.join("assembly/index.ts"), EXAMPLE_AS_INDEX)
}

fn scaffold_zig(dir: &Path, slug: &str) -> Result<(), CliError> {
    fs::create_dir_all(dir.join("src")).map_err(|e| CliError::usage(e.to_string()))?;
    write_file(&dir.join("src/main.zig"), EXAMPLE_ZIG_MAIN)?;
    write_file(
        &dir.join("Makefile"),
        &EXAMPLE_ZIG_MAKEFILE.replace("dist/zig.wasm", &format!("dist/{slug}.wasm")),
    )
}

fn scaffold_c(dir: &Path, slug: &str) -> Result<(), CliError> {
    fs::create_dir_all(dir.join("src")).map_err(|e| CliError::usage(e.to_string()))?;
    write_file(&dir.join("src/plugin.c"), EXAMPLE_C_PLUGIN)?;
    write_file(
        &dir.join("Makefile"),
        &EXAMPLE_C_MAKEFILE.replace("dist/c.wasm", &format!("dist/{slug}.wasm")),
    )
}

fn scaffold_moonbit(dir: &Path, slug: &str) -> Result<(), CliError> {
    fs::create_dir_all(dir.join("src")).map_err(|e| CliError::usage(e.to_string()))?;
    let pkg_name = slug.replace('-', "_");
    write_file(
        &dir.join("moon.mod.json"),
        &EXAMPLE_MOONBIT_MOD.replace("example/moonbit", &format!("example/{pkg_name}")),
    )?;
    write_file(&dir.join("src/moon.pkg.json"), EXAMPLE_MOONBIT_PKG)?;
    write_file(&dir.join("src/lib.mbt"), EXAMPLE_MOONBIT_LIB)?;
    write_file(
        &dir.join("Makefile"),
        &EXAMPLE_MOONBIT_MAKEFILE
            .replace("dist/moonbit.wasm", &format!("dist/{slug}.wasm"))
            .replace("build/moonbit.wasm", &format!("build/{pkg_name}.wasm")),
    )
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaffolds_all_language_starters_and_prints_valid_schema() {
        let tmp = tempfile::tempdir().unwrap();
        for (lang, expected_file) in [
            (PluginLanguage::Rust, "src/lib.rs"),
            (PluginLanguage::Go, "main.go"),
            (PluginLanguage::Ts, "src/index.ts"),
            (PluginLanguage::AssemblyScript, "assembly/index.ts"),
            (PluginLanguage::Zig, "src/main.zig"),
            (PluginLanguage::C, "src/plugin.c"),
            (PluginLanguage::MoonBit, "src/lib.mbt"),
        ] {
            let dir = tmp.path().join(format!("{lang:?}").to_ascii_lowercase());
            let report = run(PluginCommand::Init {
                dir: dir.clone(),
                lang,
                id: Some("com.example.demo".into()),
                name: Some("Demo".into()),
            })
            .expect("init");
            assert!(dir.join("manifest.json").is_file());
            assert!(dir.join("locales/en.json").is_file());
            assert!(dir.join("locales/ja.json").is_file());
            assert!(dir.join(expected_file).is_file());
            assert_eq!(report.json["id"], "com.example.demo");
        }

        let schema = run(PluginCommand::Schema).expect("schema");
        assert_eq!(schema.json["title"], "RefMD Plugin Manifest");
    }

    #[test]
    fn packs_and_inspects_minimal_wasm_module_with_script() {
        let tmp = tempfile::tempdir().unwrap();
        // Minimal valid core wasm module (magic + version only — sufficient for
        // custom section packing & manifest validation).
        let bare_wasm = b"\0asm\x01\x00\x00\x00";
        let raw_path = tmp.path().join("raw.wasm");
        let manifest_path = tmp.path().join("manifest.json");
        let script_path = tmp.path().join("bundle.js");
        let out_path = tmp.path().join("demo.wasm");
        fs::write(&raw_path, bare_wasm).unwrap();
        fs::write(&script_path, "globalThis.__refmd_handle = () => null;").unwrap();
        fs::write(
            &manifest_path,
            json!({
                "id": "com.example.packed",
                "name": "Packed",
                "version": "1.2.3",
                "publisher": "Example",
                "description": "Packed by CLI",
                "format": 1
            })
            .to_string(),
        )
        .unwrap();

        let pack_report = run(PluginCommand::Pack {
            wasm: raw_path,
            manifest: manifest_path,
            templates_dir: None,
            style: None,
            locales_dir: None,
            script: Some(script_path),
            output: out_path.clone(),
        })
        .expect("pack");
        assert_eq!(pack_report.json["id"], "com.example.packed");
        assert_eq!(pack_report.json["version"], "1.2.3");

        let inspect_report = run(PluginCommand::Inspect { wasm: out_path }).expect("inspect");
        assert_eq!(inspect_report.json["id"], "com.example.packed");
        assert_eq!(inspect_report.json["micro_wasi"], false);
        assert_eq!(inspect_report.json["has_script"], true);
    }
}
