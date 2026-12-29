mod write;
use super::{
    index::Index,
    table::{Fanout, Table},
};
use fori_core::{Error, HashKind, Id, Result};
use std::{ops::Range, os::unix::ffi::OsStrExt, path::Path};

pub(super) struct MultiIndex {
    data: Table,
    packs: Vec<Option<usize>>,
    names: Range<usize>,
    offsets: Range<usize>,
    large: Range<usize>,
    count: usize,
    fan: Fanout,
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
#[derive(Default)]
struct Chunks {
    names: Option<Range<usize>>,
    offsets: Option<Range<usize>>,
    large: Range<usize>,
    pack_names: Option<Range<usize>>,
    fanout: Option<Range<usize>>,
}
impl Chunks {
    fn parse(data: &[u8], end: usize, count: usize) -> Result<Self> {
        let mut chunks = Self::default();
        for i in 0..count {
            let at = 12 + i * 12;
            let start = usize::try_from(wide(data, at + 4)?).map_err(|_| invalid())?;
            let stop = usize::try_from(wide(data, at + 16)?).map_err(|_| invalid())?;
            if start < 24 + 12 * count || stop > end || start > stop {
                return Err(invalid());
            }
            let span = start..stop;
            match &bytes(data, at)? {
                b"PNAM" => chunks.pack_names = Some(span),
                b"OIDL" => chunks.names = Some(span),
                b"OOFF" => chunks.offsets = Some(span),
                b"LOFF" => chunks.large = span,
                b"OIDF" => chunks.fanout = Some(span),
                _ => (),
            }
        }
        Ok(chunks)
    }
}
impl MultiIndex {
    #[cfg(test)]
    pub(super) fn bytes_read(&self) -> usize {
        self.data.bytes_read()
    }
    pub(super) fn load<H: HashKind>(dir: &Path, indexes: &[Index<H>]) -> Result<Option<Self>> {
        let Some(data) = Table::open(&dir.join("multi-pack-index"))? else { return Ok(None) };
        let header = data.read::<12>(0)?;
        let [a, b, c, d, version, hash, chunks, bases] = bytes(&header, 0)?;
        if [a, b, c, d] != *b"MIDX"
            || !matches!(version, 1 | 2)
            || hash != if H::LEN == 20 { 1 } else { 2 }
            || bases != 0
        {
            return Err(invalid());
        }
        let end = data.len().checked_sub(H::LEN).ok_or_else(invalid)?;
        let count_packs = word(&header, 8)?;
        let n = usize::from(chunks);
        let chunks = data.with(0..24 + 12 * n, |toc| Chunks::parse(toc, end, n))?;
        let fanout = chunks.fanout.ok_or_else(invalid)?;
        if fanout.len() != 1024 {
            return Err(invalid());
        }
        let fan = Fanout::parse(&data.read::<1024>(fanout.start)?)?;
        let count = fan.count();
        let names = chunks.names.ok_or_else(invalid)?;
        let offsets = chunks.offsets.ok_or_else(invalid)?;
        let large = chunks.large;
        if count.checked_mul(H::LEN) != Some(names.len())
            || count.checked_mul(8) != Some(offsets.len())
            || large.len() % 8 != 0
        {
            return Err(invalid());
        }
        let packs = data.with(chunks.pack_names.ok_or_else(invalid)?, |raw| {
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
            Ok(packs)
        })?;
        Ok(Some(Self { data, packs, names, offsets, large, count, fan }))
    }
    pub(super) fn bulk(&self) -> Result<()> {
        self.data.all().map(|_| ())
    }
    pub(super) fn find<H: HashKind>(&self, id: &Id<H>) -> Result<Option<(usize, u64)>> {
        let (row, matched) = self.fan.search(&self.data, id.as_bytes(), self.names.start, H::LEN)?;
        if !matched {
            return Ok(None);
        }
        let pair = self.data.read::<8>(self.offsets.start + row * 8)?;
        let Some(pack) = *self.packs.get(word(&pair, 0)?).ok_or_else(invalid)? else { return Ok(None) };
        let off = word(&pair, 4)?;
        let offset = if !self.large.is_empty() && off >= 0x8000_0000 {
            let slot = off & 0x7fff_ffff;
            if slot >= self.large.len() / 8 {
                return Err(invalid());
            }
            u64::from_be_bytes(self.data.read(self.large.start + slot * 8)?)
        } else {
            off as u64
        };
        Ok(Some((pack, offset)))
    }
}
