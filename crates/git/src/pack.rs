//! Packfiles (gitformat-pack): reading with offset and reference deltas, and
//! writing without deltas.

use std::collections::BTreeMap;

use miniz_oxide::inflate::stream::{InflateState, inflate};
use miniz_oxide::{DataFormat, MZFlush, MZStatus};
use sha1::{Digest, Sha1};

use crate::GitError;
use crate::object::{Kind, Object, ObjectId, Store};

const OFS_DELTA: u8 = 6;
const REF_DELTA: u8 = 7;

/// Upper bound on any single unpacked or deltified Git object (128 MiB,
/// comfortably above RefMD's 100 MiB single-attachment requirement while
/// preventing remote OOM DoS from forged pack/delta size headers).
const MAX_OBJECT_SIZE: usize = 128 * 1024 * 1024;

/// Maximum eager pre-allocation before streaming output bytes.
const INITIAL_CAPACITY_CAP: usize = 64 * 1024;

/// An entry before its deltas are resolved.
enum Entry {
    Whole(Object),
    OffsetDelta { base: usize, delta: Vec<u8> },
    ReferenceDelta { base: ObjectId, delta: Vec<u8> },
}

/// Reads every object of a packfile, resolving deltas against objects of the
/// same pack. A thin pack, whose deltas refer to objects outside it, is
/// rejected.
pub fn read(pack: &[u8]) -> Result<Store, GitError> {
    if pack.len() < 32 || &pack[..4] != b"PACK" {
        return Err(GitError::corrupt("not a packfile"));
    }
    let version = u32::from_be_bytes(pack[4..8].try_into().expect("4 bytes"));
    if version != 2 && version != 3 {
        return Err(GitError::corrupt("unsupported packfile version"));
    }
    let count = u32::from_be_bytes(pack[8..12].try_into().expect("4 bytes")) as usize;
    let (body, checksum) = pack.split_at(pack.len() - 20);
    if count > body.len().saturating_sub(12) {
        return Err(GitError::corrupt("entry count exceeds pack size"));
    }
    if Sha1::digest(body).as_slice() != checksum {
        return Err(GitError::corrupt("packfile checksum mismatch"));
    }

    let mut entries: BTreeMap<usize, Entry> = BTreeMap::new();
    let mut position = 12;
    for _ in 0..count {
        let offset = position;
        let (kind, size, header) = entry_header(body, position)?;
        position += header;
        let entry = match kind {
            OFS_DELTA => {
                let (distance, used) = base_distance(body, position)?;
                position += used;
                let base = offset
                    .checked_sub(distance)
                    .ok_or_else(|| GitError::corrupt("delta base before the pack"))?;
                let (delta, used) = decompress(body, position, size)?;
                position += used;
                Entry::OffsetDelta { base, delta }
            }
            REF_DELTA => {
                let base = body
                    .get(position..position + 20)
                    .ok_or_else(|| GitError::corrupt("truncated delta base"))?;
                let base = ObjectId(base.try_into().expect("20 bytes"));
                position += 20;
                let (delta, used) = decompress(body, position, size)?;
                position += used;
                Entry::ReferenceDelta { base, delta }
            }
            value => {
                let kind = Kind::from_pack_type(value)
                    .ok_or_else(|| GitError::corrupt("unknown object type"))?;
                let (data, used) = decompress(body, position, size)?;
                position += used;
                Entry::Whole(Object::new(kind, data))
            }
        };
        entries.insert(offset, entry);
    }
    if position != body.len() {
        return Err(GitError::corrupt("trailing bytes in packfile"));
    }

    // Resolve deltas until every entry is an object.
    let mut by_offset: BTreeMap<usize, Object> = BTreeMap::new();
    let mut by_id: Store = BTreeMap::new();
    loop {
        let mut progress = false;
        let pending: Vec<usize> = entries.keys().copied().collect();
        for offset in pending {
            let resolved = match &entries[&offset] {
                Entry::Whole(object) => Some(object.clone()),
                Entry::OffsetDelta { base, delta } => match by_offset.get(base) {
                    Some(base) => Some(Object::new(base.kind, apply_delta(&base.data, delta)?)),
                    None => None,
                },
                Entry::ReferenceDelta { base, delta } => match by_id.get(base) {
                    Some(base) => Some(Object::new(base.kind, apply_delta(&base.data, delta)?)),
                    None => None,
                },
            };
            if let Some(object) = resolved {
                entries.remove(&offset);
                by_id.insert(object.id(), object.clone());
                by_offset.insert(offset, object);
                progress = true;
            }
        }
        if entries.is_empty() {
            return Ok(by_id);
        }
        if !progress {
            return Err(GitError::corrupt("delta base missing from the pack"));
        }
    }
}

/// Reads an entry header: its type, its size, and the header's length.
fn entry_header(body: &[u8], position: usize) -> Result<(u8, usize, usize), GitError> {
    let byte = |index: usize| {
        body.get(index)
            .copied()
            .ok_or_else(|| GitError::corrupt("truncated entry header"))
    };
    let first = byte(position)?;
    let kind = (first >> 4) & 0x7;
    let mut size = usize::from(first & 0x0f);
    let mut shift = 4;
    let mut used = 1;
    let mut current = first;
    while current & 0x80 != 0 {
        current = byte(position + used)?;
        if shift > 56 {
            return Err(GitError::corrupt("entry size too large"));
        }
        size |= usize::from(current & 0x7f) << shift;
        shift += 7;
        used += 1;
    }
    Ok((kind, size, used))
}

/// Reads the encoded distance of an offset delta's base.
fn base_distance(body: &[u8], position: usize) -> Result<(usize, usize), GitError> {
    let byte = |index: usize| {
        body.get(index)
            .copied()
            .ok_or_else(|| GitError::corrupt("truncated delta offset"))
    };
    let mut current = byte(position)?;
    let mut distance = usize::from(current & 0x7f);
    let mut used = 1;
    while current & 0x80 != 0 {
        current = byte(position + used)?;
        distance = distance
            .checked_add(1)
            .and_then(|value| value.checked_mul(128))
            .ok_or_else(|| GitError::corrupt("delta offset too large"))?
            | usize::from(current & 0x7f);
        used += 1;
    }
    Ok((distance, used))
}

/// Inflates a zlib stream that must produce exactly `size` bytes, and returns
/// them with the number of compressed bytes read.
fn decompress(body: &[u8], position: usize, size: usize) -> Result<(Vec<u8>, usize), GitError> {
    if size > MAX_OBJECT_SIZE {
        return Err(GitError::corrupt("compressed entry exceeds size limit"));
    }
    let input = body
        .get(position..)
        .ok_or_else(|| GitError::corrupt("truncated entry"))?;
    let mut state = InflateState::new_boxed(DataFormat::Zlib);
    let mut output = Vec::with_capacity(size.min(INITIAL_CAPACITY_CAP));
    let mut chunk = [0u8; 16 * 1024];
    let mut consumed = 0usize;
    loop {
        let result = inflate(&mut state, &input[consumed..], &mut chunk, MZFlush::None);
        consumed += result.bytes_consumed;
        if result.bytes_written > 0 {
            if output.len().saturating_add(result.bytes_written) > size {
                return Err(GitError::corrupt("invalid compressed entry"));
            }
            output.extend_from_slice(&chunk[..result.bytes_written]);
        }
        match result.status {
            Ok(MZStatus::StreamEnd) => {
                if output.len() == size {
                    return Ok((output, consumed));
                }
                return Err(GitError::corrupt("invalid compressed entry"));
            }
            Ok(MZStatus::Ok) => {
                if result.bytes_consumed == 0 && result.bytes_written == 0 {
                    return Err(GitError::corrupt("invalid compressed entry"));
                }
            }
            _ => return Err(GitError::corrupt("invalid compressed entry")),
        }
    }
}

/// Applies a delta (gitformat-pack, "Deltified representation") to `base`.
pub fn apply_delta(base: &[u8], delta: &[u8]) -> Result<Vec<u8>, GitError> {
    let mut position = 0;
    let mut varint = || -> Result<usize, GitError> {
        let mut value = 0usize;
        let mut shift = 0;
        loop {
            let byte = *delta
                .get(position)
                .ok_or_else(|| GitError::corrupt("truncated delta"))?;
            position += 1;
            if shift > 56 {
                return Err(GitError::corrupt("delta size too large"));
            }
            value |= usize::from(byte & 0x7f) << shift;
            shift += 7;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
    };
    let source_size = varint()?;
    let target_size = varint()?;
    if source_size != base.len() {
        return Err(GitError::corrupt("delta base size mismatch"));
    }
    if target_size > MAX_OBJECT_SIZE {
        return Err(GitError::corrupt("delta target exceeds size limit"));
    }
    let mut out = Vec::with_capacity(target_size.min(INITIAL_CAPACITY_CAP));
    while position < delta.len() {
        let op = delta[position];
        position += 1;
        if op & 0x80 != 0 {
            let mut field = |bits: u8, count: usize| -> Result<usize, GitError> {
                let mut value = 0usize;
                for index in 0..count {
                    if bits & (1 << index) != 0 {
                        let byte = *delta
                            .get(position)
                            .ok_or_else(|| GitError::corrupt("truncated delta copy"))?;
                        position += 1;
                        value |= usize::from(byte) << (8 * index);
                    }
                }
                Ok(value)
            };
            let offset = field(op & 0x0f, 4)?;
            let size = match field((op >> 4) & 0x07, 3)? {
                0 => 0x10000,
                size => size,
            };
            let end = offset
                .checked_add(size)
                .filter(|end| *end <= base.len())
                .ok_or_else(|| GitError::corrupt("delta copy outside its base"))?;
            if out.len().saturating_add(size) > target_size {
                return Err(GitError::corrupt("delta output exceeds target size"));
            }
            out.extend_from_slice(&base[offset..end]);
        } else if op != 0 {
            let len = usize::from(op);
            let end = position + len;
            let data = delta
                .get(position..end)
                .ok_or_else(|| GitError::corrupt("truncated delta insert"))?;
            if out.len().saturating_add(len) > target_size {
                return Err(GitError::corrupt("delta output exceeds target size"));
            }
            out.extend_from_slice(data);
            position = end;
        } else {
            return Err(GitError::corrupt("reserved delta instruction"));
        }
    }
    if out.len() != target_size {
        return Err(GitError::corrupt("delta result size mismatch"));
    }
    Ok(out)
}

/// Writes a packfile of whole objects, without deltas.
pub fn write(objects: &[Object]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"PACK");
    out.extend_from_slice(&2u32.to_be_bytes());
    out.extend_from_slice(&(objects.len() as u32).to_be_bytes());
    for object in objects {
        let mut size = object.data.len();
        let mut byte = (object.kind.pack_type() << 4) | (size & 0x0f) as u8;
        size >>= 4;
        while size > 0 {
            out.push(byte | 0x80);
            byte = (size & 0x7f) as u8;
            size >>= 7;
        }
        out.push(byte);
        out.extend_from_slice(&miniz_oxide::deflate::compress_to_vec_zlib(&object.data, 6));
    }
    let checksum = Sha1::digest(&out);
    out.extend_from_slice(checksum.as_slice());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::hash;

    fn delta_varint(out: &mut Vec<u8>, mut value: usize) {
        loop {
            let byte = (value & 0x7f) as u8;
            value >>= 7;
            if value == 0 {
                out.push(byte);
                return;
            }
            out.push(byte | 0x80);
        }
    }

    /// A delta that copies `base[..copy]` and inserts `insert`.
    fn make_delta(base: &[u8], copy: usize, insert: &[u8]) -> Vec<u8> {
        let mut delta = Vec::new();
        delta_varint(&mut delta, base.len());
        delta_varint(&mut delta, copy + insert.len());
        // Copy with offset 0 (no offset bytes) and a one-byte size.
        delta.push(0x80 | 0x10);
        delta.push(copy as u8);
        delta.push(insert.len() as u8);
        delta.extend_from_slice(insert);
        delta
    }

    #[test]
    fn written_packs_read_back() {
        let objects = vec![
            Object::new(Kind::Blob, b"hello\n".to_vec()),
            Object::new(Kind::Blob, Vec::new()),
            Object::new(Kind::Blob, vec![b'x'; 5000]),
        ];
        let store = read(&write(&objects)).unwrap();
        assert_eq!(store.len(), 3);
        for object in &objects {
            assert_eq!(store[&object.id()], *object);
        }
        let mut corrupt = write(&objects);
        corrupt[20] ^= 1;
        assert!(read(&corrupt).is_err());
    }

    #[test]
    fn deltas_are_applied() {
        let base = b"The quick brown fox".to_vec();
        let delta = make_delta(&base, 10, b"red fox");
        assert_eq!(apply_delta(&base, &delta).unwrap(), b"The quick red fox");
        assert!(apply_delta(b"short", &delta).is_err());
        let mut outside = make_delta(&base, 10, b"");
        outside[3] = 200;
        assert!(apply_delta(&base, &outside).is_err());
    }

    /// Builds a pack with a whole blob, an offset delta, and a reference
    /// delta.
    #[test]
    fn offset_and_reference_deltas_resolve() {
        let base = b"line one\nline two\n".to_vec();
        let ofs = make_delta(&base, 9, b"line 2\n");
        let target = apply_delta(&base, &ofs).unwrap();
        let reference = make_delta(&target, 9, b"line 3\n");
        let target_id = hash(Kind::Blob, &target);

        let mut pack = Vec::new();
        pack.extend_from_slice(b"PACK");
        pack.extend_from_slice(&2u32.to_be_bytes());
        pack.extend_from_slice(&3u32.to_be_bytes());
        let header = |out: &mut Vec<u8>, kind: u8, size: usize| {
            let mut size = size;
            let mut byte = (kind << 4) | (size & 0x0f) as u8;
            size >>= 4;
            while size > 0 {
                out.push(byte | 0x80);
                byte = (size & 0x7f) as u8;
                size >>= 7;
            }
            out.push(byte);
        };
        // A reference delta whose base comes later in the pack.
        header(&mut pack, REF_DELTA, reference.len());
        pack.extend_from_slice(&target_id.0);
        pack.extend_from_slice(&miniz_oxide::deflate::compress_to_vec_zlib(&reference, 6));
        let base_offset = pack.len();
        header(&mut pack, 3, base.len());
        pack.extend_from_slice(&miniz_oxide::deflate::compress_to_vec_zlib(&base, 6));
        let delta_offset = pack.len();
        header(&mut pack, OFS_DELTA, ofs.len());
        let distance = delta_offset - base_offset;
        assert!(distance < 128);
        pack.push(distance as u8);
        pack.extend_from_slice(&miniz_oxide::deflate::compress_to_vec_zlib(&ofs, 6));
        let checksum = Sha1::digest(&pack);
        pack.extend_from_slice(checksum.as_slice());

        let store = read(&pack).unwrap();
        assert_eq!(store.len(), 3);
        assert_eq!(store[&target_id].data, b"line one\nline 2\n");
        assert_eq!(
            store[&hash(Kind::Blob, b"line one\nline 3\n")].kind,
            Kind::Blob
        );
    }

    #[test]
    fn multi_byte_offsets_decode() {
        // 0x91 0x2e encodes ((0x11 + 1) << 7) | 0x2e.
        assert_eq!(
            base_distance(&[0x91, 0x2e], 0).unwrap(),
            (((0x11 + 1) << 7) | 0x2e, 2)
        );
    }

    #[test]
    fn forged_delta_and_pack_sizes_are_rejected_without_oom() {
        // Regression from cargo-fuzz `git_codec`: 8-byte base with forged huge
        // target_size varint must fail cleanly instead of OOMing.
        let base = b"ethor \x04\x01";
        let delta = [0x08, 0xd4, 0xd4, 0xd4, 0xcf, 0x09, 0x00, 0xd4, 0xd4];
        assert!(apply_delta(base, &delta).is_err());

        // Packfile declaring an entry larger than MAX_OBJECT_SIZE must fail
        // cleanly without allocating.
        let mut pack = Vec::new();
        pack.extend_from_slice(b"PACK");
        pack.extend_from_slice(&2u32.to_be_bytes());
        pack.extend_from_slice(&1u32.to_be_bytes());
        // Type 3 (blob), declared size = 1 << 40.
        pack.extend_from_slice(&[0xb0, 0x80, 0x80, 0x80, 0x80, 0x80, 0x02]);
        pack.extend_from_slice(&miniz_oxide::deflate::compress_to_vec_zlib(b"x", 6));
        let checksum = Sha1::digest(&pack);
        pack.extend_from_slice(checksum.as_slice());
        assert!(read(&pack).is_err());
    }
}
