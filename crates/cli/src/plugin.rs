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

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum PluginLanguage {
    Rust,
    Go,
    Ts,
}

#[derive(Subcommand)]
pub enum PluginCommand {
    /// Scaffolds a starter RefMD plugin project (Rust, Go `wasip1`, or TypeScript).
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
    /// Embeds `manifest.json`, templates, styles, and locales into any `.wasm` module.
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
            output,
        } => pack_plugin(
            &wasm,
            &manifest,
            templates_dir.as_deref(),
            style.as_deref(),
            locales_dir.as_deref(),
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

    let packed = pack_module(
        &wasm,
        &PackInput {
            manifest_json,
            templates,
            style,
            locales,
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
    let import_list = inspection.import_modules;
    let caps: Vec<String> = manifest
        .capabilities
        .iter()
        .cloned()
        .map(String::from)
        .collect();

    let text = format!(
        "Plugin: {} ({})\nVersion: {}\nPublisher: {}\nSize: {} bytes\nSHA-384: {}\nMicro-WASI: {} (reactor _initialize: {})\nImports: {}\nCapabilities: {}\nTemplates: {}\nLocales: {}",
        manifest.id,
        manifest.name,
        manifest.version,
        manifest.publisher,
        bytes.len(),
        sha384,
        if uses_wasi { "yes" } else { "no" },
        if has_reactor_init { "yes" } else { "no" },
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
        "$schema": "https://refmd.io/schemas/plugin-manifest-v1.json",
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
refmd-plugin-sdk = "0.1"
serde_json = "1"
"#
        ),
    )
    .map_err(|e| CliError::usage(e.to_string()))?;
    fs::write(
        dir.join("src/lib.rs"),
        r#"use refmd_plugin_sdk::{Error, Plugin, host};
use serde_json::{Value, json};

#[derive(Default)]
pub struct MyPlugin;

impl Plugin for MyPlugin {
    fn handle(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        match method {
            "plugin.activate" => {
                eprintln!("plugin activated (captured in RefMD diagnostic logs)");
                Ok(Value::Null)
            }
            "command.run" => {
                let cmd = params["command"].as_str().unwrap_or_default();
                host::notify(&format!("Hello from Rust plugin ({cmd})!"))?;
                Ok(json!({ "ok": true }))
            }
            _ => Err(Error::new("not_found", format!("unknown method: {method}"))),
        }
    }
}

refmd_plugin_sdk::manifest!(include_str!("../manifest.json"));
refmd_plugin_sdk::locales! {
    "en" => include_str!("../locales/en.json"),
    "ja" => include_str!("../locales/ja.json"),
}
refmd_plugin_sdk::plugin!(crate::MyPlugin);
"#,
    )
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
        format!(
            r#"//go:generate sh -c "GOOS=wasip1 GOARCH=wasm go build -buildmode=c-shared -o dist/raw.wasm . && go run ./cmd/pack -in dist/raw.wasm -out dist/{slug}.wasm"

package main

import (
	"encoding/json"
	"fmt"
	"os"
	"unsafe"
)

//go:wasmimport refmd call
func refmdCall(ptr uint32, length uint32) uint64

var allocations = map[uint32][]byte{{}}

//go:wasmexport refmd_alloc
func refmdAlloc(size uint32) uint32 {{
	buf := make([]byte, size)
	if size == 0 {{
		return 0
	}}
	ptr := uint32(uintptr(unsafe.Pointer(&buf[0])))
	allocations[ptr] = buf
	return ptr
}}

//go:wasmexport refmd_dealloc
func refmdDealloc(ptr uint32, _ uint32) {{
	delete(allocations, ptr)
}}

//go:wasmexport refmd_handle
func refmdHandle(ptr uint32, length uint32) uint64 {{
	reqBytes := unsafe.Slice((*byte)(unsafe.Pointer(uintptr(ptr))), length)
	var req struct {{
		Method string         `json:"method"`
		Params map[string]any `json:"params"`
	}}
	_ = json.Unmarshal(reqBytes, &req)
	resp := handle(req.Method, req.Params)
	out, _ := json.Marshal(resp)
	outPtr := refmdAlloc(uint32(len(out)))
	copy(allocations[outPtr], out)
	return (uint64(outPtr) << 32) | uint64(len(out))
}}

func hostCall(method string, params any) (map[string]any, error) {{
	raw, err := json.Marshal(map[string]any{{"method": method, "params": params}})
	if err != nil {{
		return nil, err
	}}
	ptr := refmdAlloc(uint32(len(raw)))
	copy(allocations[ptr], raw)
	packed := refmdCall(ptr, uint32(len(raw)))
	refmdDealloc(ptr, uint32(len(raw)))
	rPtr := uint32(packed >> 32)
	rLen := uint32(packed)
	respBytes := unsafe.Slice((*byte)(unsafe.Pointer(uintptr(rPtr))), rLen)
	var out map[string]any
	err = json.Unmarshal(respBytes, &out)
	refmdDealloc(rPtr, rLen)
	return out, err
}}

func handle(method string, params map[string]any) map[string]any {{
	switch method {{
	case "plugin.activate":
		fmt.Fprintln(os.Stderr, "Go Micro-WASI plugin activated!")
		return map[string]any{{"result": nil}}
	case "command.run":
		_, _ = hostCall("notifications.show", map[string]any{{"text": "Hello from Go Micro-WASI plugin!"}})
		return map[string]any{{"result": map[string]any{{"ok": true}}}}
	default:
		return map[string]any{{"error": map[string]any{{"code": "not_found", "message": "unknown method: " + method}}}}
	}}
}}

func main() {{}}
"#
        ),
    )
    .map_err(|e| CliError::usage(e.to_string()))?;
    // Pure-Go zero-CLI custom section packer so Go authors need only `go generate ./...`.
    fs::write(
        dir.join("cmd/pack/main.go"),
        r#"package main

import (
	"encoding/json"
	"flag"
	"os"
	"path/filepath"
	"strings"
)

func appendLEB(dst []byte, v uint32) []byte {
	for {
		b := byte(v & 0x7f)
		v >>= 7
		if v != 0 {
			b |= 0x80
		}
		dst = append(dst, b)
		if v == 0 {
			return dst
		}
	}
}

func appendCustomSection(wasm []byte, name string, data []byte) []byte {
	nameLen := appendLEB(nil, uint32(len(name)))
	payloadLen := uint32(len(nameLen) + len(name) + len(data))
	wasm = append(wasm, 0x00)
	wasm = appendLEB(wasm, payloadLen)
	wasm = append(wasm, nameLen...)
	wasm = append(wasm, name...)
	wasm = append(wasm, data...)
	return wasm
}

func main() {
	inPath := flag.String("in", "dist/raw.wasm", "input wasm")
	outPath := flag.String("out", "dist/plugin.wasm", "output wasm")
	flag.Parse()

	wasm, err := os.ReadFile(*inPath)
	if err != nil {
		panic(err)
	}
	manifest, err := os.ReadFile("manifest.json")
	if err != nil {
		panic(err)
	}
	wasm = appendCustomSection(wasm, "refmd-plugin", manifest)

	if entries, err := os.ReadDir("locales"); err == nil {
		locales := map[string]json.RawMessage{}
		for _, e := range entries {
			if strings.HasSuffix(e.Name(), ".json") {
				raw, err := os.ReadFile(filepath.Join("locales", e.Name()))
				if err == nil {
					locales[strings.TrimSuffix(e.Name(), ".json")] = raw
				}
			}
		}
		if len(locales) > 0 {
			encoded, _ := json.Marshal(locales)
			wasm = appendCustomSection(wasm, "refmd-locales", encoded)
		}
	}
	if err := os.WriteFile(*outPath, wasm, 0o644); err != nil {
		panic(err)
	}
}
"#,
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
    fs::write(
        dir.join("src/index.ts"),
        r#"// RefMD TypeScript plugin entry point (runs inside QuickJS Micro-WASI sandbox).
// Declares the thin host bridge provided by the RefMD QuickJS-WASI runtime.
declare const RefMD: {
  call(method: string, params?: Record<string, unknown>): unknown;
  log(message: string): void;
};

export function handle(method: string, params: Record<string, unknown>): unknown {
  switch (method) {
    case "plugin.activate":
      RefMD.log("TypeScript plugin activated!");
      return null;
    case "command.run":
      RefMD.call("notifications.show", {
        text: `Hello from TypeScript plugin (${String(params.command ?? "")})!`,
      });
      return { ok: true };
    default:
      throw new Error(`unknown method: ${method}`);
  }
}

(globalThis as Record<string, unknown>).__refmd_handle = handle;
"#,
    )
    .map_err(|e| CliError::usage(e.to_string()))?;
    // Zero-CLI Node packer script that appends standard RefMD WASM custom sections.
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

// Expects `dist/raw.wasm` built by your QuickJS/Javy or AssemblyScript compiler.
const rawPath = "dist/raw.wasm";
if (!fs.existsSync(rawPath)) {{
  console.log("Bundled JS at dist/bundle.js. Compile dist/bundle.js with QuickJS/Javy into dist/raw.wasm, then re-run `node scripts/pack.mjs` (or `refmd plugin pack`).");
  process.exit(0);
}}

const parts = [fs.readFileSync(rawPath)];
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
console.log(`Packed ${{outPath}}`);
"#
        ),
    )
    .map_err(|e| CliError::usage(e.to_string()))?;
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaffolds_rust_go_and_ts_starters_and_prints_valid_schema() {
        let tmp = tempfile::tempdir().unwrap();
        for (lang, expected_file) in [
            (PluginLanguage::Rust, "src/lib.rs"),
            (PluginLanguage::Go, "main.go"),
            (PluginLanguage::Ts, "src/index.ts"),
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
    fn packs_and_inspects_minimal_wasm_module() {
        let tmp = tempfile::tempdir().unwrap();
        // Minimal valid core wasm module (magic + version only — sufficient for
        // custom section packing & manifest validation).
        let bare_wasm = b"\0asm\x01\x00\x00\x00";
        let raw_path = tmp.path().join("raw.wasm");
        let manifest_path = tmp.path().join("manifest.json");
        let out_path = tmp.path().join("demo.wasm");
        fs::write(&raw_path, bare_wasm).unwrap();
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
            output: out_path.clone(),
        })
        .expect("pack");
        assert_eq!(pack_report.json["id"], "com.example.packed");
        assert_eq!(pack_report.json["version"], "1.2.3");

        let inspect_report = run(PluginCommand::Inspect { wasm: out_path }).expect("inspect");
        assert_eq!(inspect_report.json["id"], "com.example.packed");
        assert_eq!(inspect_report.json["micro_wasi"], false);
    }
}
