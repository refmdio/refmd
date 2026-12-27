//! Sanitizing of images from content and plugins (docs/plugins.md, section
//! 5.8): SVG without scripts, event handlers, foreign objects, or references to
//! anything outside the image, at a bounded size; and raster images whose
//! size is known and bounded before they are decoded.

use std::collections::HashMap;

use base64ct::{Base64, Encoding as _};
use quick_xml::Reader;
use quick_xml::Writer;
use quick_xml::events::attributes::Attribute;
use quick_xml::events::{BytesStart, Event};

use crate::PluginError;

/// The largest SVG a renderer may return.
pub const MAX_SVG_SIZE: usize = 4 * 1024 * 1024;

/// The largest width and height an SVG image is drawn at, in pixels. A larger
/// image is scaled down to fit, so that drawing it never needs more than
/// 64 MiB of pixels.
pub const MAX_SVG_DIMENSION: f64 = 4096.;

/// The most pixels, over all frames, a raster image may decode to, and the
/// largest width or height.
pub const MAX_RASTER_PIXELS: u64 = 50_000_000;
pub const MAX_RASTER_DIMENSION: u32 = 16_384;

/// The most elements an SVG image may contain.
pub const MAX_SVG_ELEMENTS: usize = 5_000;

/// The deepest element nesting an SVG image may have.
pub const MAX_SVG_DEPTH: usize = 64;

/// The maximum transitive element count after expanding `<use href="#...">`
/// references in an SVG image.
pub const MAX_SVG_USE_EXPANSIONS: usize = 20_000;

/// The most pixels a raster image embedded in an SVG image may have.
const MAX_EMBEDDED_PIXELS: u64 = 16_777_216;

/// Elements removed together with their content (matched case-insensitively on
/// local name).
const REMOVED: &[&str] = &[
    "script",
    "foreignobject",
    "iframe",
    "object",
    "embed",
    "audio",
    "video",
    "animate",
    "animatetransform",
    "animatemotion",
    "animatecolor",
    "set",
    "discard",
    "feimage",
    "feconvolvematrix",
    "fedisplacementmap",
    "handler",
    "listener",
];

struct SvgNode {
    children: Vec<usize>,
    use_targets: Vec<String>,
}

/// Returns the SVG without active or external content, scaled down to at
/// most [`MAX_SVG_DIMENSION`] pixels in each direction, and checked against
/// element, nesting, and `<use>` expansion limits.
pub fn sanitize_svg(svg: &str) -> Result<String, PluginError> {
    if svg.len() > MAX_SVG_SIZE {
        return Err(PluginError::limit("SVG larger than 4 MiB"));
    }
    let mut reader = Reader::from_str(svg);
    let mut writer = Writer::new(Vec::with_capacity(svg.len()));
    let mut skipping = 0usize;
    let mut style_depth = 0usize;
    let mut style_buf = String::new();
    let mut saw_svg = false;
    let mut elements = 0usize;
    let mut depth = 0usize;
    let mut nodes: Vec<SvgNode> = Vec::new();
    let mut roots: Vec<usize> = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    let mut id_to_nodes: HashMap<String, Vec<usize>> = HashMap::new();
    loop {
        let event = reader
            .read_event()
            .map_err(|error| PluginError::invalid(error.to_string()))?;
        match event {
            Event::Eof => break,
            Event::Start(start) => {
                elements += 1;
                depth += 1;
                if elements > MAX_SVG_ELEMENTS {
                    return Err(PluginError::limit("SVG exceeds element limit"));
                }
                if depth > MAX_SVG_DEPTH {
                    return Err(PluginError::limit("SVG exceeds nesting depth limit"));
                }
                if style_depth > 0 {
                    // Nested elements are invalid inside `<style>`; drop them
                    // while staying in style mode so trailing text is still
                    // buffered and cleaned.
                    style_depth += 1;
                    continue;
                }
                let local = start.local_name().as_ref().to_ascii_lowercase();
                if skipping > 0 || REMOVED.contains(&local.as_str()) {
                    skipping += 1;
                    continue;
                }
                let root = !saw_svg && local == "svg";
                saw_svg |= local == "svg";
                if local == "style" {
                    style_depth = 1;
                    style_buf.clear();
                }
                let (cleaned, meta) = clean(&start, root)?;
                let node_idx = record_node(&mut nodes, &mut roots, &stack, &mut id_to_nodes, meta);
                stack.push(node_idx);
                write(&mut writer, Event::Start(cleaned))?;
            }
            Event::Empty(start) => {
                elements += 1;
                if elements > MAX_SVG_ELEMENTS {
                    return Err(PluginError::limit("SVG exceeds element limit"));
                }
                if depth + 1 > MAX_SVG_DEPTH {
                    return Err(PluginError::limit("SVG exceeds nesting depth limit"));
                }
                if style_depth > 0 {
                    continue;
                }
                let local = start.local_name().as_ref().to_ascii_lowercase();
                if skipping > 0 || REMOVED.contains(&local.as_str()) {
                    continue;
                }
                let root = !saw_svg && local == "svg";
                saw_svg |= local == "svg";
                let (cleaned, meta) = clean(&start, root)?;
                record_node(&mut nodes, &mut roots, &stack, &mut id_to_nodes, meta);
                write(&mut writer, Event::Empty(cleaned))?;
            }
            Event::End(end) => {
                depth = depth.saturating_sub(1);
                if skipping > 0 {
                    skipping -= 1;
                    continue;
                }
                if style_depth > 0 {
                    style_depth -= 1;
                    if style_depth > 0 {
                        continue;
                    }
                    // Clean the full concatenated `<style>` text once so XML
                    // comments or nested elements cannot split tokens across
                    // separate `clean_css()` calls.
                    let css = clean_css(&style_buf);
                    style_buf.clear();
                    if !css.is_empty() {
                        write(
                            &mut writer,
                            Event::Text(quick_xml::events::BytesText::new(&css)),
                        )?;
                    }
                }
                stack.pop();
                write(&mut writer, Event::End(end))?;
            }
            Event::Text(text) if skipping == 0 => {
                if style_depth > 0 {
                    style_buf.push_str(&text.xml10_content());
                } else {
                    write(&mut writer, Event::Text(text))?;
                }
            }
            Event::CData(data) if skipping == 0 && style_depth == 0 => {
                write(&mut writer, Event::CData(data))?
            }
            // Processing instructions, doctypes, and comments are dropped.
            _ => {}
        }
    }
    if !saw_svg {
        return Err(PluginError::invalid("not an SVG image"));
    }
    verify_use_expansion(&nodes, &roots, &id_to_nodes)?;
    String::from_utf8(writer.into_inner()).map_err(|error| PluginError::invalid(error.to_string()))
}

struct ElementMeta {
    ids: Vec<String>,
    use_targets: Vec<String>,
}

fn record_node(
    nodes: &mut Vec<SvgNode>,
    roots: &mut Vec<usize>,
    stack: &[usize],
    id_to_nodes: &mut HashMap<String, Vec<usize>>,
    meta: ElementMeta,
) -> usize {
    let idx = nodes.len();
    nodes.push(SvgNode {
        children: Vec::new(),
        use_targets: meta.use_targets,
    });
    if let Some(&parent) = stack.last() {
        nodes[parent].children.push(idx);
    } else {
        roots.push(idx);
    }
    for id in meta.ids {
        id_to_nodes.entry(id).or_default().push(idx);
    }
    idx
}

fn verify_use_expansion(
    nodes: &[SvgNode],
    roots: &[usize],
    id_to_nodes: &HashMap<String, Vec<usize>>,
) -> Result<(), PluginError> {
    fn visit(
        idx: usize,
        use_depth: usize,
        nodes: &[SvgNode],
        id_to_nodes: &HashMap<String, Vec<usize>>,
        state: &mut [u8],
        cost: &mut [usize],
    ) -> Result<usize, PluginError> {
        if use_depth > MAX_SVG_DEPTH {
            return Err(PluginError::limit("SVG <use> chain exceeds nesting limit"));
        }
        match state[idx] {
            1 => return Err(PluginError::invalid("cyclic SVG <use> reference")),
            2 => return Ok(cost[idx]),
            _ => {}
        }
        state[idx] = 1;
        let mut total = 1usize;
        for &child in &nodes[idx].children {
            let child_cost = visit(child, use_depth, nodes, id_to_nodes, state, cost)?;
            total = total.saturating_add(child_cost);
            if total > MAX_SVG_USE_EXPANSIONS {
                return Err(PluginError::limit("SVG <use> expansion limit exceeded"));
            }
        }
        for target_id in &nodes[idx].use_targets {
            if let Some(targets) = id_to_nodes.get(target_id) {
                for &target_idx in targets {
                    let target_cost =
                        visit(target_idx, use_depth + 1, nodes, id_to_nodes, state, cost)?;
                    total = total.saturating_add(target_cost);
                    if total > MAX_SVG_USE_EXPANSIONS {
                        return Err(PluginError::limit("SVG <use> expansion limit exceeded"));
                    }
                }
            }
        }
        state[idx] = 2;
        cost[idx] = total;
        Ok(total)
    }

    let mut state = vec![0u8; nodes.len()];
    let mut cost = vec![0usize; nodes.len()];
    let mut total = 0usize;
    for &root in roots {
        total = total.saturating_add(visit(root, 0, nodes, id_to_nodes, &mut state, &mut cost)?);
        if total > MAX_SVG_USE_EXPANSIONS {
            return Err(PluginError::limit("SVG <use> expansion limit exceeded"));
        }
    }
    Ok(())
}

/// Parses the intrinsic pixel dimensions `(width, height)` of an SVG from its
/// outermost `<svg>` element's `width`, `height`, and `viewBox` attributes.
pub fn svg_dimensions(svg: &str) -> Option<(f32, f32)> {
    let mut reader = Reader::from_str(svg);
    loop {
        match reader.read_event().ok()? {
            Event::Eof => return None,
            Event::Start(start) | Event::Empty(start)
                if start.local_name().as_ref().eq_ignore_ascii_case("svg") =>
            {
                let mut size = RootSize::default();
                for attribute in start.attributes().flatten() {
                    if attribute.key.prefix().is_some() {
                        continue;
                    }
                    let local = attribute.key.local_name().as_ref().to_ascii_lowercase();
                    let Ok(value) = attribute.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                    else {
                        continue;
                    };
                    match local.as_str() {
                        "width" => size.width = Some(value.into_owned()),
                        "height" => size.height = Some(value.into_owned()),
                        "viewbox" => size.view_box = Some(value.into_owned()),
                        _ => {}
                    }
                }
                let view_box = size.view_box.as_deref().and_then(parse_view_box);
                let width = size
                    .width
                    .as_deref()
                    .and_then(parse_length)
                    .or(view_box.map(|(w, _)| w))?;
                let height = size
                    .height
                    .as_deref()
                    .and_then(parse_length)
                    .or(view_box.map(|(_, h)| h))?;
                return Some((width as f32, height as f32));
            }
            _ => {}
        }
    }
}

fn write(writer: &mut Writer<Vec<u8>>, event: Event<'_>) -> Result<(), PluginError> {
    writer
        .write_event(event)
        .map_err(|error| PluginError::failed(error.to_string()))
}

/// Drops event handlers and references outside the image from an element.
/// Attributes are recognized by their local name, whatever namespace prefix
/// they carry, since an SVG renderer resolves prefixes by namespace: `x:href`
/// is `xlink:href` when `x` names the XLink namespace.
fn clean(
    start: &BytesStart<'_>,
    root: bool,
) -> Result<(BytesStart<'static>, ElementMeta), PluginError> {
    let name = start.name().as_ref().to_owned();
    let local_name = start.local_name().as_ref().to_ascii_lowercase();
    let mut element = BytesStart::new(name.clone());
    let mut size = RootSize::default();
    let mut meta = ElementMeta {
        ids: Vec::new(),
        use_targets: Vec::new(),
    };
    for attribute in start.attributes() {
        let attribute = attribute.map_err(|error| PluginError::invalid(error.to_string()))?;
        let key = attribute.key.as_ref().to_owned();
        let local = attribute.key.local_name().as_ref().to_ascii_lowercase();
        let value = attribute
            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
            .map_err(|error| PluginError::invalid(error.to_string()))?
            .into_owned();
        if local.starts_with("on") {
            continue;
        }
        // Index both `id` and `xml:id` so `<use>` targets cannot bypass
        // expansion/cycle checks via `xml:id`.
        if local == "id"
            && attribute
                .key
                .prefix()
                .is_none_or(|p| p.as_ref().eq_ignore_ascii_case("xml"))
            && !value.is_empty()
        {
            meta.ids.push(value.clone());
        }
        if local == "href" || local == "src" {
            let trimmed = value.trim();
            let image = local_name == "image" && embedded_raster_allowed(trimmed);
            if !(trimmed.starts_with('#') || image) {
                continue;
            }
            if local_name == "use"
                && local == "href"
                && let Some(target) = trimmed.strip_prefix('#')
                && !target.is_empty()
            {
                meta.use_targets.push(target.to_owned());
            }
        }
        // Clamp expensive SVG filter parameters to prevent rasterization DoS.
        if local == "stddeviation" {
            let clamped = clamp_number_list(&value, 20.0);
            element.push_attribute(Attribute::from((key.as_str(), clamped.as_str())));
            continue;
        }
        if local == "numoctaves" {
            let clamped = value
                .trim()
                .parse::<u32>()
                .unwrap_or(1)
                .clamp(1, 4)
                .to_string();
            element.push_attribute(Attribute::from((key.as_str(), clamped.as_str())));
            continue;
        }
        if root {
            match local.as_str() {
                "width" if attribute.key.prefix().is_none() => {
                    size.width = Some(value);
                    continue;
                }
                "height" if attribute.key.prefix().is_none() => {
                    size.height = Some(value);
                    continue;
                }
                "viewbox" if attribute.key.prefix().is_none() => {
                    size.view_box = Some(value.clone())
                }
                _ => {}
            }
        }
        if local == "style" || needs_css_clean(&value) {
            element.push_attribute(Attribute::from((key.as_str(), clean_css(&value).as_str())));
            continue;
        }
        element.push_attribute(Attribute::from((key.as_str(), value.as_str())));
    }
    if root {
        size.write(&mut element);
    }
    Ok((element, meta))
}

fn clamp_number_list(value: &str, max_val: f64) -> String {
    let clamped: Vec<String> = value
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|part| !part.is_empty())
        .take(2)
        .filter_map(|part| part.parse::<f64>().ok().filter(|n| n.is_finite()))
        .map(|n| format!("{}", n.clamp(0.0, max_val)))
        .collect();
    if clamped.is_empty() {
        "0".to_owned()
    } else {
        clamped.join(" ")
    }
}

fn needs_css_clean(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.contains("url(")
        || lower.contains("image-set(")
        || lower.contains("@import")
        || value.contains('\\')
        || value.contains("/*")
}

/// The size attributes of the outermost `svg` element, which decide how many
/// pixels drawing the image takes.
#[derive(Default)]
struct RootSize {
    width: Option<String>,
    height: Option<String>,
    view_box: Option<String>,
}

impl RootSize {
    fn write(self, element: &mut BytesStart<'static>) {
        let view_box = self.view_box.as_deref().and_then(parse_view_box);
        // A missing or relative length is resolved against the view box,
        // as SVG renderers do, or is 100 pixels without one.
        let resolve = |value: &Option<String>, from_view_box: Option<f64>| {
            value
                .as_deref()
                .and_then(parse_length)
                .or(from_view_box)
                .unwrap_or(100.)
        };
        let width = resolve(&self.width, view_box.map(|(width, _)| width));
        let height = resolve(&self.height, view_box.map(|(_, height)| height));
        if width <= MAX_SVG_DIMENSION && height <= MAX_SVG_DIMENSION {
            for (key, value) in [("width", self.width), ("height", self.height)] {
                if let Some(value) = value {
                    element.push_attribute(Attribute::from((key, value.as_str())));
                }
            }
            return;
        }
        let scale = (MAX_SVG_DIMENSION / width).min(MAX_SVG_DIMENSION / height);
        let scaled = |length: f64| format!("{}", ((length * scale).max(1.)).floor());
        element.push_attribute(Attribute::from(("width", scaled(width).as_str())));
        element.push_attribute(Attribute::from(("height", scaled(height).as_str())));
        // Without a view box, a smaller size would crop the image instead of
        // scaling it.
        if view_box.is_none() {
            let original = format!("0 0 {width} {height}");
            element.push_attribute(Attribute::from(("viewBox", original.as_str())));
        }
    }
}

/// An absolute length in pixels, or `None` for a relative or invalid one.
fn parse_length(text: &str) -> Option<f64> {
    let text = text.trim();
    if text.len() > 64 {
        return None;
    }
    let mut split = text
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E')))
        .unwrap_or(text.len());
    // An exponent marker may begin a unit, as in `1em`.
    while split > 0 && text[..split].parse::<f64>().is_err() {
        split -= 1;
    }
    let number: f64 = text[..split].parse().ok()?;
    let factor = match text[split..].trim().to_ascii_lowercase().as_str() {
        "" | "px" => 1.,
        "pt" => 4. / 3.,
        "pc" => 16.,
        "mm" => 96. / 25.4,
        "cm" => 96. / 2.54,
        "in" => 96.,
        "em" => 16.,
        "ex" => 8.,
        _ => return None,
    };
    let length = number * factor;
    (length.is_finite() && length > 0.).then_some(length)
}

/// The width and height of a `viewBox`.
fn parse_view_box(text: &str) -> Option<(f64, f64)> {
    let numbers: Vec<f64> = text
        .split(|character: char| character.is_whitespace() || character == ',')
        .filter(|part| !part.is_empty())
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    match numbers.as_slice() {
        [_, _, width, height] if width.is_finite() && height.is_finite() => {
            (*width > 0. && *height > 0.).then_some((*width, *height))
        }
        _ => None,
    }
}

/// Whether an `image` element may keep `href`: a PNG, JPEG, GIF, or WebP
/// image carried in a `data:` URL, of a size known to be small enough.
fn embedded_raster_allowed(value: &str) -> bool {
    let allowed_type = [
        "data:image/png;",
        "data:image/jpeg;",
        "data:image/gif;",
        "data:image/webp;",
    ]
    .iter()
    .any(|prefix| value.starts_with(prefix));
    allowed_type
        && decode_data_url(value)
            .and_then(|(_, bytes)| raster_size(&bytes))
            .is_some_and(|size| size.pixels() <= MAX_EMBEDDED_PIXELS && size.fits())
}

/// Keeps only references to fragments of the image in CSS, neutralizing
/// comment-split and backslash-escaped `url(...)`, `image-set(...)`, and
/// `@import` rules.
fn clean_css(css: &str) -> String {
    let normalized = normalize_css_escapes_and_comments(css);
    let no_imports = remove_imports(&normalized);
    let no_image_sets =
        replace_css_functions(&no_imports, &["-webkit-image-set(", "image-set("], |_| None);
    replace_css_functions(&no_image_sets, &["url("], |inner| {
        let target = inner.trim().trim_matches(['"', '\'']).trim();
        let fragment = target.strip_prefix('#')?;
        let safe = !fragment.is_empty()
            && !fragment
                .chars()
                .any(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '(' | ')' | '\\'));
        safe.then(|| format!("url(#{fragment})"))
    })
}

/// Strips CSS comments outside strings and decodes CSS backslash escapes so
/// obfuscated tokens like `u/**/rl(...)`, `\75rl(...)`, or `@\69mport` become
/// canonical text before filtering.
///
/// Follows CSS Syntax Level 3 §4.3.5: an unescaped newline (`\n`, `\r`, `\x0c`)
/// terminates an unclosed string (`bad-string-token`), and escapes outside
/// strings never synthesize quote or comment delimiters (`"`, `'`, `\`, `/`, `*`).
fn normalize_css_escapes_and_comments(css: &str) -> String {
    let bytes = css.as_bytes();
    let mut out = String::with_capacity(css.len());
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if quote.is_none() && b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = if i + 1 < bytes.len() {
                i + 2
            } else {
                bytes.len()
            };
            continue;
        }
        if b == b'\\' {
            if let Some((decoded, next)) = decode_css_escape(css, i) {
                i = next;
                if matches!(
                    decoded,
                    '"' | '\'' | '\\' | '/' | '*' | '\n' | '\r' | '\x0c'
                ) {
                    out.push(' ');
                } else {
                    out.push(decoded);
                }
                continue;
            }
            // Escaped newline inside a string is a line continuation; consume it.
            if quote.is_some() {
                if bytes.get(i + 1) == Some(&b'\r') && bytes.get(i + 2) == Some(&b'\n') {
                    i += 3;
                } else if matches!(bytes.get(i + 1), Some(b'\n' | b'\r' | b'\x0c')) {
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }
            i += 1;
            continue;
        }
        if let Some(q) = quote {
            if b == q || matches!(b, b'\n' | b'\r' | 0x0c) {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        }
        let ch = css[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn decode_css_escape(css: &str, backslash: usize) -> Option<(char, usize)> {
    let bytes = css.as_bytes();
    let start = backslash + 1;
    let first = *bytes.get(start)?;
    if first == b'\n' {
        return None;
    }
    if first == b'\r' {
        return None;
    }
    if first.is_ascii_hexdigit() {
        let mut end = start;
        while end < bytes.len() && end - start < 6 && bytes[end].is_ascii_hexdigit() {
            end += 1;
        }
        let code = u32::from_str_radix(&css[start..end], 16).ok()?;
        let mut next = end;
        if let Some(&ws) = bytes.get(next) {
            if ws == b'\r' && bytes.get(next + 1) == Some(&b'\n') {
                next += 2;
            } else if matches!(ws, b' ' | b'\t' | b'\n' | b'\r' | 0x0c) {
                next += 1;
            }
        }
        let ch = match code {
            0 | 0xD800..=0xDFFF | 0x11_0000.. => '\u{FFFD}',
            valid => char::from_u32(valid).unwrap_or('\u{FFFD}'),
        };
        Some((ch, next))
    } else {
        let ch = css[start..].chars().next()?;
        Some((ch, start + ch.len_utf8()))
    }
}

fn replace_css_functions(
    text: &str,
    prefixes: &[&str],
    keep: impl Fn(&str) -> Option<String>,
) -> String {
    let bytes = text.as_bytes();
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q || matches!(b, b'\n' | b'\r' | 0x0c) {
                quote = None;
            }
            let ch = text[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        if let Some(&prefix) = prefixes.iter().find(|p| lower[i..].starts_with(*p)) {
            let arg_start = i + prefix.len();
            let end = scan_balanced_parens(text, arg_start);
            let inner = &text[arg_start
                ..end.saturating_sub(usize::from(bytes.get(end.saturating_sub(1)) == Some(&b')')))];
            match keep(inner) {
                Some(replacement) => out.push_str(&replacement),
                None => out.push_str("none"),
            }
            i = end;
            continue;
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn scan_balanced_parens(text: &str, start: usize) -> usize {
    let bytes = text.as_bytes();
    let mut i = start;
    let mut depth = 1usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q || matches!(b, b'\n' | b'\r' | 0x0c) {
                quote = None;
            }
        } else {
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        return i + 1;
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    bytes.len()
}

/// Removes every `@import` rule outside quoted strings, up to its semicolon.
fn remove_imports(text: &str) -> String {
    let bytes = text.as_bytes();
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q || matches!(b, b'\n' | b'\r' | 0x0c) {
                quote = None;
            }
            let ch = text[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        if lower[i..].starts_with("@import") {
            let mut j = i + "@import".len();
            let mut inner_quote: Option<u8> = None;
            while j < bytes.len() {
                let c = bytes[j];
                if let Some(q) = inner_quote {
                    if c == q || matches!(c, b'\n' | b'\r' | 0x0c) {
                        inner_quote = None;
                    }
                } else if c == b'"' || c == b'\'' {
                    inner_quote = Some(c);
                } else if c == b';' {
                    j += 1;
                    break;
                } else if c == b'}' {
                    break;
                }
                j += 1;
            }
            i = j;
            continue;
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// The media type and bytes of a `data:` URL, in base64 or percent-encoded.
pub fn decode_data_url(url: &str) -> Option<(String, Vec<u8>)> {
    let rest = url
        .get(..5)?
        .eq_ignore_ascii_case("data:")
        .then(|| &url[5..])?;
    let (header, data) = rest.split_once(',')?;
    let (media_type, base64) = match header.strip_suffix(";base64") {
        Some(media_type) => (media_type, true),
        None => (header, false),
    };
    let media_type = media_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let bytes = if base64 {
        let compact: String = data.chars().filter(|c| !c.is_ascii_whitespace()).collect();
        Base64::decode_vec(&compact)
            .or_else(|_| base64ct::Base64Unpadded::decode_vec(&compact))
            .ok()?
    } else {
        percent_decode(data)?
    };
    Some((media_type, bytes))
}

fn percent_decode(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = std::str::from_utf8(bytes.get(index + 1..index + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    Some(out)
}

/// The size of a raster image, read from its header without decoding it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RasterSize {
    pub width: u32,
    pub height: u32,
    /// The number of frames of an animated image, which are all decoded.
    pub frames: u32,
}

impl RasterSize {
    /// The pixels of all frames.
    pub fn pixels(&self) -> u64 {
        u64::from(self.width)
            .saturating_mul(u64::from(self.height))
            .saturating_mul(u64::from(self.frames.max(1)))
    }

    /// Whether the image is small enough to decode.
    pub fn fits(&self) -> bool {
        self.width > 0
            && self.height > 0
            && self.width <= MAX_RASTER_DIMENSION
            && self.height <= MAX_RASTER_DIMENSION
            && self.pixels() <= MAX_RASTER_PIXELS
    }
}

/// The size of a PNG, JPEG, GIF, or WebP image, or `None` if its header
/// cannot be read.
pub fn raster_size(bytes: &[u8]) -> Option<RasterSize> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        png_size(bytes)
    } else if bytes.starts_with(&[0xff, 0xd8]) {
        jpeg_size(bytes)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        gif_size(bytes)
    } else if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        webp_size(bytes)
    } else {
        None
    }
}

fn be32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn be16(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn le16(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn le24(bytes: &[u8], at: usize) -> Option<u32> {
    let part = bytes.get(at..at + 3)?;
    Some(u32::from(part[0]) | u32::from(part[1]) << 8 | u32::from(part[2]) << 16)
}

fn le32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn png_size(bytes: &[u8]) -> Option<RasterSize> {
    (bytes.get(12..16)? == b"IHDR").then_some(())?;
    // An animated PNG declares its frame count in `acTL`.
    let mut frames = 1;
    let mut at = 8;
    while let (Some(length), Some(kind)) = (be32(bytes, at), bytes.get(at + 4..at + 8)) {
        match kind {
            b"acTL" => frames = be32(bytes, at + 8)?,
            b"IDAT" | b"IEND" => break,
            _ => {}
        }
        at = at.checked_add(12)?.checked_add(length as usize)?;
    }
    Some(RasterSize {
        width: be32(bytes, 16)?,
        height: be32(bytes, 20)?,
        frames,
    })
}

fn jpeg_size(bytes: &[u8]) -> Option<RasterSize> {
    let mut at = 2;
    loop {
        // Markers may be padded with any number of 0xff bytes.
        while *bytes.get(at)? == 0xff && *bytes.get(at + 1)? == 0xff {
            at += 1;
        }
        (*bytes.get(at)? == 0xff).then_some(())?;
        let marker = *bytes.get(at + 1)?;
        match marker {
            0xd8 | 0x01 | 0xd0..=0xd7 => at += 2,
            0xc0..=0xcf if !matches!(marker, 0xc4 | 0xc8 | 0xcc) => {
                return Some(RasterSize {
                    height: u32::from(be16(bytes, at + 5)?),
                    width: u32::from(be16(bytes, at + 7)?),
                    frames: 1,
                });
            }
            0xd9 | 0xda => return None,
            _ => {
                at = at
                    .checked_add(2)?
                    .checked_add(usize::from(be16(bytes, at + 2)?))?
            }
        }
    }
}

fn gif_size(bytes: &[u8]) -> Option<RasterSize> {
    let width = u32::from(le16(bytes, 6)?);
    let height = u32::from(le16(bytes, 8)?);
    let flags = *bytes.get(10)?;
    let mut at = 13;
    if flags & 0x80 != 0 {
        at += 3 * (1 << ((flags & 0x07) + 1));
    }
    // Frames are counted by walking the blocks; each frame is drawn on a
    // canvas of the image's size, so it costs as many pixels as the image.
    let mut frames = 0u32;
    let skip_sub_blocks = |mut at: usize| -> Option<usize> {
        loop {
            let length = usize::from(*bytes.get(at)?);
            at += 1;
            if length == 0 {
                return Some(at);
            }
            at += length;
        }
    };
    loop {
        match *bytes.get(at)? {
            0x2c => {
                frames += 1;
                let local = *bytes.get(at + 9)?;
                at += 10;
                if local & 0x80 != 0 {
                    at += 3 * (1 << ((local & 0x07) + 1));
                }
                at = skip_sub_blocks(at + 1)?;
            }
            0x21 => at = skip_sub_blocks(at + 2)?,
            0x3b => break,
            _ => return None,
        }
    }
    Some(RasterSize {
        width,
        height,
        frames,
    })
}

fn webp_size(bytes: &[u8]) -> Option<RasterSize> {
    let (width, height) = match bytes.get(12..16)? {
        b"VP8 " => (
            u32::from(le16(bytes, 26)? & 0x3fff),
            u32::from(le16(bytes, 28)? & 0x3fff),
        ),
        b"VP8L" => {
            let bits = le32(bytes, 21)?;
            ((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1)
        }
        b"VP8X" => (le24(bytes, 24)? + 1, le24(bytes, 27)? + 1),
        _ => return None,
    };
    // Frames of an animation are `ANMF` chunks.
    let mut frames = 0u32;
    let mut at = 12;
    while let (Some(kind), Some(length)) = (bytes.get(at..at + 4), le32(bytes, at + 4)) {
        if kind == b"ANMF" {
            frames += 1;
        }
        at = at
            .checked_add(8)?
            .checked_add(length as usize + (length as usize & 1))?;
    }
    Some(RasterSize {
        width,
        height,
        frames: frames.max(1),
    })
}

/// Validates a static theme image (`png`, `jpg`/`jpeg`, or `webp`): verifies
/// that its magic bytes match its filename extension, that it is non-animated
/// (`frames <= 1`), and that its dimensions fit within [`MAX_RASTER_DIMENSION`]
/// and `max_pixels`.
pub fn is_valid_theme_image(name: &str, data: &[u8], max_pixels: u64) -> bool {
    let extension = name
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default();
    let kind_matches = match extension.as_str() {
        "png" => data.starts_with(b"\x89PNG\r\n\x1a\n"),
        "jpg" | "jpeg" => data.starts_with(&[0xff, 0xd8]),
        "webp" => data.len() > 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP",
        _ => false,
    };
    kind_matches
        && raster_size(data)
            .is_some_and(|size| size.fits() && size.frames <= 1 && size.pixels() <= max_pixels)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_and_external_content_is_removed() {
        let svg = r##"<?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg" onload="alert(1)">
            <script>alert(2)</script>
            <style>@import url(https://evil.example/x.css); .a { fill: url(#g); background: url('https://evil.example/t.png') }</style>
            <foreignObject><div>html</div></foreignObject>
            <a href="https://evil.example"><rect width="1" height="1"/></a>
            <use href="#shape"/>
            <image href="data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg=="/>
            <image href="https://evil.example/i.png"/>
            <text>Hello</text>
        </svg>"##;
        let clean = sanitize_svg(svg).unwrap();
        for forbidden in [
            "onload",
            "script",
            "alert",
            "foreignObject",
            "evil.example",
            "@import",
        ] {
            assert!(!clean.contains(forbidden), "{forbidden} remains in {clean}");
        }
        for kept in [
            "url(#g)",
            "href=\"#shape\"",
            "data:image/png;base64,iVBORw0KGgo",
            "Hello",
        ] {
            assert!(clean.contains(kept), "{kept} missing in {clean}");
        }
        assert!(sanitize_svg("<html/>").is_err());
    }

    #[test]
    fn references_are_recognized_under_any_namespace_prefix() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:x="http://www.w3.org/1999/xlink" xmlns:e="http://www.w3.org/2000/svg">
            <image x:href="file:///home/user/secret.png" width="10" height="10"/>
            <use x:href="https://evil.example/sprite.svg#a"/>
            <feImage x:href="file:///etc/x.png"/>
            <rect x:onclick="alert(1)" e:onload="alert(2)" style="fill: URL(https://evil.example/p)" width="1" height="1"/>
            <style>.a { fill: URL( "https://evil.example/q" ) } @IMPORT "https://evil.example/r.css";</style>
            <use x:href="#kept"/>
        </svg>"##;
        let clean = sanitize_svg(svg).unwrap();
        for forbidden in [
            "file:",
            "evil.example",
            "alert",
            "onclick",
            "onload",
            "@IMPORT",
        ] {
            assert!(!clean.contains(forbidden), "{forbidden} remains in {clean}");
        }
        assert!(clean.contains(r##"x:href="#kept""##), "{clean}");
    }

    #[test]
    fn huge_images_are_scaled_down_before_drawing() {
        let clean =
            sanitize_svg(r#"<svg xmlns="http://www.w3.org/2000/svg" width="100000" height="50000"><rect width="10" height="10"/></svg>"#)
                .unwrap();
        assert!(clean.contains(r#"width="4096""#), "{clean}");
        assert!(clean.contains(r#"height="2048""#), "{clean}");
        // The original size becomes the view box, so the content scales.
        assert!(clean.contains(r#"viewBox="0 0 100000 50000""#), "{clean}");

        // A view box alone sets the size when no width or height is given.
        let clean =
            sanitize_svg(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1e6 1e6"/>"#)
                .unwrap();
        assert!(clean.contains(r#"width="4096""#), "{clean}");
        assert!(clean.contains(r#"viewBox="0 0 1e6 1e6""#), "{clean}");

        let clean =
            sanitize_svg(r#"<svg xmlns="http://www.w3.org/2000/svg" width="200in" height="1in"/>"#)
                .unwrap();
        assert!(clean.contains(r#"width="4096""#), "{clean}");

        // Small images keep their size attributes as written.
        let small = r#"<svg xmlns="http://www.w3.org/2000/svg" width="40mm" height="20"/>"#;
        assert!(sanitize_svg(small).unwrap().contains(r#"width="40mm""#));
    }

    /// A PNG header claiming `width` × `height` pixels, without image data.
    fn png_header(width: u32, height: u32) -> Vec<u8> {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png.extend_from_slice(&width.to_be_bytes());
        png.extend_from_slice(&height.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        png
    }

    #[test]
    fn embedded_rasters_must_be_small() {
        let huge = Base64::encode_string(&png_header(100_000, 100_000));
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg"><image href="data:image/png;base64,{huge}"/></svg>"#
        );
        let clean = sanitize_svg(&svg).unwrap();
        assert!(!clean.contains("data:image/png"), "{clean}");
    }

    #[test]
    fn raster_sizes_are_read_from_headers() {
        let size = raster_size(&png_header(100_000, 100_000)).unwrap();
        assert_eq!(
            (size.width, size.height, size.frames),
            (100_000, 100_000, 1)
        );
        assert!(!size.fits());
        assert!(raster_size(&png_header(640, 480)).unwrap().fits());

        // A GIF of two 2 × 2 frames.
        let gif: &[u8] = &[
            b'G', b'I', b'F', b'8', b'9', b'a', 2, 0, 2, 0, 0, 0, 0, //
            0x2c, 0, 0, 0, 0, 2, 0, 2, 0, 0, 2, 2, 0x4c, 0x01, 0, //
            0x21, 0xf9, 4, 0, 0, 0, 0, 0, //
            0x2c, 0, 0, 0, 0, 2, 0, 2, 0, 0, 2, 2, 0x4c, 0x01, 0, //
            0x3b,
        ];
        assert_eq!(
            raster_size(gif),
            Some(RasterSize {
                width: 2,
                height: 2,
                frames: 2
            })
        );

        // A JPEG whose frame header follows an application segment.
        let jpeg: &[u8] = &[
            0xff, 0xd8, 0xff, 0xe0, 0, 4, 0, 0, 0xff, 0xc0, 0, 11, 8, 0x01, 0x2c, 0x02, 0x58, 3,
        ];
        let size = raster_size(jpeg).unwrap();
        assert_eq!((size.width, size.height), (600, 300));

        assert_eq!(raster_size(b"not an image"), None);
    }

    #[test]
    fn data_urls_decode() {
        assert_eq!(
            decode_data_url("data:image/svg+xml;utf8,%3Csvg%2F%3E"),
            Some(("image/svg+xml".into(), b"<svg/>".to_vec()))
        );
        assert_eq!(
            decode_data_url("DATA:image/png;base64,iVBO Rw=="),
            Some(("image/png".into(), vec![0x89, 0x50, 0x4e, 0x47]))
        );
        assert_eq!(decode_data_url("https://example.com/x.png"), None);
    }

    #[test]
    fn svg_use_dag_bomb_and_cycle_are_rejected() {
        // Exponential DAG bomb: 20 levels of doubling <use> = 2^20 > MAX_SVG_USE_EXPANSIONS.
        let mut dag = String::from(r#"<svg xmlns="http://www.w3.org/2000/svg"><defs>"#);
        dag.push_str(r#"<rect id="g0" width="1" height="1"/>"#);
        for i in 1..=20 {
            dag.push_str(&format!(
                r##"<g id="g{i}"><use href="#g{prev}"/><use href="#g{prev}"/></g>"##,
                prev = i - 1
            ));
        }
        dag.push_str(r##"</defs><use href="#g20"/></svg>"##);
        let err = sanitize_svg(&dag).unwrap_err();
        assert_eq!(err.code, "limit");

        // Direct and indirect <use> cycles are rejected.
        let direct =
            r##"<svg xmlns="http://www.w3.org/2000/svg"><g id="a"><use href="#a"/></g></svg>"##;
        assert_eq!(sanitize_svg(direct).unwrap_err().code, "invalid");
        let indirect = r##"<svg xmlns="http://www.w3.org/2000/svg"><g id="a"><use href="#b"/></g><g id="b"><use href="#a"/></g></svg>"##;
        assert_eq!(sanitize_svg(indirect).unwrap_err().code, "invalid");
    }

    #[test]
    fn svg_element_and_depth_limits_are_enforced() {
        let mut many = String::from(r#"<svg xmlns="http://www.w3.org/2000/svg">"#);
        for _ in 0..=MAX_SVG_ELEMENTS {
            many.push_str("<rect/>");
        }
        many.push_str("</svg>");
        assert_eq!(sanitize_svg(&many).unwrap_err().code, "limit");

        let mut deep = String::from(r#"<svg xmlns="http://www.w3.org/2000/svg">"#);
        for _ in 0..=MAX_SVG_DEPTH {
            deep.push_str("<g>");
        }
        for _ in 0..=MAX_SVG_DEPTH {
            deep.push_str("</g>");
        }
        deep.push_str("</svg>");
        assert_eq!(sanitize_svg(&deep).unwrap_err().code, "limit");
    }

    #[test]
    fn svg_case_insensitive_removed_and_obfuscated_css_are_neutralized() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="80">
            <FOREIGNOBJECT><div>bad</div></FOREIGNOBJECT>
            <AnimateTransform attributeName="transform" type="rotate"/>
            <DISCARD begin="0s"/>
            <feImage href="https://evil.example/a.png"/>
            <style>
                @\69mport "https://evil.example/a.css";
                .a { fill: u/**/rl(https://evil.example/b.png); }
                .b { fill: \75rl("https://evil.example/c.png"); }
                .c { background: image-set("https://evil.example/d.png" 1x); }
                .ok { fill: url(#grad); }
            </style>
            <rect style="fill: \75 rl(https://evil.example/e.png)"/>
        </svg>"##;
        let clean = sanitize_svg(svg).unwrap();
        for forbidden in [
            "FOREIGNOBJECT",
            "AnimateTransform",
            "DISCARD",
            "feImage",
            "evil.example",
            "@import",
            "image-set",
        ] {
            assert!(!clean.contains(forbidden), "{forbidden} leaked in {clean}");
        }
        assert!(clean.contains("url(#grad)"), "{clean}");
        assert_eq!(svg_dimensions(&clean), Some((120., 80.)));
    }

    #[test]
    fn svg_clean_css_blocks_unclosed_quote_newline_and_escaped_quote_bypass() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg">
            <style>
                .a { content: "x
                ; background: url(https://evil.example/newline-leak.png); }
                .b { content: "y
                } @import url(https://evil.example/newline-import.css);
                .c\22 { background: url(https://evil.example/escaped-quote.png); }
                .d { fill: \2f*url(https://evil.example/comment-synth.png)*\2f; }
                .ok { fill: url(#safe); }
            </style>
        </svg>"##;
        let clean = sanitize_svg(svg).unwrap();
        assert!(
            !clean.contains("evil.example"),
            "external URL survived clean_css: {clean}"
        );
        assert!(
            !clean.contains("@import"),
            "@import survived clean_css: {clean}"
        );
        assert!(clean.contains("url(#safe)"), "{clean}");
    }

    #[test]
    fn svg_use_blocks_duplicate_href_xml_id_deep_chain_and_expensive_filters() {
        // 1. Duplicate href attributes (`href="#bomb" x:href="#ok"`) cannot bypass DAG limit.
        let mut dup = String::from(
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:x="http://www.w3.org/1999/xlink"><defs>"#,
        );
        dup.push_str(r#"<rect id="ok" width="1" height="1"/><rect id="g0" width="1" height="1"/>"#);
        for i in 1..=20 {
            dup.push_str(&format!(
                r##"<g id="g{i}"><use href="#g{prev}" x:href="#ok"/><use href="#g{prev}" x:href="#ok"/></g>"##,
                prev = i - 1
            ));
        }
        dup.push_str(r##"</defs><use href="#g20" x:href="#ok"/></svg>"##);
        assert_eq!(sanitize_svg(&dup).unwrap_err().code, "limit");

        // 2. `xml:id` targets cannot bypass DAG expansion check.
        let mut xml_id = String::from(r#"<svg xmlns="http://www.w3.org/2000/svg"><defs>"#);
        xml_id.push_str(r#"<rect xml:id="g0" width="1" height="1"/>"#);
        for i in 1..=20 {
            xml_id.push_str(&format!(
                r##"<g xml:id="g{i}"><use href="#g{prev}"/><use href="#g{prev}"/></g>"##,
                prev = i - 1
            ));
        }
        xml_id.push_str(r##"</defs><use href="#g20"/></svg>"##);
        assert_eq!(sanitize_svg(&xml_id).unwrap_err().code, "limit");

        // 3. Flat 100-deep `<use>` chain cannot overflow stack.
        let mut chain = String::from(r#"<svg xmlns="http://www.w3.org/2000/svg">"#);
        for i in 0..100 {
            chain.push_str(&format!(
                r##"<use id="u{i}" href="#u{next}"/>"##,
                next = i + 1
            ));
        }
        chain.push_str(r#"<rect id="u100" width="1" height="1"/></svg>"#);
        assert_eq!(sanitize_svg(&chain).unwrap_err().code, "limit");

        // 4. Expensive filters removed/clamped.
        let filter = r#"<svg xmlns="http://www.w3.org/2000/svg"><defs><filter id="f"><feGaussianBlur stdDeviation="99999"/><feTurbulence numOctaves="50"/><feConvolveMatrix/><feDisplacementMap/></filter></defs></svg>"#;
        let clean = sanitize_svg(filter).unwrap();
        assert!(!clean.contains("feConvolveMatrix"), "{clean}");
        assert!(!clean.contains("feDisplacementMap"), "{clean}");
        assert!(clean.contains(r#"stdDeviation="20""#), "{clean}");
        assert!(clean.contains(r#"numOctaves="4""#), "{clean}");
    }

    #[test]
    fn svg_style_buffers_across_xml_comments_and_nested_elements() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg">
            <style>
                .a { background: u<!-- -->rl(https://evil.example/comment-split.png); }
                @im<!-- -->port "https://evil.example/comment-import.css";
                <g></g>@import url(https://evil.example/nested-el.css);
                .b { fill: url(https://evil.example/after-nested.png); }
                .ok { fill: url(#kept); }
            </style>
        </svg>"##;
        let clean = sanitize_svg(svg).unwrap();
        assert!(
            !clean.contains("evil.example"),
            "external URL leaked across <style> chunking: {clean}"
        );
        assert!(
            !clean.contains("@import"),
            "@import leaked across <style> chunking: {clean}"
        );
        assert!(
            !clean.contains("<g>"),
            "nested element leaked inside <style>: {clean}"
        );
        assert!(clean.contains("url(#kept)"), "{clean}");
    }
}
