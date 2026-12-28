use super::index::Index;
use fori_core::{Error, FileDigest, HashKind, Id, Result};
use std::fs;
use std::io;
use std::ops::Range;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

pub(super) struct MultiIndex {
    data: Vec<u8>,
    packs: Vec<Option<usize>>,
    names: Range<usize>,
    offsets: Range<usize>,
    large: Range<usize>,
    count: usize,
}
fn invalid() -> Error {
    Error::corrupt("invalid multi-pack-index")
}
fn bytes<const N: usize>(data: &[u8], pos: usize) -> Result<[u8; N]> {
    data.get(pos..).and_then(|s| s.first_chunk()).copied().ok_or_else(invalid)
}
fn word(data: &[u8], pos: usize) -> Result<usize> {
    Ok(u32::from_be_bytes(bytes(data, pos)?) as usize)
}
fn wide(data: &[u8], pos: usize) -> Result<u64> {
    Ok(u64::from_be_bytes(bytes(data, pos)?))
}
impl MultiIndex {
    pub(super) fn load<H: HashKind>(dir: &Path, indexes: &[Index<H>]) -> Result<Option<Self>> {
        let path = dir.join("multi-pack-index");
        let data = match fs::read(&path) {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(Error::io("read", path, e)),
        };
        let [a, b, c, d, version, hash, chunks, bases] = bytes(&data, 0)?;
        if [a, b, c, d] != *b"MIDX"
            || !matches!(version, 1 | 2)
            || hash != if H::LEN == 20 { 1 } else { 2 }
            || bases != 0
        {
            return Err(invalid());
        }
        let end = data.len().checked_sub(H::LEN).ok_or_else(invalid)?;
        let (body, trailer) = data.split_at(end);
        let mut digest = H::File::default();
        digest.update(body);
        if digest.finish().as_bytes() != trailer {
            return Err(invalid());
        }
        let count_packs = word(body, 8)?;
        let mut names = None;
        let mut offsets = None;
        let mut large = 0..0;
        let mut pack_names = None;
        let mut fanout = None;
        for i in 0..usize::from(chunks) {
            let at = 12 + i * 12;
            let start = usize::try_from(wide(body, at + 4)?).map_err(|_| invalid())?;
            let stop = usize::try_from(wide(body, at + 16)?).map_err(|_| invalid())?;
            if start < 24 + 12 * usize::from(chunks) || stop > body.len() || start > stop {
                return Err(invalid());
            }
            let span = start..stop;
            match &bytes(body, at)? {
                b"PNAM" => pack_names = Some(span),
                b"OIDL" => names = Some(span),
                b"OOFF" => offsets = Some(span),
                b"LOFF" => large = span,
                b"OIDF" => fanout = Some(span),
                _ => (),
            }
        }
        let fan = body.get(fanout.ok_or_else(invalid)?).ok_or_else(invalid)?;
        let count = word(fan, 1020)?;
        let names = names.ok_or_else(invalid)?;
        let offsets = offsets.ok_or_else(invalid)?;
        if count.checked_mul(H::LEN) != Some(names.len())
            || count.checked_mul(8) != Some(offsets.len())
            || large.len() % 8 != 0
        {
            return Err(invalid());
        }
        let raw = body.get(pack_names.ok_or_else(invalid)?).ok_or_else(invalid)?;
        let mut packs = Vec::new();
        for name in raw.split(|b| *b == 0).take(count_packs) {
            if name.is_empty() || name.contains(&b'/') {
                return Err(invalid());
            }
            let pack = dir.join(std::ffi::OsStr::from_bytes(name)).with_extension("pack");
            packs.push(indexes.iter().position(|idx| idx.path == pack));
        }
        if packs.len() != count_packs {
            return Err(invalid());
        }
        Ok(Some(Self { data, packs, names, offsets, large, count }))
    }
    pub(super) fn find<H: HashKind>(&self, id: &Id<H>) -> Result<Option<(usize, u64)>> {
        let names = self.data.get(self.names.clone()).ok_or_else(invalid)?;
        let mut lo = 0;
        let mut hi = self.count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let key = names.get(mid * H::LEN..(mid + 1) * H::LEN).ok_or_else(invalid)?;
            match key.cmp(id.as_bytes()) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    let table = self.data.get(self.offsets.clone()).ok_or_else(invalid)?;
                    let Some(pack) = *self.packs.get(word(table, mid * 8)?).ok_or_else(invalid)? else {
                        return Ok(None);
                    };
                    let off = word(table, mid * 8 + 4)?;
                    let offset = if !self.large.is_empty() && off >= 0x8000_0000 {
                        let pos = (off & 0x7fff_ffff).checked_mul(8).ok_or_else(invalid)?;
                        wide(self.data.get(self.large.clone()).ok_or_else(invalid)?, pos)?
                    } else {
                        off as u64
                    };
                    return Ok(Some((pack, offset)));
                }
            }
        }
        Ok(None)
    }
}
