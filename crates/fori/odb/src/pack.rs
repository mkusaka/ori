use super::{ObjectStore, delta, index::Index, loose::Decoder};
use fori_core::{Error, HashKind, Id, ObjectKind, Result, hash_object};
use std::collections::{HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{self, BufReader, Read};
use std::os::unix::fs::FileExt;
use std::sync::{Arc, Mutex, RwLock};

pub(super) enum Entry<H: HashKind> {
    Whole(ObjectKind),
    Ofs(u64),
    Ref(Id<H>),
}
fn invalid() -> Error {
    Error::corrupt("bad packed object")
}
fn byte(input: &mut impl Read) -> Result<u8> {
    let mut b = [0];
    input.read_exact(&mut b).map_err(|_| invalid())?;
    Ok(b[0])
}
pub(super) fn header<H: HashKind>(input: &mut impl Read, offset: u64) -> Result<(Entry<H>, u64)> {
    let first = byte(input)?;
    let mut size = u64::from(first & 15);
    let mut shift = 4;
    let mut b = first;
    while b & 128 != 0 {
        b = byte(input)?;
        if shift >= 64 || u64::from(b & 127) > (u64::MAX >> shift) {
            return Err(invalid());
        }
        size |= u64::from(b & 127) << shift;
        shift += 7;
    }
    let entry = match (first >> 4) & 7 {
        1 => Entry::Whole(ObjectKind::Commit),
        2 => Entry::Whole(ObjectKind::Tree),
        3 => Entry::Whole(ObjectKind::Blob),
        4 => Entry::Whole(ObjectKind::Tag),
        6 => {
            let mut b = byte(input)?;
            let mut distance = u64::from(b & 127);
            while b & 128 != 0 {
                b = byte(input)?;
                distance =
                    distance.checked_add(1).and_then(|n| n.checked_mul(128)).ok_or_else(invalid)? | u64::from(b & 127);
            }
            if distance == 0 {
                return Err(invalid());
            }
            Entry::Ofs(offset.checked_sub(distance).filter(|n| *n >= 12).ok_or_else(invalid)?)
        }
        7 => {
            let mut buf = H::Bytes::default();
            input.read_exact(buf.as_mut()).map_err(|_| invalid())?;
            Entry::Ref(Id::from_bytes(buf.as_ref()).ok_or_else(invalid)?)
        }
        _ => return Err(invalid()),
    };
    Ok((entry, size))
}

pub(super) struct Region<'a> {
    pub file: &'a File,
    pub pos: u64,
    pub end: u64,
}
impl Read for Region<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let len = self.end.saturating_sub(self.pos).min(buf.len() as u64) as usize;
        if len == 0 {
            return Ok(0);
        }
        let n = self.file.read_at(&mut buf[..len], self.pos)?;
        self.pos += n as u64;
        Ok(n)
    }
}

pub(super) fn inflate(input: impl Read, size: u64, out: &mut Vec<u8>) -> Result<()> {
    out.clear();
    let mut decoder = Decoder::new(BufReader::new(input)).take(size.saturating_add(1));
    decoder.read_to_end(out).map_err(|_| invalid())?;
    if out.len() as u64 != size {
        return Err(invalid());
    }
    Ok(())
}

struct Base<H: HashKind> {
    pack: Id<H>,
    offset: u64,
    kind: ObjectKind,
    data: Arc<Vec<u8>>,
}
#[derive(Default)]
pub(super) struct Cache<H: HashKind> {
    bytes: usize,
    queue: VecDeque<Base<H>>,
}
impl<H: HashKind> Cache<H> {
    fn insert(&mut self, base: Base<H>, limit: usize) {
        let cost = base.data.capacity().saturating_add(size_of::<Base<H>>());
        if cost > limit {
            return;
        }
        while self.bytes > limit - cost {
            let Some(old) = self.queue.pop_front() else { return };
            self.bytes -= old.data.capacity() + size_of::<Base<H>>();
        }
        self.bytes += cost;
        self.queue.push_back(base);
    }
}

pub(super) struct Snapshot<H: HashKind> {
    indexes: Vec<Index<H>>,
    multi: Vec<super::midx::MultiIndex>,
}
impl<H: HashKind> Snapshot<H> {
    pub(super) fn iter(&self) -> std::slice::Iter<'_, Index<H>> {
        self.indexes.iter()
    }
    fn preferred(&self, id: &Id<H>) -> Result<Option<(usize, u64)>> {
        for m in &self.multi {
            if let Some(hit) = m.find(id)? {
                return Ok(Some(hit));
            }
        }
        Ok(None)
    }
}
type Catalog<H> = Arc<Snapshot<H>>;
#[derive(Default)]
pub(super) struct Packs<H: HashKind> {
    catalog: RwLock<Option<Catalog<H>>>,
    cache: Mutex<Cache<H>>,
}
impl<H: HashKind> ObjectStore<H> {
    pub(super) fn indexes(&self, refresh: bool) -> Result<Catalog<H>> {
        if !refresh && let Some(current) = self.packs.catalog.read().map_err(|_| invalid())?.as_ref() {
            return Ok(current.clone());
        }
        let mut indexes = Vec::new();
        let mut multi = Vec::new();
        for dir in self.dirs() {
            let path = dir.join("pack");
            let entries = match fs::read_dir(&path) {
                Ok(e) => e,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(Error::io("list", path, e)),
            };
            for entry in entries {
                let idx = entry.map_err(|e| Error::io("list", &path, e))?.path();
                if idx.extension().is_none_or(|ext| ext != "idx") {
                    continue;
                }
                let pack = idx.with_extension("pack");
                if !pack.is_file() {
                    continue;
                }
                match fs::read(&idx) {
                    Ok(bytes) => indexes.push(Index::parse(pack, bytes)?),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(Error::io("read", idx, e)),
                }
            }
            if let Some(m) = super::midx::MultiIndex::load(&path, &indexes)? {
                multi.push(m);
            }
        }
        let catalog = Arc::new(Snapshot { indexes, multi });
        *self.packs.catalog.write().map_err(|_| invalid())? = Some(catalog.clone());
        Ok(catalog)
    }
    pub(super) fn packed(&self, id: &Id<H>, refresh: bool) -> Result<Option<(ObjectKind, Arc<Vec<u8>>)>> {
        let catalog = self.indexes(refresh)?;
        let preferred = catalog.preferred(id)?;
        let first = preferred.into_iter().map(|(i, off)| (i, Some(off)));
        let rest = (0..catalog.indexes.len()).filter(|&i| preferred.is_none_or(|p| p.0 != i)).map(|i| (i, None));
        for (i, known) in first.chain(rest) {
            let idx = catalog.indexes.get(i).ok_or_else(invalid)?;
            let offset = match known {
                Some(offset) => offset,
                None => {
                    let Some(offset) = idx.find(id)? else { continue };
                    offset
                }
            };
            let file = match File::open(&idx.path) {
                Ok(f) => f,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(Error::io("open", &idx.path, e)),
            };
            let (kind, data) = self.resolve(idx, &file, offset)?;
            if hash_object(kind, &data)? != *id {
                return Err(invalid());
            }
            return Ok(Some((kind, data)));
        }
        Ok(None)
    }
    fn resolve(&self, idx: &Index<H>, file: &File, mut pos: u64) -> Result<(ObjectKind, Arc<Vec<u8>>)> {
        let end = file
            .metadata()
            .map_err(|e| Error::io("stat", &idx.path, e))?
            .len()
            .checked_sub(H::LEN as u64)
            .ok_or_else(invalid)?;
        let mut trailer = H::Bytes::default();
        file.read_exact_at(trailer.as_mut(), end).map_err(|_| invalid())?;
        if trailer.as_ref() != idx.checksum.as_bytes() {
            return Err(invalid());
        }
        let mut seen = HashSet::new();
        let mut stack = Vec::new();
        let (kind, mut data) = loop {
            if pos < 12 || pos >= end || !seen.insert(pos) || seen.len() > idx.count {
                return Err(invalid());
            }
            if let Some(base) = self
                .packs
                .cache
                .lock()
                .map_err(|_| invalid())?
                .queue
                .iter()
                .rev()
                .find(|b| b.pack == idx.checksum && b.offset == pos)
            {
                break (base.kind, base.data.clone());
            }
            let mut input = BufReader::new(Region { file, pos, end });
            let (entry, size) = header(&mut input, pos)?;
            let next = match entry {
                Entry::Whole(kind) => {
                    let mut bytes = Vec::new();
                    inflate(input, size, &mut bytes)?;
                    break (kind, Arc::new(bytes));
                }
                Entry::Ofs(base) => base,
                Entry::Ref(id) => idx.find(&id)?.ok_or_else(invalid)?,
            };
            stack.push((pos, input.get_ref().pos - input.buffer().len() as u64, size));
            pos = next;
        };
        let mut delta = Vec::new();
        while let Some((offset, start, size)) = stack.pop() {
            inflate(Region { file, pos: start, end }, size, &mut delta)?;
            let mut result = Vec::new();
            delta::apply(&data, &delta, &mut result)?;
            let base = Base { pack: idx.checksum, offset: pos, kind, data };
            self.packs
                .cache
                .lock()
                .map_err(|_| invalid())?
                .insert(base, self.options.delta_cache_bytes.unwrap_or(96 * 1024 * 1024));
            pos = offset;
            data = Arc::new(result);
        }
        Ok((kind, data))
    }
}
