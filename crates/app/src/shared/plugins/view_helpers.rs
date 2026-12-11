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

/// Markdown with each match of `marks`, outside code, made a link to
/// itself, so that the Markdown view draws it as a link and reports clicks.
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
        let mut last = 0;
        let mut in_code = false;
        let mut code_spans = Vec::new();
        for (index, c) in line.char_indices() {
            if c == '`' {
                in_code = !in_code;
            }
            if in_code {
                code_spans.push(index);
            }
        }
        for found in marks.find_iter(line) {
            if code_spans
                .iter()
                .any(|at| (found.start()..found.end()).contains(at))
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

pub(super) fn unmark(encoded: &str) -> String {
    let bytes: Vec<u8> = (0..encoded.len() / 2)
        .filter_map(|index| u8::from_str_radix(&encoded[index * 2..index * 2 + 2], 16).ok())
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
