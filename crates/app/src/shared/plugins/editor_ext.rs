//! Editor extensions and inline parts (docs/plugins.md, sections 6.4 and
//! 6.5): block context detection for `editor.key`, edit application, paste
//! MIME matching for `editor.paste`, `decoration.activate`, and inline
//! pattern matching outside code blocks for `inline.render`.

use std::ops::Range;
use std::time::Duration;

use base64ct::{Base64, Encoding as _};
use gpui_kit::component::WindowExt as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::decorations::Decoration;
use super::view::PluginView;
use super::{document_id, editor_keys, editor_paste_handlers, enabled, inline_parts};
use crate::shared::theme_parts::dialog_part;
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
pub fn parse_inline_results(
    plugin: &str,
    part: &str,
    matches: &[(Range<usize>, String)],
    answer: &Value,
) -> Vec<(Range<usize>, InlineRender)> {
    let Some(results) = answer["results"].as_array() else {
        return Vec::new();
    };
    matches
        .iter()
        .zip(results.iter())
        .filter_map(|((range, matched), result)| {
            if let Some(class) = result["class"].as_str() {
                return Some((
                    range.clone(),
                    InlineRender::Class {
                        plugin: plugin.to_owned(),
                        part: part.to_owned(),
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
                        part: part.to_owned(),
                        template: template.to_owned(),
                        data: result["data"].clone(),
                    },
                ));
            }
            None
        })
        .collect()
}

impl<B: Hooks> Workbench<B> {
    /// Activates the first decoration with an `id` covering the caret in the
    /// active editor (`decoration.activate`, section 6.5).
    pub fn activate_decoration_at_caret(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.plugin_host() else {
            return;
        };
        let Some(editor) = self.editor.clone() else {
            return;
        };
        let (doc_pair, cursor) = {
            let editor = editor.read(cx);
            (
                (editor.workspace(), editor.resource()),
                editor.body().read(cx).cursor(),
            )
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
            return;
        };
        self.activate_decoration(host, doc_pair, decoration, window, cx);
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
                "id": id,
                "document": doc,
                "start": decoration.range.start,
                "end": decoration.range.end,
            }),
            vec![doc],
            cx,
        );
        let plugin = decoration.plugin;
        cx.spawn_in(window, async move |this, cx| {
            let Ok(answer) = reply.await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.after_plugin_request(window, cx);
                if answer.is_object() {
                    let shown = cx.new(|cx| {
                        PluginView::new(host.clone(), plugin, id.clone(), answer, window, cx)
                    });
                    this.watch_view(&shown, cx);
                    this.plugins.dialog = Some(shown.clone());
                    window.open_dialog(
                        cx,
                        dialog_part(move |dialog, _, _| dialog.w(px(420.)).child(shown.clone())),
                    );
                }
            });
        })
        .detach();
    }

    /// Asks plugins that declared `editor.keys` matching `key` and the
    /// caret's block context (`editor.key`, section 6.5).
    pub fn dispatch_plugin_editor_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(host) = self.plugin_host() else {
            return false;
        };
        let Some(editor) = self.editor.clone() else {
            return false;
        };
        let (doc, text, selection) = {
            let ed = editor.read(cx);
            let body = ed.body().read(cx);
            let range = body.selected_range();
            (
                document_id(ed.workspace(), ed.resource()),
                body.value().to_string(),
                (range.start, range.end),
            )
        };
        let (context_name, block_range) = block_context(&text, selection.0);
        let key_lower = key.to_ascii_lowercase();
        let matching: Vec<String> = editor_keys(&enabled(host.as_ref()))
            .into_iter()
            .filter(|spec| {
                spec.key == key_lower
                    && spec
                        .contexts
                        .iter()
                        .any(|ctx| ctx == "any" || ctx == context_name)
            })
            .map(|spec| spec.plugin)
            .collect();
        if matching.is_empty() {
            return false;
        }
        let params = json!({
            "key": key,
            "context": context_name,
            "document": doc,
            "block": {
                "start": block_range.start,
                "end": block_range.end,
                "text": &text[block_range.clone()],
            },
            "selection": { "start": selection.0, "end": selection.1 },
        });
        let replies: Vec<_> = matching
            .into_iter()
            .map(|plugin| {
                host.request(&plugin, "editor.key", params.clone(), vec![doc.clone()], cx)
            })
            .collect();
        cx.spawn_in(window, async move |this, cx| {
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
                let _ = this.update_in(cx, |this, window, cx| {
                    let Some(editor) = this.editor.clone() else {
                        return;
                    };
                    if let Some(edits) = answer["edits"].as_array() {
                        let current = editor.read(cx).body().read(cx).value().to_string();
                        if let Some(updated) = apply_edits(&current, edits) {
                            let body = editor.read(cx).body().clone();
                            body.update(cx, |body, cx| {
                                body.set_value(updated, window, cx);
                                if let (Some(start), Some(end)) = (
                                    answer["selection"]["start"].as_u64(),
                                    answer["selection"]["end"].as_u64(),
                                ) {
                                    body.set_selected_range(start as usize..end as usize, cx);
                                }
                            });
                        }
                    }
                });
                break;
            }
        })
        .detach();
        true
    }

    /// Asks plugins that declared `editor.paste` matching any of `items`'s
    /// MIME types (`editor.paste`, section 6.5).
    pub fn dispatch_plugin_editor_paste(
        &mut self,
        items: Vec<(String, Option<String>, Option<Vec<u8>>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(host) = self.plugin_host() else {
            return false;
        };
        let Some(editor) = self.editor.clone() else {
            return false;
        };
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
        let (workspace, resource) = {
            let ed = editor.read(cx);
            (ed.workspace(), ed.resource())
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
        let params = json!({ "document": doc, "items": payload_items });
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
            for reply in replies {
                let Ok(answer) = reply.await else {
                    continue;
                };
                if answer["handled"] != Value::Bool(true) {
                    continue;
                }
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
                        editor.update(cx, |editor, cx| {
                            editor.insert_at_cursor(&insert, window, cx);
                        });
                    }
                    this.after_plugin_request(window, cx);
                });
                break;
            }
        })
        .detach();
        true
    }

    /// Evaluates inline parts (`contributes.inline`, section 6.4) for a
    /// Markdown document.
    pub async fn render_inline_parts(
        host: super::Host,
        document: String,
        text: String,
        cx: &gpui_kit::AsyncApp,
    ) -> Vec<(Range<usize>, InlineRender)> {
        let parts = inline_parts(&enabled(host.as_ref()));
        let mut out = Vec::new();
        for part in parts {
            let matches = find_inline_matches(&text, &part.pattern);
            if matches.is_empty() {
                continue;
            }
            let matched_texts: Vec<String> = matches.iter().map(|(_, m)| m.clone()).collect();
            let reply = cx.update(|cx: &mut App| {
                host.request(
                    &part.plugin,
                    "inline.render",
                    json!({
                        "part": part.id,
                        "document": document,
                        "matches": matched_texts,
                    }),
                    vec![document.clone()],
                    cx,
                )
            });
            if let Ok(answer) = reply.await {
                out.extend(parse_inline_results(
                    &part.plugin,
                    &part.id,
                    &matches,
                    &answer,
                ));
            }
        }
        out
    }
}
