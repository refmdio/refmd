//! Sanitizing of SVG returned by renderers and views (docs/plugins.md,
//! section 5.2): no scripts, event handlers, foreign objects, or references to
//! anything outside the image.

use quick_xml::Reader;
use quick_xml::Writer;
use quick_xml::events::attributes::Attribute;
use quick_xml::events::{BytesStart, Event};

use crate::PluginError;

/// The largest SVG a renderer may return.
pub const MAX_SVG_SIZE: usize = 4 * 1024 * 1024;

/// Elements removed together with their content.
const REMOVED: &[&str] = &[
    "script",
    "foreignObject",
    "iframe",
    "object",
    "embed",
    "audio",
    "video",
    "animate",
    "set",
];

/// Returns the SVG without active or external content.
pub fn sanitize_svg(svg: &str) -> Result<String, PluginError> {
    if svg.len() > MAX_SVG_SIZE {
        return Err(PluginError::limit("SVG larger than 4 MiB"));
    }
    let mut reader = Reader::from_str(svg);
    let mut writer = Writer::new(Vec::with_capacity(svg.len()));
    let mut skipping = 0usize;
    let mut in_style = false;
    let mut saw_svg = false;
    loop {
        let event = reader
            .read_event()
            .map_err(|error| PluginError::invalid(error.to_string()))?;
        match event {
            Event::Eof => break,
            Event::Start(start) => {
                let name = start.local_name().as_ref().to_owned();
                if skipping > 0 || REMOVED.contains(&name.as_str()) {
                    skipping += 1;
                    continue;
                }
                saw_svg |= name == "svg";
                in_style = name == "style";
                write(&mut writer, Event::Start(clean(&start)?))?;
            }
            Event::Empty(start) => {
                let name = start.local_name().as_ref().to_owned();
                if skipping > 0 || REMOVED.contains(&name.as_str()) {
                    continue;
                }
                write(&mut writer, Event::Empty(clean(&start)?))?;
            }
            Event::End(end) => {
                if skipping > 0 {
                    skipping -= 1;
                    continue;
                }
                in_style = false;
                write(&mut writer, Event::End(end))?;
            }
            Event::Text(text) if skipping == 0 => {
                if in_style {
                    let css = clean_css(&text.xml10_content());
                    write(
                        &mut writer,
                        Event::Text(quick_xml::events::BytesText::new(&css)),
                    )?;
                } else {
                    write(&mut writer, Event::Text(text))?;
                }
            }
            Event::CData(data) if skipping == 0 && !in_style => {
                write(&mut writer, Event::CData(data))?
            }
            // Processing instructions, doctypes, and comments are dropped.
            _ => {}
        }
    }
    if !saw_svg {
        return Err(PluginError::invalid("not an SVG image"));
    }
    String::from_utf8(writer.into_inner()).map_err(|error| PluginError::invalid(error.to_string()))
}

fn write(writer: &mut Writer<Vec<u8>>, event: Event<'_>) -> Result<(), PluginError> {
    writer
        .write_event(event)
        .map_err(|error| PluginError::failed(error.to_string()))
}

/// Drops event handlers and references outside the image from an element.
fn clean(start: &BytesStart<'_>) -> Result<BytesStart<'static>, PluginError> {
    let name = start.name().as_ref().to_owned();
    let mut element = BytesStart::new(name.clone());
    for attribute in start.attributes() {
        let attribute = attribute.map_err(|error| PluginError::invalid(error.to_string()))?;
        let key = attribute.key.as_ref().to_ascii_lowercase();
        let value = attribute
            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
            .map_err(|error| PluginError::invalid(error.to_string()))?
            .into_owned();
        if key.starts_with("on") {
            continue;
        }
        if key == "href" || key == "xlink:href" || key == "src" {
            let image = name == "image"
                && [
                    "data:image/png;",
                    "data:image/jpeg;",
                    "data:image/gif;",
                    "data:image/webp;",
                ]
                .iter()
                .any(|prefix| value.starts_with(prefix));
            if !(value.starts_with('#') || image) {
                continue;
            }
        }
        if key == "style" || value.contains("url(") {
            element.push_attribute(Attribute::from((key.as_str(), clean_css(&value).as_str())));
            continue;
        }
        element.push_attribute(Attribute::from((key.as_str(), value.as_str())));
    }
    Ok(element)
}

/// Keeps only references to fragments of the image in CSS.
fn clean_css(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(index) = rest.find("url(") {
        out.push_str(&rest[..index]);
        let after = &rest[index + 4..];
        let end = after.find(')').map_or(after.len(), |end| end + 1);
        let target = after[..end.saturating_sub(1)]
            .trim()
            .trim_matches(['"', '\'']);
        if target.starts_with('#') {
            out.push_str("url(");
            out.push_str(&after[..end]);
        } else {
            out.push_str("none");
        }
        rest = &after[end..];
    }
    out.push_str(rest);
    out.replace("@import", "")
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
            <image href="data:image/png;base64,AAAA"/>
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
            "data:image/png;base64,AAAA",
            "Hello",
        ] {
            assert!(clean.contains(kept), "{kept} missing in {clean}");
        }
        assert!(sanitize_svg("<html/>").is_err());
    }
}
