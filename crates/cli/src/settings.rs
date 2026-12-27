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

use refmd_engine::preferences::MAX_SYNCED_THEME_BYTES;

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
        ConfigCommand::List { read } => context.read_with(&read, |remote| {
            let mut entries = Map::new();
            let mut lines = Vec::new();
            with_engine(remote, |engine| {
                for key in refmd_engine::preferences::SYNCED_UI_SETTING_KEYS {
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
        }),
        ConfigCommand::Get { key, read } => context.read_with(&read, |remote| {
            let value = read_ui_setting(remote, &key)?;
            let text = value.clone().unwrap_or_default();
            Ok(Report::new(text, json!({ "key": key, "value": value })))
        }),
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
        ThemeCommand::List { read } => context.read_with(&read, |remote| {
            let appearance = read_appearance_json(remote)?;
            let active_tag = refmd_model::canonicalize_theme_tag(
                appearance
                    .get("theme")
                    .and_then(Value::as_str)
                    .unwrap_or("default"),
            );
            let mode = appearance
                .get("mode")
                .and_then(Value::as_str)
                .unwrap_or("system")
                .to_owned();
            let synced_pkg = read_ui_setting(remote, "theme_package")?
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
                "{} high-contrast (High Contrast)",
                mark("high-contrast")
            ));
            let custom_json = if let Some((id, name, size)) = synced_pkg {
                lines.push(format!("{} {id} ({name}, {size} bytes)", mark(&id)));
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
        }),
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
                    appearance.insert("theme".into(), Value::String(id.clone()));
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
            let tag = refmd_model::canonicalize_theme_tag(&id);
            if tag.is_empty() {
                return Err(CliError::usage("theme identifier must not be empty"));
            }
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
                .map(refmd_model::canonicalize_theme_tag)
                .is_some_and(|t| refmd_model::is_valid_theme_id(&t));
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
    use refmd_engine::theme_package::{
        THEME_MAX_CONTENT, THEME_MAX_ENTRIES, THEME_MAX_PACKAGE, THEME_MAX_TEXT, THEME_MAX_THEMES,
        ThemeEntryPlace, classify_theme_entry, is_theme_font_signature, is_valid_theme_id,
    };

    if bytes.len() > THEME_MAX_PACKAGE {
        return Err(CliError::usage(
            "invalid .refmd-theme archive: package exceeds 20 MiB limit",
        ));
    }
    let mut zip = ZipSource::from_bytes(bytes.to_vec())
        .map_err(|e| CliError::usage(format!("invalid .refmd-theme archive: {e}")))?;
    let paths = zip.paths();
    if paths.len() > THEME_MAX_ENTRIES {
        return Err(CliError::usage(
            "invalid .refmd-theme archive: too many entries",
        ));
    }

    let mut total_content: usize = 0;
    let mut font_files = std::collections::BTreeSet::new();
    let mut has_manifest = false;
    for segments in &paths {
        let joined = segments.join("/");
        let Some(place) = classify_theme_entry(&joined) else {
            return Err(CliError::usage(format!(
                "invalid .refmd-theme archive: disallowed entry `{joined}`"
            )));
        };
        if matches!(place, ThemeEntryPlace::Directory) {
            continue;
        }
        if matches!(place, ThemeEntryPlace::Manifest) {
            has_manifest = true;
        } else if let ThemeEntryPlace::Font(name) = &place {
            font_files.insert(name.clone());
        }
        let data = zip
            .read(segments)
            .map_err(|e| CliError::usage(format!("unreadable entry `{joined}`: {e}")))?;
        total_content = total_content.saturating_add(data.len());
        if total_content > THEME_MAX_CONTENT {
            return Err(CliError::usage(
                "invalid .refmd-theme archive: decompressed size exceeds 64 MiB limit",
            ));
        }
        if matches!(place, ThemeEntryPlace::Style) {
            if data.len() > THEME_MAX_TEXT {
                return Err(CliError::usage(
                    "invalid .refmd-theme archive: style.css exceeds 1 MiB limit",
                ));
            }
            let css = String::from_utf8(data).map_err(|_| {
                CliError::usage("invalid .refmd-theme archive: style.css is not valid UTF-8")
            })?;
            let lower = css.to_ascii_lowercase();
            if lower.contains("@import") || lower.contains("javascript:") {
                return Err(CliError::usage(
                    "invalid .refmd-theme archive: style.css contains disallowed directives",
                ));
            }
        } else if matches!(place, ThemeEntryPlace::Font(_)) && !is_theme_font_signature(&data) {
            return Err(CliError::usage(format!(
                "invalid .refmd-theme archive: `{joined}` is not a valid OpenType/TrueType font"
            )));
        } else if let ThemeEntryPlace::Image(name) = &place
            && !refmd_plugins::sanitize::is_valid_theme_image(
                name,
                &data,
                refmd_model::THEME_MAX_IMAGE_PIXELS,
            )
        {
            return Err(CliError::usage(format!(
                "invalid .refmd-theme archive: `{joined}` is not a valid static raster image within 16 megapixels"
            )));
        }
    }

    if !has_manifest {
        return Err(CliError::usage(
            "missing theme.json in .refmd-theme archive",
        ));
    }
    let manifest_bytes = zip
        .read(&["theme.json".to_owned()])
        .map_err(|e| CliError::usage(format!("missing or unreadable theme.json: {e}")))?;
    if manifest_bytes.len() > THEME_MAX_TEXT {
        return Err(CliError::usage("theme.json exceeds 1 MiB limit"));
    }
    let manifest: Value = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| CliError::usage(format!("invalid theme.json: {e}")))?;

    let req_string = |field: &str, max: usize| -> Result<String, CliError> {
        manifest[field]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.chars().count() <= max)
            .map(str::to_owned)
            .ok_or_else(|| CliError::usage(format!("theme.json has invalid or missing `{field}`")))
    };
    let id = req_string("id", 255)?;
    if !is_valid_theme_id(&id) {
        return Err(CliError::usage(format!(
            "theme.json `id` must be a reverse-domain identifier (e.g. `com.example.theme`), got `{id}`"
        )));
    }
    let name = req_string("name", 100)?;
    let _version = req_string("version", 64)?;
    if manifest["names"].as_u64().is_none_or(|n| n < 1) {
        return Err(CliError::usage(
            "theme.json `names` must be a positive integer",
        ));
    }
    let themes = manifest["themes"]
        .as_array()
        .filter(|arr| !arr.is_empty() && arr.len() <= THEME_MAX_THEMES)
        .ok_or_else(|| {
            CliError::usage("theme.json `themes` must be a non-empty array of at most 16 entries")
        })?;
    for entry in themes {
        let entry_name = entry["name"].as_str().map(str::trim).unwrap_or("");
        let mode = entry["mode"].as_str();
        if entry_name.is_empty() || !matches!(mode, Some("light" | "dark")) {
            return Err(CliError::usage(
                "theme.json `themes` entries require non-empty `name` and `mode` (`light` or `dark`)",
            ));
        }
    }
    if let Some(declared_fonts) = manifest["fonts"].as_array() {
        for font in declared_fonts {
            let file = font["file"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 255)
                .ok_or_else(|| {
                    CliError::usage("theme.json `fonts` entries require a valid `file` name")
                })?;
            if !font_files.contains(file) {
                return Err(CliError::usage(format!(
                    "theme.json declares font `{file}` which is missing from `fonts/`"
                )));
            }
        }
    } else if !manifest["fonts"].is_null() {
        return Err(CliError::usage("theme.json `fonts` must be an array"));
    }

    Ok((id, name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorKind;
    use crate::testing::temp_context;

    fn read_local() -> Read_ {
        Read_ { sync: false }
    }

    fn change_offline() -> Change {
        Change { offline: true }
    }

    fn build_zip(files: &[(&[&str], &[u8])]) -> Vec<u8> {
        let owned: Vec<(String, Vec<u8>)> = files
            .iter()
            .map(|(path, data)| (path.join("/"), data.to_vec()))
            .collect();
        refmd_model::zip::write_stored(&owned).unwrap()
    }

    fn valid_manifest_json(extra_fonts: Value) -> Vec<u8> {
        let mut obj = json!({
            "id": "org.example.solar",
            "name": "Solar",
            "version": "1.0.0",
            "names": 1,
            "themes": [
                { "name": "Solar Dark", "mode": "dark" },
                { "name": "Solar Light", "mode": "light" }
            ]
        });
        if !extra_fonts.is_null() {
            obj["fonts"] = extra_fonts;
        }
        serde_json::to_vec(&obj).unwrap()
    }

    #[test]
    fn config_list_get_set_and_unset_roundtrip() {
        let tc = temp_context();

        // Initially empty.
        let empty = run_config(&tc.context, ConfigCommand::List { read: read_local() }).unwrap();
        assert_eq!(empty.text, "No synchronized settings set.");
        assert_eq!(empty.json, json!({}));

        let missing = run_config(
            &tc.context,
            ConfigCommand::Get {
                key: "language".into(),
                read: read_local(),
            },
        )
        .unwrap();
        assert_eq!(missing.text, "");
        assert_eq!(missing.json["value"], Value::Null);

        // Set a key and verify Get + List.
        let set = run_config(
            &tc.context,
            ConfigCommand::Set {
                key: "language".into(),
                value: "ja".into(),
                change: change_offline(),
            },
        )
        .unwrap();
        assert_eq!(set.text, "Set language.");
        assert_eq!(set.json["key"], "language");
        assert_eq!(set.json["value"], "ja");

        let got = run_config(
            &tc.context,
            ConfigCommand::Get {
                key: "language".into(),
                read: read_local(),
            },
        )
        .unwrap();
        assert_eq!(got.text, "ja");
        assert_eq!(got.json["value"], "ja");

        let listed = run_config(&tc.context, ConfigCommand::List { read: read_local() }).unwrap();
        assert!(listed.text.contains("language = ja"));
        assert_eq!(listed.json["language"], "ja");

        // Unset clears the key.
        let unset = run_config(
            &tc.context,
            ConfigCommand::Unset {
                key: "language".into(),
                change: change_offline(),
            },
        )
        .unwrap();
        assert_eq!(unset.text, "Cleared language.");
        let after = run_config(
            &tc.context,
            ConfigCommand::Get {
                key: "language".into(),
                read: read_local(),
            },
        )
        .unwrap();
        assert_eq!(after.text, "");
    }

    #[test]
    fn theme_install_list_use_and_remove_lifecycle() {
        let tc = temp_context();
        let tmp = tempfile::tempdir().unwrap();

        // Default theme list before installing custom theme.
        let initial = run_theme(&tc.context, ThemeCommand::List { read: read_local() }).unwrap();
        assert!(initial.text.contains("* default (Default)"));
        assert_eq!(initial.json["active"], "default");
        assert_eq!(initial.json["mode"], "system");
        assert_eq!(initial.json["custom"], Value::Null);

        // Build a valid .refmd-theme zip with style.css and an OpenType font header ("OTTO").
        let font_bytes = b"OTTO\x00\x01\x00\x00\x00\x00\x00\x00";
        let zip = build_zip(&[
            (
                &["theme.json"],
                &valid_manifest_json(json!([{ "file": "mono.otf" }])),
            ),
            (&["style.css"], b"body { color: #111; }"),
            (&["fonts", "mono.otf"], font_bytes),
        ]);
        let pkg_path = tmp.path().join("solar.refmd-theme");
        std::fs::write(&pkg_path, &zip).unwrap();

        // Install without --use.
        let installed = run_theme(
            &tc.context,
            ThemeCommand::Install {
                path: pkg_path.clone(),
                use_now: false,
                mode: None,
                change: change_offline(),
            },
        )
        .unwrap();
        assert!(
            installed
                .text
                .contains("Run `refmd theme use org.example.solar`")
        );
        assert_eq!(installed.json["id"], "org.example.solar");
        assert_eq!(installed.json["applied"], false);

        // Config list summarizes theme_package as <N bytes>.
        let cfg_list = run_config(&tc.context, ConfigCommand::List { read: read_local() }).unwrap();
        assert!(cfg_list.text.contains("theme_package = <"));
        assert_eq!(cfg_list.json["theme_package"]["bytes"], zip.len());

        // Install with --use and --mode dark.
        let applied = run_theme(
            &tc.context,
            ThemeCommand::Install {
                path: pkg_path,
                use_now: true,
                mode: Some("dark".into()),
                change: change_offline(),
            },
        )
        .unwrap();
        assert!(applied.text.contains("Installed and applied"));
        assert_eq!(applied.json["applied"], true);

        let listed = run_theme(&tc.context, ThemeCommand::List { read: read_local() }).unwrap();
        assert!(listed.text.contains("* org.example.solar (Solar"));
        assert!(listed.text.contains("Mode: dark"));
        assert_eq!(listed.json["active"], "org.example.solar");
        assert_eq!(listed.json["custom"]["id"], "org.example.solar");

        // Switch via `theme use` (high-contrast canonical tag, legacy aliases, bare id, default).
        let hc = run_theme(
            &tc.context,
            ThemeCommand::Use {
                id: "high_contrast".into(),
                mode: Some("light".into()),
                change: change_offline(),
            },
        )
        .unwrap();
        assert_eq!(hc.json["theme"], "high-contrast");
        assert_eq!(hc.json["mode"], "light");

        let pref = run_theme(
            &tc.context,
            ThemeCommand::Use {
                id: "installed:org.example.solar".into(),
                mode: None,
                change: change_offline(),
            },
        )
        .unwrap();
        assert_eq!(pref.json["theme"], "org.example.solar");

        // Removing while custom theme is active resets to default.
        let removed = run_theme(
            &tc.context,
            ThemeCommand::Remove {
                change: change_offline(),
            },
        )
        .unwrap();
        assert_eq!(removed.json["removed"], true);
        assert_eq!(removed.json["reset_to_default"], true);

        // Removing again when already on default reports reset_to_default = false.
        let removed_again = run_theme(
            &tc.context,
            ThemeCommand::Remove {
                change: change_offline(),
            },
        )
        .unwrap();
        assert_eq!(removed_again.json["reset_to_default"], false);

        // Invalid mode rejected.
        let bad_mode = run_theme(
            &tc.context,
            ThemeCommand::Use {
                id: "default".into(),
                mode: Some("sepia".into()),
                change: change_offline(),
            },
        )
        .unwrap_err();
        assert_eq!(bad_mode.kind, ErrorKind::Usage);

        // Missing file and oversized package rejected.
        let missing_file = run_theme(
            &tc.context,
            ThemeCommand::Install {
                path: tmp.path().join("nope.refmd-theme"),
                use_now: false,
                mode: None,
                change: change_offline(),
            },
        )
        .unwrap_err();
        assert_eq!(missing_file.kind, ErrorKind::Usage);

        let huge_path = tmp.path().join("huge.refmd-theme");
        std::fs::write(&huge_path, vec![0u8; MAX_SYNCED_THEME_BYTES + 1]).unwrap();
        let too_big = run_theme(
            &tc.context,
            ThemeCommand::Install {
                path: huge_path,
                use_now: false,
                mode: None,
                change: change_offline(),
            },
        )
        .unwrap_err();
        assert_eq!(too_big.kind, ErrorKind::Usage);
    }

    #[test]
    fn read_theme_manifest_rejects_malformed_and_unsafe_archives() {
        // Not a zip.
        assert!(read_theme_manifest(b"not a zip").is_err());

        // Missing theme.json.
        let no_manifest = build_zip(&[(&["style.css"], b"body {}")]);
        assert!(
            read_theme_manifest(&no_manifest)
                .unwrap_err()
                .message
                .contains("missing theme.json")
        );

        // Disallowed entry path.
        let bad_entry = build_zip(&[
            (&["theme.json"], &valid_manifest_json(Value::Null)),
            (&["script.js"], b"alert(1)"),
        ]);
        assert!(
            read_theme_manifest(&bad_entry)
                .unwrap_err()
                .message
                .contains("disallowed entry")
        );

        // Disallowed CSS directive (@import and javascript:).
        let bad_css_import = build_zip(&[
            (&["theme.json"], &valid_manifest_json(Value::Null)),
            (&["style.css"], b"@IMPORT url(https://evil.example);"),
        ]);
        assert!(
            read_theme_manifest(&bad_css_import)
                .unwrap_err()
                .message
                .contains("disallowed directives")
        );

        let bad_css_utf8 = build_zip(&[
            (&["theme.json"], &valid_manifest_json(Value::Null)),
            (&["style.css"], &[0xFF, 0xFE]),
        ]);
        assert!(
            read_theme_manifest(&bad_css_utf8)
                .unwrap_err()
                .message
                .contains("not valid UTF-8")
        );

        // Invalid font signature.
        let bad_font = build_zip(&[
            (&["theme.json"], &valid_manifest_json(Value::Null)),
            (&["fonts", "bad.ttf"], b"not-a-font-header"),
        ]);
        assert!(
            read_theme_manifest(&bad_font)
                .unwrap_err()
                .message
                .contains("not a valid OpenType/TrueType font")
        );

        // Invalid JSON in theme.json.
        let bad_json = build_zip(&[(&["theme.json"], b"{not json")]);
        assert!(read_theme_manifest(&bad_json).is_err());

        // Non-reverse-domain id.
        let bad_id = build_zip(&[(
            &["theme.json"],
            br#"{"id":"simple","name":"X","version":"1","names":1,"themes":[{"name":"T","mode":"dark"}]}"#,
        )]);
        assert!(
            read_theme_manifest(&bad_id)
                .unwrap_err()
                .message
                .contains("reverse-domain")
        );

        // Invalid names (0).
        let bad_names = build_zip(&[(
            &["theme.json"],
            br#"{"id":"org.example.x","name":"X","version":"1","names":0,"themes":[{"name":"T","mode":"dark"}]}"#,
        )]);
        assert!(read_theme_manifest(&bad_names).is_err());

        // Empty themes array and invalid theme entry mode.
        let empty_themes = build_zip(&[(
            &["theme.json"],
            br#"{"id":"org.example.x","name":"X","version":"1","names":1,"themes":[]}"#,
        )]);
        assert!(read_theme_manifest(&empty_themes).is_err());

        let bad_theme_mode = build_zip(&[(
            &["theme.json"],
            br#"{"id":"org.example.x","name":"X","version":"1","names":1,"themes":[{"name":"T","mode":"neon"}]}"#,
        )]);
        assert!(read_theme_manifest(&bad_theme_mode).is_err());

        // Declared font missing from fonts/ and non-array fonts field.
        let missing_font = build_zip(&[(
            &["theme.json"],
            &valid_manifest_json(json!([{ "file": "ghost.ttf" }])),
        )]);
        assert!(
            read_theme_manifest(&missing_font)
                .unwrap_err()
                .message
                .contains("missing from `fonts/`")
        );

        let non_array_fonts =
            build_zip(&[(&["theme.json"], &valid_manifest_json(json!("not-an-array")))]);
        assert!(read_theme_manifest(&non_array_fonts).is_err());
    }
}
