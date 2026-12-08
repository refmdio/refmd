//! Minimal MessagePack encoder and streaming decoder for Neovim RPC
//! (no external dependencies, works on both desktop and wasm32).

/// A MessagePack value as used by Neovim's RPC protocol.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Nil,
    Bool(bool),
    Int(i64),
    Uint(u64),
    Float(f64),
    Str(String),
    Bin(Vec<u8>),
    Array(Vec<Value>),
    Map(Vec<(Value, Value)>),
    Ext(i8, Vec<u8>),
}

impl Value {
    pub fn as_u64(&self) -> Option<u64> {
        match *self {
            Self::Uint(n) => Some(n),
            Self::Int(n) if n >= 0 => Some(n as u64),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match *self {
            Self::Int(n) => Some(n),
            Self::Uint(n) => i64::try_from(n).ok(),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match *self {
            Self::Bool(b) => Some(b),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Self::Array(items) => Some(items.as_slice()),
            _ => None,
        }
    }

    pub fn as_map(&self) -> Option<&[(Value, Value)]> {
        match self {
            Self::Map(entries) => Some(entries.as_slice()),
            _ => None,
        }
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.as_map()?
            .iter()
            .find(|(k, _)| k.as_str() == Some(key))
            .map(|(_, v)| v)
    }
}

impl From<&str> for Value {
    fn from(s: &str) -> Self {
        Self::Str(s.to_owned())
    }
}

impl From<String> for Value {
    fn from(s: String) -> Self {
        Self::Str(s)
    }
}

impl From<bool> for Value {
    fn from(b: bool) -> Self {
        Self::Bool(b)
    }
}

impl From<u64> for Value {
    fn from(n: u64) -> Self {
        Self::Uint(n)
    }
}

impl From<i64> for Value {
    fn from(n: i64) -> Self {
        Self::Int(n)
    }
}

impl From<usize> for Value {
    fn from(n: usize) -> Self {
        Self::Uint(n as u64)
    }
}

/// Encodes `value` into `out`.
pub fn encode(value: &Value, out: &mut Vec<u8>) {
    match value {
        Value::Nil => out.push(0xc0),
        Value::Bool(false) => out.push(0xc2),
        Value::Bool(true) => out.push(0xc3),
        Value::Uint(n) => encode_uint(*n, out),
        Value::Int(n) => {
            if *n >= 0 {
                encode_uint(*n as u64, out);
            } else if *n >= -32 {
                out.push(*n as i8 as u8);
            } else if *n >= i8::MIN as i64 {
                out.push(0xd0);
                out.push(*n as i8 as u8);
            } else if *n >= i16::MIN as i64 {
                out.push(0xd1);
                out.extend_from_slice(&(*n as i16).to_be_bytes());
            } else if *n >= i32::MIN as i64 {
                out.push(0xd2);
                out.extend_from_slice(&(*n as i32).to_be_bytes());
            } else {
                out.push(0xd3);
                out.extend_from_slice(&n.to_be_bytes());
            }
        }
        Value::Float(f) => {
            out.push(0xcb);
            out.extend_from_slice(&f.to_be_bytes());
        }
        Value::Str(s) => {
            let bytes = s.as_bytes();
            let len = bytes.len();
            if len < 32 {
                out.push(0xa0 | (len as u8));
            } else if len <= u8::MAX as usize {
                out.push(0xd9);
                out.push(len as u8);
            } else if len <= u16::MAX as usize {
                out.push(0xda);
                out.extend_from_slice(&(len as u16).to_be_bytes());
            } else {
                out.push(0xdb);
                out.extend_from_slice(&(len as u32).to_be_bytes());
            }
            out.extend_from_slice(bytes);
        }
        Value::Bin(bytes) => {
            let len = bytes.len();
            if len <= u8::MAX as usize {
                out.push(0xc4);
                out.push(len as u8);
            } else if len <= u16::MAX as usize {
                out.push(0xc5);
                out.extend_from_slice(&(len as u16).to_be_bytes());
            } else {
                out.push(0xc6);
                out.extend_from_slice(&(len as u32).to_be_bytes());
            }
            out.extend_from_slice(bytes);
        }
        Value::Array(items) => {
            let len = items.len();
            if len < 16 {
                out.push(0x90 | (len as u8));
            } else if len <= u16::MAX as usize {
                out.push(0xdc);
                out.extend_from_slice(&(len as u16).to_be_bytes());
            } else {
                out.push(0xdd);
                out.extend_from_slice(&(len as u32).to_be_bytes());
            }
            for item in items {
                encode(item, out);
            }
        }
        Value::Map(entries) => {
            let len = entries.len();
            if len < 16 {
                out.push(0x80 | (len as u8));
            } else if len <= u16::MAX as usize {
                out.push(0xde);
                out.extend_from_slice(&(len as u16).to_be_bytes());
            } else {
                out.push(0xdf);
                out.extend_from_slice(&(len as u32).to_be_bytes());
            }
            for (k, v) in entries {
                encode(k, out);
                encode(v, out);
            }
        }
        Value::Ext(kind, data) => {
            let len = data.len();
            match len {
                1 => out.push(0xd4),
                2 => out.push(0xd5),
                4 => out.push(0xd6),
                8 => out.push(0xd7),
                16 => out.push(0xd8),
                _ if len <= u8::MAX as usize => {
                    out.push(0xc7);
                    out.push(len as u8);
                }
                _ if len <= u16::MAX as usize => {
                    out.push(0xc8);
                    out.extend_from_slice(&(len as u16).to_be_bytes());
                }
                _ => {
                    out.push(0xc9);
                    out.extend_from_slice(&(len as u32).to_be_bytes());
                }
            }
            out.push(*kind as u8);
            out.extend_from_slice(data);
        }
    }
}

fn encode_uint(n: u64, out: &mut Vec<u8>) {
    if n < 128 {
        out.push(n as u8);
    } else if n <= u8::MAX as u64 {
        out.push(0xcc);
        out.push(n as u8);
    } else if n <= u16::MAX as u64 {
        out.push(0xcd);
        out.extend_from_slice(&(n as u16).to_be_bytes());
    } else if n <= u32::MAX as u64 {
        out.push(0xce);
        out.extend_from_slice(&(n as u32).to_be_bytes());
    } else {
        out.push(0xcf);
        out.extend_from_slice(&n.to_be_bytes());
    }
}

/// Decodes one complete MessagePack value from the prefix of `buf`.
/// Returns `Ok(None)` when `buf` does not yet hold a complete value.
pub fn decode_one(buf: &[u8]) -> Result<Option<(Value, usize)>, String> {
    let mut pos = 0usize;
    match decode_at(buf, &mut pos, 0)? {
        Some(value) => Ok(Some((value, pos))),
        None => Ok(None),
    }
}

/// Advances past one complete MessagePack value in `buf` without allocating.
/// Returns `Ok(Some(consumed))` when a full value is present, or `Ok(None)`
/// when more bytes are needed.
pub fn skip_one(buf: &[u8]) -> Result<Option<usize>, String> {
    let mut pos = 0usize;
    if skip_at(buf, &mut pos)? {
        Ok(Some(pos))
    } else {
        Ok(None)
    }
}

/// Decodes one complete Neovim RPC frame from the prefix of `buf`.
///
/// Checks frame completeness with zero allocations first (avoiding repeated
/// allocation when large frames arrive across multiple chunks), and skips
/// unused `redraw` UI batches (such as `grid_line`) without allocating.
/// Returns `Ok(Some((None, consumed)))` when a frame was skipped completely.
pub fn decode_nvim_rpc_one(buf: &[u8]) -> Result<Option<(Option<Value>, usize)>, String> {
    let Some(consumed) = skip_one(buf)? else {
        return Ok(None);
    };
    let frame = &buf[..consumed];
    // Fast-path `[2, "redraw", [...]]` notifications so grid_line bursts do
    // not allocate thousands of unused `Value` nodes.
    if frame.len() >= 9 && frame[0] == 0x93 && frame[1] == 0x02 && &frame[2..9] == b"\xa6redraw" {
        let mut pos = 9usize;
        if let Some(batch_count) = read_array_len(frame, &mut pos)? {
            let mut kept = Vec::new();
            for _ in 0..batch_count {
                let batch_start = pos;
                if is_kept_redraw_batch(frame, batch_start) {
                    if let Some(batch) = decode_at(frame, &mut pos, 0)? {
                        kept.push(batch);
                    }
                } else if !skip_at(frame, &mut pos)? {
                    return Ok(None);
                }
            }
            if kept.is_empty() {
                return Ok(Some((None, consumed)));
            }
            return Ok(Some((
                Some(Value::Array(vec![
                    Value::Uint(2),
                    Value::from("redraw"),
                    Value::Array(kept),
                ])),
                consumed,
            )));
        }
    }
    match decode_one(frame)? {
        Some((val, _)) => Ok(Some((Some(val), consumed))),
        None => Ok(None),
    }
}

fn read_array_len(buf: &[u8], pos: &mut usize) -> Result<Option<usize>, String> {
    let Some(first) = need(buf, pos, 1) else {
        return Ok(None);
    };
    match first[0] {
        0x90..=0x9f => Ok(Some(usize::from(first[0] & 0x0f))),
        0xdc => Ok(need(buf, pos, 2).map(|b| usize::from(u16::from_be_bytes([b[0], b[1]])))),
        0xdd => Ok(
            need(buf, pos, 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize),
        ),
        _ => Ok(None),
    }
}

fn read_str_bytes<'a>(buf: &'a [u8], pos: &mut usize) -> Option<&'a [u8]> {
    let first = need(buf, pos, 1)?[0];
    let len = match first {
        0xa0..=0xbf => usize::from(first & 0x1f),
        0xd9 => usize::from(need(buf, pos, 1)?[0]),
        0xda => {
            let b = need(buf, pos, 2)?;
            usize::from(u16::from_be_bytes([b[0], b[1]]))
        }
        0xdb => {
            let b = need(buf, pos, 4)?;
            u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize
        }
        _ => return None,
    };
    need(buf, pos, len)
}

fn is_kept_redraw_batch(buf: &[u8], start: usize) -> bool {
    let mut pos = start;
    let Ok(Some(len)) = read_array_len(buf, &mut pos) else {
        return false;
    };
    if len == 0 {
        return false;
    }
    matches!(
        read_str_bytes(buf, &mut pos),
        Some(
            b"cmdline_show"
                | b"cmdline_pos"
                | b"cmdline_hide"
                | b"msg_showcmd"
                | b"msg_show"
                | b"msg_clear"
        )
    )
}

fn skip_at(buf: &[u8], pos: &mut usize) -> Result<bool, String> {
    let mut remaining = 1usize;
    while remaining > 0 {
        remaining -= 1;
        let Some(first) = need(buf, pos, 1) else {
            return Ok(false);
        };
        let tag = first[0];
        match tag {
            0x00..=0x7f | 0xe0..=0xff | 0xc0 | 0xc2 | 0xc3 => {}
            0xa0..=0xbf => {
                if need(buf, pos, usize::from(tag & 0x1f)).is_none() {
                    return Ok(false);
                }
            }
            0x90..=0x9f => {
                remaining = remaining
                    .checked_add(usize::from(tag & 0x0f))
                    .ok_or_else(|| "msgpack container overflow".to_owned())?;
            }
            0x80..=0x8f => {
                remaining = remaining
                    .checked_add(usize::from(tag & 0x0f) * 2)
                    .ok_or_else(|| "msgpack container overflow".to_owned())?;
            }
            0xc4 | 0xd9 => {
                let Some(len) = need(buf, pos, 1) else {
                    return Ok(false);
                };
                if need(buf, pos, usize::from(len[0])).is_none() {
                    return Ok(false);
                }
            }
            0xc5 | 0xda => {
                let Some(len) = need(buf, pos, 2) else {
                    return Ok(false);
                };
                if need(buf, pos, usize::from(u16::from_be_bytes([len[0], len[1]]))).is_none() {
                    return Ok(false);
                }
            }
            0xc6 | 0xdb => {
                let Some(len) = need(buf, pos, 4) else {
                    return Ok(false);
                };
                let n = u32::from_be_bytes([len[0], len[1], len[2], len[3]]) as usize;
                if need(buf, pos, n).is_none() {
                    return Ok(false);
                }
            }
            0xc7 => {
                let Some(len) = need(buf, pos, 1) else {
                    return Ok(false);
                };
                if need(buf, pos, usize::from(len[0]) + 1).is_none() {
                    return Ok(false);
                }
            }
            0xc8 => {
                let Some(len) = need(buf, pos, 2) else {
                    return Ok(false);
                };
                let n = usize::from(u16::from_be_bytes([len[0], len[1]])) + 1;
                if need(buf, pos, n).is_none() {
                    return Ok(false);
                }
            }
            0xc9 => {
                let Some(len) = need(buf, pos, 4) else {
                    return Ok(false);
                };
                let Some(n) =
                    (u32::from_be_bytes([len[0], len[1], len[2], len[3]]) as usize).checked_add(1)
                else {
                    return Ok(false);
                };
                if need(buf, pos, n).is_none() {
                    return Ok(false);
                }
            }
            0xca | 0xce | 0xd2 => {
                if need(buf, pos, 4).is_none() {
                    return Ok(false);
                }
            }
            0xcb | 0xcf | 0xd3 => {
                if need(buf, pos, 8).is_none() {
                    return Ok(false);
                }
            }
            0xcc | 0xd0 => {
                if need(buf, pos, 1).is_none() {
                    return Ok(false);
                }
            }
            0xcd | 0xd1 | 0xd4 => {
                if need(buf, pos, 2).is_none() {
                    return Ok(false);
                }
            }
            0xd5 => {
                if need(buf, pos, 3).is_none() {
                    return Ok(false);
                }
            }
            0xd6 => {
                if need(buf, pos, 5).is_none() {
                    return Ok(false);
                }
            }
            0xd7 => {
                if need(buf, pos, 9).is_none() {
                    return Ok(false);
                }
            }
            0xd8 => {
                if need(buf, pos, 17).is_none() {
                    return Ok(false);
                }
            }
            0xdc => {
                let Some(len) = need(buf, pos, 2) else {
                    return Ok(false);
                };
                remaining = remaining
                    .checked_add(usize::from(u16::from_be_bytes([len[0], len[1]])))
                    .ok_or_else(|| "msgpack container overflow".to_owned())?;
            }
            0xdd => {
                let Some(len) = need(buf, pos, 4) else {
                    return Ok(false);
                };
                remaining = remaining
                    .checked_add(u32::from_be_bytes([len[0], len[1], len[2], len[3]]) as usize)
                    .ok_or_else(|| "msgpack container overflow".to_owned())?;
            }
            0xde => {
                let Some(len) = need(buf, pos, 2) else {
                    return Ok(false);
                };
                let pairs = usize::from(u16::from_be_bytes([len[0], len[1]]));
                remaining = remaining
                    .checked_add(pairs * 2)
                    .ok_or_else(|| "msgpack container overflow".to_owned())?;
            }
            0xdf => {
                let Some(len) = need(buf, pos, 4) else {
                    return Ok(false);
                };
                let pairs = u32::from_be_bytes([len[0], len[1], len[2], len[3]]) as usize;
                let items = pairs
                    .checked_mul(2)
                    .ok_or_else(|| "msgpack container overflow".to_owned())?;
                remaining = remaining
                    .checked_add(items)
                    .ok_or_else(|| "msgpack container overflow".to_owned())?;
            }
            0xc1 => return Err("invalid msgpack tag 0xc1".into()),
        }
    }
    Ok(true)
}

const MAX_DEPTH: usize = 64;

fn need<'a>(buf: &'a [u8], pos: &mut usize, n: usize) -> Option<&'a [u8]> {
    let end = pos.checked_add(n)?;
    if end > buf.len() {
        return None;
    }
    let slice = &buf[*pos..end];
    *pos = end;
    Some(slice)
}

fn decode_at(buf: &[u8], pos: &mut usize, depth: usize) -> Result<Option<Value>, String> {
    if depth > MAX_DEPTH {
        return Err("msgpack nesting too deep".into());
    }
    let Some(first) = need(buf, pos, 1) else {
        return Ok(None);
    };
    let tag = first[0];
    match tag {
        0x00..=0x7f => Ok(Some(Value::Uint(u64::from(tag)))),
        0xe0..=0xff => Ok(Some(Value::Int(i64::from(tag as i8)))),
        0xa0..=0xbf => decode_str(buf, pos, usize::from(tag & 0x1f)),
        0x90..=0x9f => decode_array(buf, pos, usize::from(tag & 0x0f), depth + 1),
        0x80..=0x8f => decode_map(buf, pos, usize::from(tag & 0x0f), depth + 1),
        0xc0 => Ok(Some(Value::Nil)),
        0xc2 => Ok(Some(Value::Bool(false))),
        0xc3 => Ok(Some(Value::Bool(true))),
        0xc4 => {
            let Some(len) = need(buf, pos, 1) else {
                return Ok(None);
            };
            decode_bin(buf, pos, usize::from(len[0]))
        }
        0xc5 => {
            let Some(len) = need(buf, pos, 2) else {
                return Ok(None);
            };
            decode_bin(buf, pos, usize::from(u16::from_be_bytes([len[0], len[1]])))
        }
        0xc6 => {
            let Some(len) = need(buf, pos, 4) else {
                return Ok(None);
            };
            decode_bin(
                buf,
                pos,
                u32::from_be_bytes([len[0], len[1], len[2], len[3]]) as usize,
            )
        }
        0xc7 => {
            let Some(len) = need(buf, pos, 1) else {
                return Ok(None);
            };
            decode_ext(buf, pos, usize::from(len[0]))
        }
        0xc8 => {
            let Some(len) = need(buf, pos, 2) else {
                return Ok(None);
            };
            decode_ext(buf, pos, usize::from(u16::from_be_bytes([len[0], len[1]])))
        }
        0xc9 => {
            let Some(len) = need(buf, pos, 4) else {
                return Ok(None);
            };
            decode_ext(
                buf,
                pos,
                u32::from_be_bytes([len[0], len[1], len[2], len[3]]) as usize,
            )
        }
        0xca => {
            let Some(b) = need(buf, pos, 4) else {
                return Ok(None);
            };
            Ok(Some(Value::Float(f64::from(f32::from_be_bytes([
                b[0], b[1], b[2], b[3],
            ])))))
        }
        0xcb => {
            let Some(b) = need(buf, pos, 8) else {
                return Ok(None);
            };
            Ok(Some(Value::Float(f64::from_be_bytes([
                b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
            ]))))
        }
        0xcc => {
            let Some(b) = need(buf, pos, 1) else {
                return Ok(None);
            };
            Ok(Some(Value::Uint(u64::from(b[0]))))
        }
        0xcd => {
            let Some(b) = need(buf, pos, 2) else {
                return Ok(None);
            };
            Ok(Some(Value::Uint(u64::from(u16::from_be_bytes([
                b[0], b[1],
            ])))))
        }
        0xce => {
            let Some(b) = need(buf, pos, 4) else {
                return Ok(None);
            };
            Ok(Some(Value::Uint(u64::from(u32::from_be_bytes([
                b[0], b[1], b[2], b[3],
            ])))))
        }
        0xcf => {
            let Some(b) = need(buf, pos, 8) else {
                return Ok(None);
            };
            Ok(Some(Value::Uint(u64::from_be_bytes([
                b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
            ]))))
        }
        0xd0 => {
            let Some(b) = need(buf, pos, 1) else {
                return Ok(None);
            };
            Ok(Some(Value::Int(i64::from(b[0] as i8))))
        }
        0xd1 => {
            let Some(b) = need(buf, pos, 2) else {
                return Ok(None);
            };
            Ok(Some(Value::Int(i64::from(i16::from_be_bytes([
                b[0], b[1],
            ])))))
        }
        0xd2 => {
            let Some(b) = need(buf, pos, 4) else {
                return Ok(None);
            };
            Ok(Some(Value::Int(i64::from(i32::from_be_bytes([
                b[0], b[1], b[2], b[3],
            ])))))
        }
        0xd3 => {
            let Some(b) = need(buf, pos, 8) else {
                return Ok(None);
            };
            Ok(Some(Value::Int(i64::from_be_bytes([
                b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
            ]))))
        }
        0xd4 => decode_ext(buf, pos, 1),
        0xd5 => decode_ext(buf, pos, 2),
        0xd6 => decode_ext(buf, pos, 4),
        0xd7 => decode_ext(buf, pos, 8),
        0xd8 => decode_ext(buf, pos, 16),
        0xd9 => {
            let Some(len) = need(buf, pos, 1) else {
                return Ok(None);
            };
            decode_str(buf, pos, usize::from(len[0]))
        }
        0xda => {
            let Some(len) = need(buf, pos, 2) else {
                return Ok(None);
            };
            decode_str(buf, pos, usize::from(u16::from_be_bytes([len[0], len[1]])))
        }
        0xdb => {
            let Some(len) = need(buf, pos, 4) else {
                return Ok(None);
            };
            decode_str(
                buf,
                pos,
                u32::from_be_bytes([len[0], len[1], len[2], len[3]]) as usize,
            )
        }
        0xdc => {
            let Some(len) = need(buf, pos, 2) else {
                return Ok(None);
            };
            decode_array(
                buf,
                pos,
                usize::from(u16::from_be_bytes([len[0], len[1]])),
                depth + 1,
            )
        }
        0xdd => {
            let Some(len) = need(buf, pos, 4) else {
                return Ok(None);
            };
            decode_array(
                buf,
                pos,
                u32::from_be_bytes([len[0], len[1], len[2], len[3]]) as usize,
                depth + 1,
            )
        }
        0xde => {
            let Some(len) = need(buf, pos, 2) else {
                return Ok(None);
            };
            decode_map(
                buf,
                pos,
                usize::from(u16::from_be_bytes([len[0], len[1]])),
                depth + 1,
            )
        }
        0xdf => {
            let Some(len) = need(buf, pos, 4) else {
                return Ok(None);
            };
            decode_map(
                buf,
                pos,
                u32::from_be_bytes([len[0], len[1], len[2], len[3]]) as usize,
                depth + 1,
            )
        }
        0xc1 => Err("invalid msgpack tag 0xc1".into()),
    }
}

fn decode_str(buf: &[u8], pos: &mut usize, len: usize) -> Result<Option<Value>, String> {
    let Some(bytes) = need(buf, pos, len) else {
        return Ok(None);
    };
    let text = String::from_utf8_lossy(bytes).into_owned();
    Ok(Some(Value::Str(text)))
}

fn decode_bin(buf: &[u8], pos: &mut usize, len: usize) -> Result<Option<Value>, String> {
    let Some(bytes) = need(buf, pos, len) else {
        return Ok(None);
    };
    Ok(Some(Value::Bin(bytes.to_vec())))
}

fn decode_ext(buf: &[u8], pos: &mut usize, len: usize) -> Result<Option<Value>, String> {
    let Some(kind) = need(buf, pos, 1) else {
        return Ok(None);
    };
    let Some(data) = need(buf, pos, len) else {
        return Ok(None);
    };
    Ok(Some(Value::Ext(kind[0] as i8, data.to_vec())))
}

fn decode_array(
    buf: &[u8],
    pos: &mut usize,
    len: usize,
    depth: usize,
) -> Result<Option<Value>, String> {
    let mut items = Vec::with_capacity(len.min(1024));
    for _ in 0..len {
        let Some(item) = decode_at(buf, pos, depth)? else {
            return Ok(None);
        };
        items.push(item);
    }
    Ok(Some(Value::Array(items)))
}

fn decode_map(
    buf: &[u8],
    pos: &mut usize,
    len: usize,
    depth: usize,
) -> Result<Option<Value>, String> {
    let mut entries = Vec::with_capacity(len.min(1024));
    for _ in 0..len {
        let Some(key) = decode_at(buf, pos, depth)? else {
            return Ok(None);
        };
        let Some(value) = decode_at(buf, pos, depth)? else {
            return Ok(None);
        };
        entries.push((key, value));
    }
    Ok(Some(Value::Map(entries)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_rpc_values_and_handles_partial_frames() {
        let frame = Value::Array(vec![
            Value::Uint(0),
            Value::Uint(42),
            Value::from("nvim_buf_set_lines"),
            Value::Array(vec![
                Value::Ext(0, vec![1]),
                Value::Uint(0),
                Value::Int(-1),
                Value::Bool(false),
                Value::Array(vec![Value::from("hello"), Value::from("日本語")]),
                Value::Map(vec![(Value::from("ext_cmdline"), Value::Bool(true))]),
            ]),
        ]);
        let mut bytes = Vec::new();
        encode(&frame, &mut bytes);

        for cut in 0..bytes.len() {
            assert_eq!(skip_one(&bytes[..cut]).unwrap(), None);
            assert_eq!(decode_one(&bytes[..cut]).unwrap(), None);
        }
        assert_eq!(skip_one(&bytes).unwrap(), Some(bytes.len()));
        let (decoded, consumed) = decode_one(&bytes).unwrap().unwrap();
        assert_eq!(consumed, bytes.len());
        assert_eq!(decoded, frame);
    }

    #[test]
    fn decode_nvim_rpc_one_skips_grid_lines_and_keeps_messages() {
        let grid_only = Value::Array(vec![
            Value::Uint(2),
            Value::from("redraw"),
            Value::Array(vec![
                Value::Array(vec![
                    Value::from("grid_line"),
                    Value::Array(vec![
                        Value::Uint(1),
                        Value::Uint(0),
                        Value::Uint(0),
                        Value::Array(vec![Value::Array(vec![Value::from("a")])]),
                    ]),
                ]),
                Value::Array(vec![Value::from("flush")]),
            ]),
        ]);
        let mut bytes = Vec::new();
        encode(&grid_only, &mut bytes);
        assert_eq!(
            decode_nvim_rpc_one(&bytes).unwrap(),
            Some((None, bytes.len()))
        );

        let mixed = Value::Array(vec![
            Value::Uint(2),
            Value::from("redraw"),
            Value::Array(vec![
                Value::Array(vec![Value::from("grid_line"), Value::Array(vec![])]),
                Value::Array(vec![
                    Value::from("msg_show"),
                    Value::Array(vec![
                        Value::from(""),
                        Value::Array(vec![Value::Array(vec![
                            Value::Uint(0),
                            Value::from("120 lines yanked"),
                        ])]),
                    ]),
                ]),
                Value::Array(vec![Value::from("flush")]),
            ]),
        ]);
        bytes.clear();
        encode(&mixed, &mut bytes);
        let (Some(decoded), consumed) = decode_nvim_rpc_one(&bytes).unwrap().unwrap() else {
            panic!("expected msg_show batch to be preserved");
        };
        assert_eq!(consumed, bytes.len());
        let batches = decoded.as_array().unwrap()[2].as_array().unwrap();
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].as_array().unwrap()[0].as_str(), Some("msg_show"));
    }
}
