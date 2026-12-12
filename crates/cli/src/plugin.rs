//! Offline developer tooling for authoring, packing, and inspecting RefMD
//! WebAssembly plugins in any language (Rust, Go, TypeScript, Zig, C, Lua).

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
const EXAMPLE_RUST_LIB: &str = include_str!("../../../examples/plugins/rust/src/lib.rs");
const EXAMPLE_GO_MAIN: &str = include_str!("../../../examples/plugins/go/main.go");
const EXAMPLE_GO_PACK: &str = include_str!("../../../examples/plugins/go/cmd/pack/main.go");
const EXAMPLE_TS_INDEX: &str = include_str!("../../../examples/plugins/ts/src/index.ts");
const EXAMPLE_AS_INDEX: &str = include_str!("../../../examples/plugins/as/assembly/index.ts");
const EXAMPLE_ZIG_MAIN: &str = include_str!("../../../examples/plugins/zig/src/main.zig");
const EXAMPLE_C_PLUGIN: &str = include_str!("../../../examples/plugins/c/src/plugin.c");
const EXAMPLE_PY_PLUGIN: &str = include_str!("../../../examples/plugins/py/src/plugin.py");
const EXAMPLE_MOONBIT_LIB: &str = include_str!("../../../examples/plugins/moonbit/src/lib.mbt");
const EXAMPLE_PYTHON_PACKER: &str = include_str!("../../../examples/plugins/zig/tools/pack.py");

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
    #[value(name = "py", alias = "python")]
    Python,
    #[value(name = "moonbit", alias = "mbt")]
    MoonBit,
}

#[derive(Subcommand)]
pub enum PluginCommand {
    /// Scaffolds a starter RefMD plugin project (Rust, Go, TypeScript, AssemblyScript, Zig, C/C++, Python, or MoonBit).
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
        /// Output `.wasm` path (defaults to overwriting `<wasm>` or `<stem>.refmd.wasm`).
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
        .map_err(|e| CliError::usage(format!("could not read {}: {e}", wasm_path.display())))?;
    let manifest_json = fs::read_to_string(manifest_path)
        .map_err(|e| CliError::usage(format!("could not read {}: {e}", manifest_path.display())))?;

    let mut templates = BTreeMap::new();
    if let Some(dir) = templates_dir {
        for entry in fs::read_dir(dir)
            .map_err(|e| CliError::usage(format!("could not read {}: {e}", dir.display())))?
        {
            let entry = entry.map_err(|e| CliError::usage(e.to_string()))?;
            let path = entry.path();
            if path.is_file()
                && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
            {
                let content = fs::read_to_string(&path).map_err(|e| {
                    CliError::usage(format!("could not read {}: {e}", path.display()))
                })?;
                templates.insert(stem.to_owned(), content);
            }
        }
    }

    let style = match style_path {
        Some(path) => Some(
            fs::read_to_string(path)
                .map_err(|e| CliError::usage(format!("could not read {}: {e}", path.display())))?,
        ),
        None => None,
    };

    let mut locales = BTreeMap::new();
    if let Some(dir) = locales_dir {
        for entry in fs::read_dir(dir)
            .map_err(|e| CliError::usage(format!("could not read {}: {e}", dir.display())))?
        {
            let entry = entry.map_err(|e| CliError::usage(e.to_string()))?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json")
                && let Some(lang) = path.file_stem().and_then(|s| s.to_str())
            {
                let raw = fs::read_to_string(&path).map_err(|e| {
                    CliError::usage(format!("could not read {}: {e}", path.display()))
                })?;
                let parsed: Value = serde_json::from_str(&raw).map_err(|e| {
                    CliError::usage(format!("invalid JSON in {}: {e}", path.display()))
                })?;
                locales.insert(lang.to_owned(), parsed);
            }
        }
    }

    let script = match script_path {
        Some(path) => Some(
            fs::read_to_string(path)
                .map_err(|e| CliError::usage(format!("could not read {}: {e}", path.display())))?,
        ),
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
        fs::create_dir_all(parent).map_err(|e| CliError::usage(e.to_string()))?;
    }
    fs::write(output_path, &packed)
        .map_err(|e| CliError::usage(format!("could not write {}: {e}", output_path.display())))?;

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
            "go generate ./..."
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
        PluginLanguage::Python => {
            scaffold_python(dir, &slug)?;
            "python3 tools/pack.py"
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

fn scaffold_rust(dir: &Path, slug: &str) -> Result<(), CliError> {
    fs::create_dir_all(dir.join("src")).map_err(|e| CliError::usage(e.to_string()))?;
    let crate_name = slug.replace('-', "_");
    fs::write(
        dir.join("Cargo.toml"),
        format!(
            r#"[package]
name = "{crate_name}"
version = "0.1.0"
edition = "2024"

[lib]
crate-type = ["cdylib"]

[dependencies]
# Switch to `refmd-plugin-sdk = "0.1"` once published to crates.io.
refmd-plugin-sdk = {{ git = "https://github.com/refmdio/refmd", package = "refmd-plugin-sdk" }}
serde_json = "1"
"#
        ),
    )
    .map_err(|e| CliError::usage(e.to_string()))?;
    fs::write(dir.join("src/lib.rs"), EXAMPLE_RUST_LIB)
        .map_err(|e| CliError::usage(e.to_string()))?;
    Ok(())
}

fn scaffold_go(dir: &Path, slug: &str) -> Result<(), CliError> {
    fs::create_dir_all(dir.join("cmd/pack")).map_err(|e| CliError::usage(e.to_string()))?;
    fs::write(
        dir.join("go.mod"),
        format!("module example.com/{slug}\n\ngo 1.24\n"),
    )
    .map_err(|e| CliError::usage(e.to_string()))?;
    fs::write(
        dir.join("main.go"),
        EXAMPLE_GO_MAIN.replace("dist/go.wasm", &format!("dist/{slug}.wasm")),
    )
    .map_err(|e| CliError::usage(e.to_string()))?;
    // Pure-Go zero-CLI custom section packer so Go authors need only `go generate ./...`.
    fs::write(dir.join("cmd/pack/main.go"), EXAMPLE_GO_PACK)
        .map_err(|e| CliError::usage(e.to_string()))?;
    fs::write(
        dir.join("README.md"),
        format!(
            r#"# {slug} (Go Micro-WASI RefMD Plugin)

## Build with standard Go (Go 1.24+, ~4.5 MB, full standard library)

```sh
go generate ./...
```

## Build with TinyGo (~150–300 KB, smaller binary)

If you want a much smaller `.wasm` for Web distribution and do not rely on heavy
reflection (`reflect`), build the same source with [TinyGo](https://tinygo.org/):

```sh
tinygo build -target=wasip1 -buildmode=c-shared -no-debug -o dist/raw.wasm .
go run ./cmd/pack -in dist/raw.wasm -out dist/{slug}.wasm
```

> Note: TinyGo's `encoding/json` covers common structs/maps; if you need full
> reflection or large standard-library packages, prefer standard Go `GOOS=wasip1`.
"#
        ),
    )
    .map_err(|e| CliError::usage(e.to_string()))?;
    Ok(())
}

fn scaffold_ts(dir: &Path, slug: &str) -> Result<(), CliError> {
    fs::create_dir_all(dir.join("src")).map_err(|e| CliError::usage(e.to_string()))?;
    fs::create_dir_all(dir.join("scripts")).map_err(|e| CliError::usage(e.to_string()))?;
    fs::write(
        dir.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": slug,
            "version": "0.1.0",
            "private": true,
            "type": "module",
            "scripts": {
                "build": "esbuild src/index.ts --bundle --format=iife --target=es2022 --outfile=dist/bundle.js && node scripts/pack.mjs"
            },
            "devDependencies": {
                "esbuild": "^0.25.0",
                "typescript": "^5.8.0"
            }
        }))
        .unwrap()
            + "\n",
    )
    .map_err(|e| CliError::usage(e.to_string()))?;
    fs::write(
        dir.join("tsconfig.json"),
        serde_json::to_string_pretty(&json!({
            "compilerOptions": {
                "target": "ES2022",
                "module": "ESNext",
                "moduleResolution": "Bundler",
                "strict": true,
                "noEmit": true
            },
            "include": ["src"]
        }))
        .unwrap()
            + "\n",
    )
    .map_err(|e| CliError::usage(e.to_string()))?;
    fs::write(dir.join("src/index.ts"), EXAMPLE_TS_INDEX)
        .map_err(|e| CliError::usage(e.to_string()))?;
    // Zero-CLI Node packer script that embeds `dist/bundle.js` into `refmd-script`
    // alongside `refmd-plugin`, `refmd-locales`, `refmd-style`, and `refmd-templates`.
    fs::write(
        dir.join("scripts/pack.mjs"),
        format!(
            r#"import fs from "node:fs";
import path from "node:path";

function encodeLEB128(value) {{
  const out = [];
  do {{
    let byte = value & 0x7f;
    value >>>= 7;
    if (value !== 0) byte |= 0x80;
    out.push(byte);
  }} while (value !== 0);
  return Buffer.from(out);
}}

function customSection(name, data) {{
  const nameBuf = Buffer.from(name, "utf8");
  const nameLen = encodeLEB128(nameBuf.length);
  const payloadLen = encodeLEB128(nameLen.length + nameBuf.length + data.length);
  return Buffer.concat([Buffer.from([0x00]), payloadLen, nameLen, nameBuf, data]);
}}

const runtimeCandidates = [
  process.env.REFMD_JS_RUNTIME,
  "runtime/refmd-js-runtime.wasm",
  "dist/raw.wasm",
].filter(Boolean);

const runtimePath = runtimeCandidates.find((p) => fs.existsSync(p));
if (!runtimePath) {{
  console.log(
    "Bundled JS at dist/bundle.js.\n" +
      "Place `refmd-js-runtime.wasm` at `runtime/refmd-js-runtime.wasm` (or set REFMD_JS_RUNTIME=/path/to/refmd_js_runtime.wasm),\n" +
      "then re-run `node scripts/pack.mjs` (or `refmd plugin pack <runtime.wasm> --script dist/bundle.js --locales-dir locales -o dist/{slug}.wasm`)."
  );
  process.exit(0);
}}

const parts = [fs.readFileSync(runtimePath)];
parts.push(customSection("refmd-plugin", fs.readFileSync("manifest.json")));
parts.push(customSection("refmd-script", fs.readFileSync("dist/bundle.js")));

if (fs.existsSync("locales")) {{
  const locales = {{}};
  for (const file of fs.readdirSync("locales")) {{
    if (file.endsWith(".json")) {{
      locales[file.slice(0, -5)] = JSON.parse(fs.readFileSync(path.join("locales", file), "utf8"));
    }}
  }}
  if (Object.keys(locales).length > 0) {{
    parts.push(customSection("refmd-locales", Buffer.from(JSON.stringify(locales), "utf8")));
  }}
}}

if (fs.existsSync("templates")) {{
  const templates = {{}};
  for (const file of fs.readdirSync("templates")) {{
    const full = path.join("templates", file);
    if (fs.statSync(full).isFile()) {{
      templates[path.parse(file).name] = fs.readFileSync(full, "utf8");
    }}
  }}
  if (Object.keys(templates).length > 0) {{
    parts.push(customSection("refmd-templates", Buffer.from(JSON.stringify(templates), "utf8")));
  }}
}}

if (fs.existsSync("style.css")) {{
  parts.push(customSection("refmd-style", fs.readFileSync("style.css")));
}}

const outPath = "dist/{slug}.wasm";
fs.writeFileSync(outPath, Buffer.concat(parts));
console.log(`Packed ${{outPath}} (${{fs.statSync(outPath).size}} bytes)`);
"#
        ),
    )
    .map_err(|e| CliError::usage(e.to_string()))?;
    fs::write(
        dir.join("README.md"),
        format!(
            r#"# {slug} (TypeScript RefMD Plugin)

This project bundles TypeScript with `esbuild` and embeds `dist/bundle.js` into
the `refmd-script` custom section of `refmd-js-runtime.wasm` (RefMD's sandboxed
Boa Micro-WASI JavaScript runtime).

## Build

1. Obtain `refmd-js-runtime.wasm` (from RefMD releases, or build it from the
   RefMD repository with `cargo build --manifest-path plugins/js-runtime/Cargo.toml --target wasm32-wasip1 --release`).
2. Save it as `runtime/refmd-js-runtime.wasm` (or set `REFMD_JS_RUNTIME`).
3. Run:

```sh
npm install
npm run build
```

Output: `dist/{slug}.wasm` (single self-contained plugin for Desktop & Web).
"#
        ),
    )
    .map_err(|e| CliError::usage(e.to_string()))?;
    Ok(())
}

fn scaffold_assemblyscript(dir: &Path, slug: &str) -> Result<(), CliError> {
    fs::create_dir_all(dir.join("assembly")).map_err(|e| CliError::usage(e.to_string()))?;
    fs::create_dir_all(dir.join("scripts")).map_err(|e| CliError::usage(e.to_string()))?;
    fs::write(
        dir.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": slug,
            "version": "0.1.0",
            "private": true,
            "type": "module",
            "scripts": {
                "build": "asc assembly/index.ts --config asconfig.json --target release && node scripts/pack.mjs"
            },
            "devDependencies": {
                "assemblyscript": "^0.27.32"
            }
        }))
        .unwrap()
            + "\n",
    )
    .map_err(|e| CliError::usage(e.to_string()))?;
    fs::write(
        dir.join("asconfig.json"),
        serde_json::to_string_pretty(&json!({
            "targets": {
                "release": {
                    "outFile": "dist/raw.wasm",
                    "optimizeLevel": 3,
                    "shrinkLevel": 2,
                    "converge": false,
                    "noAssert": true
                }
            },
            "options": {
                "runtime": "stub"
            }
        }))
        .unwrap()
            + "\n",
    )
    .map_err(|e| CliError::usage(e.to_string()))?;
    fs::write(dir.join("assembly/index.ts"), EXAMPLE_AS_INDEX)
        .map_err(|e| CliError::usage(e.to_string()))?;
    fs::write(
        dir.join("scripts/pack.mjs"),
        format!(
            r#"import fs from "node:fs";
import path from "node:path";

function encodeLEB128(value) {{
  const out = [];
  do {{
    let byte = value & 0x7f;
    value >>>= 7;
    if (value !== 0) byte |= 0x80;
    out.push(byte);
  }} while (value !== 0);
  return Buffer.from(out);
}}

function customSection(name, data) {{
  const nameBuf = Buffer.from(name, "utf8");
  const nameLen = encodeLEB128(nameBuf.length);
  const payloadLen = encodeLEB128(nameLen.length + nameBuf.length + data.length);
  return Buffer.concat([Buffer.from([0x00]), payloadLen, nameLen, nameBuf, data]);
}}

const parts = [fs.readFileSync("dist/raw.wasm")];
parts.push(customSection("refmd-plugin", fs.readFileSync("manifest.json")));

if (fs.existsSync("locales")) {{
  const locales = {{}};
  for (const file of fs.readdirSync("locales")) {{
    if (file.endsWith(".json")) {{
      locales[file.slice(0, -5)] = JSON.parse(fs.readFileSync(path.join("locales", file), "utf8"));
    }}
  }}
  if (Object.keys(locales).length > 0) {{
    parts.push(customSection("refmd-locales", Buffer.from(JSON.stringify(locales), "utf8")));
  }}
}}

if (fs.existsSync("style.css")) {{
  parts.push(customSection("refmd-style", fs.readFileSync("style.css")));
}}

const outPath = "dist/{slug}.wasm";
fs.writeFileSync(outPath, Buffer.concat(parts));
console.log(`Packed ${{outPath}} (${{fs.statSync(outPath).size}} bytes)`);
"#
        ),
    )
    .map_err(|e| CliError::usage(e.to_string()))?;
    Ok(())
}

fn scaffold_zig(dir: &Path, slug: &str) -> Result<(), CliError> {
    fs::create_dir_all(dir.join("src")).map_err(|e| CliError::usage(e.to_string()))?;
    fs::create_dir_all(dir.join("tools")).map_err(|e| CliError::usage(e.to_string()))?;
    fs::write(dir.join("src/main.zig"), EXAMPLE_ZIG_MAIN)
        .map_err(|e| CliError::usage(e.to_string()))?;
    fs::write(
        dir.join("Makefile"),
        format!(
            r#"ZIG ?= zig
PYTHON ?= python3
OUT ?= dist/{slug}.wasm

.PHONY: all clean

all: $(OUT)

dist/raw.wasm: src/main.zig
	mkdir -p dist
	$(ZIG) build-exe src/main.zig -target wasm32-wasi -fno-entry -rdynamic -O ReleaseSmall -femit-bin=dist/raw.wasm

$(OUT): dist/raw.wasm manifest.json
	$(PYTHON) tools/pack.py dist/raw.wasm $(OUT)

clean:
	rm -rf dist
"#
        ),
    )
    .map_err(|e| CliError::usage(e.to_string()))?;
    write_python_packer(&dir.join("tools/pack.py"))?;
    Ok(())
}

fn scaffold_c(dir: &Path, slug: &str) -> Result<(), CliError> {
    fs::create_dir_all(dir.join("src")).map_err(|e| CliError::usage(e.to_string()))?;
    fs::create_dir_all(dir.join("tools")).map_err(|e| CliError::usage(e.to_string()))?;
    fs::write(dir.join("src/plugin.c"), EXAMPLE_C_PLUGIN)
        .map_err(|e| CliError::usage(e.to_string()))?;
    fs::write(
        dir.join("Makefile"),
        format!(
            r#"# Works with either `zig cc` (bundled WASI libc) or wasi-sdk (`WASM_CC=/opt/wasi-sdk/bin/clang`).
WASM_CC ?= zig cc
PYTHON ?= python3
OUT ?= dist/{slug}.wasm
CFLAGS ?= --target=wasm32-wasi -mexec-model=reactor -Os

.PHONY: all clean

all: $(OUT)

dist/raw.wasm: src/plugin.c
	mkdir -p dist
	$(WASM_CC) $(CFLAGS) src/plugin.c -o dist/raw.wasm

$(OUT): dist/raw.wasm manifest.json
	$(PYTHON) tools/pack.py dist/raw.wasm $(OUT)

clean:
	rm -rf dist
"#
        ),
    )
    .map_err(|e| CliError::usage(e.to_string()))?;
    write_python_packer(&dir.join("tools/pack.py"))?;
    Ok(())
}

fn write_python_packer(path: &Path) -> Result<(), CliError> {
    fs::write(path, EXAMPLE_PYTHON_PACKER).map_err(|e| CliError::usage(e.to_string()))?;
    Ok(())
}

fn scaffold_python(dir: &Path, slug: &str) -> Result<(), CliError> {
    fs::create_dir_all(dir.join("src")).map_err(|e| CliError::usage(e.to_string()))?;
    fs::create_dir_all(dir.join("tools")).map_err(|e| CliError::usage(e.to_string()))?;
    fs::write(dir.join("src/plugin.py"), EXAMPLE_PY_PLUGIN)
        .map_err(|e| CliError::usage(e.to_string()))?;
    fs::write(
        dir.join("tools/pack.py"),
        format!(
            r#"#!/usr/bin/env python3
"""Zero-CLI RefMD Python plugin packer (embeds src/plugin.py into refmd-py-runtime.wasm)."""
import json
import os
import pathlib
import sys


def encode_leb128(value: int) -> bytes:
    out = bytearray()
    while True:
        byte = value & 0x7F
        value >>= 7
        if value:
            byte |= 0x80
        out.append(byte)
        if not value:
            break
    return bytes(out)


def custom_section(name: str, data: bytes) -> bytes:
    name_bytes = name.encode("utf-8")
    name_len = encode_leb128(len(name_bytes))
    payload_len = encode_leb128(len(name_len) + len(name_bytes) + len(data))
    return b"\x00" + payload_len + name_len + name_bytes + data


def main() -> None:
    candidates = [
        os.environ.get("REFMD_PY_RUNTIME"),
        "runtime/refmd-py-runtime.wasm",
        "dist/raw.wasm",
    ]
    runtime_path = next((pathlib.Path(p) for p in candidates if p and pathlib.Path(p).is_file()), None)
    if runtime_path is None:
        print(
            "Place `refmd-py-runtime.wasm` at `runtime/refmd-py-runtime.wasm` "
            "(or set REFMD_PY_RUNTIME=/path/to/refmd-py-runtime.wasm),\n"
            "then re-run `python3 tools/pack.py` "
            "(or `refmd plugin pack <runtime.wasm> --script src/plugin.py --locales-dir locales -o dist/{slug}.wasm`)."
        )
        sys.exit(0)

    parts = [runtime_path.read_bytes()]
    parts.append(custom_section("refmd-plugin", pathlib.Path("manifest.json").read_bytes()))
    parts.append(custom_section("refmd-script", pathlib.Path("src/plugin.py").read_bytes()))

    locales_dir = pathlib.Path("locales")
    if locales_dir.is_dir():
        locales = {{f.stem: json.loads(f.read_text("utf-8")) for f in sorted(locales_dir.glob("*.json"))}}
        if locales:
            parts.append(custom_section("refmd-locales", json.dumps(locales).encode("utf-8")))

    templates_dir = pathlib.Path("templates")
    if templates_dir.is_dir():
        templates = {{f.stem: f.read_text("utf-8") for f in sorted(templates_dir.iterdir()) if f.is_file()}}
        if templates:
            parts.append(custom_section("refmd-templates", json.dumps(templates).encode("utf-8")))

    style = pathlib.Path("style.css")
    if style.is_file():
        parts.append(custom_section("refmd-style", style.read_bytes()))

    out_path = pathlib.Path("dist/{slug}.wasm")
    out_path.parent.mkdir(parents=True, exist_ok=True)
    data = b"".join(parts)
    out_path.write_bytes(data)
    print(f"Packed {{out_path}} ({{len(data)}} bytes)")


if __name__ == "__main__":
    main()
"#
        ),
    )
    .map_err(|e| CliError::usage(e.to_string()))?;
    fs::write(
        dir.join("README.md"),
        format!(
            r#"# {slug} (Python RefMD Plugin)

This project embeds `src/plugin.py` into the `refmd-script` custom section of
`refmd-py-runtime.wasm` (RefMD's sandboxed RustPython Micro-WASI runtime).

## Build

1. Download `refmd-py-runtime.wasm` from RefMD GitHub Releases (or build it
   from the RefMD repository with
   `cargo build --manifest-path plugins/py-runtime/Cargo.toml --target wasm32-wasip1 --release`).
2. Save it at `runtime/refmd-py-runtime.wasm` (or set `REFMD_PY_RUNTIME`).
3. Run:

```sh
python3 tools/pack.py
```

Output: `dist/{slug}.wasm` (single self-contained plugin for Desktop & Web; pure Python only, no native C extensions).
"#
        ),
    )
    .map_err(|e| CliError::usage(e.to_string()))?;
    Ok(())
}

fn scaffold_moonbit(dir: &Path, slug: &str) -> Result<(), CliError> {
    fs::create_dir_all(dir.join("src")).map_err(|e| CliError::usage(e.to_string()))?;
    fs::create_dir_all(dir.join("tools")).map_err(|e| CliError::usage(e.to_string()))?;
    let pkg_name = slug.replace('-', "_");
    fs::write(
        dir.join("moon.mod.json"),
        serde_json::to_string_pretty(&json!({
            "name": format!("example/{pkg_name}"),
            "version": "0.1.0",
            "source": "src"
        }))
        .unwrap()
            + "\n",
    )
    .map_err(|e| CliError::usage(e.to_string()))?;
    fs::write(
        dir.join("src/moon.pkg.json"),
        serde_json::to_string_pretty(&json!({
            "link": {
                "wasm": {
                    "exports": ["refmd_alloc", "refmd_dealloc", "refmd_handle"],
                    "export-memory-name": "memory",
                    "heap-start-address": 65536
                }
            }
        }))
        .unwrap()
            + "\n",
    )
    .map_err(|e| CliError::usage(e.to_string()))?;
    fs::write(dir.join("src/lib.mbt"), EXAMPLE_MOONBIT_LIB)
        .map_err(|e| CliError::usage(e.to_string()))?;
    fs::write(
        dir.join("Makefile"),
        format!(
            r#"MOON ?= moon
PYTHON ?= python3
OUT ?= dist/{slug}.wasm
RAW ?= target/wasm/release/build/{pkg_name}.wasm

.PHONY: all clean

all: $(OUT)

$(RAW): src/lib.mbt src/moon.pkg.json
	$(MOON) build --target wasm --release

$(OUT): $(RAW) manifest.json
	$(PYTHON) tools/pack.py $(RAW) $(OUT)

clean:
	rm -rf dist target
"#
        ),
    )
    .map_err(|e| CliError::usage(e.to_string()))?;
    write_python_packer(&dir.join("tools/pack.py"))?;
    Ok(())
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
            (PluginLanguage::Python, "src/plugin.py"),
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
