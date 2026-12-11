//! Desktop in-app updater backed by GitHub Releases and `SHA256SUMS`.
//!
//! Checks `refmdio/refmd` releases over HTTPS, verifies downloaded artifacts
//! against `SHA256SUMS` using SHA-256, and hands the installer/archive to the
//! host platform (Windows `msiexec /qb`, macOS `open .dmg`, Linux binary swap
//! or `.deb` path guidance).

use std::path::{Path, PathBuf};

use gpui_kit::base::StyledExt as _;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde::Deserialize;
use sha2::{Digest as _, Sha256};

use crate::i18n::{tr, tr_with};
use crate::shared::settings_view::setting_row;

const RELEASES_API: &str = "https://api.github.com/repos/refmdio/refmd/releases?per_page=10";
const USER_AGENT: &str = "refmd-desktop";
const PKG_VERSION: &str = env!("CARGO_PKG_VERSION");
const BUILD_SHA: &str = env!("REFMD_BUILD_SHA");

/// A release newer than this running binary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateInfo {
    pub tag: String,
    pub name: String,
    pub asset_name: String,
    pub asset_url: String,
    pub sha256_url: Option<String>,
    pub release_url: String,
    pub prerelease: bool,
}

/// Current state of the updater panel.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum UpdateState {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available(UpdateInfo),
    Downloading(UpdateInfo),
    Applied(String),
    Failed(String),
}

/// Human-readable version string of the running desktop binary.
pub fn current_version_label() -> String {
    format!("{PKG_VERSION} ({BUILD_SHA})")
}

/// Whether pre-releases should be included by default.
pub fn default_include_prerelease() -> bool {
    PKG_VERSION.starts_with("0.")
}

/// Checks GitHub Releases on a background thread and resolves to the newest
/// applicable release, if any.
pub fn check_async(
    include_prerelease: bool,
) -> futures::channel::oneshot::Receiver<Result<Option<UpdateInfo>, String>> {
    let (tx, rx) = futures::channel::oneshot::channel();
    let spawned = std::thread::Builder::new()
        .name("refmd-update-check".into())
        .spawn(move || {
            let _ = tx.send(check_for_updates(include_prerelease));
        });
    if let Err(error) = spawned {
        let (tx, rx) = futures::channel::oneshot::channel();
        let _ = tx.send(Err(error.to_string()));
        return rx;
    }
    rx
}

/// Downloads, SHA-256 verifies, and applies `info` on a background thread.
pub fn download_and_apply_async(
    info: UpdateInfo,
) -> futures::channel::oneshot::Receiver<Result<String, String>> {
    let (tx, rx) = futures::channel::oneshot::channel();
    let spawned = std::thread::Builder::new()
        .name("refmd-update-apply".into())
        .spawn(move || {
            let _ = tx.send(download_and_apply(&info));
        });
    if let Err(error) = spawned {
        let (tx, rx) = futures::channel::oneshot::channel();
        let _ = tx.send(Err(error.to_string()));
        return rx;
    }
    rx
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    published_at: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
}

fn check_for_updates(include_prerelease: bool) -> Result<Option<UpdateInfo>, String> {
    let body = fetch_https(RELEASES_API, "application/vnd.github+json")?;
    let releases: Vec<GhRelease> =
        serde_json::from_slice(&body).map_err(|e| format!("Invalid release metadata: {e}"))?;
    let target_os = std::env::consts::OS;
    let target_arch = std::env::consts::ARCH;
    let prefer_tarball = linux_exe_writable();
    Ok(select_latest_update(
        releases,
        include_prerelease,
        target_os,
        target_arch,
        prefer_tarball,
        PKG_VERSION,
        BUILD_SHA,
    ))
}

fn select_latest_update(
    mut releases: Vec<GhRelease>,
    include_prerelease: bool,
    target_os: &str,
    target_arch: &str,
    prefer_tarball: bool,
    current_version: &str,
    current_sha: &str,
) -> Option<UpdateInfo> {
    // GitHub's `/releases` endpoint can order pre-releases by tag name rather
    // than chronology (e.g. `v0.0.0-f5d2ca8a` ahead of newer `v0.0.0-ef712674`).
    // Always sort by ISO-8601 UTC `published_at` descending and only consider
    // the single newest applicable release so we never downgrade to an older one.
    releases.sort_by(|a, b| b.published_at.cmp(&a.published_at));

    let latest = releases.into_iter().find(|release| {
        if release.draft || (release.prerelease && !include_prerelease) {
            return false;
        }
        let asset_names: Vec<&str> = release.assets.iter().map(|a| a.name.as_str()).collect();
        pick_asset_for_target(&asset_names, target_os, target_arch, prefer_tarball).is_some()
    })?;

    if !is_newer_release(&latest.tag_name, current_version, current_sha) {
        return None;
    }

    let asset_names: Vec<&str> = latest.assets.iter().map(|a| a.name.as_str()).collect();
    let chosen_name = pick_asset_for_target(&asset_names, target_os, target_arch, prefer_tarball)?;
    let asset = latest.assets.iter().find(|a| a.name == chosen_name)?;
    let sha256_url = latest
        .assets
        .iter()
        .find(|a| a.name == "SHA256SUMS")
        .map(|a| a.browser_download_url.clone());
    let name = if latest.name.trim().is_empty() {
        latest.tag_name.clone()
    } else {
        latest.name
    };
    Some(UpdateInfo {
        tag: latest.tag_name,
        name,
        asset_name: asset.name.clone(),
        asset_url: asset.browser_download_url.clone(),
        sha256_url,
        release_url: latest.html_url,
        prerelease: latest.prerelease,
    })
}

fn download_and_apply(info: &UpdateInfo) -> Result<String, String> {
    let dir = update_cache_dir(&info.tag);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let dest = dir.join(&info.asset_name);

    let bytes = fetch_https(&info.asset_url, "application/octet-stream")?;
    if let Some(sha_url) = &info.sha256_url {
        let sums = fetch_https(sha_url, "text/plain")?;
        let sums_text = String::from_utf8_lossy(&sums);
        let expected = find_sha256_for_asset(&sums_text, &info.asset_name).ok_or_else(|| {
            format!(
                "SHA256SUMS does not contain an entry for {}",
                info.asset_name
            )
        })?;
        let actual = sha256_hex(&bytes);
        if actual != expected {
            return Err(format!(
                "SHA-256 verification failed for {} (expected {expected}, got {actual})",
                info.asset_name
            ));
        }
    }
    let partial = dest.with_extension("partial");
    std::fs::write(&partial, &bytes).map_err(|e| e.to_string())?;
    std::fs::rename(&partial, &dest).map_err(|e| e.to_string())?;

    apply_downloaded_asset(&dest)
}

fn apply_downloaded_asset(path: &Path) -> Result<String, String> {
    #[cfg(target_os = "windows")]
    {
        if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("msi"))
        {
            std::process::Command::new("msiexec")
                .args(["/i"])
                .arg(path)
                .arg("/qb")
                .spawn()
                .map_err(|e| format!("Failed to start installer: {e}"))?;
            return Ok(tr("updater.windows_started").to_string());
        }
        return Ok(tr_with(
            "updater.downloaded_to",
            &[("path", &path.display().to_string())],
        )
        .to_string());
    }

    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(path)
            .spawn()
            .map_err(|e| format!("Failed to open disk image: {e}"))?;
        return Ok(tr("updater.macos_opened").to_string());
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if path.to_string_lossy().ends_with(".tar.gz")
            && let Ok(exe) = std::env::current_exe()
            && install_linux_tarball(path, &exe).is_ok()
        {
            return Ok(tr("updater.linux_replaced").to_string());
        }
        Ok(tr_with(
            "updater.downloaded_to",
            &[("path", &path.display().to_string())],
        )
        .to_string())
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn install_linux_tarball(archive: &Path, target_exe: &Path) -> Result<(), String> {
    use std::io::Read as _;
    let file = std::fs::File::open(archive).map_err(|e| e.to_string())?;
    let gz = flate2::read::GzDecoder::new(file);
    let mut tar = tar::Archive::new(gz);
    for entry in tar.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        let entry_path = entry.path().map_err(|e| e.to_string())?;
        let is_desktop = entry_path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == "refmd-desktop" || n == "desktop");
        if !is_desktop {
            continue;
        }
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        let staged = target_exe.with_extension("new");
        std::fs::write(&staged, &bytes).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755));
        }
        std::fs::rename(&staged, target_exe).map_err(|e| e.to_string())?;
        return Ok(());
    }
    Err("refmd-desktop binary not found in archive".to_owned())
}

fn linux_exe_writable() -> bool {
    #[cfg(target_os = "linux")]
    {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .is_some_and(|dir| {
                let probe = dir.join(".refmd-update-probe");
                if std::fs::write(&probe, b"").is_ok() {
                    let _ = std::fs::remove_file(&probe);
                    true
                } else {
                    false
                }
            })
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

fn update_cache_dir(tag: &str) -> PathBuf {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    #[cfg(target_os = "windows")]
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".cache"));
    #[cfg(not(target_os = "windows"))]
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".cache"));
    let safe_tag: String = tag
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    base.join("refmd").join("updates").join(safe_tag)
}

pub(super) fn fetch_https(initial_url: &str, accept: &str) -> Result<Vec<u8>, String> {
    let mut url: url::Url = initial_url
        .parse()
        .map_err(|_| "invalid release URL".to_owned())?;
    for _ in 0..5 {
        let response = refmd_engine::session::run_blocking(refmd_engine::session::fetch::fetch(
            refmd_engine::session::fetch::FetchRequest {
                method: "GET".into(),
                url: url.clone(),
                headers: vec![
                    ("Accept".into(), accept.into()),
                    ("User-Agent".into(), USER_AGENT.into()),
                ],
                body: Vec::new(),
            },
        ))
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
        if matches!(response.status, 301 | 302 | 303 | 307 | 308) {
            let location = response
                .header("location")
                .ok_or_else(|| format!("HTTP {} without Location", response.status))?;
            let next = url
                .join(location)
                .map_err(|_| "invalid redirect URL".to_owned())?;
            if next.scheme() != "https" {
                return Err("refusing non-HTTPS redirect".to_owned());
            }
            url = next;
            continue;
        }
        if response.status != 200 {
            return Err(format!("HTTP {}", response.status));
        }
        return Ok(response.body);
    }
    Err("too many redirects".to_owned())
}

pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Compares a GitHub release tag against the running package version and build SHA.
pub fn is_newer_release(tag: &str, current_version: &str, current_sha: &str) -> bool {
    let cleaned = tag.strip_prefix('v').unwrap_or(tag);
    if let Some(sha) = cleaned.strip_prefix("0.0.0-") {
        if current_sha == "dev" || current_sha.is_empty() {
            return true;
        }
        return !sha.starts_with(current_sha) && !current_sha.starts_with(sha);
    }
    let parse = |v: &str| -> Option<(u64, u64, u64)> {
        let core = v.split('-').next()?;
        let mut parts = core.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        let patch = parts.next()?.parse().ok()?;
        Some((major, minor, patch))
    };
    match (parse(cleaned), parse(current_version)) {
        (Some(remote), Some(local)) => remote > local,
        _ => cleaned != current_version,
    }
}

/// Selects the best desktop asset name for `(os, arch)` from a release's assets.
pub fn pick_asset_for_target<'a>(
    assets: &[&'a str],
    os: &str,
    arch: &str,
    prefer_linux_tarball: bool,
) -> Option<&'a str> {
    let desktop: Vec<&'a str> = assets
        .iter()
        .copied()
        .filter(|name| {
            !name.starts_with("refmd-cli-") && !name.ends_with(".sig") && !name.ends_with(".pem")
        })
        .collect();
    match (os, arch) {
        ("windows", "x86_64") => desktop
            .iter()
            .copied()
            .find(|n| n.contains("windows-x86_64") && n.ends_with(".msi"))
            .or_else(|| {
                desktop
                    .iter()
                    .copied()
                    .find(|n| n.contains("windows-x86_64") && n.ends_with(".zip"))
            }),
        ("macos", "aarch64") => desktop
            .iter()
            .copied()
            .find(|n| n.contains("macos-arm64") && n.ends_with(".dmg")),
        ("macos", "x86_64") => desktop
            .iter()
            .copied()
            .find(|n| n.contains("macos-x86_64") && n.ends_with(".dmg")),
        ("linux", "x86_64") => {
            if prefer_linux_tarball {
                desktop
                    .iter()
                    .copied()
                    .find(|n| n.contains("linux-x86_64") && n.ends_with(".tar.gz"))
                    .or_else(|| {
                        desktop
                            .iter()
                            .copied()
                            .find(|n| n.contains("linux-x86_64") && n.ends_with(".deb"))
                    })
            } else {
                desktop
                    .iter()
                    .copied()
                    .find(|n| n.contains("linux-x86_64") && n.ends_with(".deb"))
                    .or_else(|| {
                        desktop
                            .iter()
                            .copied()
                            .find(|n| n.contains("linux-x86_64") && n.ends_with(".tar.gz"))
                    })
            }
        }
        _ => None,
    }
}

/// Extracts the expected lowercase SHA-256 hex digest for `asset_name` from a
/// `SHA256SUMS` file.
pub fn find_sha256_for_asset(sums: &str, asset_name: &str) -> Option<String> {
    for line in sums.lines() {
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(file) = parts.next() else {
            continue;
        };
        let file = file.trim_start_matches('*');
        if file == asset_name || file.ends_with(&format!("/{asset_name}")) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// Settings page panel for checking and applying desktop updates.
pub struct UpdaterPanel {
    include_prerelease: bool,
    state: UpdateState,
}

impl UpdaterPanel {
    pub fn new(initial: Option<UpdateInfo>, _cx: &mut Context<Self>) -> Self {
        Self {
            include_prerelease: default_include_prerelease(),
            state: match initial {
                Some(info) => UpdateState::Available(info),
                None => UpdateState::Idle,
            },
        }
    }

    fn check(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.state,
            UpdateState::Checking | UpdateState::Downloading(_)
        ) {
            return;
        }
        self.state = UpdateState::Checking;
        cx.notify();
        let rx = check_async(self.include_prerelease);
        cx.spawn(async move |this, cx| {
            let result = rx
                .await
                .unwrap_or_else(|_| Err("Update check canceled".to_owned()));
            let _ = this.update(cx, |this, cx| {
                this.state = match result {
                    Ok(Some(info)) => UpdateState::Available(info),
                    Ok(None) => UpdateState::UpToDate,
                    Err(error) => UpdateState::Failed(error),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn apply(&mut self, info: UpdateInfo, cx: &mut Context<Self>) {
        if matches!(
            self.state,
            UpdateState::Checking | UpdateState::Downloading(_)
        ) {
            return;
        }
        self.state = UpdateState::Downloading(info.clone());
        cx.notify();
        let rx = download_and_apply_async(info);
        cx.spawn(async move |this, cx| {
            let result = rx
                .await
                .unwrap_or_else(|_| Err("Update download canceled".to_owned()));
            let _ = this.update(cx, |this, cx| {
                this.state = match result {
                    Ok(message) => UpdateState::Applied(message),
                    Err(error) => UpdateState::Failed(error),
                };
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for UpdaterPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let busy = matches!(
            self.state,
            UpdateState::Checking | UpdateState::Downloading(_)
        );
        let include_prerelease = self.include_prerelease;

        let status_card = match &self.state {
            UpdateState::Idle => None,
            UpdateState::Checking => Some(
                div()
                    .w_full()
                    .p_3()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted.opacity(0.3))
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(tr("updater.checking"))
                    .into_any_element(),
            ),
            UpdateState::UpToDate => Some(
                div()
                    .w_full()
                    .p_3()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted.opacity(0.25))
                    .text_sm()
                    .child(tr("updater.up_to_date"))
                    .into_any_element(),
            ),
            UpdateState::Available(info) => {
                let info_for_apply = info.clone();
                let release_url = info.release_url.clone();
                Some(
                    v_flex()
                        .w_full()
                        .p_3()
                        .gap_3()
                        .rounded(theme.radius)
                        .border_1()
                        .border_color(theme.primary)
                        .bg(theme.muted.opacity(0.3))
                        .child(
                            v_flex()
                                .gap_1()
                                .child(div().text_sm().font_medium().child(tr_with(
                                    "updater.available_title",
                                    &[("version", &info.tag)],
                                )))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(info.asset_name.clone()),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    Button::new("updater-install")
                                        .primary()
                                        .label(tr("updater.download_and_install"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.apply(info_for_apply.clone(), cx);
                                        })),
                                )
                                .when(!release_url.is_empty(), |this| {
                                    this.child(
                                        Button::new("updater-open-release")
                                            .outline()
                                            .label(tr("updater.view_release"))
                                            .on_click(move |_, _, cx| {
                                                cx.open_url(&release_url);
                                            }),
                                    )
                                }),
                        )
                        .into_any_element(),
                )
            }
            UpdateState::Downloading(info) => Some(
                v_flex()
                    .w_full()
                    .p_3()
                    .gap_1()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted.opacity(0.35))
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .child(tr_with("updater.downloading", &[("version", &info.tag)])),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(info.asset_name.clone()),
                    )
                    .into_any_element(),
            ),
            UpdateState::Applied(message) => Some(
                v_flex()
                    .w_full()
                    .p_3()
                    .gap_1()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted.opacity(0.25))
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .child(tr("updater.ready_title")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(message.clone()),
                    )
                    .into_any_element(),
            ),
            UpdateState::Failed(error) => Some(
                v_flex()
                    .w_full()
                    .p_3()
                    .gap_1()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.danger)
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .text_color(theme.danger)
                            .child(tr("updater.failed_title")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(error.clone()),
                    )
                    .into_any_element(),
            ),
        };

        v_flex()
            .w_full()
            .gap_4()
            .child(setting_row(
                tr("updater.current_version"),
                Some(SharedString::from(current_version_label())),
                Button::new("updater-check")
                    .label(tr("updater.check_now"))
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| this.check(cx))),
                cx,
            ))
            .child(setting_row(
                tr("updater.include_prerelease"),
                Some(tr("updater.include_prerelease_hint")),
                Switch::new("updater-prerelease")
                    .checked(include_prerelease)
                    .disabled(busy)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.include_prerelease = *checked;
                        cx.notify();
                    })),
                cx,
            ))
            .when_some(status_card, |this, card| this.child(card))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        GhAsset, GhRelease, find_sha256_for_asset, is_newer_release, pick_asset_for_target,
        select_latest_update,
    };

    #[test]
    fn selects_newest_by_published_at_and_never_downgrades() {
        let mk = |tag: &str, published_at: &str| GhRelease {
            tag_name: tag.into(),
            name: tag.into(),
            html_url: format!("https://github.com/refmdio/refmd/releases/tag/{tag}"),
            published_at: published_at.into(),
            draft: false,
            prerelease: true,
            assets: vec![GhAsset {
                name: "windows-x86_64-refmd-desktop_0.0.0_x64_en-US.msi".into(),
                browser_download_url: format!("https://example.test/{tag}.msi"),
            }],
        };
        // Intentionally out-of-order by published_at (matching GitHub's tag sort).
        let releases = || {
            vec![
                mk("v0.0.0-f5d2ca8a", "2026-12-11T02:12:19Z"),
                mk("v0.0.0-efc659c5", "2026-12-11T03:23:11Z"),
                mk("v0.0.0-ef712674", "2026-12-11T07:11:45Z"),
                mk("v0.0.0-e7ae7981", "2026-12-11T05:49:21Z"),
            ]
        };
        // Older build (`e7ae7981`) must upgrade to newest by date (`ef712674`), NOT `f5d2ca8a`.
        let update = select_latest_update(
            releases(),
            true,
            "windows",
            "x86_64",
            false,
            "0.1.0",
            "e7ae7981",
        )
        .expect("should offer newest release");
        assert_eq!(update.tag, "v0.0.0-ef712674");

        // Already on newest (`ef712674`): must return None and NEVER fall through to older releases.
        let none = select_latest_update(
            releases(),
            true,
            "windows",
            "x86_64",
            false,
            "0.1.0",
            "ef712674",
        );
        assert_eq!(none, None);
    }

    #[test]
    fn compares_prerelease_and_semver_tags() {
        assert!(is_newer_release("v0.0.0-abcdef12", "0.1.0", "12345678"));
        assert!(!is_newer_release("v0.0.0-12345678", "0.1.0", "12345678"));
        assert!(is_newer_release("v0.2.0", "0.1.0", "12345678"));
        assert!(!is_newer_release("v0.1.0", "0.1.0", "12345678"));
        assert!(!is_newer_release("v0.0.9", "0.1.0", "12345678"));
    }

    #[test]
    fn picks_expected_desktop_asset_per_os() {
        let assets = [
            "SHA256SUMS",
            "refmd-cli-0.1.0-windows-x86_64.zip",
            "windows-x86_64-refmd_0.1.0_x64_en-US.msi",
            "macos-arm64-RefMD_0.1.0_aarch64.dmg",
            "macos-x86_64-RefMD_0.1.0_x64.dmg",
            "linux-x86_64-refmd_0.1.0_amd64.deb",
            "refmd-desktop-0.1.0-linux-x86_64.tar.gz",
        ];
        assert_eq!(
            pick_asset_for_target(&assets, "windows", "x86_64", false),
            Some("windows-x86_64-refmd_0.1.0_x64_en-US.msi")
        );
        assert_eq!(
            pick_asset_for_target(&assets, "macos", "aarch64", false),
            Some("macos-arm64-RefMD_0.1.0_aarch64.dmg")
        );
        assert_eq!(
            pick_asset_for_target(&assets, "linux", "x86_64", true),
            Some("refmd-desktop-0.1.0-linux-x86_64.tar.gz")
        );
        assert_eq!(
            pick_asset_for_target(&assets, "linux", "x86_64", false),
            Some("linux-x86_64-refmd_0.1.0_amd64.deb")
        );
    }

    #[test]
    fn parses_sha256sums_entries() {
        let sums = "deadbeef  windows-x86_64-refmd_0.1.0_x64_en-US.msi\n\
                    01234567 *dist/refmd-desktop-0.1.0-linux-x86_64.tar.gz\n";
        assert_eq!(
            find_sha256_for_asset(sums, "windows-x86_64-refmd_0.1.0_x64_en-US.msi"),
            Some("deadbeef".into())
        );
        assert_eq!(
            find_sha256_for_asset(sums, "refmd-desktop-0.1.0-linux-x86_64.tar.gz"),
            Some("01234567".into())
        );
        assert_eq!(find_sha256_for_asset(sums, "missing.msi"), None);
    }
}
