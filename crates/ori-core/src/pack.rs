//! PACK v2/v3 + IDX v2 reader. Intentionally excludes multi-pack indexes,
//! alternate object stores, promisor downloads, and IDX v1.

use std::fs;

use crate::ObjectId;
use crate::Result;
use crate::hash::HashKind;
use crate::object::{GitObject, MAX_OBJECT_SIZE, ObjectKind, read_zlib_limited};
use crate::repo::Repository;

fn u32be(bytes: &[u8]) -> Result<u32> {
    let x: [u8; 4] = bytes.try_into().map_err(|_| "truncated pack index")?;
    Ok(u32::from_be_bytes(x))
}
fn u64be(bytes: &[u8]) -> Result<u64> {
    let x: [u8; 8] = bytes.try_into().map_err(|_| "truncated pack index")?;
    Ok(u64::from_be_bytes(x))
}

/// Find a full OID in a v2 pack index and obtain its pack-relative offset.
fn find_idx_offset(index: &[u8], oid: &ObjectId, hash: HashKind) -> Result<Option<usize>> {
    if !index.starts_with(b"\xfftOc") {
        return Err("unsupported pack index format (expected IDX v2)".into());
    }
    if u32be(index.get(4..8).ok_or("short idx header")?)? != 2 {
        return Err("unsupported pack index version".into());
    }
    let fanout = index.get(8..8 + 256 * 4).ok_or("truncated idx fanout")?;
    let n = u32be(&fanout[255 * 4..256 * 4])? as usize;
    let nbytes = n.checked_mul(hash.size()).ok_or("idx overflow")?;
    let table_start = 8 + 256 * 4;
    let table = index
        .get(table_start..table_start + nbytes)
        .ok_or("truncated idx oid table")?;
    let mut low = 0;
    let mut high = n;
    while low < high {
        let mid = low + (high - low) / 2;
        match table[mid * hash.size()..(mid + 1) * hash.size()].cmp(oid.as_bytes()) {
            std::cmp::Ordering::Less => low = mid + 1,
            std::cmp::Ordering::Greater => high = mid,
            std::cmp::Ordering::Equal => {
                let offsets_start = table_start + nbytes + n * 4;
                let offsets = index
                    .get(offsets_start..offsets_start + n * 4)
                    .ok_or("truncated idx offsets")?;
                let raw = u32be(&offsets[mid * 4..mid * 4 + 4])?;
                if raw & 0x8000_0000 != 0 {
                    let large_index = (raw & 0x7fff_ffff) as usize;
                    let large_start = offsets_start + n * 4;
                    let i = large_start
                        .checked_add(
                            large_index
                                .checked_mul(8)
                                .ok_or("large idx offset overflow")?,
                        )
                        .ok_or("large idx offset overflow")?;
                    let value = u64be(index.get(i..i + 8).ok_or("truncated idx large offsets")?)?;
                    return Ok(Some(
                        usize::try_from(value).map_err(|_| "pack offset overflow")?,
                    ));
                }
                return Ok(Some(raw as usize));
            }
        }
    }
    Ok(None)
}

pub fn find_packed(repo: &Repository, oid: &ObjectId, depth: usize) -> Result<Option<GitObject>> {
    let dir = repo.objects_dir().join("pack");
    if !dir.is_dir() {
        return Ok(None);
    }
    for entry in fs::read_dir(&dir).map_err(|e| e.to_string())? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.extension().and_then(|s| s.to_str()) != Some("idx") {
            continue;
        }
        let index = fs::read(&path).map_err(|e| e.to_string())?;
        if let Some(offset) = find_idx_offset(&index, oid, repo.hash)? {
            let pack_path = path.with_extension("pack");
            let data = fs::read(&pack_path).map_err(|e| format!("{}: {e}", pack_path.display()))?;
            verify_pack_header(&data)?;
            let object = unpack_at(&data, offset, repo, depth + 1)?;
            if object.oid(repo.hash) != *oid {
                return Err(
                    format!("pack object ID does not match index: {}", path.display()).into(),
                );
            }
            return Ok(Some(object));
        }
    }
    Ok(None)
}

fn verify_pack_header(pack: &[u8]) -> Result<()> {
    if !pack.starts_with(b"PACK") {
        return Err("invalid pack signature".into());
    }
    let v = u32be(pack.get(4..8).ok_or("truncated pack")?)?;
    if v != 2 && v != 3 {
        return Err("unsupported pack version".into());
    }
    let _count = u32be(pack.get(8..12).ok_or("truncated pack header")?)?;
    Ok(())
}

fn next(data: &[u8], pos: &mut usize) -> Result<u8> {
    let b = *data.get(*pos).ok_or("truncated pack object")?;
    *pos += 1;
    Ok(b)
}

fn unpack_at(pack: &[u8], offset: usize, repo: &Repository, depth: usize) -> Result<GitObject> {
    if depth > 128 {
        return Err("pack delta depth limit exceeded".into());
    }
    if offset < 12 || offset >= pack.len() {
        return Err("bad pack object offset".into());
    }
    let mut pos = offset;
    let mut c = next(pack, &mut pos)?;
    let object_type = (c >> 4) & 7;
    let mut size = (c & 0x0f) as u64;
    let mut shift = 4;
    while c & 0x80 != 0 {
        c = next(pack, &mut pos)?;
        if shift > 56 {
            return Err("pack object size overflow".into());
        }
        size |= ((c & 0x7f) as u64) << shift;
        shift += 7;
    }
    if size > MAX_OBJECT_SIZE as u64 {
        return Err("pack object exceeds safety limit".into());
    }
    let mut base_offset = None;
    let mut base_id = None;
    if object_type == 6 {
        let mut c = next(pack, &mut pos)?;
        let mut distance = (c & 0x7f) as u64;
        while c & 0x80 != 0 {
            c = next(pack, &mut pos)?;
            distance = distance
                .checked_add(1)
                .and_then(|x| x.checked_shl(7))
                .and_then(|x| x.checked_add((c & 0x7f) as u64))
                .ok_or("bad delta offset")?;
        }
        let base = (offset as u64)
            .checked_sub(distance)
            .ok_or("invalid OFS_DELTA base")?;
        base_offset = Some(base as usize);
    } else if object_type == 7 {
        let end = pos
            .checked_add(repo.hash.size())
            .ok_or("base object offset overflow")?;
        base_id = Some(
            pack.get(pos..end)
                .ok_or("truncated REF_DELTA base")?
                .to_vec(),
        );
        pos = end;
    }
    let compressed = pack.get(pos..).ok_or("truncated pack zlib data")?;
    let decoded = read_zlib_limited(compressed)?;
    if decoded.len() as u64 != size {
        return Err("incorrect pack object uncompressed size".into());
    }
    match object_type {
        1..=4 => Ok(GitObject {
            kind: match object_type {
                1 => ObjectKind::Commit,
                2 => ObjectKind::Tree,
                3 => ObjectKind::Blob,
                _ => ObjectKind::Tag,
            },
            data: decoded,
        }),
        6 | 7 => {
            let base = if let Some(off) = base_offset {
                unpack_at(pack, off, repo, depth + 1)?
            } else {
                repo.read_object_depth(
                    &ObjectId::from_bytes(repo.hash, &base_id.ok_or("missing REF_DELTA base")?)?,
                    depth + 1,
                )?
            };
            let content = apply_delta(&base.data, &decoded)?;
            Ok(GitObject {
                kind: base.kind,
                data: content,
            })
        }
        _ => Err(format!("unsupported packed object type {object_type}").into()),
    }
}

fn read_varint(delta: &[u8], pos: &mut usize) -> Result<usize> {
    let mut value = 0usize;
    let mut shift = 0;
    loop {
        let c = next(delta, pos)?;
        if shift >= usize::BITS {
            return Err("invalid delta varint".into());
        }
        value |= ((c & 0x7f) as usize)
            .checked_shl(shift)
            .ok_or("delta varint overflow")?;
        if c & 0x80 == 0 {
            return Ok(value);
        }
        shift += 7;
    }
}

fn apply_delta(base: &[u8], delta: &[u8]) -> Result<Vec<u8>> {
    let mut pos = 0;
    let source_size = read_varint(delta, &mut pos)?;
    let result_size = read_varint(delta, &mut pos)?;
    if source_size != base.len() || result_size > MAX_OBJECT_SIZE {
        return Err("pack delta header size mismatch or safety limit".into());
    }
    let mut output = Vec::with_capacity(result_size);
    while pos < delta.len() {
        let opcode = next(delta, &mut pos)?;
        if opcode == 0 {
            return Err("invalid zero opcode in pack delta".into());
        }
        if opcode & 0x80 == 0 {
            let length = opcode as usize;
            let end = pos.checked_add(length).ok_or("delta insert overflow")?;
            output.extend_from_slice(delta.get(pos..end).ok_or("truncated delta insert")?);
            pos = end;
        } else {
            let mut offset = 0usize;
            let mut length = 0usize;
            for i in 0..4 {
                if opcode & (1 << i) != 0 {
                    offset |= (next(delta, &mut pos)? as usize) << (8 * i);
                }
            }
            for i in 0..3 {
                if opcode & (1 << (i + 4)) != 0 {
                    length |= (next(delta, &mut pos)? as usize) << (8 * i);
                }
            }
            if length == 0 {
                length = 0x10000;
            }
            let end = offset.checked_add(length).ok_or("delta copy overflow")?;
            output.extend_from_slice(base.get(offset..end).ok_or("delta copies outside source")?);
        }
        if output.len() > result_size {
            return Err("delta exceeds declared size".into());
        }
    }
    if output.len() != result_size {
        return Err("incorrect delta result length".into());
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn literal_delta() {
        // Base "abc" -> Result "abcx" using a three-byte copy and one literal.
        let d = [3, 4, 0x90, 3, 1, b'x'];
        assert_eq!(apply_delta(b"abc", &d).unwrap(), b"abcx");
    }
    #[test]
    fn idx_header_rejection() {
        assert!(
            find_idx_offset(b"garbage", &ObjectId::null(HashKind::Sha1), HashKind::Sha1).is_err()
        );
    }
}
