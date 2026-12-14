//! Editor extensions and inline parts (docs/plugins.md, sections 6.4 and
//! 6.5): block context detection for `editor.key`, edit application, paste
//! MIME matching for `editor.paste`, `decoration.activate`, and inline
//! pattern matching outside code blocks for `inline.render`.

use std::collections::BTreeMap;
use std::ops::Range;
use std::path::PathBuf;
use std::time::Duration;

use base64ct::{Base64, Encoding as _};
use gpui_kit::*;
use serde_json::{Value, json};

use super::decorations::Decoration;
use super::{document_id, editor_keys, editor_paste_handlers, enabled, inline_parts};
use crate::shared::layout::Mode;
use crate::shared::workbench::{Hooks, Workbench};

/// Maximum time the editor waits for `editor.key` before acting as usual (6.5).
pub const KEY_TIMEOUT: Duration = Duration::from_millis(100);

/// One edit returned by `editor.key`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextEdit {
    pub start: usize,
    pub end: usize,
    pub insert: String,
}

/// The Markdown block context at byte `offset` in `text`, and the byte range
/// of the block around it (section 6.5).
pub fn block_context(text: &str, offset: usize) -> (&'static str, Range<usize>) {
    let offset = offset.min(text.len());
    if let Some(end) = refmd_markdown::front_matter::end(text)
        && offset < end
    {
        return ("front_matter", 0..end);
    }
    let mut fence: Option<(char, usize, usize)> = None;
    let mut math_start: Option<usize> = None;
    let mut pos = 0;
    let mut line_range = 0..0;
    let mut line_text = "";
    for line in text.split_inclusive('\n') {
        let end = pos + line.len();
        let trimmed = line.trim();
        let inside = offset >= pos && (offset < end || (end == text.len() && offset == end));
        if let Some((ch, count, start)) = fence {
            let closes = trimmed.len() >= count && trimmed.chars().all(|c| c == ch);
            if closes {
                if offset >= start && offset <= end {
                    return ("code", start..end);
                }
                fence = None;
            }
        } else if let Some(start) = math_start {
            if trimmed == "$$" {
                if offset >= start && offset <= end {
                    return ("math", start..end);
                }
                math_start = None;
            }
        } else if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            let ch = trimmed.chars().next().unwrap();
            let count = trimmed.chars().take_while(|&c| c == ch).count();
            fence = Some((ch, count, pos));
        } else if trimmed == "$$" {
            math_start = Some(pos);
        }
        if inside {
            line_range = pos..end;
            line_text = line;
        }
        pos = end;
    }
    if let Some((_, _, start)) = fence
        && offset >= start
    {
        return ("code", start..text.len());
    }
    if let Some(start) = math_start
        && offset >= start
    {
        return ("math", start..text.len());
    }
    let trimmed = line_text.trim_start();
    if is_heading(trimmed) {
        return ("heading", line_range);
    }
    if trimmed.starts_with('|') {
        return (
            "table",
            expand_block(text, line_range, |l| l.trim_start().starts_with('|')),
        );
    }
    if is_list_item(trimmed) {
        return (
            "list",
            expand_block(text, line_range, |l| {
                let t = l.trim_start();
                is_list_item(t) || (!t.is_empty() && l.starts_with([' ', '\t']))
            }),
        );
    }
    (
        "paragraph",
        expand_block(text, line_range, |l| !l.trim().is_empty()),
    )
}

fn is_heading(trimmed: &str) -> bool {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    (1..=6).contains(&hashes) && trimmed.as_bytes().get(hashes) == Some(&b' ')
}

fn is_list_item(trimmed: &str) -> bool {
    if let Some(rest) = trimmed.strip_prefix(['-', '*', '+']) {
        return rest.starts_with(' ') || rest.starts_with('\t');
    }
    let digits = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    digits > 0
        && matches!(trimmed.as_bytes().get(digits), Some(b'.' | b')'))
        && matches!(trimmed.as_bytes().get(digits + 1), Some(b' ' | b'\t'))
}

fn expand_block(text: &str, seed: Range<usize>, keep: impl Fn(&str) -> bool) -> Range<usize> {
    let mut start = seed.start;
    while start > 0 {
        let prev_end = start;
        let prev_start = text[..prev_end.saturating_sub(1)]
            .rfind('\n')
            .map_or(0, |i| i + 1);
        if keep(&text[prev_start..prev_end]) {
            start = prev_start;
        } else {
            break;
        }
    }
    let mut end = seed.end;
    while end < text.len() {
        let next_end = text[end..].find('\n').map_or(text.len(), |i| end + i + 1);
        if keep(&text[end..next_end]) {
            end = next_end;
        } else {
            break;
        }
    }
    start..end
}

/// Applies non-overlapping UTF-8 byte edits to `text`.
pub fn apply_edits(text: &str, raw: &[Value]) -> Option<String> {
    let mut edits: Vec<TextEdit> = Vec::with_capacity(raw.len());
    for edit in raw {
        let start = usize::try_from(edit["start"].as_u64()?).ok()?;
        let end = usize::try_from(edit["end"].as_u64()?).ok()?;
        let insert = edit["insert"].as_str()?.to_owned();
        if start > end
            || end > text.len()
            || !text.is_char_boundary(start)
            || !text.is_char_boundary(end)
        {
            return None;
        }
        edits.push(TextEdit { start, end, insert });
    }
    edits.sort_by_key(|edit| (edit.start, edit.end));
    for pair in edits.windows(2) {
        if pair[0].end > pair[1].start {
            return None;
        }
    }
    let mut out = text.to_owned();
    for edit in edits.into_iter().rev() {
        out.replace_range(edit.start..edit.end, &edit.insert);
    }
    Some(out)
}

/// Whether `mime` matches a declared pattern such as `"image/*"` or `"text/uri-list"`.
pub fn mime_matches(pattern: &str, mime: &str) -> bool {
    let pattern = pattern.trim().to_ascii_lowercase();
    let mime = mime
        .split(';')
        .next()
        .unwrap_or(mime)
        .trim()
        .to_ascii_lowercase();
    if pattern == "*/*" || pattern == mime {
        return true;
    }
    if let Some(prefix) = pattern.strip_suffix("/*") {
        return mime
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'));
    }
    false
}

/// Finds matches of regex `pattern` in `text`, skipping front matter and
/// fenced code blocks (section 6.4).
pub fn find_inline_matches(text: &str, pattern: &str) -> Vec<(Range<usize>, String)> {
    let Ok(regex) = regex::Regex::new(pattern) else {
        return Vec::new();
    };
    let mut masked = refmd_markdown::front_matter::mask(text).into_owned();
    // Blank fenced code blocks with spaces so byte offsets remain exact.
    let mut fence: Option<(char, usize)> = None;
    let mut pos = 0;
    let mut ranges = Vec::new();
    for line in text.split_inclusive('\n') {
        let end = pos + line.len();
        let trimmed = line.trim();
        if let Some((ch, count)) = fence {
            ranges.push(pos..end);
            if trimmed.len() >= count && trimmed.chars().all(|c| c == ch) {
                fence = None;
            }
        } else if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            let ch = trimmed.chars().next().unwrap();
            let count = trimmed.chars().take_while(|&c| c == ch).count();
            fence = Some((ch, count));
            ranges.push(pos..end);
        }
        pos = end;
    }
    for range in ranges {
        let spaces = " ".repeat(range.len());
        masked.replace_range(range, &spaces);
    }
    regex
        .find_iter(&masked)
        .take(500)
        .map(|found| (found.range(), found.as_str().to_owned()))
        .collect()
}

/// One inline replacement rendered by a plugin (section 6.4).
#[derive(Clone, Debug, PartialEq)]
pub enum InlineRender {
    Class {
        plugin: String,
        part: String,
        class: String,
        click: bool,
        matched: String,
    },
    View {
        plugin: String,
        part: String,
        template: String,
        data: Value,
    },
}

/// Parses the `results` array returned by `inline.render`.
#[cfg(test)]
pub fn parse_inline_results(
    plugin: &str,
    part: &str,
    matches: &[(Range<usize>, String)],
    answer: &Value,
) -> Vec<(Range<usize>, InlineRender)> {
    let tagged: Vec<(String, Range<usize>, String)> = matches
        .iter()
        .map(|(range, matched)| (part.to_owned(), range.clone(), matched.clone()))
        .collect();
    parse_inline_results_batch(plugin, &tagged, answer)
}

/// Parses the `results` array returned by `inline.render` for a batch of
/// `(part_id, range, matched_text)` matches belonging to one plugin.
pub fn parse_inline_results_batch(
    plugin: &str,
    matches: &[(String, Range<usize>, String)],
    answer: &Value,
) -> Vec<(Range<usize>, InlineRender)> {
    let Some(results) = answer["results"].as_array() else {
        return Vec::new();
    };
    matches
        .iter()
        .zip(results.iter())
        .filter_map(|((part, range, matched), result)| {
            if let Some(class) = result["class"].as_str() {
                return Some((
                    range.clone(),
                    InlineRender::Class {
                        plugin: plugin.to_owned(),
                        part: part.clone(),
                        class: class.to_owned(),
                        click: result["click"] == Value::Bool(true),
                        matched: matched.clone(),
                    },
                ));
            }
            if let Some(template) = result["template"].as_str() {
                return Some((
                    range.clone(),
                    InlineRender::View {
                        plugin: plugin.to_owned(),
                        part: part.clone(),
                        template: template.to_owned(),
                        data: result["data"].clone(),
                    },
                ));
            }
            None
        })
        .collect()
}

/// Fallback action run when no plugin handles `editor.paste`.
pub enum PasteFallback {
    Clipboard(ClipboardItem),
    Dropped(Vec<PathBuf>),
    DroppedBytes(Vec<(String, Vec<u8>)>),
}

/// Computes the minimal `(start, old_end, new_slice)` diff between `old` and
/// `new` at UTF-8 character boundaries so replacing it is a single undo step.
fn minimal_diff<'a>(old: &str, new: &'a str) -> (Range<usize>, &'a str) {
    let mut prefix = old
        .bytes()
        .zip(new.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    while prefix > 0 && (!old.is_char_boundary(prefix) || !new.is_char_boundary(prefix)) {
        prefix -= 1;
    }
    let old_rest = &old[prefix..];
    let new_rest = &new[prefix..];
    let mut suffix = old_rest
        .bytes()
        .rev()
        .zip(new_rest.bytes().rev())
        .take_while(|(a, b)| a == b)
        .count();
    while suffix > 0
        && (!old.is_char_boundary(old.len() - suffix) || !new.is_char_boundary(new.len() - suffix))
    {
        suffix -= 1;
    }
    (prefix..old.len() - suffix, &new[prefix..new.len() - suffix])
}

fn image_mime(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Png => "image/png",
        ImageFormat::Jpeg => "image/jpeg",
        ImageFormat::Webp => "image/webp",
        ImageFormat::Gif => "image/gif",
        ImageFormat::Svg => "image/svg+xml",
        ImageFormat::Bmp => "image/bmp",
        ImageFormat::Tiff => "image/tiff",
        ImageFormat::Ico => "image/x-icon",
        _ => "image/png",
    }
}

fn looks_like_uri_list(text: &str) -> bool {
    let mut saw_uri = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with("http://")
            || trimmed.starts_with("https://")
            || trimmed.starts_with("file://")
        {
            saw_uri = true;
        } else {
            return false;
        }
    }
    saw_uri
}

/// Converts a clipboard item into `(mime, text, content)` tuples for `editor.paste`.
pub fn clipboard_paste_items(
    item: &ClipboardItem,
) -> Vec<(String, Option<String>, Option<Vec<u8>>)> {
    let mut out = Vec::new();
    if let Some(text) = item.text()
        && !text.is_empty()
    {
        if looks_like_uri_list(&text) {
            out.push(("text/uri-list".to_owned(), Some(text.clone()), None));
        }
        out.push(("text/plain".to_owned(), Some(text), None));
    }
    for entry in item.entries() {
        match entry {
            ClipboardEntry::Image(image) if !image.bytes.is_empty() => {
                out.push((
                    image_mime(image.format).to_owned(),
                    None,
                    Some(image.bytes.clone()),
                ));
            }
            #[cfg(not(target_arch = "wasm32"))]
            ClipboardEntry::ExternalPaths(paths) => {
                for path in paths.paths() {
                    if path.is_file()
                        && let Ok(bytes) = std::fs::read(path)
                        && !bytes.is_empty()
                    {
                        let name = path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        let mime = crate::shared::attachments::media_type(&name).to_owned();
                        out.push((mime, None, Some(bytes)));
                    }
                }
            }
            _ => {}
        }
    }
    out
}

impl<B: Hooks> Workbench<B> {
    /// Activates the first decoration with an `id` covering the caret in the
    /// active editor (`decoration.activate`, section 6.5).
    pub fn activate_decoration_at_caret(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(host) = self.plugin_host() else {
            return false;
        };
        let Some(editor) = self.editor.clone() else {
            return false;
        };
        let doc_pair = {
            let editor = editor.read(cx);
            (editor.workspace(), editor.resource())
        };
        let cursor = if matches!(self.mode(), Some(Mode::Rendered | Mode::Source)) {
            self.active_tab()
                .and_then(|open| open.rendered.as_ref())
                .and_then(|rendered| rendered.read(cx).caret_offset(cx))
                .unwrap_or_else(|| editor.read(cx).body().read(cx).cursor())
        } else {
            editor.read(cx).body().read(cx).cursor()
        };
        let Some(decoration) = self
            .plugins
            .decorations
            .as_ref()
            .filter(|(doc, _, _)| *doc == doc_pair)
            .and_then(|(_, _, list)| {
                list.iter().find(|dec| {
                    dec.id.is_some() && dec.range.start <= cursor && cursor <= dec.range.end
                })
            })
            .cloned()
        else {
            return false;
        };
        self.activate_decoration(host, doc_pair, decoration, window, cx);
        true
    }

    fn activate_decoration(
        &mut self,
        host: super::Host,
        doc_pair: (crate::shared::model::ItemId, crate::shared::model::ItemId),
        decoration: Decoration,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = decoration.id else {
            return;
        };
        let doc = document_id(doc_pair.0, doc_pair.1);
        let reply = host.request(
            &decoration.plugin,
            "decoration.activate",
            json!({
                "document": doc,
                "decoration": id,
            }),
            vec![doc.clone()],
            cx,
        );
        let plugin = decoration.plugin;
        cx.spawn_in(window, async move |this, cx| {
            let Ok(answer) = reply.await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.after_plugin_request(window, cx);
                this.handle_command_answer(
                    host,
                    plugin,
                    id.clone(),
                    id,
                    answer,
                    vec![doc],
                    window,
                    cx,
                );
            });
        })
        .detach();
    }

    /// Asks plugins that declared `editor.keys` matching `keystroke` and the
    /// caret's block context (`editor.key`, section 6.5). If no plugin handles
    /// it within [`KEY_TIMEOUT`], replays the keystroke on the editor.
    pub fn dispatch_plugin_editor_key(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.plugins.replaying_plugin_key {
            return false;
        }
        let Some(host) = self.plugin_host() else {
            return false;
        };
        let Some(editor) = self.editor.clone() else {
            return false;
        };
        let (doc, text, selection) = {
            let ed = editor.read(cx);
            if !ed.editable() {
                return false;
            }
            let body = ed.body().read(cx);
            if body.is_composing() {
                return false;
            }
            let range = body.selected_range();
            (
                document_id(ed.workspace(), ed.resource()),
                body.value().to_string(),
                (range.start, range.end),
            )
        };
        let (context_name, block_range) = block_context(&text, selection.0);
        let canonical = crate::shared::commands::canonical(keystroke);
        let printable = (!keystroke.modifiers.control
            && !keystroke.modifiers.alt
            && !keystroke.modifiers.platform)
            .then_some(keystroke.key_char.as_deref())
            .flatten()
            .filter(|ch| !ch.is_empty());
        let printable_lower = printable.map(str::to_ascii_lowercase);
        let matching: Vec<(String, String)> = editor_keys(&enabled(host.as_ref()))
            .into_iter()
            .filter_map(|spec| {
                let context_ok = spec
                    .contexts
                    .iter()
                    .any(|ctx| ctx == "any" || ctx == context_name);
                if !context_ok {
                    return None;
                }
                if spec.key == canonical {
                    Some((spec.plugin, canonical.clone()))
                } else if printable_lower.as_deref() == Some(spec.key.as_str()) {
                    Some((spec.plugin, printable.unwrap_or(&canonical).to_owned()))
                } else {
                    None
                }
            })
            .collect();
        if matching.is_empty() {
            return false;
        }
        let replies: Vec<_> = matching
            .into_iter()
            .map(|(plugin, matched_key)| {
                let params = json!({
                    "key": matched_key,
                    "context": context_name,
                    "document": doc,
                    "block": {
                        "start": block_range.start,
                        "end": block_range.end,
                        "text": &text[block_range.clone()],
                    },
                    "selection": { "start": selection.0, "end": selection.1 },
                });
                host.request(&plugin, "editor.key", params, vec![doc.clone()], cx)
            })
            .collect();
        let replay = keystroke.clone();
        cx.spawn_in(window, async move |this, cx| {
            let mut handled = false;
            for reply in replies {
                let timer = std::pin::pin!(cx.background_executor().timer(KEY_TIMEOUT));
                let answer = futures::future::select(reply, timer).await;
                let Ok(answer) = (match answer {
                    futures::future::Either::Left((result, _)) => result,
                    futures::future::Either::Right(_) => continue,
                }) else {
                    continue;
                };
                if answer["handled"] != Value::Bool(true) {
                    continue;
                }
                handled = true;
                let _ = this.update_in(cx, |this, window, cx| {
                    let Some(editor) = this.editor.clone() else {
                        return;
                    };
                    if let Some(edits) = answer["edits"].as_array() {
                        let current = editor.read(cx).body().read(cx).value().to_string();
                        if let Some(updated) = apply_edits(&current, edits) {
                            let (replace_range, slice) = minimal_diff(&current, &updated);
                            let slice = slice.to_owned();
                            let body = editor.read(cx).body().clone();
                            body.update(cx, |body, cx| {
                                body.set_selected_range(replace_range, cx);
                                body.replace(slice, window, cx);
                                if let (Some(start), Some(end)) = (
                                    answer["selection"]["start"].as_u64(),
                                    answer["selection"]["end"].as_u64(),
                                ) {
                                    let len = body.value().len();
                                    let mut s = (start as usize).min(len);
                                    let mut e = (end as usize).min(len);
                                    let val = body.value();
                                    while !val.is_char_boundary(s) {
                                        s -= 1;
                                    }
                                    while !val.is_char_boundary(e) {
                                        e -= 1;
                                    }
                                    body.set_selected_range(s.min(e)..s.max(e), cx);
                                }
                            });
                            editor.update(cx, |editor, cx| editor.save_now(cx));
                        }
                    }
                    this.after_plugin_request(window, cx);
                });
                break;
            }
            if !handled {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.plugins.replaying_plugin_key = true;
                    let result = window.dispatch_event(
                        PlatformInput::KeyDown(KeyDownEvent {
                            keystroke: replay.clone(),
                            is_held: false,
                            prefer_character_input: false,
                        }),
                        cx,
                    );
                    this.plugins.replaying_plugin_key = false;
                    if result.propagate
                        && !replay.modifiers.control
                        && !replay.modifiers.alt
                        && !replay.modifiers.platform
                        && let Some(ch) = replay.key_char.as_deref()
                        && !ch.is_empty()
                        && let Some(editor) = this.editor.clone()
                    {
                        let body = editor.read(cx).body().clone();
                        body.update(cx, |body, cx| {
                            body.replace(ch.to_owned(), window, cx);
                        });
                    }
                });
            }
        })
        .detach();
        true
    }

    /// Asks plugins that declared `editor.paste` matching clipboard `item`'s
    /// MIME types before default paste handling.
    pub fn dispatch_plugin_clipboard_paste(
        &mut self,
        item: &ClipboardItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let items = clipboard_paste_items(item);
        if items.is_empty() {
            return false;
        }
        self.dispatch_plugin_editor_paste(
            items,
            false,
            PasteFallback::Clipboard(item.clone()),
            window,
            cx,
        )
    }

    /// Asks plugins that declared `editor.paste` matching dropped `paths`'s
    /// MIME types before default attachment upload.
    pub fn dispatch_plugin_editor_drop(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(host) = self.plugin_host() else {
            return false;
        };
        let handlers = editor_paste_handlers(&enabled(host.as_ref()));
        if handlers.is_empty() {
            return false;
        }
        let mut items = Vec::new();
        for path in &paths {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let mime = crate::shared::attachments::media_type(&name).to_owned();
            let matches_any = handlers
                .iter()
                .any(|(_, patterns)| patterns.iter().any(|p| mime_matches(p, &mime)));
            if !matches_any {
                continue;
            }
            #[cfg(not(target_arch = "wasm32"))]
            let bytes = std::fs::read(path).ok();
            #[cfg(target_arch = "wasm32")]
            let bytes: Option<Vec<u8>> = None;
            items.push((mime, None, bytes));
        }
        if items.is_empty() {
            return false;
        }
        self.dispatch_plugin_editor_paste(items, true, PasteFallback::Dropped(paths), window, cx)
    }

    /// Asks plugins that declared `editor.paste` matching dropped `(name, bytes)`
    /// MIME types before default attachment upload (used by Web DataTransfer drops).
    pub fn dispatch_plugin_editor_drop_bytes(
        &mut self,
        files: Vec<(String, Vec<u8>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(host) = self.plugin_host() else {
            return false;
        };
        let handlers = editor_paste_handlers(&enabled(host.as_ref()));
        if handlers.is_empty() {
            return false;
        }
        let mut items = Vec::new();
        for (name, bytes) in &files {
            let mime = crate::shared::attachments::media_type(name).to_owned();
            let matches_any = handlers
                .iter()
                .any(|(_, patterns)| patterns.iter().any(|p| mime_matches(p, &mime)));
            if matches_any {
                items.push((mime, None, Some(bytes.clone())));
            }
        }
        if items.is_empty() {
            return false;
        }
        self.dispatch_plugin_editor_paste(
            items,
            true,
            PasteFallback::DroppedBytes(files),
            window,
            cx,
        )
    }

    /// Asks plugins that declared `editor.paste` matching any of `items`'s
    /// MIME types (`editor.paste`, section 6.5).
    pub fn dispatch_plugin_editor_paste(
        &mut self,
        items: Vec<(String, Option<String>, Option<Vec<u8>>)>,
        drop: bool,
        fallback: PasteFallback,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(host) = self.plugin_host() else {
            return false;
        };
        let Some(editor) = self.editor.clone() else {
            return false;
        };
        if !editor.read(cx).editable() {
            return false;
        }
        let matching: Vec<String> = editor_paste_handlers(&enabled(host.as_ref()))
            .into_iter()
            .filter(|(_, patterns)| {
                items
                    .iter()
                    .any(|(mime, _, _)| patterns.iter().any(|p| mime_matches(p, mime)))
            })
            .map(|(plugin, _)| plugin)
            .collect();
        if matching.is_empty() {
            return false;
        }
        let (workspace, resource, selection) = {
            let ed = editor.read(cx);
            let range = ed.body().read(cx).selected_range();
            (ed.workspace(), ed.resource(), (range.start, range.end))
        };
        let doc = document_id(workspace, resource);
        let payload_items: Vec<Value> = items
            .into_iter()
            .map(|(mime, text, content)| {
                let mut obj = json!({ "type": mime });
                if let Some(text) = text {
                    obj["text"] = text.into();
                }
                if let Some(bytes) = content {
                    obj["content"] = Base64::encode_string(&bytes).into();
                }
                obj
            })
            .collect();
        let params = json!({
            "document": doc,
            "selection": { "start": selection.0, "end": selection.1 },
            "items": payload_items,
            "drop": drop,
        });
        let replies: Vec<_> = matching
            .into_iter()
            .map(|plugin| {
                host.request(
                    &plugin,
                    "editor.paste",
                    params.clone(),
                    vec![doc.clone()],
                    cx,
                )
            })
            .collect();
        let backend = self.backend.clone();
        cx.spawn_in(window, async move |this, cx| {
            let mut handled = false;
            for reply in replies {
                let Ok(answer) = reply.await else {
                    continue;
                };
                if answer["handled"] != Value::Bool(true) {
                    continue;
                }
                handled = true;
                let mut insert = answer["insert"].as_str().unwrap_or_default().to_owned();
                if let Some(attachments) = answer["attachments"].as_array() {
                    for (index, att) in attachments.iter().enumerate() {
                        let Some(content) = att["content"].as_str() else {
                            continue;
                        };
                        let Ok(bytes) = Base64::decode_vec(content) else {
                            continue;
                        };
                        let name = att["name"]
                            .as_str()
                            .unwrap_or("attachment")
                            .replace(['[', ']'], "");
                        let Ok((_, path)) = backend
                            .attach_bytes(workspace, resource, name.clone(), bytes)
                            .await
                        else {
                            continue;
                        };
                        let media = att["type"].as_str().unwrap_or("application/octet-stream");
                        let link = if media.starts_with("image/") {
                            format!("![{name}]({path})")
                        } else {
                            format!("[{name}]({path})")
                        };
                        insert =
                            insert.replace(&format!("{{{{attachment:{}}}}}", index + 1), &link);
                    }
                }
                let _ = this.update_in(cx, |this, window, cx| {
                    if let Some(editor) = this.editor.clone() {
                        let body = editor.read(cx).body().clone();
                        body.update(cx, |body, cx| {
                            body.replace(insert, window, cx);
                        });
                        editor.update(cx, |editor, cx| editor.save_now(cx));
                    }
                    this.after_plugin_request(window, cx);
                });
                break;
            }
            if !handled {
                let _ = this.update_in(cx, |this, window, cx| match fallback {
                    PasteFallback::Clipboard(item) => {
                        let Some(editor) = this.editor.clone() else {
                            return;
                        };
                        let attachments = crate::shared::editor::clipboard_attachments_from(&item);
                        if !attachments.is_empty() {
                            editor.update(cx, |editor, cx| {
                                editor.attach_pasted_items(attachments, None, window, cx);
                            });
                        } else if let Some(text) = item.text() {
                            let body = editor.read(cx).body().clone();
                            body.update(cx, |body, cx| {
                                body.replace(text, window, cx);
                            });
                        }
                    }
                    PasteFallback::Dropped(paths) => {
                        B::attach_dropped(this, paths, window, cx);
                    }
                    PasteFallback::DroppedBytes(files) => {
                        this.attach_dropped_bytes_direct(files, window, cx);
                    }
                });
            }
        })
        .detach();
        true
    }

    /// Evaluates inline parts (`contributes.inline`, section 6.4) for a
    /// Markdown document, grouping matches per plugin and sending
    /// `{"pattern", "text", "start", "end"}` objects as specified.
    pub async fn render_inline_parts(
        host: super::Host,
        document: String,
        text: String,
        cx: &gpui_kit::AsyncApp,
    ) -> Vec<(Range<usize>, InlineRender)> {
        let parts = inline_parts(&enabled(host.as_ref()));
        let mut by_plugin: BTreeMap<String, Vec<(String, Range<usize>, String)>> = BTreeMap::new();
        for part in parts {
            let matches = find_inline_matches(&text, &part.pattern);
            if matches.is_empty() {
                continue;
            }
            let entry = by_plugin.entry(part.plugin).or_default();
            for (range, matched) in matches {
                entry.push((part.id.clone(), range, matched));
            }
        }
        let mut out = Vec::new();
        for (plugin, mut matches) in by_plugin {
            matches.sort_by_key(|(_, range, _)| (range.start, range.end));
            let payload_matches: Vec<Value> = matches
                .iter()
                .map(|(part_id, range, matched)| {
                    json!({
                        "pattern": part_id,
                        "text": matched,
                        "start": range.start,
                        "end": range.end,
                    })
                })
                .collect();
            let reply = cx.update(|cx: &mut App| {
                host.request(
                    &plugin,
                    "inline.render",
                    json!({
                        "document": document,
                        "matches": payload_matches,
                    }),
                    vec![document.clone()],
                    cx,
                )
            });
            if let Ok(answer) = reply.await {
                out.extend(parse_inline_results_batch(&plugin, &matches, &answer));
            }
        }
        out.sort_by_key(|(range, _)| (range.start, range.end));
        out
    }

    /// Evaluates inline parts for the active document and pushes them to its
    /// rendered/preview view.
    pub fn refresh_inline_parts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.plugin_host() else {
            return;
        };
        if inline_parts(&enabled(host.as_ref())).is_empty() {
            if self.plugins.inline_renders.take().is_some() {
                self.apply_inline_renders(cx);
            }
            return;
        }
        let Some(editor) = self.editor.clone() else {
            return;
        };
        let (workspace, resource, text) = {
            let ed = editor.read(cx);
            (
                ed.workspace(),
                ed.resource(),
                ed.body().read(cx).value().to_string(),
            )
        };
        let document = document_id(workspace, resource);
        self.plugins.inline_rendering = Some(cx.spawn_in(window, async move |this, cx| {
            let rendered = Self::render_inline_parts(host, document, text.clone(), cx).await;
            this.update(cx, |this, cx| {
                this.plugins.inline_renders = Some(((workspace, resource), text, rendered));
                this.apply_inline_renders(cx);
            })
            .ok();
        }));
    }

    /// Pushes evaluated inline part renders to any open rendered/preview view
    /// showing the active document.
    pub(crate) fn apply_inline_renders(&mut self, cx: &mut Context<Self>) {
        let Some(host) = self.plugin_host() else {
            return;
        };
        let Some(editor) = self.editor.clone() else {
            return;
        };
        let (workspace, resource, current_text) = {
            let ed = editor.read(cx);
            (
                ed.workspace(),
                ed.resource(),
                ed.body().read(cx).value().to_string(),
            )
        };
        let doc_pair = (workspace, resource);
        let renders = match &self.plugins.inline_renders {
            Some((doc, text, list)) if *doc == doc_pair && *text == current_text => list.clone(),
            _ => Vec::new(),
        };
        let doc_id = document_id(workspace, resource);
        let workbench = Some(cx.entity().downgrade());
        for (&(_, ws, res), open) in &self.editing.open {
            if (ws, res) == doc_pair
                && let Some(rendered) = &open.rendered
            {
                rendered.update(cx, |view, cx| {
                    view.set_inline_renders(
                        Some(host.clone()),
                        workbench.clone(),
                        doc_id.clone(),
                        current_text.clone(),
                        renders.clone(),
                        cx,
                    );
                });
            }
        }
    }
}
