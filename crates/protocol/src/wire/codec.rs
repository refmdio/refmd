//! Encoding in the presentation language of TLS 1.3 (wire format, section 1).

use super::Error;

/// The largest top-level structure a decoder accepts.
pub const MAX_STRUCTURE_SIZE: usize = 8 * 1024 * 1024;

/// A value with exactly one encoding.
pub trait Encode {
    /// Appends the encoding of `self`.
    fn encode(&self, writer: &mut Writer);
}

/// A value decoded canonically.
pub trait Decode: Sized {
    /// Reads one value, rejecting any non-canonical encoding.
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error>;
}

/// Encodes a value.
#[cfg_attr(hax, hax_lib::proverif::replace_body("refmd__encode(value)"))]
pub fn encode<T: Encode + ?Sized>(value: &T) -> Vec<u8> {
    let mut writer = Writer::default();
    value.encode(&mut writer);
    writer.into_bytes()
}

/// Decodes a top-level structure that must occupy all of `bytes`.
#[cfg_attr(hax, hax_lib::proverif::replace_body("refmd__decode(bytes)"))]
pub fn decode<T: Decode>(bytes: &[u8]) -> Result<T, Error> {
    if bytes.len() > MAX_STRUCTURE_SIZE {
        return Err(Error::TooLarge);
    }
    let mut reader = Reader::new(bytes);
    let value = T::decode(&mut reader)?;
    reader.finish()?;
    Ok(value)
}

/// The size in bytes of the length prefix of a vector whose length is at most
/// `ceiling`: the smallest of 1, 2, and 4 bytes that can represent it.
pub const fn prefix_size(ceiling: u64) -> usize {
    if ceiling <= 0xff {
        1
    } else if ceiling <= 0xffff {
        2
    } else {
        4
    }
}

/// Builds an encoding.
#[derive(Default)]
pub struct Writer {
    bytes: Vec<u8>,
}

impl Writer {
    /// The encoding written so far.
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    pub fn u8(&mut self, value: u8) {
        self.bytes.push(value);
    }

    pub fn u16(&mut self, value: u16) {
        self.bytes.push((value >> 8) as u8);
        self.bytes.push(value as u8);
    }

    pub fn u32(&mut self, value: u32) {
        self.bytes.extend_from_slice(&value.to_be_bytes());
    }

    pub fn u64(&mut self, value: u64) {
        self.bytes.extend_from_slice(&value.to_be_bytes());
    }

    /// Writes a fixed-length byte string.
    pub fn fixed(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }

    /// Writes a variable-length byte vector with the prefix for `ceiling`.
    ///
    /// # Panics
    ///
    /// Panics if `bytes` is longer than `ceiling`, which is a bug in the
    /// caller: structures are validated when they are built.
    pub fn opaque(&mut self, ceiling: u64, bytes: &[u8]) {
        assert!(
            bytes.len() as u64 <= ceiling,
            "vector longer than its ceiling"
        );
        self.prefix(ceiling, bytes.len());
        self.bytes.extend_from_slice(bytes);
    }

    /// Writes a vector of encoded elements with the prefix for `ceiling`.
    #[cfg_attr(
        hax,
        hax_lib::proverif::replace_body("rust_primitives__hax__Tuple0__Tuple0")
    )]
    pub fn vector<T: Encode>(&mut self, ceiling: u64, elements: &[T]) {
        let mut inner = Writer::default();
        for element in elements {
            element.encode(&mut inner);
        }
        self.opaque(ceiling, &inner.bytes);
    }

    /// Writes `optional<T>`.
    #[cfg_attr(
        hax,
        hax_lib::proverif::replace_body("rust_primitives__hax__Tuple0__Tuple0")
    )]
    pub fn optional<T: Encode>(&mut self, value: Option<&T>) {
        match value {
            None => self.u8(0),
            Some(value) => {
                self.u8(1);
                value.encode(self);
            }
        }
    }

    fn prefix(&mut self, ceiling: u64, length: usize) {
        match prefix_size(ceiling) {
            1 => self.u8(length as u8),
            2 => self.u16(length as u16),
            _ => self.u32(length as u32),
        }
    }
}

/// Reads an encoding.
pub struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }

    /// Whether every byte has been read.
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// The number of unread bytes remaining.
    pub fn remaining(&self) -> usize {
        self.bytes.len()
    }

    /// Fails if bytes remain.
    pub fn finish(self) -> Result<(), Error> {
        if self.bytes.is_empty() {
            Ok(())
        } else {
            Err(Error::TrailingBytes)
        }
    }

    fn take(&mut self, length: usize) -> Result<&'a [u8], Error> {
        if self.bytes.len() < length {
            return Err(Error::Truncated);
        }
        let (taken, rest) = self.bytes.split_at(length);
        self.bytes = rest;
        Ok(taken)
    }

    pub fn u8(&mut self) -> Result<u8, Error> {
        Ok(self.take(1)?[0])
    }

    pub fn u16(&mut self) -> Result<u16, Error> {
        let bytes = self.take(2)?;
        Ok(((bytes[0] as u16) << 8) | (bytes[1] as u16))
    }

    pub fn u32(&mut self) -> Result<u32, Error> {
        Ok(u32::from_be_bytes(self.fixed()?))
    }

    pub fn u64(&mut self) -> Result<u64, Error> {
        Ok(u64::from_be_bytes(self.fixed()?))
    }

    /// Reads a fixed-length byte string.
    #[cfg_attr(hax, hax_lib::proverif::replace_body("refmd__reader_value(self)"))]
    pub fn fixed<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        Ok(self.take(N)?.try_into().expect("taken length"))
    }

    /// Reads a variable-length byte vector of `floor..=ceiling` bytes.
    pub fn opaque(&mut self, floor: u64, ceiling: u64) -> Result<&'a [u8], Error> {
        let length = match prefix_size(ceiling) {
            1 => u64::from(self.u8()?),
            2 => u64::from(self.u16()?),
            _ => u64::from(self.u32()?),
        };
        if length < floor || length > ceiling {
            return Err(Error::InvalidLength);
        }
        self.take(length as usize)
    }

    /// Reads a vector of elements of `floor..=ceiling` bytes in total. Every
    /// element must end exactly at the end of the vector.
    #[cfg_attr(hax, hax_lib::proverif::replace_body("refmd__reader_value(self)"))]
    pub fn vector<T: Decode>(&mut self, floor: u64, ceiling: u64) -> Result<Vec<T>, Error> {
        let mut inner = Reader::new(self.opaque(floor, ceiling)?);
        let mut elements = Vec::new();
        while !inner.is_empty() {
            let before = inner.bytes.len();
            elements.push(T::decode(&mut inner).map_err(|error| match error {
                Error::Truncated => Error::InvalidLength,
                other => other,
            })?);
            if inner.bytes.len() == before {
                return Err(Error::InvalidLength);
            }
        }
        Ok(elements)
    }

    /// Reads `optional<T>`.
    #[cfg_attr(hax, hax_lib::proverif::replace_body("refmd__reader_value(self)"))]
    pub fn optional<T: Decode>(&mut self) -> Result<Option<T>, Error> {
        match self.u8()? {
            0 => Ok(None),
            1 => Ok(Some(T::decode(self)?)),
            other => Err(Error::InvalidPresence(other)),
        }
    }
}

macro_rules! integer {
    ($($type:ty => $method:ident),+) => {
        $(
            impl Encode for $type {
                fn encode(&self, writer: &mut Writer) {
                    writer.$method(*self);
                }
            }

            impl Decode for $type {
                fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
                    reader.$method()
                }
            }
        )+
    };
}

integer!(u8 => u8, u16 => u16, u32 => u32, u64 => u64);

impl<T: Encode + ?Sized> Encode for &T {
    fn encode(&self, writer: &mut Writer) {
        (**self).encode(writer);
    }
}
