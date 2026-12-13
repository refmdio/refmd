//! Pure DOM, markup, style-resolution, and accessibility helpers for [`PluginView`].

use super::*;

/// Whether the element holds the element with `id`.
pub(super) fn holds(element: &Element, id: &str) -> bool {
    element.children.iter().any(|child| match child {
        Node::Element(child) => child.id() == Some(id) || holds(child, id),
        Node::Text(_) => false,
    })
}

/// The prefix of the links that marked text is drawn as.
pub(super) const MARK_LINK: &str = "refmd-mark:";
/// The prefix of links created from `[[Title]]` wikilinks.
pub(super) const WIKILINK_LINK: &str = "refmd-wikilink:";
/// The prefix of clickable task-list checkboxes (`refmd-checkbox:<index>:<0|1>`).
pub(super) const CHECKBOX_LINK: &str = "refmd-checkbox:";

/// Byte ranges in a single Markdown line that must not be rewritten by inline
/// mark or wikilink matchers: inline code spans, Markdown links/images,
/// autolinks (`<https://...>`), and bare `http(s)://` or `mailto:` URLs.
/// Operates strictly on raw UTF-8 bytes so multi-byte characters (CJK, emoji)
/// can never trigger a char-boundary slice panic.
fn protected_line_ranges(line: &str) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    // 1. Inline code spans.
    while i < len {
        if bytes[i] == b'`' {
            let start = i;
            while i < len && bytes[i] == b'`' {
                i += 1;
            }
            let ticks = i - start;
            let mut j = i;
            let mut found = None;
            while j + ticks <= len {
                if bytes[j..j + ticks].iter().all(|&b| b == b'`')
                    && (j == 0 || bytes[j - 1] != b'`')
                    && (j + ticks == len || bytes[j + ticks] != b'`')
                {
                    found = Some(j + ticks);
                    break;
                }
                j += 1;
            }
            if let Some(end) = found {
                ranges.push(start..end);
                i = end;
                continue;
            }
            ranges.push(start..len);
            break;
        }
        i += 1;
    }

    let in_code = |pos: usize, ranges: &[std::ops::Range<usize>]| {
        ranges.iter().any(|r| r.start <= pos && pos < r.end)
    };

    // 2. Markdown links/images `[...](...)`, autolinks `<scheme:...>`, and bare URLs.
    i = 0;
    while i < len {
        if in_code(i, &ranges) {
            i += 1;
            continue;
        }
        // Markdown link/image: `[label](target)`
        if bytes[i] == b'[' && (i == 0 || bytes[i - 1] != b'\\') {
            let start = if i > 0 && bytes[i - 1] == b'!' {
                i - 1
            } else {
                i
            };
            let mut depth = 1usize;
            let mut j = i + 1;
            while j < len && depth > 0 {
                if bytes[j] == b'\\' {
                    j = (j + 2).min(len);
                    continue;
                }
                if bytes[j] == b'[' {
                    depth += 1;
                } else if bytes[j] == b']' {
                    depth -= 1;
                }
                j += 1;
            }
            if depth == 0 && j < len && bytes[j] == b'(' {
                let mut pdepth = 1usize;
                let mut k = j + 1;
                while k < len && pdepth > 0 {
                    if bytes[k] == b'\\' {
                        k = (k + 2).min(len);
                        continue;
                    }
                    if bytes[k] == b'(' {
                        pdepth += 1;
                    } else if bytes[k] == b')' {
                        pdepth -= 1;
                    }
                    k += 1;
                }
                if pdepth == 0 {
                    ranges.push(start..k);
                    i = k;
                    continue;
                }
            }
        }
        // Autolink: `<https://...>` / `<http://...>` / `<mailto:...>`
        if bytes[i] == b'<'
            && (bytes[i + 1..].starts_with(b"https://")
                || bytes[i + 1..].starts_with(b"http://")
                || bytes[i + 1..].starts_with(b"mailto:"))
            && let Some(close) = bytes[i + 1..].iter().position(|&b| b == b'>')
        {
            let end = i + 1 + close + 1;
            ranges.push(i..end);
            i = end;
            continue;
        }
        // Bare URL: `https://...`, `http://...`, `mailto:...`
        if bytes[i..].starts_with(b"https://")
            || bytes[i..].starts_with(b"http://")
            || bytes[i..].starts_with(b"mailto:")
        {
            let mut end = i;
            while end < len {
                let b = bytes[end];
                if b.is_ascii_whitespace() || matches!(b, b'<' | b'>' | b'"' | b'\'') {
                    break;
                }
                end += 1;
            }
            ranges.push(i..end);
            i = end;
            continue;
        }
        i += 1;
    }
    ranges
}

fn overlaps_any(range: &std::ops::Range<usize>, protected: &[std::ops::Range<usize>]) -> bool {
    protected
        .iter()
        .any(|p| p.start < range.end && range.start < p.end)
}

/// Rewrites GFM task list markers (`- [ ] `, `- [x] `) outside fenced code
/// blocks into clickable links (`refmd-checkbox:<index>:<0|1>`) so plugins can
/// toggle tasks inline on click.
pub(super) fn checkbox_links(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_fence = false;
    let mut index = 0usize;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            out.push_str(line);
            continue;
        }
        if in_fence {
            out.push_str(line);
            continue;
        }
        let indent_len = line.len() - trimmed.len();
        let after_bullet = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .or_else(|| trimmed.strip_prefix("+ "));
        if let Some(rest) = after_bullet
            && let Some((checked, tail)) = rest
                .strip_prefix("[ ] ")
                .map(|t| (false, t))
                .or_else(|| rest.strip_prefix("[x] ").map(|t| (true, t)))
                .or_else(|| rest.strip_prefix("[X] ").map(|t| (true, t)))
        {
            let bullet = &trimmed[..2];
            let symbol = if checked { "☑" } else { "☐" };
            let state = if checked { 1 } else { 0 };
            out.push_str(&line[..indent_len]);
            out.push_str(bullet);
            out.push_str(&format!("[{symbol}]({CHECKBOX_LINK}{index}:{state}) "));
            out.push_str(tail);
            index += 1;
            continue;
        }
        out.push_str(line);
    }
    out
}

/// Rewrites `[[Target]]` / `[[Target|Alias]]` wikilinks outside code blocks,
/// inline code, and existing links into clickable Markdown links handled by
/// `PluginView`.
pub(super) fn wikilink_links(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_fence = false;
    for line in text.split_inclusive('\n') {
        if line.trim_start().starts_with("```") || line.trim_start().starts_with("~~~") {
            in_fence = !in_fence;
            out.push_str(line);
            continue;
        }
        if in_fence {
            out.push_str(line);
            continue;
        }
        let protected = protected_line_ranges(line);
        let bytes = line.as_bytes();
        let mut last = 0;
        let mut i = 0;
        while i + 3 < bytes.len() {
            if bytes[i] == b'['
                && bytes[i + 1] == b'['
                && (i == 0 || bytes[i - 1] != b'!')
                && let Some(rel_end) = line[i + 2..].find("]]")
            {
                let end = i + 2 + rel_end + 2;
                let inner = &line[i + 2..i + 2 + rel_end];
                if !inner.trim().is_empty()
                    && !inner.contains('[')
                    && !inner.contains('\n')
                    && !overlaps_any(&(i..end), &protected)
                {
                    let (target, alias) = match inner.split_once('|') {
                        Some((t, a)) if !a.trim().is_empty() => (t.trim(), a.trim()),
                        _ => (inner.trim(), inner.trim()),
                    };
                    if !target.is_empty() {
                        out.push_str(&line[last..i]);
                        let escaped = alias.replace('[', "\\[").replace(']', "\\]");
                        out.push_str(&format!(
                            "[{escaped}]({WIKILINK_LINK}{})",
                            mark_encode(target)
                        ));
                        last = end;
                        i = end;
                        continue;
                    }
                }
            }
            i += 1;
        }
        out.push_str(&line[last..]);
    }
    out
}

/// Markdown with each match of `marks`, outside code and URLs/links, made a
/// link to itself, so that the Markdown view draws it as a link and reports
/// clicks.
pub(super) fn mark_links(text: &str, marks: &regex::Regex) -> String {
    let mut out = String::new();
    let mut in_fence = false;
    for line in text.split_inclusive('\n') {
        if line.trim_start().starts_with("```") || line.trim_start().starts_with("~~~") {
            in_fence = !in_fence;
            out.push_str(line);
            continue;
        }
        if in_fence {
            out.push_str(line);
            continue;
        }
        let protected = protected_line_ranges(line);
        let mut last = 0;
        for found in marks.find_iter(line) {
            if overlaps_any(&(found.start()..found.end()), &protected) {
                continue;
            }
            // Don't match a `#tag` immediately preceded by an alphanumeric or
            // URL path character (e.g., `foo#bar`).
            if found.start() > 0
                && let Some(prev) = line[..found.start()].chars().next_back()
                && (prev.is_alphanumeric() || matches!(prev, '/' | '_' | '-' | '.'))
            {
                continue;
            }
            out.push_str(&line[last..found.start()]);
            let matched = found.as_str();
            let escaped = matched.replace('[', "\\[").replace(']', "\\]");
            out.push_str(&format!("[{escaped}]({MARK_LINK}{})", mark_encode(matched)));
            last = found.end();
        }
        out.push_str(&line[last..]);
    }
    out
}

/// The ranges of the marked texts in Markdown that [`mark_links`] wrote: the
/// text inside each link's brackets.
pub(super) fn mark_ranges(source: &str) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    let mut from = 0;
    while let Some(at) = source[from..].find(&format!("]({MARK_LINK}")) {
        let end = from + at;
        // The opening bracket, skipping escaped ones.
        let mut start = end;
        let bytes = source.as_bytes();
        while start > 0 {
            start -= 1;
            if bytes[start] == b'[' && (start == 0 || bytes[start - 1] != b'\\') {
                break;
            }
        }
        if bytes.get(start) == Some(&b'[') {
            ranges.push(start + 1..end);
        }
        from = end + 2;
    }
    ranges
}

pub(super) fn mark_encode(text: &str) -> String {
    text.bytes().map(|byte| format!("{byte:02x}")).collect()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub(super) fn unmark(encoded: &str) -> String {
    let bytes: Vec<u8> = encoded
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .filter_map(|&[hi, lo]| Some((hex_nibble(hi)? << 4) | hex_nibble(lo)?))
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

pub(super) fn now_millis() -> i64 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_millis() as i64)
    }
    #[cfg(target_arch = "wasm32")]
    {
        js_sys::Date::now() as i64
    }
}

/// A duration in milliseconds, with `%H`, `%M`, and `%S` fields.
pub(super) fn elapsed(milliseconds: i64, format: &str) -> String {
    let seconds = milliseconds / 1000;
    format
        .replace("%H", &format!("{:02}", seconds / 3600))
        .replace("%M", &format!("{:02}", seconds % 3600 / 60))
        .replace("%S", &format!("{:02}", seconds % 60))
}

/// Lengths relative to the font size and the view, in pixels.
pub(super) fn resolve(style: &mut PartStyle, font: f32, view: (f32, f32)) {
    let one = |length: &mut Option<Length>| {
        if let Some(value) = length {
            *value = value.resolve(font, view);
        }
    };
    for side in style.padding.iter_mut() {
        one(side);
    }
    for side in style.margin.iter_mut() {
        one(side);
    }
    for side in style.inset.iter_mut() {
        one(side);
    }
    for length in [
        &mut style.row_gap,
        &mut style.column_gap,
        &mut style.width,
        &mut style.height,
        &mut style.min_width,
        &mut style.min_height,
        &mut style.max_width,
        &mut style.max_height,
        &mut style.flex_basis,
    ] {
        one(length);
    }
}

/// The text styles of an element, for a span of text.
pub(super) fn highlight(style: &PartStyle) -> HighlightStyle {
    use crate::shared::theme_values::TextDecoration;
    HighlightStyle {
        color: style.color,
        font_weight: style.font_weight.map(FontWeight),
        font_style: style.italic.map(|italic| {
            if italic {
                FontStyle::Italic
            } else {
                FontStyle::Normal
            }
        }),
        background_color: match &style.background {
            Some(crate::shared::theme_values::Background::Color(color)) => Some(*color),
            _ => None,
        },
        underline: matches!(style.text_decoration, Some(TextDecoration::Underline)).then(|| {
            UnderlineStyle {
                thickness: px(1.),
                ..Default::default()
            }
        }),
        strikethrough: matches!(style.text_decoration, Some(TextDecoration::LineThrough)).then(
            || StrikethroughStyle {
                thickness: px(1.),
                ..Default::default()
            },
        ),
        ..Default::default()
    }
}

/// Runs of whitespace as one space, as HTML draws text.
pub(super) fn collapse(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut space = false;
    for c in text.chars() {
        if c.is_whitespace() && c != '\u{a0}' {
            if !space {
                out.push(' ');
            }
            space = true;
        } else {
            out.push(c);
            space = false;
        }
    }
    out
}

/// The spans measured on the text before its whitespace collapsed, moved
/// onto the collapsed text by their content, in order.
pub(super) fn remap(
    spans: &[(std::ops::Range<usize>, HighlightStyle, String)],
    text: &str,
) -> Vec<(std::ops::Range<usize>, HighlightStyle)> {
    let mut out = Vec::new();
    let mut from = 0;
    // Inner spans come first; each is found from where its outer one could
    // start, which is no later than its own start.
    for (_, style, content) in spans {
        let content = collapse(content);
        let content = content.trim();
        if content.is_empty() || *style == HighlightStyle::default() {
            continue;
        }
        if let Some(found) = text[from.min(text.len())..]
            .find(content)
            .map(|at| at + from)
        {
            out.push((found..found + content.len(), *style));
            from = found;
        } else if let Some(found) = text.find(content) {
            out.push((found..found + content.len(), *style));
        }
    }
    out.sort_by_key(|(range, _)| (range.start, std::cmp::Reverse(range.end)));
    out
}

pub(super) fn find_range(text: &str, content: &str) -> Option<std::ops::Range<usize>> {
    let content = collapse(content);
    let content = content.trim();
    (!content.is_empty())
        .then(|| text.find(content).map(|at| at..at + content.len()))
        .flatten()
}

/// Whether an element is drawn as a block, by its tag, unless its style
/// says otherwise.
pub(super) fn is_block_tag(tag: &str) -> bool {
    matches!(
        tag,
        "div"
            | "section"
            | "article"
            | "aside"
            | "header"
            | "footer"
            | "main"
            | "nav"
            | "form"
            | "figure"
            | "figcaption"
            | "p"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "ul"
            | "ol"
            | "li"
            | "blockquote"
            | "pre"
            | "hr"
            | "details"
            | "refmd-markdown"
            | "refmd-list"
            | "refmd-editor"
            | "refmd-canvas"
            | "textarea"
    )
}

pub(super) fn is_block(element: &Element, style: &PartStyle) -> bool {
    match style.display {
        Some(CssDisplay::Block | CssDisplay::Flex | CssDisplay::Grid) => true,
        Some(CssDisplay::None) => true,
        None => is_block_tag(&element.tag),
    }
}

/// The fields of the markup: identifier, value, placeholder, whether
/// hidden as typed, and whether of several lines.
pub(super) fn collect_fields(nodes: &[Node], out: &mut Vec<(String, String, String, bool, bool)>) {
    for node in nodes {
        let Node::Element(element) = node else {
            continue;
        };
        let text_input = element.tag == "input"
            && !matches!(element.attribute("type"), Some("checkbox" | "radio"));
        if (text_input || matches!(element.tag.as_str(), "textarea" | "refmd-editor"))
            && let Some(id) = element.id()
        {
            let value = element
                .attribute("value")
                .map(str::to_owned)
                .unwrap_or_else(|| element.text());
            out.push((
                id.to_owned(),
                value,
                element
                    .attribute("placeholder")
                    .unwrap_or_default()
                    .to_owned(),
                element.attribute("type") == Some("password"),
                matches!(element.tag.as_str(), "textarea" | "refmd-editor"),
            ));
        }
        collect_fields(&element.children, out);
    }
}

pub(super) fn collect_timers(nodes: &[Node], out: &mut Vec<(Option<String>, Option<i64>)>) {
    for node in nodes {
        let Node::Element(element) = node else {
            continue;
        };
        if matches!(element.tag.as_str(), "refmd-timer" | "refmd-clock") {
            out.push((
                element.id().map(str::to_owned),
                element
                    .attribute("until")
                    .and_then(|value| value.parse().ok()),
            ));
        }
        collect_timers(&element.children, out);
    }
}

/// The drop targets that take `kind`: identifier, label, and the
/// identifiers of their children.
pub(super) fn collect_targets(
    nodes: &[Node],
    kind: &str,
    out: &mut Vec<(String, String, Vec<String>)>,
) {
    for node in nodes {
        let Node::Element(element) = node else {
            continue;
        };
        if let (Some(id), Some(kinds)) = (element.id(), element.attribute("data-drop"))
            && kinds.split_ascii_whitespace().any(|own| own == kind)
        {
            let label = element
                .attribute("aria-label")
                .map(str::to_owned)
                .or_else(|| {
                    element.children.iter().find_map(|child| match child {
                        Node::Element(heading) if heading.tag.starts_with('h') => {
                            Some(heading.text().trim().to_owned())
                        }
                        _ => None,
                    })
                })
                .unwrap_or_else(|| id.to_owned());
            let children = element
                .children
                .iter()
                .filter_map(|child| match child {
                    Node::Element(child) if child.has("data-drag") => child.id().map(str::to_owned),
                    _ => None,
                })
                .collect();
            out.push((id.to_owned(), label, children));
        }
        collect_targets(&element.children, kind, out);
    }
}

/// The form a field is in, if it is in one with an identifier.
pub(super) fn form_of(nodes: &[Node], field: &str) -> Option<String> {
    fn search(nodes: &[Node], field: &str, form: Option<&str>) -> Option<Option<String>> {
        for node in nodes {
            let Node::Element(element) = node else {
                continue;
            };
            if element.id() == Some(field) {
                return Some(form.map(str::to_owned));
            }
            let form = if element.tag == "form" {
                element.id().or(form)
            } else {
                form
            };
            if let Some(found) = search(&element.children, field, form) {
                return Some(found);
            }
        }
        None
    }
    search(nodes, field, None).flatten()
}

pub(super) fn radio_group(nodes: &[Node], group: &str) -> Vec<String> {
    let mut out = Vec::new();
    fn walk(nodes: &[Node], group: &str, out: &mut Vec<String>) {
        for node in nodes {
            let Node::Element(element) = node else {
                continue;
            };
            if element.tag == "input"
                && element.attribute("type") == Some("radio")
                && element.attribute("name") == Some(group)
                && let Some(id) = element.id()
            {
                out.push(id.to_owned());
            }
            walk(&element.children, group, out);
        }
    }
    walk(nodes, group, &mut out);
    out
}

/// A control's name for screen readers: `aria-label`, `title`, the label
/// for it, its placeholder, or its text.
pub(super) fn accessible_name(element: &Element, nodes: &[Node]) -> String {
    if let Some(label) = element
        .attribute("aria-label")
        .or(element.attribute("title"))
    {
        return label.to_owned();
    }
    if let Some(id) = element.id() {
        fn label_for(nodes: &[Node], id: &str) -> Option<String> {
            for node in nodes {
                let Node::Element(element) = node else {
                    continue;
                };
                if element.tag == "label" && element.attribute("for") == Some(id) {
                    return Some(element.text().trim().to_owned());
                }
                if let Some(found) = label_for(&element.children, id) {
                    return Some(found);
                }
            }
            None
        }
        if let Some(label) = label_for(nodes, id) {
            return label;
        }
    }
    element
        .attribute("placeholder")
        .map(str::to_owned)
        .unwrap_or_else(|| element.text().trim().to_owned())
}

/// The position of an element among its siblings of the same kind.
pub(super) fn element_position(element: &Element, nodes: &[Node]) -> Option<usize> {
    fn search(nodes: &[Node], wanted: &Element) -> Option<usize> {
        let siblings: Vec<&Element> = nodes
            .iter()
            .filter_map(|node| match node {
                Node::Element(element) => Some(element),
                Node::Text(_) => None,
            })
            .collect();
        if let Some(index) = siblings
            .iter()
            .position(|sibling| std::ptr::eq(*sibling, wanted) || *sibling == wanted)
        {
            return Some(
                siblings[..index]
                    .iter()
                    .filter(|sibling| sibling.tag == wanted.tag)
                    .count(),
            );
        }
        siblings
            .iter()
            .find_map(|sibling| search(&sibling.children, wanted))
    }
    search(nodes, element)
}

/// The items of a `refmd-menu`: identifier and label, or `None` for a
/// separator.
pub(super) fn menu_items(menu: &Element) -> Vec<Option<(String, String)>> {
    menu.children
        .iter()
        .filter_map(|child| match child {
            Node::Element(item) if item.tag == "button" => Some(Some((
                item.id().unwrap_or_default().to_owned(),
                item.text().trim().to_owned(),
            ))),
            Node::Element(rule) if rule.tag == "hr" => Some(None),
            _ => None,
        })
        .collect()
}

pub(super) fn fill_menu(
    mut menu: PopupMenu,
    items: &[Option<(String, String)>],
    view: &WeakEntity<PluginView>,
) -> PopupMenu {
    for item in items {
        match item {
            Some((id, label)) => {
                let view = view.clone();
                let id = id.clone();
                menu = menu.item(PopupMenuItem::new(label.clone()).on_click(move |_, _, cx| {
                    view.update(cx, |this, cx| this.press(&id, cx)).ok();
                }));
            }
            None => menu = menu.separator(),
        }
    }
    menu
}

/// The roles markup may give.
pub(super) fn role_of(role: &str) -> Option<Role> {
    Some(match role {
        "button" => Role::Button,
        "list" => Role::List,
        "listitem" => Role::ListItem,
        "heading" => Role::Heading,
        "group" => Role::Group,
        "region" => Role::Region,
        "img" => Role::Image,
        "link" => Role::Link,
        "alert" => Role::Alert,
        "status" => Role::Status,
        "tab" => Role::Tab,
        "tablist" => Role::TabList,
        "dialog" => Role::Dialog,
        "navigation" => Role::Navigation,
        _ => return None,
    })
}

/// A key's name as `data-keys` writes it: `Enter`, `ArrowDown`, `Ctrl+K`.
pub(super) fn key_name(keystroke: &Keystroke) -> String {
    let key = match keystroke.key.as_str() {
        "enter" => "Enter".to_owned(),
        "escape" => "Escape".to_owned(),
        "space" => "Space".to_owned(),
        "tab" => "Tab".to_owned(),
        "backspace" => "Backspace".to_owned(),
        "delete" => "Delete".to_owned(),
        "up" => "ArrowUp".to_owned(),
        "down" => "ArrowDown".to_owned(),
        "left" => "ArrowLeft".to_owned(),
        "right" => "ArrowRight".to_owned(),
        "home" => "Home".to_owned(),
        "end" => "End".to_owned(),
        "pageup" => "PageUp".to_owned(),
        "pagedown" => "PageDown".to_owned(),
        other => other.to_uppercase(),
    };
    let mut name = String::new();
    if keystroke.modifiers.control {
        name.push_str("Ctrl+");
    }
    if keystroke.modifiers.alt {
        name.push_str("Alt+");
    }
    if keystroke.modifiers.shift {
        name.push_str("Shift+");
    }
    if keystroke.modifiers.platform {
        name.push_str("Meta+");
    }
    name.push_str(&key);
    name
}

#[cfg(test)]
mod tests {
    use super::{
        CHECKBOX_LINK, MARK_LINK, WIKILINK_LINK, checkbox_links, mark_encode, mark_links, unmark,
        wikilink_links,
    };

    #[test]
    fn mark_links_preserves_url_fragments_and_markdown_links() {
        let re = regex::Regex::new(r"#[^\s#.,!?;:()\[\]{}]+").unwrap();
        let src = "See https://example.com/page#section and [Docs](https://example.com/a#b) #work";
        let out = mark_links(src, &re);
        assert!(
            out.contains("https://example.com/page#section"),
            "bare URL fragment corrupted: {out}"
        );
        assert!(
            out.contains("[Docs](https://example.com/a#b)"),
            "markdown link fragment corrupted: {out}"
        );
        assert!(
            out.contains(&format!("[#work]({MARK_LINK}{})", mark_encode("#work"))),
            "standalone tag should still be marked: {out}"
        );
    }

    #[test]
    fn wikilink_links_rewrites_targets_and_skips_code() {
        let src = "Open [[Daily Note]] or [[Spec|Design]] but not `[[code]]`";
        let out = wikilink_links(src);
        assert!(out.contains(&format!(
            "[Daily Note]({WIKILINK_LINK}{})",
            mark_encode("Daily Note")
        )));
        assert!(out.contains(&format!("[Design]({WIKILINK_LINK}{})", mark_encode("Spec"))));
        assert!(out.contains("`[[code]]`"));
    }

    #[test]
    fn checkbox_links_rewrites_task_items_outside_code_fences() {
        let src = "- [ ] First\n- [x] Second\n```\n- [ ] Code\n```\n* [X] Third";
        let out = checkbox_links(src);
        assert!(out.contains(&format!("- [☐]({CHECKBOX_LINK}0:0) First")));
        assert!(out.contains(&format!("- [☑]({CHECKBOX_LINK}1:1) Second")));
        assert!(out.contains("- [ ] Code"));
        assert!(out.contains(&format!("* [☑]({CHECKBOX_LINK}2:1) Third")));
    }

    #[test]
    fn utf8_multibyte_text_and_malformed_unmark_never_panic() {
        let re = regex::Regex::new(r"#[^\s#.,!?;:()\[\]{}]+").unwrap();
        let src = "日本語のメモ 🚀 https://example.com/a#見出し と [[設計書|仕様]] #仕事/設計";
        let wl = wikilink_links(src);
        assert!(wl.contains(&format!("[仕様]({WIKILINK_LINK}{})", mark_encode("設計書"))));
        let marked = mark_links(&wl, &re);
        assert!(marked.contains("https://example.com/a#見出し"));
        assert!(marked.contains(&format!(
            "[#仕事/設計]({MARK_LINK}{})",
            mark_encode("#仕事/設計")
        )));
        // Non-ASCII malformed input to `unmark` must not panic.
        assert_eq!(unmark("あいう"), "");
        assert_eq!(unmark(&mark_encode("日本語")), "日本語");
    }
}
