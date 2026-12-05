//! Sanitizing of images from content and plugins (docs/plugins.md, section
//! 5.2): SVG without scripts, event handlers, foreign objects, or references to
//! anything outside the image, at a bounded size; and raster images whose
//! size is known and bounded before they are decoded.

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

/// The most pixels a raster image embedded in an SVG image may have.
const MAX_EMBEDDED_PIXELS: u64 = 16_777_216;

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

/// Returns the SVG without active or external content, scaled down to at
/// most [`MAX_SVG_DIMENSION`] pixels in each direction.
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
                let root = !saw_svg && name == "svg";
                saw_svg |= name == "svg";
                in_style = name == "style";
                write(&mut writer, Event::Start(clean(&start, root)?))?;
            }
            Event::Empty(start) => {
                let name = start.local_name().as_ref().to_owned();
                if skipping > 0 || REMOVED.contains(&name.as_str()) {
                    continue;
                }
                let root = !saw_svg && name == "svg";
                saw_svg |= name == "svg";
                write(&mut writer, Event::Empty(clean(&start, root)?))?;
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
/// Attributes are recognized by their local name, whatever namespace prefix
/// they carry, since an SVG renderer resolves prefixes by namespace: `x:href`
/// is `xlink:href` when `x` names the XLink namespace.
fn clean(start: &BytesStart<'_>, root: bool) -> Result<BytesStart<'static>, PluginError> {
    let name = start.name().as_ref().to_owned();
    let local_name = start.local_name().as_ref().to_owned();
    let mut element = BytesStart::new(name.clone());
    let mut size = RootSize::default();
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
        if local == "href" || local == "src" {
            let image = local_name == "image" && embedded_raster_allowed(&value);
            if !(value.starts_with('#') || image) {
                continue;
            }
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
        if local == "style" || value.to_ascii_lowercase().contains("url(") {
            element.push_attribute(Attribute::from((key.as_str(), clean_css(&value).as_str())));
            continue;
        }
        element.push_attribute(Attribute::from((key.as_str(), value.as_str())));
    }
    if root {
        size.write(&mut element);
    }
    Ok(element)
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

/// Keeps only references to fragments of the image in CSS.
fn clean_css(css: &str) -> String {
    let lower = css.to_ascii_lowercase();
    let mut out = String::with_capacity(css.len());
    let mut position = 0;
    while let Some(found) = lower[position..].find("url(") {
        let index = position + found;
        out.push_str(&css[position..index]);
        let after = &css[index + 4..];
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
        position = index + 4 + end;
    }
    out.push_str(&css[position..]);
    remove_imports(&out)
}

/// Removes every `@import` rule, up to its semicolon.
fn remove_imports(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut position = 0;
    while let Some(found) = lower[position..].find("@import") {
        out.push_str(&text[position..position + found]);
        let rule = position + found;
        position = lower[rule..]
            .find(';')
            .map_or(text.len(), |end| rule + end + 1);
    }
    out.push_str(&text[position..]);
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
}
