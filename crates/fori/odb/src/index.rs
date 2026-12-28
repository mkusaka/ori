use fori_core::{Error, FileDigest, HashKind, Id, Result};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

pub(super) struct Index<H: HashKind> {
    pub path: PathBuf,
    pub freshened: AtomicBool,
    pub checksum: Id<H>,
    bytes: Vec<u8>,
    first: usize,
    stride: usize,
    offsets: Option<usize>,
    pub count: usize,
}
fn invalid() -> Error {
    Error::corrupt("bad pack index")
}
fn word(data: &[u8], at: usize) -> Result<u32> {
    let (bytes, _) = data.get(at..).and_then(|s| s.split_first_chunk()).ok_or_else(invalid)?;
    Ok(u32::from_be_bytes(*bytes))
}
impl<H: HashKind> Index<H> {
    pub(super) fn parse(path: PathBuf, bytes: Vec<u8>) -> Result<Self> {
        let v2 = bytes.starts_with(b"\xfftOc");
        if v2 && word(&bytes, 4)? != 2 {
            return Err(Error::unsupported("pack index version"));
        }
        let fan = if v2 { 8 } else { 0 };
        let start = fan + 1024;
        let count = word(&bytes, start - 4)? as usize;
        let end = bytes.len().checked_sub(2 * H::LEN).ok_or_else(invalid)?;
        let tables = count
            .checked_mul(H::LEN + if v2 { 8 } else { 4 })
            .and_then(|n| n.checked_add(start))
            .ok_or_else(invalid)?;
        let extra = end.checked_sub(tables).ok_or_else(invalid)?;
        if (!v2 && extra != 0) || extra % 8 != 0 || extra / 8 > count {
            return Err(invalid());
        }
        let checksum = Id::from_bytes(bytes.get(end..end + H::LEN).ok_or_else(invalid)?).ok_or_else(invalid)?;
        let (body, trailer) = bytes.split_at(end + H::LEN);
        let mut digest = H::File::default();
        digest.update(body);
        if digest.finish().as_bytes() != trailer {
            return Err(invalid());
        }
        let pad = if v2 { 0 } else { 4 };
        let index = Self {
            path,
            freshened: AtomicBool::new(false),
            checksum,
            bytes,
            first: start + pad,
            stride: H::LEN + pad,
            offsets: v2.then_some(start + count * (H::LEN + 4)),
            count,
        };
        let mut previous = 0;
        for bucket in 0..256 {
            let next = word(&index.bytes, fan + 4 * bucket)? as usize;
            if next < previous || next > count {
                return Err(invalid());
            }
            previous = next;
        }
        Ok(index)
    }
    pub(super) fn id(&self, i: usize) -> Result<Id<H>> {
        if i >= self.count {
            return Err(invalid());
        }
        let at = self.first + i * self.stride;
        Id::from_bytes(self.bytes.get(at..at + H::LEN).ok_or_else(invalid)?).ok_or_else(invalid)
    }
    pub(super) fn lower_bound(&self, id: &Id<H>) -> Result<usize> {
        let (mut lo, mut hi) = (0, self.count);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.id(mid)? < *id {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        Ok(lo)
    }
    pub(super) fn find(&self, id: &Id<H>) -> Result<Option<u64>> {
        let i = self.lower_bound(id)?;
        if i == self.count || self.id(i)? != *id {
            return Ok(None);
        }
        Ok(Some(self.offset(i)?))
    }
    fn offset(&self, i: usize) -> Result<u64> {
        if i >= self.count {
            return Err(invalid());
        }
        let Some(table) = self.offsets else {
            return Ok(u64::from(word(&self.bytes, self.first - 4 + i * self.stride)?));
        };
        let off = word(&self.bytes, table + i * 4)?;
        if off < 0x8000_0000 {
            return Ok(off.into());
        }
        let slot = (off & 0x7fff_ffff) as usize;
        let start = table + 4 * self.count;
        let len = self.bytes.len() - 2 * H::LEN - start;
        if slot >= len / 8 {
            return Err(invalid());
        }
        let (bytes, _) = self.bytes.get(start + slot * 8..).and_then(|s| s.split_first_chunk()).ok_or_else(invalid)?;
        Ok(u64::from_be_bytes(*bytes))
    }
}
