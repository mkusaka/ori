use super::{
    ObjectStore, delta,
    loose::Decoder,
    pack::{self, Entry, Region},
};
use fori_core::{Error, FileMode, HashKind, Id, ObjectDigest, ObjectHasher, ObjectKind, Result, TempFile, hash_object};
use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

mod existing;
#[cfg(test)]
mod mutations;
mod publish;
mod thin;

#[derive(Default, Clone, Debug)]
pub struct ReceiveOptions {
    pub fix_thin: bool,
    pub pipe: bool,
    pub compression: Option<i32>,
    pub strict: bool,
    pub keep: Option<Vec<u8>>,
    pub output: Option<PathBuf>,
    pub pack_path: Option<PathBuf>,
    pub no_reverse_index: bool,
    pub index_v1: bool,
    pub fsync_pack: bool,
    pub fsync_index: bool,
    pub workers: Option<usize>,
}
pub struct ReceivedPack<H: HashKind> {
    pub checksum: Id<H>,
    pub count: u32,
    pub kept: bool,
    pub tail: Vec<u8>,
}
fn invalid() -> Error {
    Error::corrupt("invalid incoming pack")
}
fn io_error(e: io::Error) -> Error {
    Error::io("receive pack", "pack", e)
}

// Only bytes consumed by the inflater belong in the current entry's CRC.
struct Incoming<H: HashKind, R, W: Write> {
    input: BufReader<R>,
    file: BufWriter<W>,
    hash: H::Object,
    crc: crc32fast::Hasher,
    pos: u64,
    error: Option<io::Error>,
}
impl<H: HashKind, R: Read, W: Write> Read for Incoming<H, R, W> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = self.fill_buf()?.read(out)?;
        self.consume(n);
        Ok(n)
    }
}
impl<H: HashKind, R: Read, W: Write> BufRead for Incoming<H, R, W> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if let Some(e) = self.error.take() {
            return Err(e);
        }
        self.input.fill_buf()
    }
    fn consume(&mut self, n: usize) {
        let Some(bytes) = self.input.buffer().get(..n) else {
            self.error = Some(io::ErrorKind::UnexpectedEof.into());
            return;
        };
        if let Err(e) = self.file.write_all(bytes) {
            self.error = Some(e);
            return;
        }
        self.crc.update(bytes);
        self.hash.update(bytes);
        self.pos = self.pos.saturating_add(n as u64);
        self.input.consume(n);
    }
}
struct Item<H: HashKind> {
    offset: u64,
    start: u64,
    end: u64,
    size: u64,
    crc: u32,
    entry: Entry<H>,
    resolved: Option<(Id<H>, ObjectKind)>,
}
struct Batch<H: HashKind> {
    tail: Vec<u8>,
    items: Vec<Item<H>>,
    checksum: Id<H>,
}
fn scan<H: HashKind>(input: impl Read, temp: impl Write, pipe: bool) -> Result<Batch<H>> {
    let mut stream = Incoming::<H, _, _> {
        input: BufReader::with_capacity(65536, input),
        file: BufWriter::with_capacity(65536, temp),
        hash: H::Object::default(),
        crc: crc32fast::Hasher::new(),
        pos: 0,
        error: None,
    };
    let mut header = [0; 12];
    stream.read_exact(&mut header).map_err(io_error)?;
    let [a, b, c, d, e, f, g, h, i, j, k, l] = header;
    if [a, b, c, d] != *b"PACK" || !matches!(u32::from_be_bytes([e, f, g, h]), 2 | 3) {
        return Err(invalid());
    }
    let mut items = Vec::new();
    let mut buf = [0; 32768];
    let mut state = None;
    for _ in 0..u32::from_be_bytes([i, j, k, l]) {
        stream.crc.reset();
        let offset = stream.pos;
        let (entry, size) = pack::header(&mut stream, offset)?;
        let start = stream.pos;
        let mut hash = match entry {
            Entry::Whole(kind) => Some((ObjectHasher::<H>::new(kind, size), kind)),
            _ => None,
        };
        let mut decoder = match state.take() {
            Some(z) => Decoder::reuse(&mut stream, z),
            None => Decoder::new(&mut stream),
        };
        let mut left = size;
        loop {
            let n = decoder.read(&mut buf).map_err(io_error)?;
            if n == 0 {
                break;
            }
            left = left.checked_sub(n as u64).ok_or_else(invalid)?;
            if let Some((h, _)) = &mut hash {
                h.update(&buf[..n]);
            }
        }
        state = Some(decoder.state());
        if left != 0 {
            return Err(invalid());
        }
        let resolved = match hash {
            Some((h, kind)) => Some((h.finish()?, kind)),
            None => None,
        };
        items.push(Item {
            offset,
            start,
            end: stream.pos,
            size,
            crc: std::mem::take(&mut stream.crc).finalize(),
            entry,
            resolved,
        });
    }
    if let Some(e) = stream.error {
        return Err(io_error(e));
    }
    let checksum = stream.hash.finish()?;
    let mut trailer = H::Bytes::default();
    stream.input.read_exact(trailer.as_mut()).map_err(io_error)?;
    if checksum.as_bytes() != trailer.as_ref() || (!pipe && !stream.input.fill_buf().map_err(io_error)?.is_empty()) {
        return Err(invalid());
    }
    stream.file.write_all(checksum.as_bytes()).map_err(io_error)?;
    stream.file.flush().map_err(io_error)?;
    Ok(Batch { items, checksum, tail: stream.input.buffer().to_vec() })
}

#[derive(Default)]
struct Bases {
    queue: VecDeque<(usize, Arc<Vec<u8>>)>,
    bytes: usize,
}
impl Bases {
    fn remember(&mut self, key: usize, data: Arc<Vec<u8>>, limit: usize) {
        let cost = data.capacity().saturating_add(size_of::<(usize, Arc<Vec<u8>>)>());
        if cost > limit {
            return;
        }
        while self.bytes > limit - cost {
            let Some((_, old)) = self.queue.pop_front() else { return };
            self.bytes -= old.capacity() + size_of::<(usize, Arc<Vec<u8>>)>();
        }
        self.bytes += cost;
        self.queue.push_back((key, data));
    }
}
struct Resolver<'a, H: HashKind> {
    file: &'a File,
    offsets: HashMap<u64, usize>,
    ids: HashMap<Id<H>, usize>,
    cache: Mutex<Bases>,
    limit: usize,
}
impl<H: HashKind> Resolver<'_, H> {
    fn parent(&self, item: &Item<H>) -> Option<usize> {
        match item.entry {
            Entry::Whole(_) => None,
            Entry::Ofs(offset) => self.offsets.get(&offset).copied(),
            Entry::Ref(id) => self.ids.get(&id).copied(),
        }
    }
    fn reconstruct(&self, items: &[Item<H>], mut key: usize) -> Result<Arc<Vec<u8>>> {
        let mut chain = Vec::new();
        let mut scratch = Vec::new();
        let mut data = loop {
            if let Some((_, bytes)) =
                self.cache.lock().map_err(|_| invalid())?.queue.iter().rev().find(|(i, _)| *i == key)
            {
                break bytes.clone();
            }
            let item = items.get(key).ok_or_else(invalid)?;
            if matches!(item.entry, Entry::Whole(_)) {
                pack::inflate(Region { file: self.file, pos: item.start, end: item.end }, item.size, &mut scratch)?;
                break Arc::new(std::mem::take(&mut scratch));
            }
            chain.push(key);
            if chain.len() > items.len() {
                return Err(invalid());
            }
            key = self.parent(item).ok_or_else(invalid)?;
        };
        while let Some(child) = chain.pop() {
            self.cache.lock().map_err(|_| invalid())?.remember(key, data.clone(), self.limit);
            let item = items.get(child).ok_or_else(invalid)?;
            pack::inflate(Region { file: self.file, pos: item.start, end: item.end }, item.size, &mut scratch)?;
            let mut next = Vec::new();
            delta::apply(&data, &scratch, &mut next)?;
            data = Arc::new(next);
            key = child;
        }
        Ok(data)
    }
    fn solve(
        &self,
        items: &[Item<H>],
        key: usize,
        offsets: &HashMap<u64, Vec<usize>>,
        refs: &HashMap<Id<H>, Vec<usize>>,
    ) -> Result<(usize, Id<H>, ObjectKind)> {
        let parent = self.parent(items.get(key).ok_or_else(invalid)?).ok_or_else(invalid)?;
        let (_, kind) = items.get(parent).and_then(|item| item.resolved).ok_or_else(invalid)?;
        let data = self.reconstruct(items, key)?;
        let id = hash_object(kind, &data)?;
        // Only a base for a later wave is worth keeping. Leaves can dwarf the pack.
        if offsets.contains_key(&items.get(key).ok_or_else(invalid)?.offset) || refs.contains_key(&id) {
            self.cache.lock().map_err(|_| invalid())?.remember(key, data, self.limit);
        }
        Ok((key, id, kind))
    }
    fn resolve(&mut self, items: &mut [Item<H>], workers: usize) -> Result<bool> {
        let mut offsets = HashMap::<u64, Vec<usize>>::new();
        let mut refs = HashMap::<Id<H>, Vec<usize>>::new();
        let mut ready = Vec::new();
        for (key, item) in items.iter().enumerate() {
            self.offsets.insert(item.offset, key);
            if let Some((id, _)) = item.resolved {
                self.ids.insert(id, key);
            } else {
                match item.entry {
                    Entry::Ofs(off) => offsets.entry(off).or_default().push(key),
                    Entry::Ref(id) => refs.entry(id).or_default().push(key),
                    Entry::Whole(_) => return Err(invalid()),
                }
            }
        }
        for item in items.iter() {
            if let Some((id, _)) = item.resolved {
                ready.extend(offsets.remove(&item.offset).unwrap_or_default());
                ready.extend(refs.remove(&id).unwrap_or_default());
            }
        }
        while !ready.is_empty() {
            let n = workers.max(1).min(fori_core::threads(ready.len()));
            let run = |keys: &[usize]| {
                keys.iter().map(|&key| self.solve(items, key, &offsets, &refs)).collect::<Result<Vec<_>>>()
            };
            let results = if n == 1 {
                run(&ready)?
            } else {
                std::thread::scope(|scope| {
                    let mut handles = Vec::new();
                    for chunk in ready.chunks(ready.len().div_ceil(n)) {
                        handles.push(
                            std::thread::Builder::new().spawn_scoped(scope, move || run(chunk)).map_err(io_error)?,
                        );
                    }
                    let mut results = Vec::new();
                    for h in handles {
                        results.extend(h.join().map_err(|_| invalid())??);
                    }
                    Ok::<_, Error>(results)
                })?
            };
            ready.clear();
            for (key, id, kind) in results {
                let item = items.get_mut(key).ok_or_else(invalid)?;
                item.resolved = Some((id, kind));
                ready.extend(offsets.remove(&item.offset).unwrap_or_default());
                ready.extend(refs.remove(&id).unwrap_or_default());
                self.ids.insert(id, key);
            }
        }
        Ok(offsets.is_empty() && refs.is_empty())
    }
}
impl<H: HashKind> ObjectStore<H> {
    /// Index an existing pack without copying it into the object directory or replacing it.
    pub fn index_file(&self, options: &ReceiveOptions) -> Result<ReceivedPack<H>> {
        if options.strict {
            return Err(Error::unsupported("index-pack --strict"));
        }
        if options.fix_thin {
            return Err(Error::invalid("--fix-thin requires --stdin"));
        }
        let path = options.pack_path.as_deref().ok_or_else(|| Error::invalid("missing pack path"))?;
        let file = File::open(path).map_err(|e| Error::io("open", path, e))?;
        let mut batch = scan(&file, io::sink(), false)?;
        let mut resolver = Resolver {
            file: &file,
            offsets: HashMap::new(),
            ids: HashMap::new(),
            cache: Mutex::default(),
            limit: self.options.delta_cache_bytes.unwrap_or(96 * 1024 * 1024),
        };
        if !resolver.resolve(&mut batch.items, options.workers.unwrap_or(4))? {
            return Err(Error::corrupt("unresolved pack delta"));
        }
        resolver.check_existing(self, &batch.items)?;
        drop(resolver);
        publish::install(None, batch, &self.root.join("pack"), options, self.options.shared_repository)
    }
    pub fn receive_pack(&self, input: impl Read, options: &ReceiveOptions) -> Result<ReceivedPack<H>> {
        if options.strict {
            return Err(Error::unsupported("index-pack --strict"));
        }
        if let Some(path) = &options.pack_path {
            match std::fs::symlink_metadata(path) {
                Ok(_) => return Err(Error::invalid("pack already exists")),
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(Error::io("stat", path, e)),
            }
        }
        let compression = options.compression.or(self.options.compression).unwrap_or(1);
        if !(-1..=9).contains(&compression) {
            return Err(Error::invalid("invalid pack compression"));
        }
        let dir = self.root.join("pack");
        let mut temp = TempFile::new(&dir, FileMode::ReadOnly)?;
        let mut batch = scan(input, &mut temp, options.pipe)?;
        let mut resolver = Resolver {
            file: temp.file(),
            offsets: HashMap::new(),
            ids: HashMap::new(),
            cache: Mutex::default(),
            limit: self.options.delta_cache_bytes.unwrap_or(96 * 1024 * 1024),
        };
        let original = batch.items.len();
        while !resolver.resolve(&mut batch.items, options.workers.unwrap_or(4))? {
            if !options.fix_thin || !resolver.append_base(self, &mut batch.items, compression)? {
                return Err(Error::corrupt("unresolved pack delta"));
            }
        }
        resolver.check_existing(self, &batch.items)?;
        drop(resolver);
        if original != batch.items.len() {
            batch.checksum = thin::finish(temp.file(), &batch.items)?;
        }
        publish::install(Some(temp), batch, &dir, options, self.options.shared_repository)
    }
}
