//! pkt-line framing of the Git wire protocol (gitprotocol-common).

use crate::GitError;

/// One pkt-line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Packet {
    Data(Vec<u8>),
    /// `0000`.
    Flush,
    /// `0001`, which separates sections in protocol version 2.
    Delimiter,
    /// `0002`, the end of a stateless response.
    ResponseEnd,
}

/// The largest pkt-line payload.
const MAX_PAYLOAD: usize = 65516;

/// Appends a pkt-line with `data`.
pub fn data(out: &mut Vec<u8>, data: &[u8]) {
    debug_assert!(data.len() <= MAX_PAYLOAD);
    out.extend_from_slice(format!("{:04x}", data.len() + 4).as_bytes());
    out.extend_from_slice(data);
}

/// Appends a pkt-line with a text line, adding its newline.
pub fn line(out: &mut Vec<u8>, text: &str) {
    let mut payload = text.as_bytes().to_vec();
    payload.push(b'\n');
    data(out, &payload);
}

pub fn flush(out: &mut Vec<u8>) {
    out.extend_from_slice(b"0000");
}

pub fn delimiter(out: &mut Vec<u8>) {
    out.extend_from_slice(b"0001");
}

/// Reads pkt-lines from a byte string.
pub struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }

    /// The bytes after the packets read so far.
    pub fn rest(&self) -> &'a [u8] {
        self.bytes
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Reads the next packet, or `None` at the end of the input.
    pub fn next_packet(&mut self) -> Result<Option<Packet>, GitError> {
        if self.bytes.is_empty() {
            return Ok(None);
        }
        if self.bytes.len() < 4 {
            return Err(GitError::protocol("truncated pkt-line"));
        }
        let length = std::str::from_utf8(&self.bytes[..4])
            .ok()
            .and_then(|text| usize::from_str_radix(text, 16).ok())
            .ok_or_else(|| GitError::protocol("invalid pkt-line length"))?;
        let packet = match length {
            0 => Packet::Flush,
            1 => Packet::Delimiter,
            2 => Packet::ResponseEnd,
            3 => return Err(GitError::protocol("invalid pkt-line length")),
            _ => {
                if self.bytes.len() < length {
                    return Err(GitError::protocol("truncated pkt-line"));
                }
                Packet::Data(self.bytes[4..length].to_vec())
            }
        };
        self.bytes = &self.bytes[length.max(4)..];
        Ok(Some(packet))
    }
}

/// The text of a data packet without its trailing newline.
pub fn text(payload: &[u8]) -> &[u8] {
    payload.strip_suffix(b"\n").unwrap_or(payload)
}

/// Reads side-band-64k multiplexed packets until a flush or the end, and
/// returns the bytes of band 1. Band 2 is progress, which is ignored; band 3
/// is a fatal error from the server.
pub fn demultiplex(reader: &mut Reader<'_>) -> Result<Vec<u8>, GitError> {
    let mut out = Vec::new();
    while let Some(packet) = reader.next_packet()? {
        match packet {
            Packet::Data(payload) => match payload.split_first() {
                Some((1, rest)) => out.extend_from_slice(rest),
                Some((2, _)) => {}
                Some((3, message)) => {
                    return Err(GitError::remote(
                        String::from_utf8_lossy(text(message)).into_owned(),
                    ));
                }
                _ => return Err(GitError::protocol("invalid side-band packet")),
            },
            Packet::Flush | Packet::ResponseEnd => break,
            Packet::Delimiter => return Err(GitError::protocol("unexpected delimiter")),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_round_trip() {
        let mut out = Vec::new();
        line(&mut out, "command=ls-refs");
        delimiter(&mut out);
        data(&mut out, b"peel");
        flush(&mut out);
        assert!(out.starts_with(b"0014command=ls-refs\n0001"));
        let mut reader = Reader::new(&out);
        assert_eq!(
            reader.next_packet().unwrap(),
            Some(Packet::Data(b"command=ls-refs\n".to_vec()))
        );
        assert_eq!(reader.next_packet().unwrap(), Some(Packet::Delimiter));
        assert_eq!(
            reader.next_packet().unwrap(),
            Some(Packet::Data(b"peel".to_vec()))
        );
        assert_eq!(reader.next_packet().unwrap(), Some(Packet::Flush));
        assert_eq!(reader.next_packet().unwrap(), None);
        assert!(Reader::new(b"00").next_packet().is_err());
        assert!(Reader::new(b"0003").next_packet().is_err());
        assert!(Reader::new(b"0009abc").next_packet().is_err());
    }

    #[test]
    fn side_bands_are_separated() {
        let mut out = Vec::new();
        data(&mut out, b"\x01PACK");
        data(&mut out, b"\x02progress");
        data(&mut out, b"\x01more");
        flush(&mut out);
        assert_eq!(demultiplex(&mut Reader::new(&out)).unwrap(), b"PACKmore");
        let mut error = Vec::new();
        data(&mut error, b"\x03access denied\n");
        assert_eq!(
            demultiplex(&mut Reader::new(&error)).unwrap_err(),
            GitError::remote("access denied".into())
        );
    }
}
