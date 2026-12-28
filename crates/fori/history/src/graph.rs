//! Immutable graph layers. Parent indices are global, chunk offsets local.
use std::fs;
use std::ops::Range;
use std::path::Path;

use fori_core::{FileDigest, Format, HashKind, Id};

mod bloom;
pub use bloom::Filter;

const NONE: u32 = 0x7000_0000;
const HIGH: u32 = 1 << 31;

fn word(bytes: &[u8], index: usize) -> Option<u32> {
    Some(u32::from_be_bytes(*bytes.get(index.checked_mul(4)?..)?.first_chunk()?))
}

fn wide(bytes: &[u8], index: usize) -> Option<u64> {
    Some(u64::from_be_bytes(*bytes.get(index.checked_mul(8)?..)?.first_chunk()?))
}

fn record(bytes: &[u8], index: usize, width: usize) -> Option<&[u8]> {
    bytes.get(index.checked_mul(width)?..)?.get(..width)
}

#[derive(Default)]
struct Chunks {
    fanout: Range<usize>,
    ids: Range<usize>,
    data: Range<usize>,
    extra: Range<usize>,
    dates: Range<usize>,
    overflow: Range<usize>,
    index: Range<usize>,
    filters: Range<usize>,
    base: Range<usize>,
}

impl Chunks {
    fn parse(bytes: &[u8], count: u8) -> Option<Self> {
        let mut out = Self::default();
        let table_len = 12 * (usize::from(count) + 1);
        let table = bytes.get(8..)?.get(..table_len)?;
        let mut from = 8 + table_len;
        for entry in table.as_chunks::<12>().0 {
            let offset = usize::try_from(wide(entry.get(4..)?, 0)?).ok()?;
            if offset < from || offset > bytes.len() {
                return None;
            }
            from = offset;
        }
        if from != bytes.len() || table.last_chunk::<12>()?.get(..4)? != [0; 4] {
            return None;
        }
        for pair in table.windows(24).step_by(12) {
            let field = match pair.get(..4)? {
                b"OIDF" => &mut out.fanout,
                b"OIDL" => &mut out.ids,
                b"CDAT" => &mut out.data,
                b"EDGE" => &mut out.extra,
                b"GDA2" => &mut out.dates,
                b"GDO2" => &mut out.overflow,
                b"BIDX" => &mut out.index,
                b"BDAT" => &mut out.filters,
                b"BASE" => &mut out.base,
                b"\0\0\0\0" => return None,
                _ => continue,
            };
            if field.start != 0 {
                return None;
            }
            *field =
                usize::try_from(wide(pair.get(4..)?, 0)?).ok()?..usize::try_from(wide(pair.get(16..)?, 0)?).ok()?;
        }
        Some(out)
    }
}

struct Layer<H: HashKind> {
    bytes: Vec<u8>,
    chunks: Chunks,
    checksum: Id<H>,
    start: usize,
    end: usize,
}

pub(crate) struct Entry<'a, H: HashKind> {
    pub tree: Id<H>,
    pub time: u64,
    pub generation: u64,
    pub filter: Option<Filter<'a>>,
    first: u32,
    second: u32,
    extra: &'a [u8],
}

impl<H: HashKind> Entry<'_, H> {
    fn parents(&self) -> impl Iterator<Item = usize> + '_ {
        let direct = [self.first, self.second].into_iter().filter(|&p| p < NONE);
        let mut done = false;
        let extra = self.extra.as_chunks::<4>().0.iter().map_while(move |b| {
            if done {
                return None;
            }
            let edge = word(b, 0)?;
            done = edge & HIGH != 0;
            Some(edge & !HIGH)
        });
        direct.chain(extra).map(|p| p as usize)
    }
}

impl<H: HashKind> Layer<H> {
    fn parse(bytes: Vec<u8>, bases: &[Self]) -> Option<Self> {
        let (body, trailer) = bytes.split_at_checked(bytes.len().checked_sub(H::LEN)?)?;
        let [b'C', b'G', b'P', b'H', 1, hash, count, depth] = *body.first_chunk()? else { return None };
        let expected = match H::FORMAT {
            Format::Sha1 => 1,
            Format::Sha256 => 2,
        };
        if hash != expected || usize::from(depth) != bases.len() {
            return None;
        }
        let chunks = Chunks::parse(body, count)?;
        let checksum = Id::from_bytes(trailer)?;
        let base_ids = body.get(chunks.base.clone())?;
        if base_ids.len() != bases.len().checked_mul(H::LEN)?
            || bases.iter().zip(base_ids.chunks_exact(H::LEN)).any(|(layer, id)| layer.checksum.as_bytes() != id)
        {
            return None;
        }
        let fanout = body.get(chunks.fanout.clone())?;
        let n = word(fanout, 255)? as usize;
        if fanout.len() != 1024
            || n == 0
            || chunks.ids.len() != n.checked_mul(H::LEN)?
            || chunks.data.len() != n.checked_mul(H::LEN + 16)?
            || (!chunks.dates.is_empty() && chunks.dates.len() != n.checked_mul(4)?)
        {
            return None;
        }
        let start = bases.last().map_or(0, |b| b.end);
        let end = start.checked_add(n)?;
        if end > NONE as usize {
            return None;
        }
        let layer = Self { bytes, chunks, checksum, start, end };
        layer.validate()?;
        Some(layer)
    }

    fn chunk(&self, range: &Range<usize>) -> Option<&[u8]> {
        self.bytes.get(range.clone())
    }

    fn validate(&self) -> Option<()> {
        let fanout = self.chunk(&self.chunks.fanout)?;
        let mut previous = None;
        let mut cursor = 0;
        let mut extra_cursor = 0usize;
        for bucket in 0..256 {
            let end = word(fanout, bucket)? as usize;
            if end < cursor || end > self.end.checked_sub(self.start)? {
                return None;
            }
            for i in cursor..end {
                let id = self.id(i)?;
                if usize::from(*id.first()?) != bucket || previous.is_some_and(|p| p >= id) {
                    return None;
                }
                previous = Some(id);
                let entry = self.entry(i, !self.chunks.dates.is_empty())?;
                if entry.first > NONE
                    || (entry.first == NONE && entry.second != NONE)
                    || (entry.second > NONE && entry.second < HIGH)
                {
                    return None;
                }
                if entry.second >= HIGH {
                    if (entry.second & !HIGH) as usize != extra_cursor {
                        return None;
                    }
                    let last =
                        entry.extra.as_chunks::<4>().0.iter().position(|b| word(b, 0).is_some_and(|w| w >= HIGH))?;
                    extra_cursor = extra_cursor.checked_add(last)?.checked_add(1)?;
                }
                if entry.parents().any(|p| p >= self.end || Some(p) == self.start.checked_add(i)) {
                    return None;
                }
            }
            cursor = end;
        }
        if extra_cursor.checked_mul(4)? != self.chunks.extra.len() {
            return None;
        }
        Some(())
    }

    fn id(&self, local: usize) -> Option<&[u8]> {
        record(self.chunk(&self.chunks.ids)?, local, H::LEN)
    }

    fn locate(&self, id: Id<H>) -> Option<usize> {
        let bucket = usize::from(*id.as_bytes().first()?);
        let fanout = self.chunk(&self.chunks.fanout)?;
        let mut low = if bucket == 0 { 0 } else { word(fanout, bucket - 1)? as usize };
        let mut high = word(fanout, bucket)? as usize;
        while low < high {
            let mid = low.checked_add((high - low) / 2)?;
            match self.id(mid)?.cmp(id.as_bytes()) {
                std::cmp::Ordering::Equal => return Some(mid),
                std::cmp::Ordering::Less => low = mid.checked_add(1)?,
                std::cmp::Ordering::Greater => high = mid,
            }
        }
        None
    }

    fn entry(&self, local: usize, corrected: bool) -> Option<Entry<'_, H>> {
        let c = &self.chunks;
        let data = record(self.chunk(&c.data)?, local, H::LEN + 16)?;
        let (tree, data) = data.split_at_checked(H::LEN)?;
        let time = wide(data, 1)? & ((1u64 << 34) - 1);
        let generation = if corrected {
            let offset = word(self.chunk(&c.dates)?, local)?;
            let delta = if offset >= HIGH {
                wide(self.chunk(&c.overflow)?, (offset & !HIGH) as usize)?
            } else {
                u64::from(offset)
            };
            time.checked_add(delta)?
        } else {
            u64::from(word(data, 2)? >> 2)
        };
        let second = word(data, 1)?;
        let extra = if second >= HIGH {
            self.chunk(&c.extra)?.get(((second & !HIGH) as usize).checked_mul(4)?..)?
        } else {
            &[]
        };
        let filter = Filter::at(self.chunk(&c.index)?, self.chunk(&c.filters)?, local);
        Some(Entry { tree: Id::from_bytes(tree)?, time, generation, filter, first: word(data, 0)?, second, extra })
    }
}

pub struct Graph<H: HashKind> {
    layers: Vec<Layer<H>>,
    corrected: bool,
}

impl<H: HashKind> Graph<H> {
    pub fn parse(bytes: Vec<u8>) -> Option<Self> {
        Self::from_layers(vec![Layer::parse(bytes, &[])?])
    }

    fn from_layers(layers: Vec<Layer<H>>) -> Option<Self> {
        layers.last()?;
        let corrected = layers.iter().all(|l| !l.chunks.dates.is_empty());
        Some(Self { layers, corrected })
    }

    /// A graph is optional. Never expose part of an inconsistent chain.
    pub fn open(objects: &Path) -> Option<Self> {
        let info = objects.join("info");
        let single = info.join("commit-graph");
        if single.exists() {
            return Self::parse(fs::read(single).ok()?);
        }
        let dir = info.join("commit-graphs");
        let chain = dir.join("commit-graph-chain");
        if fs::metadata(&chain).ok()?.len() > 256 * 66 {
            return None;
        }
        let list = fs::read(chain).ok()?;
        let mut layers = Vec::new();
        for line in list.strip_suffix(b"\n").unwrap_or(&list).split(|&b| b == b'\n') {
            let id = Id::<H>::from_hex(line)?;
            let layer = Layer::parse(fs::read(dir.join(format!("graph-{id}.graph"))).ok()?, &layers)?;
            if id != layer.checksum {
                return None;
            }
            layers.push(layer);
        }
        Self::from_layers(layers)
    }

    /// Opening checks the layout and chain identities. Only explicit verification
    /// needs to hash the full contents of every layer.
    pub fn verify_checksums(&self) -> bool {
        self.layers.iter().all(|layer| {
            let Some(len) = layer.bytes.len().checked_sub(H::LEN) else { return false };
            let Some(body) = layer.bytes.get(..len) else { return false };
            let mut digest = H::File::default();
            digest.update(body);
            digest.finish() == layer.checksum
        })
    }

    pub fn layer_count(&self) -> usize {
        self.layers.len()
    }
    pub fn corrected_dates(&self) -> bool {
        self.corrected
    }
    pub fn use_topological_levels(&mut self) {
        self.corrected = false;
    }

    pub(crate) fn find(&self, id: Id<H>) -> Option<Entry<'_, H>> {
        self.layers.iter().rev().find_map(|l| l.entry(l.locate(id)?, self.corrected))
    }

    pub fn filter(&self, id: Id<H>) -> Option<Filter<'_>> {
        self.find(id)?.filter
    }

    pub(crate) fn parents<'a>(&'a self, entry: &'a Entry<'a, H>) -> impl Iterator<Item = Option<Id<H>>> + 'a {
        entry.parents().map(|pos| {
            let layer = self.layers.get(self.layers.partition_point(|l| l.end <= pos))?;
            Id::from_bytes(layer.id(pos.checked_sub(layer.start)?)?)
        })
    }
}
