//! Shared HTTP response stream framing (`network.stream`) across Desktop and Web:
//! Server-Sent Events (`sse`), newline-delimited UTF-8 (`lines`), and raw
//! binary chunks (`bytes`), with per-item and cumulative byte limits.

use base64ct::{Base64, Encoding as _};
use serde_json::{Map, Value, json};

/// Maximum concurrent active `network.stream` sessions per plugin instance.
pub const MAX_STREAMS_PER_PLUGIN: usize = 4;

/// Maximum cumulative response body bytes across a single `network.stream` (64 MiB).
pub const MAX_STREAM_BYTES: usize = 64 * 1024 * 1024;

/// Maximum byte size of a single framed SSE event or newline-delimited line (1 MiB).
pub const MAX_STREAM_ITEM_BYTES: usize = 1024 * 1024;

/// Requested or Content-Type-resolved framing mode for `network.stream`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestedStreamFormat {
    Auto,
    Sse,
    Lines,
    Bytes,
}

impl RequestedStreamFormat {
    /// Parses the optional `"format"` parameter of `network.stream`.
    pub fn parse(value: Option<&Value>) -> Result<Self, &'static str> {
        match value {
            None | Some(Value::Null) => Ok(Self::Auto),
            Some(Value::String(s)) => match s.as_str() {
                "auto" => Ok(Self::Auto),
                "sse" => Ok(Self::Sse),
                "lines" => Ok(Self::Lines),
                "bytes" => Ok(Self::Bytes),
                _ => Err("format must be \"sse\", \"lines\", or \"bytes\""),
            },
            _ => Err("format must be \"sse\", \"lines\", or \"bytes\""),
        }
    }

    /// Resolves `Auto` against a response `Content-Type` header value.
    pub fn resolve(self, content_type: Option<&str>) -> StreamFormat {
        match self {
            Self::Sse => StreamFormat::Sse,
            Self::Lines => StreamFormat::Lines,
            Self::Bytes => StreamFormat::Bytes,
            Self::Auto => {
                let mime = content_type
                    .unwrap_or_default()
                    .split(';')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_ascii_lowercase();
                if mime == "text/event-stream" {
                    StreamFormat::Sse
                } else if matches!(
                    mime.as_str(),
                    "application/x-ndjson" | "application/ndjson" | "application/jsonl"
                ) {
                    StreamFormat::Lines
                } else {
                    StreamFormat::Bytes
                }
            }
        }
    }
}

/// Concrete framing mode once response headers arrive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamFormat {
    Sse,
    Lines,
    Bytes,
}

impl StreamFormat {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sse => "sse",
            Self::Lines => "lines",
            Self::Bytes => "bytes",
        }
    }
}

/// Failure detected during stream framing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamFrameError {
    /// Cumulative received bytes exceeded [`MAX_STREAM_BYTES`] or a single
    /// SSE event / line exceeded [`MAX_STREAM_ITEM_BYTES`].
    Limit,
    /// Invalid UTF-8 sequence in an `"sse"` or `"lines"` text stream.
    InvalidUtf8,
}

/// Incremental, chunk-boundary-safe framer for one `network.stream` response.
pub struct StreamFramer {
    format: StreamFormat,
    total_bytes: usize,
    raw_buf: Vec<u8>,
    /// Set when the previous chunk ended right after `\r` so a leading `\n`
    /// in the next chunk completes that CRLF instead of emitting a blank line.
    pending_cr: bool,
    /// Whether the very first line of an SSE stream may still carry a UTF-8 BOM.
    first_line: bool,
    /// Accumulated SSE fields for the event currently being read.
    sse_event_type: String,
    sse_data: String,
    sse_has_data: bool,
    sse_last_id: Option<String>,
    /// Ready-to-deliver framed SSE events (`format == Sse`).
    ready_events: Vec<Value>,
    /// Ready-to-deliver framed UTF-8 lines (`format == Lines`).
    ready_lines: Vec<String>,
    /// Ready-to-deliver raw bytes (`format == Bytes`).
    ready_bytes: Vec<u8>,
}

impl StreamFramer {
    pub fn new(format: StreamFormat) -> Self {
        Self {
            format,
            total_bytes: 0,
            raw_buf: Vec::new(),
            pending_cr: false,
            first_line: true,
            sse_event_type: String::new(),
            sse_data: String::new(),
            sse_has_data: false,
            sse_last_id: None,
            ready_events: Vec::new(),
            ready_lines: Vec::new(),
            ready_bytes: Vec::new(),
        }
    }

    pub const fn format(&self) -> StreamFormat {
        self.format
    }

    pub const fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Whether at least one framed event, line, or byte chunk is ready to
    /// deliver in a `network.chunk` message.
    pub fn has_ready(&self) -> bool {
        !self.ready_events.is_empty()
            || !self.ready_lines.is_empty()
            || !self.ready_bytes.is_empty()
    }

    /// Approximate queued byte size waiting to be flushed into `network.chunk`.
    pub fn ready_bytes_estimate(&self) -> usize {
        match self.format {
            StreamFormat::Bytes => self.ready_bytes.len(),
            StreamFormat::Lines => self.ready_lines.iter().map(String::len).sum(),
            StreamFormat::Sse => self
                .ready_events
                .iter()
                .map(|ev| ev["data"].as_str().map_or(32, |s| s.len() + 32))
                .sum(),
        }
    }

    /// Feeds a newly received raw network byte slice into the framer.
    pub fn push(&mut self, chunk: &[u8]) -> Result<(), StreamFrameError> {
        if chunk.is_empty() {
            return Ok(());
        }
        self.total_bytes = self
            .total_bytes
            .checked_add(chunk.len())
            .filter(|&sum| sum <= MAX_STREAM_BYTES)
            .ok_or(StreamFrameError::Limit)?;

        match self.format {
            StreamFormat::Bytes => {
                self.ready_bytes.extend_from_slice(chunk);
                Ok(())
            }
            StreamFormat::Lines => self.push_lines(chunk),
            StreamFormat::Sse => self.push_sse(chunk),
        }
    }

    /// Flushes any trailing un-terminated line or SSE state at EOF.
    pub fn finish(&mut self) -> Result<(), StreamFrameError> {
        match self.format {
            StreamFormat::Bytes => Ok(()),
            StreamFormat::Lines => {
                if !self.raw_buf.is_empty() {
                    if self.raw_buf.last() == Some(&b'\r') {
                        self.raw_buf.pop();
                    }
                    if !self.raw_buf.is_empty() {
                        let line = std::str::from_utf8(&self.raw_buf)
                            .map_err(|_| StreamFrameError::InvalidUtf8)?
                            .to_owned();
                        self.ready_lines.push(line);
                    }
                    self.raw_buf.clear();
                }
                Ok(())
            }
            StreamFormat::Sse => {
                // Per WHATWG SSE spec, an incomplete stream without a trailing
                // blank line discards the incomplete final event buffer; clear
                // internal buffers cleanly.
                self.raw_buf.clear();
                self.sse_data.clear();
                self.sse_event_type.clear();
                self.sse_has_data = false;
                Ok(())
            }
        }
    }

    /// Builds and drains the next `network.chunk` JSON payload if anything is
    /// ready. Includes `status`, `format`, and (on the first delivery) `headers`.
    pub fn take_chunk_payload(
        &mut self,
        stream_id: &str,
        instance: Option<&str>,
        status: u16,
        first_headers: Option<&Map<String, Value>>,
    ) -> Option<Value> {
        if !self.has_ready() {
            return None;
        }
        let mut obj = Map::new();
        obj.insert("stream".into(), Value::String(stream_id.to_owned()));
        if let Some(inst) = instance {
            obj.insert("instance".into(), Value::String(inst.to_owned()));
        }
        obj.insert("status".into(), Value::from(status));
        obj.insert("format".into(), Value::String(self.format.as_str().into()));
        if let Some(headers) = first_headers {
            obj.insert("headers".into(), Value::Object(headers.clone()));
        }
        match self.format {
            StreamFormat::Sse => {
                let events = std::mem::take(&mut self.ready_events);
                obj.insert("events".into(), Value::Array(events));
            }
            StreamFormat::Lines => {
                let lines: Vec<Value> = std::mem::take(&mut self.ready_lines)
                    .into_iter()
                    .map(Value::String)
                    .collect();
                obj.insert("lines".into(), Value::Array(lines));
            }
            StreamFormat::Bytes => {
                let bytes = std::mem::take(&mut self.ready_bytes);
                obj.insert("data".into(), Value::String(Base64::encode_string(&bytes)));
            }
        }
        Some(Value::Object(obj))
    }

    fn push_lines(&mut self, chunk: &[u8]) -> Result<(), StreamFrameError> {
        for &byte in chunk {
            if byte == b'\n' {
                if self.raw_buf.last() == Some(&b'\r') {
                    self.raw_buf.pop();
                }
                let line = std::str::from_utf8(&self.raw_buf)
                    .map_err(|_| StreamFrameError::InvalidUtf8)?
                    .to_owned();
                self.raw_buf.clear();
                self.ready_lines.push(line);
            } else {
                if self.raw_buf.len() >= MAX_STREAM_ITEM_BYTES {
                    return Err(StreamFrameError::Limit);
                }
                self.raw_buf.push(byte);
            }
        }
        Ok(())
    }

    fn push_sse(&mut self, chunk: &[u8]) -> Result<(), StreamFrameError> {
        for &byte in chunk {
            if self.pending_cr {
                self.pending_cr = false;
                if byte == b'\n' {
                    continue;
                }
            }
            if byte == b'\r' {
                self.pending_cr = true;
                self.process_sse_line()?;
            } else if byte == b'\n' {
                self.process_sse_line()?;
            } else {
                if self.raw_buf.len() >= MAX_STREAM_ITEM_BYTES {
                    return Err(StreamFrameError::Limit);
                }
                self.raw_buf.push(byte);
            }
        }
        Ok(())
    }

    fn process_sse_line(&mut self) -> Result<(), StreamFrameError> {
        let raw_line =
            std::str::from_utf8(&self.raw_buf).map_err(|_| StreamFrameError::InvalidUtf8)?;
        let line = if self.first_line {
            self.first_line = false;
            raw_line.strip_prefix('\u{FEFF}').unwrap_or(raw_line)
        } else {
            raw_line
        };

        if line.is_empty() {
            self.raw_buf.clear();
            if self.sse_has_data {
                let event_name = if self.sse_event_type.is_empty() {
                    "message".to_owned()
                } else {
                    std::mem::take(&mut self.sse_event_type)
                };
                let data = std::mem::take(&mut self.sse_data);
                self.sse_has_data = false;
                self.ready_events.push(json!({
                    "event": event_name,
                    "data": data,
                    "id": self.sse_last_id,
                }));
            } else {
                self.sse_event_type.clear();
            }
            return Ok(());
        }

        if line.starts_with(':') {
            self.raw_buf.clear();
            return Ok(());
        }

        let (field, rest) = match line.split_once(':') {
            Some((f, r)) => (f, r.strip_prefix(' ').unwrap_or(r)),
            None => (line, ""),
        };

        match field {
            "event" => {
                if rest.len() > MAX_STREAM_ITEM_BYTES {
                    return Err(StreamFrameError::Limit);
                }
                self.sse_event_type.clear();
                self.sse_event_type.push_str(rest);
            }
            "data" => {
                let extra = rest.len() + usize::from(self.sse_has_data);
                if self.sse_data.len().saturating_add(extra) > MAX_STREAM_ITEM_BYTES {
                    return Err(StreamFrameError::Limit);
                }
                if self.sse_has_data {
                    self.sse_data.push('\n');
                }
                self.sse_data.push_str(rest);
                self.sse_has_data = true;
            }
            "id" if !rest.contains('\0') && rest.len() <= MAX_STREAM_ITEM_BYTES => {
                self.sse_last_id = Some(rest.to_owned());
            }
            _ => {}
        }
        self.raw_buf.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_framer_reassembles_split_utf8_chunks_comments_and_multiline_data() {
        let fmt = RequestedStreamFormat::Auto.resolve(Some("text/event-stream; charset=utf-8"));
        assert_eq!(fmt, StreamFormat::Sse);
        let mut framer = StreamFramer::new(fmt);

        // Split UTF-8 ("こんにちは") and CRLF across arbitrary chunk boundaries.
        let payload = "\u{FEFF}: keep-alive\r\nevent: token\r\nid: 42\r\ndata: こんに\r\ndata: ちは\r\n\r\ndata: second\n\n";
        for piece in payload.as_bytes().chunks(5) {
            framer.push(piece).unwrap();
        }
        framer.finish().unwrap();

        let mut headers = Map::new();
        headers.insert(
            "content-type".into(),
            Value::String("text/event-stream".into()),
        );
        let msg = framer
            .take_chunk_payload("s1", Some("7"), 200, Some(&headers))
            .expect("chunk payload");
        assert_eq!(msg["stream"], "s1");
        assert_eq!(msg["instance"], "7");
        assert_eq!(msg["status"], 200);
        assert_eq!(msg["format"], "sse");
        assert_eq!(msg["headers"]["content-type"], "text/event-stream");
        let events = msg["events"].as_array().unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(
            events[0],
            json!({ "event": "token", "data": "こんに\nちは", "id": "42" })
        );
        assert_eq!(
            events[1],
            json!({ "event": "message", "data": "second", "id": "42" })
        );
        assert!(
            framer
                .take_chunk_payload("s1", Some("7"), 200, None)
                .is_none()
        );
    }

    #[test]
    fn lines_and_bytes_framers_handle_ndjson_boundaries_and_limits() {
        let fmt = RequestedStreamFormat::Auto.resolve(Some("application/x-ndjson"));
        assert_eq!(fmt, StreamFormat::Lines);
        let mut lines = StreamFramer::new(fmt);
        lines.push(b"{\"a\":1}\r\n{\"b\":").unwrap();
        lines.push(b"2}\n{\"tail\":true}").unwrap();
        lines.finish().unwrap();
        let payload = lines.take_chunk_payload("s2", None, 200, None).unwrap();
        assert_eq!(
            payload["lines"],
            json!(["{\"a\":1}", "{\"b\":2}", "{\"tail\":true}"])
        );

        // Invalid UTF-8 in text stream is rejected.
        let mut bad_utf8 = StreamFramer::new(StreamFormat::Lines);
        assert_eq!(
            bad_utf8.push(&[0xff, 0xfe, b'\n']),
            Err(StreamFrameError::InvalidUtf8)
        );

        // Oversized single line (> 1 MiB) hits Limit before newline.
        let mut huge_line = StreamFramer::new(StreamFormat::Lines);
        let big = vec![b'a'; MAX_STREAM_ITEM_BYTES + 1];
        assert_eq!(huge_line.push(&big), Err(StreamFrameError::Limit));

        // Bytes mode encodes raw binary as base64.
        let mut bytes = StreamFramer::new(
            RequestedStreamFormat::Auto.resolve(Some("application/octet-stream")),
        );
        assert_eq!(bytes.format(), StreamFormat::Bytes);
        bytes.push(&[0x00, 0x01, 0x02, 0xff]).unwrap();
        let bin_msg = bytes.take_chunk_payload("s3", None, 206, None).unwrap();
        assert_eq!(
            Base64::decode_vec(bin_msg["data"].as_str().unwrap()).unwrap(),
            vec![0x00, 0x01, 0x02, 0xff]
        );
    }
}
