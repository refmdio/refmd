//! Confined `<refmd-audio attachment="...">` client-rendered View primitive.
//!
//! Security & confinement invariants (`C4`, `C10`, `C11`):
//! - Raw HTML `<audio>` remains in `markup::DROPPED` so plugins can never cause
//!   browser/engine fetches to arbitrary external URLs (`C11`).
//! - `<refmd-audio>` accepts ONLY relative attachment paths belonging to the
//!   view's bound `self.document` (`can_render_document_attachments()`), capped
//!   at 64 MiB (`MAX_AUDIO_ATTACHMENT_BYTES`). External URLs (`https:`, `http:`),
//!   `data:`, `blob:`, `file:`, `attachment:`, and `..` traversal paths are
//!   unconditionally rejected.
//! - Playback is 100% in-memory on both Desktop (`rodio::Decoder` over
//!   `Cursor<Arc<[u8]>>`, zero temporary files on disk) and Web (ephemeral
//!   in-memory `Blob` + off-DOM `HtmlAudioElement` whose `blob:` URL is revoked
//!   immediately on drop, document switch, or view close, `C4`).

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName as AssetIconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::*;
use serde_json::json;

use super::{PluginView, record_plugin_report};
use crate::shared::plugins::markup::Element;

/// Maximum decrypted audio attachment byte size accepted by `<refmd-audio>` (64 MiB).
pub const MAX_AUDIO_ATTACHMENT_BYTES: usize = 64 * 1024 * 1024;

/// Whether `path` carries a supported audio file extension.
pub fn is_audio_attachment_path(path: &str) -> bool {
    let lower = path.trim().to_ascii_lowercase();
    matches!(
        lower.rsplit_once('.').map(|(_, ext)| ext),
        Some("mp3" | "wav" | "ogg" | "oga" | "flac" | "m4a" | "aac" | "mp4" | "opus")
    )
}

/// Normalizes a relative document attachment reference (`./attachments/foo.mp3`,
/// `attachments/foo.mp3`, or `foo.mp3`) into the canonical `attachments/<name>`
/// map key, rejecting any URI scheme, absolute path, backslash, or `..` segment.
pub fn normalize_audio_attachment_key(raw: &str) -> Option<String> {
    let trimmed = raw.trim().split(['#', '?']).next().unwrap_or("").trim();
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed.contains('\\')
        || trimmed.bytes().any(|b| b.is_ascii_control())
    {
        return None;
    }
    // Reject any URI scheme (`http:`, `https:`, `data:`, `blob:`, `file:`, `attachment:`, etc.).
    let before_slash = trimmed.split('/').next().unwrap_or(trimmed);
    if before_slash.contains(':') {
        return None;
    }
    let rel = trimmed.strip_prefix("./").unwrap_or(trimmed);
    if rel.is_empty() {
        return None;
    }
    let mut clean_parts = Vec::new();
    for seg in rel.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return None;
        }
        clean_parts.push(seg);
    }
    if clean_parts.is_empty() {
        return None;
    }
    if clean_parts[0] == "attachments" {
        if clean_parts.len() < 2 {
            return None;
        }
        Some(clean_parts.join("/"))
    } else {
        Some(format!("attachments/{}", clean_parts.join("/")))
    }
}

fn format_mm_ss(secs: f64) -> String {
    let clamped = if secs.is_finite() && secs > 0.0 {
        secs.floor() as u64
    } else {
        0
    };
    let mins = clamped / 60;
    let rem = clamped % 60;
    format!("{mins:02}:{rem:02}")
}

fn extension_hint(key: &str) -> Option<&str> {
    key.rsplit_once('.').map(|(_, ext)| ext)
}

#[cfg(target_arch = "wasm32")]
fn audio_mime_for_key(key: &str) -> &'static str {
    match extension_hint(&key.to_ascii_lowercase()) {
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("ogg" | "oga" | "opus") => "audio/ogg",
        Some("flac") => "audio/flac",
        Some("m4a" | "mp4") => "audio/mp4",
        Some("aac") => "audio/aac",
        _ => "application/octet-stream",
    }
}

pub(super) struct AudioPlayerEntry {
    pub(super) attachment_key: String,
    pub(super) generation: u64,
    pub(super) looped: bool,
    pub(super) target_id: Option<String>,
    pub(super) emits_ended: bool,
    backend: PlatformAudioBackend,
}

impl AudioPlayerEntry {
    fn new(
        attachment_key: String,
        generation: u64,
        bytes: Arc<[u8]>,
        looped: bool,
        target_id: Option<String>,
        emits_ended: bool,
    ) -> Result<Self, String> {
        let backend = PlatformAudioBackend::new(&attachment_key, bytes, looped)?;
        Ok(Self {
            attachment_key,
            generation,
            looped,
            target_id,
            emits_ended,
            backend,
        })
    }

    pub(super) fn is_playing(&self) -> bool {
        self.backend.is_playing()
    }

    pub(super) fn duration_secs(&self) -> Option<f64> {
        self.backend.duration_secs()
    }

    pub(super) fn position_secs(&self) -> f64 {
        self.backend.position_secs()
    }

    fn set_looped(&mut self, looped: bool) {
        if self.looped != looped {
            self.looped = looped;
            self.backend.set_looped(looped);
        }
    }

    fn toggle_play(&mut self) -> bool {
        if self.backend.is_playing() {
            self.backend.pause();
            false
        } else {
            self.backend.play();
            true
        }
    }

    fn seek_fraction(&mut self, ratio: f64) {
        if let Some(total) = self.duration_secs().filter(|&d| d > 0.0) {
            let target = (total * ratio.clamp(0.0, 1.0)).max(0.0);
            self.backend.seek_secs(target);
        }
    }

    /// Checks whether a non-looped track reached natural completion since the
    /// last poll; if so, resets to paused and returns the track duration.
    pub(super) fn poll_ended(&mut self) -> Option<f64> {
        self.backend.poll_ended()
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct PlatformAudioBackend {
    _sink: Option<rodio::MixerDeviceSink>,
    /// Retained only in headless fallback mode when no OS audio sink exists.
    _headless_rx: Option<rodio::queue::SourcesQueueOutput>,
    player: rodio::Player,
    bytes: Arc<[u8]>,
    hint: Option<String>,
    duration: Option<f64>,
    looped: bool,
    playing: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl PlatformAudioBackend {
    fn new(key: &str, bytes: Arc<[u8]>, looped: bool) -> Result<Self, String> {
        use rodio::Source as _;

        let hint = extension_hint(key).map(|s| s.to_ascii_lowercase());
        // Probe format & duration in-memory first before touching audio devices.
        let probe = Self::build_decoder(&bytes, hint.as_deref())?;
        let duration = probe.total_duration().map(|d| d.as_secs_f64());

        let (sink, player, headless_rx) = match rodio::DeviceSinkBuilder::open_default_sink() {
            Ok(mut handle) => {
                handle.log_on_drop(false);
                let player = rodio::Player::connect_new(handle.mixer());
                player.pause();
                (Some(handle), player, None)
            }
            Err(_) => {
                let (player, rx) = rodio::Player::new();
                player.pause();
                (None, player, Some(rx))
            }
        };

        if looped && let Ok(looped_dec) = Self::build_looped_decoder(&bytes, hint.as_deref()) {
            player.append(looped_dec);
        } else {
            player.append(probe);
        }

        Ok(Self {
            _sink: sink,
            _headless_rx: headless_rx,
            player,
            bytes,
            hint,
            duration,
            looped,
            playing: false,
        })
    }

    fn build_decoder(
        bytes: &Arc<[u8]>,
        hint: Option<&str>,
    ) -> Result<rodio::Decoder<std::io::Cursor<Arc<[u8]>>>, String> {
        let mut builder = rodio::Decoder::builder()
            .with_data(std::io::Cursor::new(bytes.clone()))
            .with_byte_len(bytes.len() as u64)
            .with_seekable(true);
        if let Some(ext) = hint {
            builder = builder.with_hint(ext);
        }
        builder.build().map_err(|e| e.to_string())
    }

    fn build_looped_decoder(
        bytes: &Arc<[u8]>,
        hint: Option<&str>,
    ) -> Result<rodio::decoder::LoopedDecoder<std::io::Cursor<Arc<[u8]>>>, String> {
        let mut builder = rodio::Decoder::builder()
            .with_data(std::io::Cursor::new(bytes.clone()))
            .with_byte_len(bytes.len() as u64)
            .with_seekable(true);
        if let Some(ext) = hint {
            builder = builder.with_hint(ext);
        }
        builder.build_looped().map_err(|e| e.to_string())
    }

    fn requeue(&mut self) {
        self.player.stop();
        self.player.pause();
        if self.looped {
            if let Ok(dec) = Self::build_looped_decoder(&self.bytes, self.hint.as_deref()) {
                self.player.append(dec);
            }
        } else if let Ok(dec) = Self::build_decoder(&self.bytes, self.hint.as_deref()) {
            self.player.append(dec);
        }
    }

    fn is_playing(&self) -> bool {
        self.playing && !self.player.is_paused() && !self.player.empty()
    }

    fn duration_secs(&self) -> Option<f64> {
        self.duration
    }

    fn position_secs(&self) -> f64 {
        let pos = self.player.get_pos().as_secs_f64();
        match self.duration {
            Some(total) if total > 0.0 && self.looped => pos % total,
            Some(total) => pos.min(total),
            None => pos,
        }
    }

    fn set_looped(&mut self, looped: bool) {
        if self.looped == looped {
            return;
        }
        let was_active = !self.player.empty();
        let was_playing = self.is_playing();
        let pos = self.position_secs();
        self.looped = looped;
        if was_active {
            self.requeue();
            let _ = self.player.try_seek(Duration::from_secs_f64(pos.max(0.0)));
            if was_playing {
                self.player.play();
                self.playing = true;
            }
        }
    }

    fn play(&mut self) {
        if self.player.empty() {
            self.requeue();
        }
        self.player.play();
        self.playing = true;
    }

    fn pause(&mut self) {
        self.player.pause();
        self.playing = false;
    }

    fn seek_secs(&mut self, secs: f64) {
        if self.player.empty() {
            self.requeue();
        }
        let _ = self.player.try_seek(Duration::from_secs_f64(secs.max(0.0)));
    }

    fn poll_ended(&mut self) -> Option<f64> {
        if self.playing && !self.looped && self.player.empty() {
            self.playing = false;
            self.player.pause();
            return Some(self.duration.unwrap_or(0.0));
        }
        None
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for PlatformAudioBackend {
    fn drop(&mut self) {
        self.player.stop();
    }
}

#[cfg(target_arch = "wasm32")]
struct PlatformAudioBackend {
    el: web_sys::HtmlAudioElement,
    blob_url: String,
    playing: bool,
    looped: bool,
}

#[cfg(target_arch = "wasm32")]
impl PlatformAudioBackend {
    fn new(key: &str, bytes: Arc<[u8]>, looped: bool) -> Result<Self, String> {
        let u8_arr = js_sys::Uint8Array::from(bytes.as_ref());
        let parts = js_sys::Array::of1(&u8_arr);
        let bag = web_sys::BlobPropertyBag::new();
        bag.set_type(audio_mime_for_key(key));
        let blob = web_sys::Blob::new_with_u8_array_sequence_and_options(&parts, &bag)
            .map_err(|_| "failed to construct in-memory audio Blob".to_owned())?;
        let blob_url = web_sys::Url::create_object_url_with_blob(&blob)
            .map_err(|_| "failed to create audio Blob URL".to_owned())?;
        let el = match web_sys::HtmlAudioElement::new_with_src(&blob_url) {
            Ok(el) => el,
            Err(_) => {
                let _ = web_sys::Url::revoke_object_url(&blob_url);
                return Err("failed to initialize off-DOM audio element".to_owned());
            }
        };
        el.set_preload("metadata");
        el.set_loop(looped);
        Ok(Self {
            el,
            blob_url,
            playing: false,
            looped,
        })
    }

    fn is_playing(&self) -> bool {
        self.playing && !self.el.paused() && !self.el.ended()
    }

    fn duration_secs(&self) -> Option<f64> {
        let d = self.el.duration();
        (d.is_finite() && d > 0.0).then_some(d)
    }

    fn position_secs(&self) -> f64 {
        let pos = self.el.current_time();
        if pos.is_finite() && pos >= 0.0 {
            pos
        } else {
            0.0
        }
    }

    fn set_looped(&mut self, looped: bool) {
        self.looped = looped;
        self.el.set_loop(looped);
    }

    fn play(&mut self) {
        if self.el.ended() {
            self.el.set_current_time(0.0);
        }
        let _ = self.el.play();
        self.playing = true;
    }

    fn pause(&mut self) {
        let _ = self.el.pause();
        self.playing = false;
    }

    fn seek_secs(&mut self, secs: f64) {
        self.el.set_current_time(secs.max(0.0));
    }

    fn poll_ended(&mut self) -> Option<f64> {
        if self.playing && !self.looped && self.el.ended() {
            self.playing = false;
            return Some(self.duration_secs().unwrap_or(0.0));
        }
        None
    }
}

#[cfg(target_arch = "wasm32")]
impl Drop for PlatformAudioBackend {
    fn drop(&mut self) {
        let _ = self.el.pause();
        self.el.set_src("");
        self.el.load();
        let _ = web_sys::Url::revoke_object_url(&self.blob_url);
    }
}

impl PluginView {
    /// Caches decrypted audio bytes belonging to `self.document` (up to 64 MiB)
    /// so `<refmd-audio attachment="...">` can play them in memory without temp files.
    pub fn insert_attachment_audio(
        &mut self,
        key: String,
        bytes: Arc<[u8]>,
        cx: &mut Context<Self>,
    ) {
        if bytes.len() > MAX_AUDIO_ATTACHMENT_BYTES {
            return;
        }
        if let Some(normalized) = normalize_audio_attachment_key(&key) {
            if let Ok(mut map) = self.attachment_audios.lock() {
                map.insert(normalized, bytes);
            }
            self.attachment_generation = self.attachment_generation.wrapping_add(1);
            cx.notify();
        }
    }

    /// Immediately stops all active `<refmd-audio>` players and clears cached
    /// decrypted audio bytes for this view.
    pub(super) fn clear_attachment_audios(&mut self) {
        self.audio_poll_task = None;
        self.audio_players.borrow_mut().clear();
        if let Ok(mut map) = self.attachment_audios.lock() {
            map.clear();
        }
    }

    fn ensure_audio_poll(&mut self, cx: &mut Context<Self>) {
        if self.audio_poll_task.is_some() {
            return;
        }
        self.audio_poll_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let keep_going = this
                    .update(cx, |this, cx| {
                        let mut ended_events: Vec<(String, f64)> = Vec::new();
                        let mut any_playing = false;
                        {
                            let mut players = this.audio_players.borrow_mut();
                            for player in players.values_mut() {
                                if let Some(dur) = player.poll_ended()
                                    && player.emits_ended
                                    && let Some(id) = player.target_id.clone()
                                {
                                    ended_events.push((id, dur));
                                }
                                if player.is_playing() {
                                    any_playing = true;
                                }
                            }
                        }
                        for (id, dur) in ended_events {
                            this.event(&id, "ended", json!({ "duration": dur }), cx);
                        }
                        cx.notify();
                        if !any_playing {
                            this.audio_poll_task = None;
                            false
                        } else {
                            true
                        }
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        }));
    }

    pub(super) fn render_audio(
        &self,
        element: &Element,
        element_id: ElementId,
        refinement: StyleRefinement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let raw_attr = element.attribute("attachment").unwrap_or_default();
        let normalized_key = normalize_audio_attachment_key(raw_attr);
        if !raw_attr.trim().is_empty() && normalized_key.is_none() {
            record_plugin_report(
                &self.plugin,
                [format!(
                    "refmd-audio refused non-attachment source {raw_attr:?}; only relative document attachments are allowed"
                )],
            );
        }
        let allowed = self.can_render_document_attachments();
        let bytes_opt = if allowed {
            normalized_key.as_ref().and_then(|key| {
                self.attachment_audios
                    .lock()
                    .ok()
                    .and_then(|map| map.get(key).cloned())
            })
        } else {
            None
        };

        let display_title = element
            .attribute("aria-label")
            .or_else(|| element.attribute("title"))
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .or_else(|| {
                normalized_key
                    .as_deref()
                    .and_then(|k| k.rsplit('/').next())
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| crate::i18n::tr("plugins.audio_unavailable").to_string());

        let player_key = element
            .id()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{element_id:?}"));
        let looped = element.has("loop");
        let target_id = element.id().map(str::to_owned);
        let emits_play = target_id.is_some() && element.words("data-events").any(|w| w == "play");
        let emits_pause = target_id.is_some() && element.words("data-events").any(|w| w == "pause");
        let emits_ended = target_id.is_some() && element.words("data-events").any(|w| w == "ended");

        let mut ready_snapshot: Option<(bool, f64, Option<f64>)> = None;
        if let (Some(key), Some(bytes)) = (normalized_key.as_ref(), bytes_opt) {
            let mut players = self.audio_players.borrow_mut();
            let needs_init = players.get(&player_key).is_none_or(|existing| {
                &existing.attachment_key != key || existing.generation != self.attachment_generation
            });
            if needs_init {
                players.remove(&player_key);
                if let Ok(entry) = AudioPlayerEntry::new(
                    key.clone(),
                    self.attachment_generation,
                    bytes,
                    looped,
                    target_id.clone(),
                    emits_ended,
                ) {
                    players.insert(player_key.clone(), entry);
                }
            } else if let Some(existing) = players.get_mut(&player_key) {
                existing.set_looped(looped);
                existing.target_id = target_id.clone();
                existing.emits_ended = emits_ended;
            }
            if let Some(entry) = players.get(&player_key) {
                ready_snapshot = Some((
                    entry.is_playing(),
                    entry.position_secs(),
                    entry.duration_secs(),
                ));
            }
        } else {
            self.audio_players.borrow_mut().remove(&player_key);
        }

        let Some((is_playing, pos_secs, dur_secs)) = ready_snapshot else {
            let mut bar = h_flex()
                .id(element_id)
                .test_support()
                .w_full()
                .items_center()
                .gap_2p5()
                .px_3()
                .py_2()
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().secondary)
                .child(
                    Icon::new(AssetIconName::FileMusic)
                        .size(px(16.))
                        .text_color(cx.theme().muted_foreground),
                )
                .child(
                    Label::new(crate::i18n::tr("plugins.audio_unavailable"))
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .truncate(),
                );
            bar.style().refine(&refinement);
            return bar.into_any_element();
        };

        let icon_name = if is_playing {
            crate::shared::plugins::icon::named("pause").unwrap_or(AssetIconName::FileMusic)
        } else {
            crate::shared::plugins::icon::named("play").unwrap_or(AssetIconName::FileMusic)
        };
        let btn_label = if is_playing {
            crate::i18n::tr("plugins.audio_pause")
        } else {
            crate::i18n::tr("plugins.audio_play")
        };
        let time_readout = match dur_secs {
            Some(total) => format!("{} / {}", format_mm_ss(pos_secs), format_mm_ss(total)),
            None => format_mm_ss(pos_secs),
        };
        let progress_pct = dur_secs
            .filter(|&d| d > 0.0)
            .map(|total| ((pos_secs / total).clamp(0.0, 1.0) * 100.0) as f32)
            .unwrap_or(0.0);

        let toggle_id = SharedString::from(format!("refmd-audio-toggle-{player_key}"));
        let toggle_key = player_key.clone();
        let toggle_target = target_id.clone();
        let play_button = Button::new(toggle_id)
            .small()
            .outline()
            .icon(Icon::new(icon_name))
            .tooltip(btn_label)
            .on_click(cx.listener(move |this, _, _, cx| {
                let mut outcome = None;
                if let Some(player) = this.audio_players.borrow_mut().get_mut(&toggle_key) {
                    let now_playing = player.toggle_play();
                    outcome = Some((now_playing, player.position_secs(), player.duration_secs()));
                }
                if let Some((now_playing, pos, dur)) = outcome {
                    if now_playing {
                        this.ensure_audio_poll(cx);
                        if emits_play && let Some(ref id) = toggle_target {
                            this.event(id, "play", json!({ "position": pos, "duration": dur }), cx);
                        }
                    } else if emits_pause && let Some(ref id) = toggle_target {
                        this.event(id, "pause", json!({ "position": pos, "duration": dur }), cx);
                    }
                    cx.notify();
                }
            }));

        let track_bounds: std::rc::Rc<std::cell::Cell<Option<Bounds<Pixels>>>> =
            std::rc::Rc::default();
        let bounds_for_canvas = track_bounds.clone();
        let seek_key = player_key.clone();
        let progress_track = div()
            .id(SharedString::from(format!(
                "refmd-audio-track-{player_key}"
            )))
            .w_full()
            .h(px(6.))
            .rounded_full()
            .bg(cx.theme().border)
            .overflow_hidden()
            .cursor_pointer()
            .relative()
            .child(
                canvas(
                    move |bounds, _, _| {
                        bounds_for_canvas.set(Some(bounds));
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(
                div()
                    .h_full()
                    .w(relative(progress_pct / 100.0))
                    .rounded_full()
                    .bg(cx.theme().primary),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    if let Some(bounds) = track_bounds.get() {
                        let width = f32::from(bounds.size.width);
                        if width > 1.0 {
                            let rel_x = f32::from(ev.position.x - bounds.origin.x);
                            let ratio = f64::from((rel_x / width).clamp(0.0, 1.0));
                            if let Some(player) = this.audio_players.borrow_mut().get_mut(&seek_key)
                            {
                                player.seek_fraction(ratio);
                                cx.notify();
                            }
                        }
                    }
                }),
            );

        let mut container = h_flex()
            .id(element_id)
            .test_support()
            .w_full()
            .items_center()
            .gap_3()
            .px_3()
            .py_2()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().secondary)
            .role(Role::Region)
            .aria_label(display_title.clone())
            .child(play_button)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                Label::new(display_title)
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(cx.theme().foreground)
                                    .truncate(),
                            )
                            .child(
                                Label::new(time_readout)
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground),
                            ),
                    )
                    .child(progress_track),
            );
        container.style().refine(&refinement);
        container.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{is_audio_attachment_path, normalize_audio_attachment_key};

    #[test]
    fn normalize_audio_attachment_key_accepts_relative_attachments_and_rejects_external_or_traversal()
     {
        assert_eq!(
            normalize_audio_attachment_key("./attachments/voice.mp3").as_deref(),
            Some("attachments/voice.mp3")
        );
        assert_eq!(
            normalize_audio_attachment_key("attachments/clips/take1.wav#t=2").as_deref(),
            Some("attachments/clips/take1.wav")
        );
        assert_eq!(
            normalize_audio_attachment_key("memo.ogg").as_deref(),
            Some("attachments/memo.ogg")
        );

        for forbidden in [
            "",
            "   ",
            "attachments",
            "attachments/",
            "https://evil.example/track.mp3",
            "http://127.0.0.1:8080/a.wav",
            "data:audio/wav;base64,AAAA",
            "blob:https://app.refmd.io/123",
            "file:///etc/passwd",
            "attachment:ws.doc.att",
            "../secret.wav",
            "attachments/../secret.wav",
            "/abs/path.mp3",
            "attachments\\win.mp3",
        ] {
            assert_eq!(
                normalize_audio_attachment_key(forbidden),
                None,
                "{forbidden:?} must be rejected"
            );
        }
        assert!(is_audio_attachment_path("attachments/demo.mp3"));
        assert!(is_audio_attachment_path("attachments/demo.FLAC"));
        assert!(!is_audio_attachment_path("attachments/photo.png"));
    }
}
