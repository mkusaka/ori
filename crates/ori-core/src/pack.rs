//! Memory-mapped PACK/IDX readers with a single sorted object lookup table.

use std::fs;
use std::io::{self, Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use flate2::{Decompress, FlushDecompress, Status};

use crate::ObjectId;
use crate::Result;
use crate::hash::HashKind;
use crate::mapped_file::MappedFile;
use crate::object::{GitObject, MAX_OBJECT_SIZE, ObjectKind, read_zlib_stream_limited};
use crate::packfile::index::PackIndex;
use crate::packfile::midx::MultiPackIndex;
use crate::repo::Repository;

pub use crate::object::ObjectInfo;

type PackEntryHeader = (u8, u64, usize, Option<usize>, Option<Vec<u8>>);

#[derive(Clone, Debug)]
struct PackLocation {
    oid: ObjectId,
    pack: PathBuf,
    offset: usize,
}

pub(crate) struct PackIndexLookup {
    records: Vec<PackLocation>,
    index_maps: Vec<Arc<MappedFile>>,
    midx_map: Option<Arc<MappedFile>>,
    midx: Option<MultiPackIndex>,
    pack_dir: PathBuf,
}

impl PackIndexLookup {
    pub(crate) fn load(objects_dir: &Path, hash: HashKind) -> Result<Self> {
        let pack_dir = objects_dir.join("pack");
        let mut paths = if pack_dir.is_dir() {
            fs::read_dir(&pack_dir)
                .map_err(|error| error.to_string())?
                .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("idx"))
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        paths.sort();
        let mut records = Vec::new();
        let mut index_maps = Vec::with_capacity(paths.len());
        for path in paths {
            let mapped = Arc::new(MappedFile::open(&path)?);
            let parsed = PackIndex::parse_for_lookup(mapped.bytes(), hash)?;
            let pack = path.with_extension("pack");
            for entry in parsed.entries() {
                records.push(PackLocation {
                    oid: entry.oid,
                    pack: pack.clone(),
                    offset: usize::try_from(entry.offset).map_err(|_| "pack offset overflow")?,
                });
            }
            index_maps.push(mapped);
        }
        records.sort_by_key(|entry| entry.oid);
        records.dedup_by(|right, left| right.oid == left.oid);

        let midx_path = pack_dir.join("multi-pack-index");
        let midx_map = MappedFile::open(&midx_path).ok().map(Arc::new);
        let midx = midx_map
            .as_ref()
            .and_then(|mapped| MultiPackIndex::parse(mapped.bytes(), hash).ok());
        Ok(Self {
            records,
            index_maps,
            midx_map,
            midx,
            pack_dir,
        })
    }

    pub(crate) fn locate(&self, oid: &ObjectId) -> Option<(PathBuf, usize)> {
        if let Some(midx) = &self.midx
            && let Some(location) = midx.lookup(oid)
        {
            let name = std::str::from_utf8(&location.pack_name).ok()?;
            let path = self.pack_dir.join(name).with_extension("pack");
            if path.is_file() {
                return Some((path, usize::try_from(location.offset).ok()?));
            }
        }
        self.records
            .binary_search_by_key(oid, |entry| entry.oid)
            .ok()
            .map(|index| {
                let location = &self.records[index];
                (location.pack.clone(), location.offset)
            })
    }

    pub(crate) fn object_ids(&self) -> impl Iterator<Item = ObjectId> + '_ {
        self.records.iter().map(|entry| entry.oid)
    }

    #[allow(dead_code)]
    fn mapped_index_count(&self) -> usize {
        self.index_maps.len() + usize::from(self.midx_map.is_some())
    }
}

pub fn find_packed(repo: &Repository, oid: &ObjectId, depth: usize) -> Result<Option<GitObject>> {
    find_packed_in_dir(repo, &repo.objects_dir(), oid, depth)
}

pub(crate) fn find_packed_in_dir(
    repo: &Repository,
    objects_dir: &Path,
    oid: &ObjectId,
    depth: usize,
) -> Result<Option<GitObject>> {
    find_packed_in_dir_with_cache(repo, objects_dir, oid, depth, false)
}

pub(crate) fn find_packed_in_dir_with_cache(
    repo: &Repository,
    objects_dir: &Path,
    oid: &ObjectId,
    depth: usize,
    is_delta_base: bool,
) -> Result<Option<GitObject>> {
    let location = if repo.is_primary_objects_dir(objects_dir)? {
        repo.cached_pack_lookup()?.locate(oid)
    } else {
        PackIndexLookup::load(objects_dir, repo.hash)?.locate(oid)
    };
    let Some((path, offset)) = location else {
        return Ok(None);
    };
    let verified = repo.is_pack_object_verified(&path, offset);
    let object = unpack_at_file(&path, offset, repo, depth + 1, is_delta_base)?;
    if !verified {
        if object.oid(repo.hash) != *oid {
            return Err(format!("pack object ID does not match index: {}", path.display()).into());
        }
        repo.mark_pack_object_verified(&path, offset);
    }
    Ok(Some(object))
}

pub(crate) fn object_info_at(
    repo: &Repository,
    path: &Path,
    offset: usize,
    depth: usize,
) -> Result<ObjectInfo> {
    if depth > 128 {
        return Err("pack delta depth limit exceeded".into());
    }
    if let Some(info) = repo.cached_pack_info(path, offset) {
        return Ok(info);
    }
    let bytes = repo.cached_pack_data(path)?;
    verify_pack_header(bytes.bytes())?;
    let (object_type, packed_size, body_start, base_offset, base_oid) =
        parse_pack_header(bytes.bytes(), offset, repo.hash)?;
    let pack_bytes = bytes.bytes();
    let stream = pack_bytes
        .get(body_start..)
        .ok_or("truncated pack object")?;
    if (1..=4).contains(&object_type) {
        let info = ObjectInfo {
            kind: pack_kind(object_type)?,
            size: usize::try_from(packed_size).map_err(|_| "pack object size overflow")?,
        };
        repo.cache_pack_info(path, offset, info);
        return Ok(info);
    }
    let result_size = delta_result_size(stream)?;
    let base_info = if let Some(base_offset) = base_offset {
        object_info_at(repo, path, base_offset, depth + 1)?
    } else {
        let oid = ObjectId::from_bytes(repo.hash, &base_oid.ok_or("missing REF_DELTA base")?)?;
        repo.object_info_depth(&oid, depth + 1)?
    };
    let info = ObjectInfo {
        kind: base_info.kind,
        size: result_size,
    };
    repo.cache_pack_info(path, offset, info);
    Ok(info)
}

fn verify_pack_header(bytes: &[u8]) -> Result<()> {
    let header = bytes.get(..12).ok_or("truncated pack header")?;
    if &header[..4] != b"PACK" {
        return Err("invalid pack signature".into());
    }
    let version = u32::from_be_bytes(
        header[4..8]
            .try_into()
            .map_err(|_| "truncated pack header")?,
    );
    if version != 2 && version != 3 {
        return Err("unsupported pack version".into());
    }
    Ok(())
}

fn parse_pack_header(pack: &[u8], offset: usize, hash: HashKind) -> Result<PackEntryHeader> {
    if offset < 12 || offset >= pack.len() {
        return Err("bad pack object offset".into());
    }
    let mut cursor = Cursor::new(pack.get(offset..).ok_or("bad pack object offset")?);
    let mut byte = next_file(&mut cursor)?;
    let object_type = (byte >> 4) & 7;
    let mut size = u64::from(byte & 0x0f);
    let mut shift = 4;
    while byte & 0x80 != 0 {
        byte = next_file(&mut cursor)?;
        if shift > 56 {
            return Err("pack object size overflow".into());
        }
        size |= u64::from(byte & 0x7f) << shift;
        shift += 7;
    }
    if size > MAX_OBJECT_SIZE as u64 {
        return Err("pack object exceeds safety limit".into());
    }
    let mut base_offset = None;
    let mut base_oid = None;
    if object_type == 6 {
        byte = next_file(&mut cursor)?;
        let mut distance = u64::from(byte & 0x7f);
        while byte & 0x80 != 0 {
            byte = next_file(&mut cursor)?;
            distance = distance
                .checked_add(1)
                .and_then(|value| value.checked_shl(7))
                .and_then(|value| value.checked_add(u64::from(byte & 0x7f)))
                .ok_or("bad delta offset")?;
        }
        let base = (offset as u64)
            .checked_sub(distance)
            .ok_or("invalid OFS_DELTA base")?;
        base_offset = Some(usize::try_from(base).map_err(|_| "pack offset overflow")?);
    } else if object_type == 7 {
        let mut oid = vec![0; hash.size()];
        cursor
            .read_exact(&mut oid)
            .map_err(|_| "truncated REF_DELTA base")?;
        base_oid = Some(oid);
    }
    let body_start = offset
        .checked_add(usize::try_from(cursor.position()).map_err(|_| "pack offset overflow")?)
        .ok_or("pack offset overflow")?;
    Ok((object_type, size, body_start, base_offset, base_oid))
}

fn pack_kind(object_type: u8) -> Result<ObjectKind> {
    match object_type {
        1 => Ok(ObjectKind::Commit),
        2 => Ok(ObjectKind::Tree),
        3 => Ok(ObjectKind::Blob),
        4 => Ok(ObjectKind::Tag),
        _ => Err(format!("unsupported packed object type {object_type}").into()),
    }
}

fn next_file(reader: &mut impl Read) -> Result<u8> {
    let mut byte = [0];
    reader
        .read_exact(&mut byte)
        .map_err(|_| "truncated pack object")?;
    Ok(byte[0])
}

fn unpack_at_file(
    path: &Path,
    offset: usize,
    repo: &Repository,
    depth: usize,
    is_delta_base: bool,
) -> Result<GitObject> {
    if depth > 128 {
        return Err("pack delta depth limit exceeded".into());
    }
    if let Some(object) = repo.cached_pack_object(path, offset) {
        return Ok(object);
    }
    let pack = repo.cached_pack_data(path)?;
    let bytes = pack.bytes();
    verify_pack_header(bytes)?;
    let (object_type, size, body_start, base_offset, base_oid) =
        parse_pack_header(bytes, offset, repo.hash)?;
    let stream = bytes.get(body_start..).ok_or("truncated pack object")?;
    let decoded = read_zlib_stream_limited(Cursor::new(stream))?;
    if decoded.len() as u64 != size {
        return Err("incorrect pack object uncompressed size".into());
    }
    let object = match object_type {
        1..=4 => GitObject {
            kind: pack_kind(object_type)?,
            data: decoded,
        },
        6 | 7 => {
            let base = if let Some(base_offset) = base_offset {
                unpack_at_file(path, base_offset, repo, depth + 1, true)?
            } else {
                repo.read_delta_base_depth(
                    &ObjectId::from_bytes(repo.hash, &base_oid.ok_or("missing REF_DELTA base")?)?,
                    depth + 1,
                )?
            };
            let content = apply_delta(&base.data, &decoded)?;
            GitObject {
                kind: base.kind,
                data: content,
            }
        }
        _ => return Err(format!("unsupported packed object type {object_type}").into()),
    };
    if is_delta_base {
        repo.cache_pack_object(path, offset, &object);
    }
    Ok(object)
}

fn delta_result_size(compressed: &[u8]) -> Result<usize> {
    let mut decoder = ZlibPrefixReader::new(compressed);
    let _source_size = read_stream_varint(&mut decoder)?;
    let result_size = read_stream_varint(&mut decoder)?;
    if result_size > MAX_OBJECT_SIZE {
        return Err("pack delta result exceeds safety limit".into());
    }
    Ok(result_size)
}

struct ZlibPrefixReader<'a> {
    decoder: Decompress,
    compressed: &'a [u8],
    input_position: usize,
}

impl<'a> ZlibPrefixReader<'a> {
    fn new(compressed: &'a [u8]) -> Self {
        Self {
            decoder: Decompress::new(true),
            compressed,
            input_position: 0,
        }
    }
}

impl Read for ZlibPrefixReader<'_> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        loop {
            let before_in = self.decoder.total_in();
            let before_out = self.decoder.total_out();
            let status = self
                .decoder
                .decompress(
                    &self.compressed[self.input_position..],
                    &mut output[..1],
                    FlushDecompress::None,
                )
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            let consumed =
                usize::try_from(self.decoder.total_in() - before_in).map_err(io::Error::other)?;
            self.input_position += consumed;
            if self.decoder.total_out() != before_out {
                return Ok(1);
            }
            if status == Status::StreamEnd || consumed == 0 {
                return Ok(0);
            }
        }
    }
}

fn read_stream_varint(reader: &mut impl Read) -> Result<usize> {
    let mut value = 0usize;
    let mut shift = 0;
    loop {
        let byte = next_file(reader)?;
        if shift >= usize::BITS {
            return Err("invalid delta varint".into());
        }
        value |= ((byte & 0x7f) as usize)
            .checked_shl(shift)
            .ok_or("delta varint overflow")?;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
        shift += 7;
    }
}

fn next(delta: &[u8], pos: &mut usize) -> Result<u8> {
    let byte = *delta.get(*pos).ok_or("truncated pack delta")?;
    *pos += 1;
    Ok(byte)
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
    use std::io::Write;
    #[test]
    fn literal_delta() {
        // Base "abc" -> Result "abcx" using a three-byte copy and one literal.
        let d = [3, 4, 0x90, 3, 1, b'x'];
        assert_eq!(apply_delta(b"abc", &d).unwrap(), b"abcx");
    }
    #[test]
    fn delta_result_size_only_inflates_the_header() {
        use flate2::Compression;
        use flate2::write::ZlibEncoder;

        let mut delta = vec![3, 4];
        delta.resize(1_000_002, 0xff);
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&delta).unwrap();
        let compressed = encoder.finish().unwrap();

        let mut reader = ZlibPrefixReader::new(&compressed);
        assert_eq!(read_stream_varint(&mut reader).unwrap(), 3);
        assert_eq!(read_stream_varint(&mut reader).unwrap(), 4);
        assert_eq!(reader.decoder.total_out(), 2);
        assert_eq!(delta_result_size(&compressed).unwrap(), 4);
    }

    #[test]
    fn idx_header_rejection() {
        assert!(PackIndex::parse(b"garbage", HashKind::Sha1).is_err());
    }
}
