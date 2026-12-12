//! Appends a PDF 1.7 incremental update that paints a solid background color
//! underneath every page's existing `/Contents` stream.
//!
//! `weavon-pdf` emits standard uncompressed cross-reference tables and classic
//! `/Type /Page` dictionaries with `/MediaBox [0 0 W H]` and `/Contents N 0 R`.
//! Using an incremental update leaves every existing object, font subset,
//! structure tree, and byte offset intact while letting dark or tinted RefMD
//! themes render accurately on every page.

use std::fmt::Write as _;

/// Paints `rgb` (components in `0.0..=1.0`) beneath every page of `pdf`.
/// Returns `pdf` unchanged if it does not match the expected PDF 1.7 structure.
pub fn apply_page_background(mut pdf: Vec<u8>, rgb: [f64; 3]) -> Vec<u8> {
    let Some(prev_xref) = find_startxref(&pdf) else {
        return pdf;
    };
    let Some(trailer_slice) = find_trailer_dict(&pdf, prev_xref) else {
        return pdf;
    };
    let Some(old_size) = extract_uint_after(&trailer_slice, "/Size") else {
        return pdf;
    };
    let pages = find_pages(&pdf);
    if pages.is_empty() {
        return pdf;
    }

    // Ensure the incremental update starts cleanly on a new line.
    if !pdf.ends_with(b"\n") {
        pdf.push(b'\n');
    }

    let mut next_id = old_size;
    let mut updated_objs: Vec<(usize, usize)> = Vec::new(); // (obj_id, byte_offset)

    // Create one background stream per unique (width, height) pair, typically 1.
    let mut bg_streams: Vec<((i64, i64), usize)> = Vec::new();
    let r = fmt_num(rgb[0].clamp(0.0, 1.0));
    let g = fmt_num(rgb[1].clamp(0.0, 1.0));
    let b = fmt_num(rgb[2].clamp(0.0, 1.0));

    for page in &pages {
        let key = (
            (page.width * 100.0).round() as i64,
            (page.height * 100.0).round() as i64,
        );
        let bg_id = if let Some((_, existing)) = bg_streams.iter().find(|(k, _)| *k == key) {
            *existing
        } else {
            let id = next_id;
            next_id += 1;
            let w = fmt_num(page.width);
            let h = fmt_num(page.height);
            let stream = format!("q\n{r} {g} {b} rg\n0 0 {w} {h} re f\nQ\n");
            let offset = pdf.len();
            let obj = format!(
                "{id} 0 obj\n<< /Length {} >>\nstream\n{stream}endstream\nendobj\n",
                stream.len()
            );
            pdf.extend_from_slice(obj.as_bytes());
            updated_objs.push((id, offset));
            bg_streams.push((key, id));
            id
        };

        let new_dict = page.dict.replacen(
            &page.contents_token,
            &format!("/Contents [{bg_id} 0 R {} 0 R]", page.contents_id),
            1,
        );
        let offset = pdf.len();
        let obj = format!("{} 0 obj\n{new_dict}\nendobj\n", page.obj_id);
        pdf.extend_from_slice(obj.as_bytes());
        updated_objs.push((page.obj_id, offset));
    }

    // Write incremental xref table with individual 1-entry subsections (valid per
    // PDF 1.7 §7.5.4 and §7.5.6, and order-independent).
    updated_objs.sort_unstable_by_key(|(id, _)| *id);
    let new_xref = pdf.len();
    let mut xref = String::from("xref\n");
    for (id, offset) in &updated_objs {
        let _ = writeln!(xref, "{id} 1");
        let _ = writeln!(xref, "{offset:010} 00000 n ");
    }

    let new_trailer = rewrite_trailer(&trailer_slice, next_id, prev_xref);
    let _ = write!(
        xref,
        "trailer\n{new_trailer}\nstartxref\n{new_xref}\n%%EOF\n"
    );
    pdf.extend_from_slice(xref.as_bytes());
    pdf
}

struct PageObject {
    obj_id: usize,
    dict: String,
    contents_token: String,
    contents_id: usize,
    width: f64,
    height: f64,
}

fn find_startxref(pdf: &[u8]) -> Option<usize> {
    let tail_start = pdf.len().saturating_sub(256);
    let tail = String::from_utf8_lossy(&pdf[tail_start..]);
    let idx = tail.rfind("startxref")?;
    let after = &tail[idx + "startxref".len()..];
    after.split_whitespace().next()?.parse::<usize>().ok()
}

fn find_trailer_dict(pdf: &[u8], prev_xref: usize) -> Option<String> {
    let slice = pdf.get(prev_xref..)?;
    let text = String::from_utf8_lossy(slice);
    let t_idx = text.find("trailer")?;
    let after = &text[t_idx + "trailer".len()..];
    let open = after.find("<<")?;
    let close = after[open..].find(">>")?;
    Some(after[open..open + close + 2].to_owned())
}

fn extract_uint_after(text: &str, key: &str) -> Option<usize> {
    let idx = text.find(key)?;
    let after = &text[idx + key.len()..];
    after.split_whitespace().next()?.parse::<usize>().ok()
}

fn rewrite_trailer(old_trailer: &str, new_size: usize, prev_xref: usize) -> String {
    // Replace `/Size N` and insert `/Prev prev_xref` before `>>`.
    let mut out = old_trailer.to_owned();
    if let Some(idx) = out.find("/Size") {
        let after_key = idx + "/Size".len();
        let rest = &out[after_key..];
        let trimmed = rest.trim_start();
        let ws_len = rest.len() - trimmed.len();
        let digits_len = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits_len > 0 {
            out.replace_range(
                after_key..after_key + ws_len + digits_len,
                &format!(" {new_size}"),
            );
        }
    }
    if let Some(end) = out.rfind(">>") {
        out.insert_str(end, &format!(" /Prev {prev_xref} "));
    }
    out
}

fn find_pages(pdf: &[u8]) -> Vec<PageObject> {
    let needle = b"/Type /Page ";
    let mut pages = Vec::new();
    let mut pos = 0;

    while let Some(rel) = find_subslice(&pdf[pos..], needle) {
        let hit = pos + rel;
        pos = hit + needle.len();

        // Walk back to the enclosing `<<` and `N 0 obj` header using raw bytes
        // because an earlier indirect object may contain a compressed binary stream.
        let back_start = hit.saturating_sub(128);
        let back_slice = &pdf[back_start..hit];
        let Some(dict_open_rel) = find_subslice_rev(back_slice, b"<<") else {
            continue;
        };
        let dict_start = back_start + dict_open_rel;
        let header_slice = &back_slice[..dict_open_rel];
        let Some(obj_id) = parse_obj_header_id_bytes(header_slice) else {
            continue;
        };

        // Find `endobj` after `dict_start` (within 4 KiB).
        let fwd_end = (dict_start + 4096).min(pdf.len());
        let fwd_slice = &pdf[dict_start..fwd_end];
        let Some(endobj_rel) = find_subslice(fwd_slice, b"endobj") else {
            continue;
        };
        let Ok(obj_body) = std::str::from_utf8(&fwd_slice[..endobj_rel]) else {
            continue;
        };
        let obj_body = obj_body.trim();
        if !obj_body.starts_with("<<") || !obj_body.ends_with(">>") {
            continue;
        }

        let Some((width, height)) = parse_mediabox(obj_body) else {
            continue;
        };
        let Some((contents_token, contents_id)) = parse_single_contents_ref(obj_body) else {
            continue;
        };

        pages.push(PageObject {
            obj_id,
            dict: obj_body.to_owned(),
            contents_token,
            contents_id,
            width,
            height,
        });
    }

    pages
}

fn parse_obj_header_id_bytes(header: &[u8]) -> Option<usize> {
    // Expect trailing `<id> 0 obj` (ASCII); skip any non-UTF8 bytes before it.
    let end = header
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map(|i| i + 1)?;
    let trimmed = &header[..end];
    if !trimmed.ends_with(b" 0 obj") {
        return None;
    }
    let before = &trimmed[..trimmed.len() - b" 0 obj".len()];
    let digits_start = before
        .iter()
        .rposition(|b| !b.is_ascii_digit())
        .map_or(0, |i| i + 1);
    let digits = std::str::from_utf8(&before[digits_start..]).ok()?;
    digits.parse::<usize>().ok()
}

fn find_subslice_rev(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .rposition(|window| window == needle)
}

fn parse_mediabox(dict: &str) -> Option<(f64, f64)> {
    let idx = dict.find("/MediaBox")?;
    let after = &dict[idx + "/MediaBox".len()..];
    let open = after.find('[')?;
    let close = after[open..].find(']')?;
    let nums: Vec<f64> = after[open + 1..open + close]
        .split_whitespace()
        .filter_map(|t| t.parse::<f64>().ok())
        .collect();
    if nums.len() != 4 {
        return None;
    }
    let w = nums[2] - nums[0];
    let h = nums[3] - nums[1];
    (w > 0.0 && h > 0.0).then_some((w, h))
}

fn parse_single_contents_ref(dict: &str) -> Option<(String, usize)> {
    let idx = dict.find("/Contents")?;
    let after = &dict[idx + "/Contents".len()..];
    let trimmed = after.trim_start();
    if trimmed.starts_with('[') {
        return None;
    }
    let mut parts = trimmed.split_whitespace();
    let id_str = parts.next()?;
    let gen_str = parts.next()?;
    let r_str = parts.next()?;
    if gen_str != "0" || r_str != "R" {
        return None;
    }
    let id = id_str.parse::<usize>().ok()?;
    let ws_len = after.len() - trimmed.len();
    let end_rel = after[ws_len..].find(" R")? + 2;
    let token = format!("/Contents{}", &after[..ws_len + end_rel]);
    Some((token, id))
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn fmt_num(v: f64) -> String {
    let rounded = (v * 1000.0).round() / 1000.0;
    if rounded.fract() == 0.0 {
        format!("{}", rounded as i64)
    } else {
        let s = format!("{rounded:.3}");
        s.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}
