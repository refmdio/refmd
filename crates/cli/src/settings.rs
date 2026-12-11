//! Account-synced configuration (`refmd config`) and custom theme management
//! (`refmd theme`), synchronized across Desktop, Web, and CLI devices via
//! end-to-end encrypted `AccountPreferences`.

use std::path::PathBuf;

use base64ct::{Base64, Encoding as _};
use clap::Subcommand;
use refmd_engine::Engine;
use refmd_engine::transfer::TreeSource as _;
use refmd_engine::transfer::zip::ZipSource;
use serde_json::{Map, Value, json};

use crate::commands::{Report, now};
use crate::error::CliError;
use crate::remote::Remote;
use crate::{Change, Context, Read_, change};

fn with_engine<T>(
    remote: &dyn Remote,
    f: impl FnOnce(&mut Engine) -> Result<T, refmd_engine::Error>,
) -> Result<T, CliError> {
    let mut engine = remote
        .engine()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    f(&mut engine).map_err(CliError::from)
}

/// Maximum size (2 MiB) of a `.refmd-theme` package synced via E2EE
/// `AccountPreferences`.
const MAX_SYNCED_THEME_BYTES: usize = 2 * 1024 * 1024;

const KNOWN_CONFIG_KEYS: [&str; 10] = [
    "appearance",
    "bookmarks",
    "core_plugins",
    "keymap",
    "language",
    "nvim_init_lua",
    "nvim_mode",
    "nvim_plugins",
    "open_mode",
    "theme_package",
];

#[derive(Subcommand)]
pub(crate) enum ConfigCommand {
    /// Lists synchronized UI configuration keys and their values.
    List {
        #[command(flatten)]
        read: Read_,
    },
    /// Prints a single UI configuration value.
    Get {
        /// Configuration key (for example: `nvim_mode`, `language`, `appearance`).
        key: String,
        #[command(flatten)]
        read: Read_,
    },
    /// Sets a UI configuration value and synchronizes it across devices.
    Set {
        /// Configuration key (for example: `nvim_mode`, `language`).
        key: String,
        /// New string value.
        value: String,
        #[command(flatten)]
        change: Change,
    },
    /// Clears a UI configuration value and synchronizes the change.
    Unset {
        /// Configuration key to clear.
        key: String,
        #[command(flatten)]
        change: Change,
    },
}

#[derive(Subcommand)]
pub(crate) enum ThemeCommand {
    /// Lists built-in themes and any synced custom theme, marking the active one.
    List {
        #[command(flatten)]
        read: Read_,
    },
    /// Validates and installs a `.refmd-theme` package into E2EE synced storage.
    Install {
        /// Path to the `.refmd-theme` archive.
        path: PathBuf,
        /// Immediately switch the active theme to the installed package.
        #[arg(long = "use")]
        use_now: bool,
        /// Optional appearance mode (`light`, `dark`, or `system`) when `--use` is set.
        #[arg(long)]
        mode: Option<String>,
        #[command(flatten)]
        change: Change,
    },
    /// Switches the active theme across all synced devices (`default`,
    /// `high_contrast`, or an installed theme id).
    Use {
        /// Theme identifier (`default`, `high_contrast`, or `org.example.theme`).
        id: String,
        /// Optional appearance mode (`light`, `dark`, or `system`).
        #[arg(long)]
        mode: Option<String>,
        #[command(flatten)]
        change: Change,
    },
    /// Removes the synced custom theme package and resets to `default` if active.
    Remove {
        #[command(flatten)]
        change: Change,
    },
}

pub(crate) fn run_config(context: &Context, command: ConfigCommand) -> Result<Report, CliError> {
    match command {
        ConfigCommand::List { read } => {
            let remote = context.reader(&read)?;
            let mut entries = Map::new();
            let mut lines = Vec::new();
            with_engine(&*remote, |engine| {
                for key in KNOWN_CONFIG_KEYS {
                    if let Some(raw) = engine.device_setting(&format!("ui.{key}"))?
                        && let Ok(text) = String::from_utf8(raw)
                        && !text.is_empty()
                    {
                        if key == "theme_package" {
                            let bytes_len = Base64::decode_vec(text.trim())
                                .map(|b| b.len())
                                .unwrap_or(0);
                            entries.insert(key.to_owned(), json!({ "bytes": bytes_len }));
                            lines.push(format!("{key} = <{bytes_len} bytes>"));
                        } else {
                            entries.insert(key.to_owned(), Value::String(text.clone()));
                            lines.push(format!("{key} = {text}"));
                        }
                    }
                }
                Ok(())
            })?;
            let text = if lines.is_empty() {
                "No synchronized settings set.".to_owned()
            } else {
                lines.join("\n")
            };
            Ok(Report::new(text, Value::Object(entries)))
        }
        ConfigCommand::Get { key, read } => {
            let remote = context.reader(&read)?;
            let value = read_ui_setting(&*remote, &key)?;
            let text = value.clone().unwrap_or_default();
            Ok(Report::new(text, json!({ "key": key, "value": value })))
        }
        ConfigCommand::Set {
            key,
            value,
            change: opts,
        } => change(context, &opts, |remote| {
            let synced = with_engine(remote, |engine| engine.set_ui_setting(&key, &value, now()))?;
            Ok(Report::new(
                format!("Set {key}."),
                json!({ "key": key, "value": value, "synced": synced }),
            ))
        }),
        ConfigCommand::Unset { key, change: opts } => change(context, &opts, |remote| {
            let synced = with_engine(remote, |engine| engine.set_ui_setting(&key, "", now()))?;
            Ok(Report::new(
                format!("Cleared {key}."),
                json!({ "key": key, "synced": synced }),
            ))
        }),
    }
}

pub(crate) fn run_theme(context: &Context, command: ThemeCommand) -> Result<Report, CliError> {
    match command {
        ThemeCommand::List { read } => {
            let remote = context.reader(&read)?;
            let appearance = read_appearance_json(&*remote)?;
            let active_tag = appearance
                .get("theme")
                .and_then(Value::as_str)
                .unwrap_or("default")
                .to_owned();
            let mode = appearance
                .get("mode")
                .and_then(Value::as_str)
                .unwrap_or("system")
                .to_owned();
            let synced_pkg = read_ui_setting(&*remote, "theme_package")?
                .filter(|s| !s.trim().is_empty())
                .and_then(|b64| Base64::decode_vec(b64.trim()).ok())
                .and_then(|bytes| {
                    let size = bytes.len();
                    read_theme_manifest(&bytes)
                        .ok()
                        .map(|(id, name)| (id, name, size))
                });

            let mut lines = Vec::new();
            let mark = |tag: &str| if active_tag == tag { "*" } else { " " };
            lines.push(format!("{} default (Default)", mark("default")));
            lines.push(format!(
                "{} high_contrast (High Contrast)",
                mark("high_contrast")
            ));
            let custom_json = if let Some((id, name, size)) = synced_pkg {
                let tag = format!("installed:{id}");
                lines.push(format!("{} {id} ({name}, {size} bytes)", mark(&tag)));
                json!({ "id": id, "name": name, "bytes": size })
            } else {
                Value::Null
            };
            lines.push(format!("Mode: {mode}"));
            Ok(Report::new(
                lines.join("\n"),
                json!({
                    "active": active_tag,
                    "mode": mode,
                    "custom": custom_json,
                }),
            ))
        }
        ThemeCommand::Install {
            path,
            use_now,
            mode,
            change: opts,
        } => {
            let bytes = std::fs::read(&path)
                .map_err(|e| CliError::usage(format!("cannot read {}: {e}", path.display())))?;
            if bytes.len() > MAX_SYNCED_THEME_BYTES {
                return Err(CliError::usage(format!(
                    "theme package is {} bytes; synced packages must be at most {MAX_SYNCED_THEME_BYTES} bytes",
                    bytes.len()
                )));
            }
            let (id, name) = read_theme_manifest(&bytes)?;
            let encoded = Base64::encode_string(&bytes);
            if let Some(m) = mode.as_deref() {
                validate_mode(m)?;
            }
            change(context, &opts, |remote| {
                with_engine(remote, |engine| {
                    engine.set_ui_setting("theme_package", &encoded, now())
                })?;
                if use_now {
                    let mut appearance = read_appearance_json(remote)?;
                    appearance.insert("theme".into(), Value::String(format!("installed:{id}")));
                    if let Some(m) = &mode {
                        appearance.insert("mode".into(), Value::String(m.clone()));
                    }
                    let json_str = Value::Object(appearance).to_string();
                    with_engine(remote, |engine| {
                        engine.set_ui_setting("appearance", &json_str, now())
                    })?;
                }
                let text = if use_now {
                    format!("Installed and applied theme {name} ({id}).")
                } else {
                    format!("Installed theme {name} ({id}). Run `refmd theme use {id}` to apply.")
                };
                Ok(Report::new(
                    text,
                    json!({
                        "id": id,
                        "name": name,
                        "bytes": bytes.len(),
                        "applied": use_now,
                    }),
                ))
            })
        }
        ThemeCommand::Use {
            id,
            mode,
            change: opts,
        } => {
            if let Some(m) = mode.as_deref() {
                validate_mode(m)?;
            }
            let tag = match id.as_str() {
                "default" => "default".to_owned(),
                "high_contrast" | "high-contrast" => "high_contrast".to_owned(),
                other if other.starts_with("installed:") => other.to_owned(),
                other => format!("installed:{other}"),
            };
            change(context, &opts, |remote| {
                let mut appearance = read_appearance_json(remote)?;
                appearance.insert("theme".into(), Value::String(tag.clone()));
                if let Some(m) = &mode {
                    appearance.insert("mode".into(), Value::String(m.clone()));
                }
                let json_str = Value::Object(appearance).to_string();
                with_engine(remote, |engine| {
                    engine.set_ui_setting("appearance", &json_str, now())
                })?;
                Ok(Report::new(
                    format!("Active theme set to {id}."),
                    json!({ "theme": tag, "mode": mode }),
                ))
            })
        }
        ThemeCommand::Remove { change: opts } => change(context, &opts, |remote| {
            with_engine(remote, |engine| {
                engine.set_ui_setting("theme_package", "", now())
            })?;
            let mut appearance = read_appearance_json(remote)?;
            let was_custom = appearance
                .get("theme")
                .and_then(Value::as_str)
                .is_some_and(|t| t.starts_with("installed:"));
            if was_custom {
                appearance.insert("theme".into(), Value::String("default".into()));
                let json_str = Value::Object(appearance).to_string();
                with_engine(remote, |engine| {
                    engine.set_ui_setting("appearance", &json_str, now())
                })?;
            }
            Ok(Report::new(
                "Removed synced custom theme.",
                json!({ "removed": true, "reset_to_default": was_custom }),
            ))
        }),
    }
}

fn read_ui_setting(remote: &dyn Remote, key: &str) -> Result<Option<String>, CliError> {
    with_engine(remote, |engine| {
        Ok(engine
            .device_setting(&format!("ui.{key}"))?
            .and_then(|bytes| String::from_utf8(bytes).ok()))
    })
}

fn read_appearance_json(remote: &dyn Remote) -> Result<Map<String, Value>, CliError> {
    let raw = read_ui_setting(remote, "appearance")?;
    let mut map = raw
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    map.entry("mode")
        .or_insert_with(|| Value::String("system".into()));
    map.entry("theme")
        .or_insert_with(|| Value::String("default".into()));
    Ok(map)
}

fn validate_mode(mode: &str) -> Result<(), CliError> {
    if matches!(mode, "light" | "dark" | "system") {
        Ok(())
    } else {
        Err(CliError::usage(format!(
            "invalid mode `{mode}`; expected `light`, `dark`, or `system`"
        )))
    }
}

fn read_theme_manifest(bytes: &[u8]) -> Result<(String, String), CliError> {
    let mut zip = ZipSource::from_bytes(bytes.to_vec())
        .map_err(|e| CliError::usage(format!("invalid .refmd-theme archive: {e}")))?;
    let manifest_bytes = zip
        .read(&["theme.json".to_owned()])
        .map_err(|e| CliError::usage(format!("missing or unreadable theme.json: {e}")))?;
    let manifest: Value = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| CliError::usage(format!("invalid theme.json: {e}")))?;
    let id = manifest["id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CliError::usage("theme.json is missing `id`"))?
        .to_owned();
    let name = manifest["name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&id)
        .to_owned();
    Ok((id, name))
}
