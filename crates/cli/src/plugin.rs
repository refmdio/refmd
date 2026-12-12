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
    fs::write(
        dir.join("src/index.ts"),
        r#"// RefMD TypeScript plugin entry point (runs inside RefMD's Boa Micro-WASI JS runtime).
// Both `RefMD.*` and standard `console.log/warn/error` are provided by `refmd-js-runtime.wasm`.
declare const RefMD: {
  call(method: string, params?: Record<string, unknown>): unknown;
  log(...args: unknown[]): void;
};

export function handle(method: string, params: Record<string, unknown>): unknown {
  switch (method) {
    case "plugin.activate":
      console.log("TypeScript plugin activated!");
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
    fs::write(
        dir.join("assembly/index.ts"),
        r#"// RefMD AssemblyScript plugin: compiles TypeScript syntax directly to tiny native WebAssembly.

@external("refmd", "call")
declare function refmdCall(ptr: usize, len: usize): u64;

export function refmd_alloc(size: usize): usize {
  if (size == 0) return 0;
  return heap.alloc(size);
}

export function refmd_dealloc(ptr: usize, _size: usize): void {
  if (ptr != 0) heap.free(ptr);
}

function packString(text: string): u64 {
  const encoded = String.UTF8.encode(text, false);
  const len = encoded.byteLength;
  const ptr = refmd_alloc(len);
  memory.copy(ptr, changetype<usize>(encoded), len);
  return ((<u64>ptr) << 32) | (<u64>len);
}

function hostCall(jsonPayload: string): string {
  const encoded = String.UTF8.encode(jsonPayload, false);
  const len = encoded.byteLength;
  const ptr = refmd_alloc(len);
  memory.copy(ptr, changetype<usize>(encoded), len);
  const packed = refmdCall(ptr, len);
  refmd_dealloc(ptr, len);
  const rPtr = <usize>(packed >> 32);
  const rLen = <usize>(packed & 0xffffffff);
  const reply = String.UTF8.decodeUnsafe(rPtr, rLen, false);
  refmd_dealloc(rPtr, rLen);
  return reply;
}

export function refmd_handle(ptr: usize, len: usize): u64 {
  const req = String.UTF8.decodeUnsafe(ptr, len, false);
  if (req.includes('"plugin.activate"')) {
    return packString('{"result":null}');
  }
  if (req.includes('"command.run"')) {
    hostCall('{"method":"notifications.show","params":{"text":"Hello from AssemblyScript plugin!"}}');
    return packString('{"result":{"ok":true}}');
  }
  return packString('{"error":{"code":"not_found","message":"unknown method"}}');
}
"#,
    )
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
    fs::write(
        dir.join("src/main.zig"),
        r#"//! RefMD Micro-WASI plugin written in Zig.
//! Compiles to a tiny (~20 KiB) wasm32-wasi reactor module.

const std = @import("std");
const allocator = std.heap.wasm_allocator;

extern "refmd" fn call(ptr: u32, len: u32) u64;

const Ciovec = extern struct {
    buf: [*]const u8,
    len: usize,
};

extern "wasi_snapshot_preview1" fn fd_write(
    fd: u32,
    iovs: [*]const Ciovec,
    iovs_len: usize,
    nwritten: *usize,
) u32;

fn logStderr(msg: []const u8) void {
    const iov = [1]Ciovec{.{ .buf = msg.ptr, .len = msg.len }};
    var written: usize = 0;
    _ = fd_write(2, &iov, 1, &written);
}

export fn refmd_alloc(size: u32) u32 {
    if (size == 0) return 0;
    const slice = allocator.alloc(u8, size) catch return 0;
    return @intCast(@intFromPtr(slice.ptr));
}

export fn refmd_dealloc(ptr: u32, size: u32) void {
    if (ptr == 0 or size == 0) return;
    const slice: [*]u8 = @ptrFromInt(ptr);
    allocator.free(slice[0..size]);
}

fn returnJson(json_bytes: []const u8) u64 {
    const out_ptr = refmd_alloc(@intCast(json_bytes.len));
    if (out_ptr == 0) return 0;
    const dst: [*]u8 = @ptrFromInt(out_ptr);
    @memcpy(dst[0..json_bytes.len], json_bytes);
    return (@as(u64, out_ptr) << 32) | @as(u64, json_bytes.len);
}

fn hostCall(payload: []const u8) void {
    const req_ptr = refmd_alloc(@intCast(payload.len));
    if (req_ptr == 0) return;
    const dst: [*]u8 = @ptrFromInt(req_ptr);
    @memcpy(dst[0..payload.len], payload);
    const packed_reply = call(req_ptr, @intCast(payload.len));
    refmd_dealloc(req_ptr, @intCast(payload.len));
    const reply_ptr: u32 = @truncate(packed_reply >> 32);
    const reply_len: u32 = @truncate(packed_reply);
    refmd_dealloc(reply_ptr, reply_len);
}

export fn refmd_handle(ptr: u32, len: u32) u64 {
    const raw: [*]const u8 = @ptrFromInt(ptr);
    const req = raw[0..len];

    if (std.mem.indexOf(u8, req, "\"plugin.activate\"") != null) {
        logStderr("Zig Micro-WASI plugin activated!\n");
        return returnJson("{\"result\":null}");
    }
    if (std.mem.indexOf(u8, req, "\"command.run\"") != null) {
        hostCall("{\"method\":\"notifications.show\",\"params\":{\"text\":\"Hello from Zig Micro-WASI plugin!\"}}");
        return returnJson("{\"result\":{\"ok\":true}}");
    }
    return returnJson("{\"error\":{\"code\":\"not_found\",\"message\":\"unknown method\"}}");
}
"#,
    )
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
    fs::write(
        dir.join("src/plugin.c"),
        r#"/* RefMD Micro-WASI plugin written in C11 (compatible with wasi-sdk clang and zig cc). */
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

__attribute__((import_module("refmd"), import_name("call")))
extern uint64_t refmd_call(uint32_t ptr, uint32_t len);

__attribute__((export_name("refmd_alloc")))
uint32_t refmd_alloc(uint32_t size) {
    if (size == 0) return 0;
    return (uint32_t)(uintptr_t)malloc((size_t)size);
}

__attribute__((export_name("refmd_dealloc")))
void refmd_dealloc(uint32_t ptr, uint32_t size) {
    (void)size;
    if (ptr != 0) free((void *)(uintptr_t)ptr);
}

static uint64_t return_json(const char *json) {
    size_t len = strlen(json);
    uint32_t ptr = refmd_alloc((uint32_t)len);
    if (ptr == 0) return 0;
    memcpy((void *)(uintptr_t)ptr, json, len);
    return (((uint64_t)ptr) << 32) | (uint64_t)len;
}

static void host_call(const char *payload) {
    size_t len = strlen(payload);
    uint32_t ptr = refmd_alloc((uint32_t)len);
    if (ptr == 0) return;
    memcpy((void *)(uintptr_t)ptr, payload, len);
    uint64_t reply = refmd_call(ptr, (uint32_t)len);
    refmd_dealloc(ptr, (uint32_t)len);
    refmd_dealloc((uint32_t)(reply >> 32), (uint32_t)(reply & 0xffffffffu));
}

__attribute__((export_name("refmd_handle")))
uint64_t refmd_handle(uint32_t ptr, uint32_t len) {
    char *req = (char *)malloc((size_t)len + 1);
    if (!req) return return_json("{\"error\":{\"code\":\"failed\",\"message\":\"oom\"}}");
    memcpy(req, (const void *)(uintptr_t)ptr, (size_t)len);
    req[len] = '\0';

    uint64_t out;
    if (strstr(req, "\"plugin.activate\"") != NULL) {
        fprintf(stderr, "C Micro-WASI plugin activated!\n");
        fflush(stderr);
        out = return_json("{\"result\":null}");
    } else if (strstr(req, "\"command.run\"") != NULL) {
        host_call("{\"method\":\"notifications.show\",\"params\":{\"text\":\"Hello from C Micro-WASI plugin!\"}}");
        out = return_json("{\"result\":{\"ok\":true}}");
    } else {
        out = return_json("{\"error\":{\"code\":\"not_found\",\"message\":\"unknown method\"}}");
    }

    free(req);
    return out;
}
"#,
    )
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
    fs::write(
        path,
        r#"#!/usr/bin/env python3
"""Zero-CLI RefMD WebAssembly custom-section packer (Python 3 stdlib only)."""
import json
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
    if len(sys.argv) != 3:
        sys.exit(f"usage: {sys.argv[0]} <raw.wasm> <out.wasm>")
    raw_path, out_path = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2])
    parts = [raw_path.read_bytes()]
    parts.append(custom_section("refmd-plugin", pathlib.Path("manifest.json").read_bytes()))

    locales_dir = pathlib.Path("locales")
    if locales_dir.is_dir():
        locales = {}
        for f in sorted(locales_dir.glob("*.json")):
            locales[f.stem] = json.loads(f.read_text("utf-8"))
        if locales:
            parts.append(custom_section("refmd-locales", json.dumps(locales).encode("utf-8")))

    templates_dir = pathlib.Path("templates")
    if templates_dir.is_dir():
        templates = {f.stem: f.read_text("utf-8") for f in sorted(templates_dir.iterdir()) if f.is_file()}
        if templates:
            parts.append(custom_section("refmd-templates", json.dumps(templates).encode("utf-8")))

    style = pathlib.Path("style.css")
    if style.is_file():
        parts.append(custom_section("refmd-style", style.read_bytes()))

    out_path.parent.mkdir(parents=True, exist_ok=True)
    data = b"".join(parts)
    out_path.write_bytes(data)
    print(f"Packed {out_path} ({len(data)} bytes)")


if __name__ == "__main__":
    main()
"#,
    )
    .map_err(|e| CliError::usage(e.to_string()))?;
    Ok(())
}

fn scaffold_python(dir: &Path, slug: &str) -> Result<(), CliError> {
    fs::create_dir_all(dir.join("src")).map_err(|e| CliError::usage(e.to_string()))?;
    fs::create_dir_all(dir.join("tools")).map_err(|e| CliError::usage(e.to_string()))?;
    fs::write(
        dir.join("src/plugin.py"),
        r#"""RefMD Python plugin entry point (runs inside RustPython on Micro-WASI)."""

import refmd


def handle(method, params):
    if method == "plugin.activate":
        refmd.log("Python Micro-WASI plugin activated!")
        return None
    if method == "command.run":
        cmd = (params or {}).get("command", "")
        refmd.call(
            "notifications.show",
            {"text": f"Hello from Python plugin ({cmd})!"},
        )
        return {"ok": True}
    raise ValueError(f"unknown method: {method}")
"#,
    )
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
    fs::write(
        dir.join("src/lib.mbt"),
        r#"// RefMD Micro-WASI plugin written in MoonBit (`moon build --target wasm`).

fn refmd_call(ptr : Int, len : Int) -> Int64 = "refmd" "call"

fn wasi_fd_write(fd : Int, iovs : Int, iovs_len : Int, nwritten : Int) -> Int = "wasi_snapshot_preview1" "fd_write"

extern "wasm" fn load8(pos : Int) -> Int =
  #|(func (param $p i32) (result i32) (i32.load8_u (local.get $p)))

extern "wasm" fn store8(pos : Int, val : Int) -> Unit =
  #|(func (param $p i32) (param $v i32) (i32.store8 (local.get $p) (local.get $v)))

extern "wasm" fn store32(pos : Int, val : Int) -> Unit =
  #|(func (param $p i32) (param $v i32) (i32.store (local.get $p) (local.get $v)))

// Scratch arena in [1024, 65536), safely below MoonBit's heap-start-address (65536).
let arena_head : Ref[Int] = { val: 1024 }

pub fn refmd_alloc(size : Int) -> Int {
  if size <= 0 {
    return 0
  }
  if arena_head.val + size > 65000 {
    arena_head.val = 1024
  }
  let ptr = arena_head.val
  arena_head.val = ptr + ((size + 7) & -8)
  ptr
}

pub fn refmd_dealloc(_ptr : Int, _size : Int) -> Unit {
  // Arena resets automatically between allocations.
}

fn write_ascii(text : String) -> (Int, Int) {
  let len = text.length()
  let ptr = refmd_alloc(len)
  for i = 0; i < len; i = i + 1 {
    store8(ptr + i, text.code_unit_at(i).to_int() & 0x7f)
  }
  (ptr, len)
}

fn read_ascii(ptr : Int, len : Int) -> String {
  let buf = StringBuilder::new()
  for i = 0; i < len; i = i + 1 {
    buf.write_char(Int::unsafe_to_char(load8(ptr + i)))
  }
  buf.to_string()
}

fn log_stderr(msg : String) -> Unit {
  let (ptr, len) = write_ascii(msg)
  // Place ciovec at address 512 and nwritten at 520 (below arena start 1024).
  store32(512, ptr)
  store32(516, len)
  let _ = wasi_fd_write(2, 512, 1, 520)
}

fn return_json(json_text : String) -> Int64 {
  let (ptr, len) = write_ascii(json_text)
  (ptr.to_int64() << 32) | (len.to_int64() & 0xffffffffL)
}

fn host_call(payload : String) -> Unit {
  let (ptr, len) = write_ascii(payload)
  let _ = refmd_call(ptr, len)
}

pub fn refmd_handle(ptr : Int, len : Int) -> Int64 {
  let req = read_ascii(ptr, len)
  if req.contains("\"plugin.activate\"") {
    log_stderr("MoonBit Micro-WASI plugin activated!\n")
    return return_json("{\"result\":null}")
  }
  if req.contains("\"command.run\"") {
    host_call("{\"method\":\"notifications.show\",\"params\":{\"text\":\"Hello from MoonBit plugin!\"}}")
    return return_json("{\"result\":{\"ok\":true}}")
  }
  return_json("{\"error\":{\"code\":\"not_found\",\"message\":\"unknown method\"}}")
}
"#,
    )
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
