//! Low-level canonical binary primitives for checkpoint serialization.

use std::collections::{BTreeMap, BTreeSet};

use crate::federation::{AuthorizationRefV2, is_canonical_hash_list, is_valid_server_name};
use crate::wire::{Decode, Encode, Error, Hash, Reader, Writer};

use super::{CHECKPOINT_FORMAT_VERSION, MAX_CHECKPOINT_BYTES};

pub(super) fn write_header(writer: &mut Writer, magic: &[u8; 8]) {
    writer.fixed(magic);
    writer.u32(CHECKPOINT_FORMAT_VERSION);
}

pub(super) fn open_reader<'a>(
    bytes: &'a [u8],
    expected_magic: &[u8; 8],
) -> Result<Reader<'a>, Error> {
    if bytes.len() > MAX_CHECKPOINT_BYTES {
        return Err(Error::TooLarge);
    }
    let mut reader = Reader::new(bytes);
    let magic: [u8; 8] = reader.fixed()?;
    if &magic != expected_magic {
        return Err(Error::InvalidValue);
    }
    let version = reader.u32()?;
    if version != CHECKPOINT_FORMAT_VERSION {
        return Err(Error::InvalidValue);
    }
    Ok(reader)
}

pub(super) fn write_bool(writer: &mut Writer, value: bool) {
    writer.u8(u8::from(value));
}

pub(super) fn read_bool(reader: &mut Reader<'_>) -> Result<bool, Error> {
    match reader.u8()? {
        0 => Ok(false),
        1 => Ok(true),
        other => Err(Error::InvalidPresence(other)),
    }
}

pub(super) fn write_opt<T: ?Sized>(
    writer: &mut Writer,
    value: Option<&T>,
    mut f: impl FnMut(&mut Writer, &T),
) {
    match value {
        None => writer.u8(0),
        Some(inner) => {
            writer.u8(1);
            f(writer, inner);
        }
    }
}

pub(super) fn read_opt<T>(
    reader: &mut Reader<'_>,
    mut f: impl FnMut(&mut Reader<'_>) -> Result<T, Error>,
) -> Result<Option<T>, Error> {
    match reader.u8()? {
        0 => Ok(None),
        1 => Ok(Some(f(reader)?)),
        other => Err(Error::InvalidPresence(other)),
    }
}

pub(super) fn write_len(writer: &mut Writer, len: usize) {
    let len_u32 = u32::try_from(len).expect("checkpoint collection length fits in u32");
    writer.u32(len_u32);
}

pub(super) fn read_len(reader: &mut Reader<'_>, min_elem_bytes: usize) -> Result<usize, Error> {
    let count = reader.u32()? as usize;
    if min_elem_bytes > 0 && count.saturating_mul(min_elem_bytes) > reader.remaining() {
        return Err(Error::Truncated);
    }
    Ok(count)
}

pub(super) fn write_slice<T>(writer: &mut Writer, items: &[T], mut f: impl FnMut(&mut Writer, &T)) {
    write_len(writer, items.len());
    for item in items {
        f(writer, item);
    }
}

pub(super) fn read_vec<T>(
    reader: &mut Reader<'_>,
    min_elem_bytes: usize,
    mut f: impl FnMut(&mut Reader<'_>) -> Result<T, Error>,
) -> Result<Vec<T>, Error> {
    let count = read_len(reader, min_elem_bytes)?;
    let mut out = Vec::with_capacity(count.min(4096));
    for _ in 0..count {
        out.push(f(reader)?);
    }
    Ok(out)
}

pub(super) fn write_btreeset<T: Ord>(
    writer: &mut Writer,
    set: &BTreeSet<T>,
    mut f: impl FnMut(&mut Writer, &T),
) {
    write_len(writer, set.len());
    for item in set {
        f(writer, item);
    }
}

pub(super) fn read_btreeset<T: Ord>(
    reader: &mut Reader<'_>,
    min_elem_bytes: usize,
    mut f: impl FnMut(&mut Reader<'_>) -> Result<T, Error>,
) -> Result<BTreeSet<T>, Error> {
    let count = read_len(reader, min_elem_bytes)?;
    let mut set = BTreeSet::new();
    for _ in 0..count {
        let item = f(reader)?;
        if let Some(last) = set.last()
            && *last >= item
        {
            return Err(Error::InvalidValue);
        }
        set.insert(item);
    }
    Ok(set)
}

pub(super) fn write_btreemap<K: Ord, V>(
    writer: &mut Writer,
    map: &BTreeMap<K, V>,
    mut fk: impl FnMut(&mut Writer, &K),
    mut fv: impl FnMut(&mut Writer, &V),
) {
    write_len(writer, map.len());
    for (k, v) in map {
        fk(writer, k);
        fv(writer, v);
    }
}

pub(super) fn read_btreemap<K: Ord, V>(
    reader: &mut Reader<'_>,
    min_entry_bytes: usize,
    mut fk: impl FnMut(&mut Reader<'_>) -> Result<K, Error>,
    mut fv: impl FnMut(&mut Reader<'_>) -> Result<V, Error>,
) -> Result<BTreeMap<K, V>, Error> {
    let count = read_len(reader, min_entry_bytes)?;
    let mut map = BTreeMap::new();
    for _ in 0..count {
        let k = fk(reader)?;
        if let Some((last_k, _)) = map.last_key_value()
            && *last_k >= k
        {
            return Err(Error::InvalidValue);
        }
        let v = fv(reader)?;
        map.insert(k, v);
    }
    Ok(map)
}

pub(super) fn write_server_name(writer: &mut Writer, server: &str) {
    writer.opaque(255, server.as_bytes());
}

pub(super) fn read_server_name(reader: &mut Reader<'_>) -> Result<String, Error> {
    let raw = reader.opaque(1, 255)?;
    if !is_valid_server_name(raw) {
        return Err(Error::InvalidValue);
    }
    String::from_utf8(raw.to_vec()).map_err(|_| Error::InvalidValue)
}

pub(super) fn write_frontier(writer: &mut Writer, frontier: &AuthorizationRefV2) {
    write_slice(writer, &frontier.heads, |w, h| h.encode(w));
}

pub(super) fn read_frontier(reader: &mut Reader<'_>) -> Result<AuthorizationRefV2, Error> {
    let heads = read_vec(reader, 48, Hash::decode)?;
    if heads.is_empty() || !is_canonical_hash_list(&heads) {
        return Err(Error::InvalidValue);
    }
    Ok(AuthorizationRefV2 { heads })
}

// ---- AccountLog & AccountView ----
