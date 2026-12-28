use fori_core::{Error, FileDigest, HashKind, Id, Result};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

pub struct Index<H: HashKind> {
    pub(super) path: PathBuf,
    pub(super) freshened: AtomicBool,
    pub(super) checksum: Id<H>,
    pub(super) opened: std::sync::OnceLock<(std::fs::File, u64)>,
    bytes: Vec<u8>,
    first: usize,
    stride: usize,
    offsets: Option<usize>,
    pub(super) count: usize,
    reverse: std::sync::OnceLock<Vec<(u64, usize)>>,
}
fn invalid() -> Error {
    Error::corrupt("bad pack index")
}
fn word(data: &[u8], at: usize) -> Result<u32> {
    let (bytes, _) = data.get(at..).and_then(|s| s.split_first_chunk()).ok_or_else(invalid)?;
    Ok(u32::from_be_bytes(*bytes))
}
impl<H: HashKind> Index<H> {
    pub fn count(&self) -> usize {
        self.count
    }
    pub fn checksum(&self) -> Id<H> {
        self.checksum
    }
    pub fn verify_checksum(&self) -> Result<()> {
        let (body, trailer) = self.bytes.split_at(self.bytes.len() - H::LEN);
        let mut digest = H::File::default();
        digest.update(body);
        if digest.finish().as_bytes() != trailer {
            return Err(invalid());
        }
        Ok(())
    }
    /// `path` names the pack, not its index.
    pub fn parse(path: PathBuf, bytes: Vec<u8>) -> Result<Self> {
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
        // Like Git load_idx, validate layout here. Full file digests belong to verify-pack.
        let pad = if v2 { 0 } else { 4 };
        let index = Self {
            path,
            freshened: AtomicBool::new(false),
            opened: Default::default(),
            reverse: Default::default(),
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
    pub fn id(&self, i: usize) -> Result<Id<H>> {
        Id::from_bytes(self.name(i)?).ok_or_else(invalid)
    }
    fn name(&self, i: usize) -> Result<&[u8]> {
        if i >= self.count {
            return Err(invalid());
        }
        let at = self.first + i * self.stride;
        self.bytes.get(at..at + H::LEN).ok_or_else(invalid)
    }
    pub(super) fn lower_bound(&self, id: &Id<H>) -> Result<usize> {
        let bucket = usize::from(*id.as_bytes().first().ok_or_else(invalid)?);
        let at = if self.offsets.is_some() { 8 } else { 0 } + 4 * bucket;
        let mut lo = if bucket == 0 { 0 } else { word(&self.bytes, at - 4)? as usize };
        let mut hi = word(&self.bytes, at)? as usize;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.name(mid)? < id.as_bytes() {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        Ok(lo)
    }
    pub fn find(&self, id: &Id<H>) -> Result<Option<u64>> {
        let i = self.lower_bound(id)?;
        if i == self.count || self.name(i)? != id.as_bytes() {
            return Ok(None);
        }
        Ok(Some(self.offset(i)?))
    }
    pub fn reverse(&self) -> Result<&[(u64, usize)]> {
        if let Some(order) = self.reverse.get() {
            return Ok(order);
        }
        let path = self.path.with_extension("rev");
        let mut order = Vec::with_capacity(self.count);
        match std::fs::read(&path) {
            Ok(data) => {
                let end = 12 + self.count * 4;
                if data.len() != end + 2 * H::LEN
                    || !data.starts_with(b"RIDX")
                    || word(&data, 4)? != 1
                    || word(&data, 8)? != if H::LEN == 20 { 1 } else { 2 }
                    || data.get(end..end + H::LEN) != Some(self.checksum.as_bytes())
                {
                    return Err(invalid());
                }
                for i in 0..self.count {
                    let row = word(&data, 12 + 4 * i)? as usize;
                    order.push((self.offset(row)?, row));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                for i in 0..self.count {
                    order.push((self.offset(i)?, i));
                }
                order.sort_unstable();
            }
            Err(e) => return Err(Error::io("read", path, e)),
        }
        if !order.is_sorted_by(|a, b| a.0 < b.0) {
            return Err(invalid());
        }
        Ok(self.reverse.get_or_init(|| order))
    }
    pub fn crc(&self, row: usize) -> Result<Option<u32>> {
        if row >= self.count {
            return Err(invalid());
        }
        self.offsets.map(|table| word(&self.bytes, table - 4 * (self.count - row))).transpose()
    }
    pub(super) fn offset(&self, i: usize) -> Result<u64> {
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
