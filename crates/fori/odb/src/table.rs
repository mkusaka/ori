//! Random access to immutable index files without mapping or a shared
//! seek position. A lookup pins the file it opened across pack rotation.
mod search;
use fori_core::{Error, Result};
use search::lower_bound;
use std::{
    collections::VecDeque,
    fs::File,
    io::{self, Read},
    ops::Range,
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

// Keep the rejected descriptor's size for fsck without restatting a mutable path.
#[derive(Debug)]
pub(crate) struct DirectorySize(pub u64);

impl std::fmt::Display for DirectorySize {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("non-regular pack file")
    }
}

impl std::error::Error for DirectorySize {}

/// Read-only pack and sidecar access follows symlinks to regular files, like Git.
/// Publication and adoption must instead use `fori_core::open_regular`.
pub fn open_pack_file(path: &Path) -> io::Result<(File, std::fs::Metadata)> {
    use rustix::fs::{Mode, OFlags, open};
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let file = File::from(open(path, flags, Mode::empty())?);
    let meta = file.metadata()?;
    if meta.is_dir() {
        return Err(io::Error::new(io::ErrorKind::IsADirectory, DirectorySize(meta.len())));
    }
    if !meta.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "non-regular pack file"));
    }
    Ok((file, meta))
}

/// Eager index readers need a resident image, not a descriptor per pack.
pub fn read_pack_index(path: &Path) -> io::Result<Vec<u8>> {
    let (file, meta) = open_pack_file(path)?;
    let len = meta.len();
    let mut bytes = Vec::new();
    let capacity = usize::try_from(len).map_err(io::Error::other)?;
    bytes.try_reserve_exact(capacity.saturating_add(1)).map_err(io::Error::other)?;
    file.take(len.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != len {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "pack index size changed while reading"));
    }
    Ok(bytes)
}

const SMALL: usize = 64 * 1024;
const MAX_BUCKET: usize = 1024 * 1024;
const PROMOTE: usize = 48;
fn bad() -> Error {
    Error::corrupt("invalid index range")
}

// Most short walks open a resident index and never open its reverse table.
// Only a paged table needs a pinned descriptor, cache and promotion lock.
enum Storage {
    Memory(Vec<u8>),
    Paged(Box<Backing>),
}
struct Backing {
    len: usize,
    file: File,
    path: PathBuf,
    full: OnceLock<Vec<u8>>,
    cache: Mutex<Cache>,
}
#[derive(Default)]
struct Cache {
    pages: VecDeque<(usize, Vec<u8>)>,
    misses: usize,
    bytes: usize,
}
impl Cache {
    // Keep FIFO order and the same byte budget. Recycle only exact-sized
    // pages so a small tail cannot retain a much larger allocation.
    fn make_room(&mut self, len: usize) -> Option<Vec<u8>> {
        let mut reuse = None;
        while self.pages.len() >= 32 || self.bytes.saturating_add(len) > MAX_BUCKET {
            let Some((_, page)) = self.pages.pop_front() else { break };
            self.bytes -= page.len();
            if page.len() == len {
                reuse = Some(page);
            }
        }
        reuse
    }
}
pub(super) struct Table {
    storage: Storage,
    #[cfg(test)]
    reads: std::sync::atomic::AtomicUsize,
}
impl Table {
    pub(super) fn memory(bytes: Vec<u8>) -> Self {
        Self {
            storage: Storage::Memory(bytes),
            #[cfg(test)]
            reads: Default::default(),
        }
    }
    pub(super) fn open(path: &Path) -> Result<Option<Self>> {
        let (file, meta) = match open_pack_file(path) {
            Ok(opened) => opened,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(Error::io("open index", path, e)),
        };
        let len = usize::try_from(meta.len()).map_err(|_| bad())?;
        if len <= SMALL {
            // The descriptor is still private. Read straight into spare capacity
            // instead of zeroing an entire index before overwriting it. Bound
            // the read by the original size even if the file is growing.
            let mut bytes = Vec::with_capacity(len.saturating_add(1));
            file.take(len as u64).read_to_end(&mut bytes).map_err(|e| Error::io("read index", path, e))?;
            if bytes.len() != len {
                return Err(bad());
            }
            let table = Self::memory(bytes);
            #[cfg(test)]
            table.reads.store(len, std::sync::atomic::Ordering::Relaxed);
            return Ok(Some(table));
        }
        Ok(Some(Self {
            storage: Storage::Paged(Box::new(Backing {
                len,
                file,
                path: path.to_owned(),
                full: OnceLock::new(),
                cache: Default::default(),
            })),
            #[cfg(test)]
            reads: Default::default(),
        }))
    }
    fn backing(&self) -> Result<&Backing> {
        match &self.storage {
            Storage::Memory(_) => Err(bad()),
            Storage::Paged(file) => Ok(file),
        }
    }
    fn image(&self) -> Option<&Vec<u8>> {
        match &self.storage {
            Storage::Memory(bytes) => Some(bytes),
            Storage::Paged(file) => file.full.get(),
        }
    }
    pub(super) fn resident(&self) -> bool {
        self.image().is_some()
    }
    pub(super) fn len(&self) -> usize {
        match &self.storage {
            Storage::Memory(bytes) => bytes.len(),
            Storage::Paged(file) => file.len,
        }
    }
    fn pread(&self, at: usize, buf: &mut [u8]) -> Result<()> {
        let file = self.backing()?;
        if at.checked_add(buf.len()).is_none_or(|end| end > file.len) {
            return Err(bad());
        }
        file.file.read_exact_at(buf, at as u64).map_err(|e| Error::io("read index", &file.path, e))?;
        #[cfg(test)]
        self.reads.fetch_add(buf.len(), std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
    pub(super) fn copy(&self, at: usize, out: &mut [u8]) -> Result<()> {
        if let Some(all) = self.image() {
            out.copy_from_slice(all.get(at..).and_then(|s| s.get(..out.len())).ok_or_else(bad)?);
            return Ok(());
        }
        // A lower-bound probe usually loaded both neighboring IDs. Don't
        // wait for another reader or charge an uncached scalar to promotion.
        if let Ok(cache) = self.backing()?.cache.try_lock()
            && let Some(bytes) =
                cache.pages.iter().rev().find_map(|(start, page)| page.get(at.checked_sub(*start)?..)?.get(..out.len()))
        {
            out.copy_from_slice(bytes);
            return Ok(());
        }
        self.pread(at, out)
    }
    pub(super) fn read<const N: usize>(&self, at: usize) -> Result<[u8; N]> {
        self.inspect(at, |bytes| Ok(*bytes))
    }
    // Borrow fixed-size metadata directly from a resident image. A cold
    // header is still one exact read, not a page-cache miss or promotion.
    pub(super) fn inspect<const N: usize, T>(&self, at: usize, read: impl FnOnce(&[u8; N]) -> Result<T>) -> Result<T> {
        if let Some(all) = self.image() {
            return read(all.get(at..).and_then(|s| s.first_chunk()).ok_or_else(bad)?);
        }
        let mut bytes = [0; N];
        self.pread(at, &mut bytes)?;
        read(&bytes)
    }
    pub(super) fn word(&self, at: usize) -> Result<usize> {
        Ok(u32::from_be_bytes(self.read(at)?) as usize)
    }
    pub(super) fn all(&self) -> Result<&[u8]> {
        if let Some(all) = self.image() {
            return Ok(all);
        }
        let mut cache = self.backing()?.cache.lock().map_err(|_| bad())?;
        self.promote(&mut cache)
    }
    fn promote(&self, cache: &mut Cache) -> Result<&[u8]> {
        let file = self.backing()?;
        if let Some(all) = file.full.get() {
            return Ok(all);
        }
        // A bounded batch hint may fail before the actual lookups. Leave
        // their pages and miss budget intact until the image is complete.
        if file.len > MAX_BUCKET {
            *cache = Cache::default();
        }
        let bytes = self.read_range(0..file.len)?;
        *cache = Cache::default();
        Ok(file.full.get_or_init(|| bytes))
    }
    // Fill spare capacity directly on the pinned descriptor. Never publish a
    // short page or reserve an entire untrusted index before reading it.
    pub(super) fn read_range(&self, range: Range<usize>) -> Result<Vec<u8>> {
        let backing = self.backing()?;
        if range.start > range.end || range.end > backing.len {
            return Err(bad());
        }
        let mut bytes = Vec::new();
        while bytes.len() < range.len() {
            let at = range.start + bytes.len();
            if bytes.len() == bytes.capacity() {
                // Grow geometrically after the first chunk, but don't double
                // past the original extent on the final read.
                let grow = (range.end - at).min(bytes.len().max(MAX_BUCKET));
                bytes.try_reserve_exact(grow).map_err(|_| bad())?;
            }
            match rustix::io::pread(&backing.file, rustix::buffer::spare_capacity(&mut bytes), at as u64) {
                Ok(0) => return Err(Error::io("read index", &backing.path, io::ErrorKind::UnexpectedEof.into())),
                Ok(_) => (),
                Err(rustix::io::Errno::INTR) => continue,
                Err(e) => return Err(Error::io("read index", &backing.path, e.into())),
            }
        }
        bytes.truncate(range.len());
        #[cfg(test)]
        self.reads.fetch_add(bytes.len(), std::sync::atomic::Ordering::Relaxed);
        Ok(bytes)
    }
    // The range is a fanout bucket, a reverse-index page, or a small
    // metadata chunk. Never size a buffer from an unchecked fanout count.
    pub(super) fn with<T>(&self, range: Range<usize>, read: impl FnOnce(&[u8]) -> Result<T>) -> Result<T> {
        if range.start > range.end || range.end > self.len() {
            return Err(bad());
        }
        if range.is_empty() {
            return read(&[]);
        }
        if let Some(full) = self.image() {
            return read(full.get(range).ok_or_else(bad)?);
        }
        let file = self.backing()?;
        let mut cache = file.cache.lock().map_err(|_| bad())?;
        if let Some((_, data)) = cache.pages.iter().find(|(at, bytes)| *at == range.start && bytes.len() == range.len())
        {
            return read(data);
        }
        if cache.misses >= PROMOTE || range.len() > MAX_BUCKET || file.full.get().is_some() {
            return read(self.promote(&mut cache)?.get(range).ok_or_else(bad)?);
        }
        cache.misses += 1;
        let data = if let Some(mut page) = cache.make_room(range.len()) {
            // The evicted bytes are initialized but not valid for this range.
            self.pread(range.start, &mut page)?;
            page
        } else {
            self.read_range(range.clone())?
        };
        let value = read(&data)?;
        cache.bytes += data.len();
        cache.pages.push_back((range.start, data));
        Ok(value)
    }
    #[cfg(test)]
    pub(super) fn bytes_read(&self) -> usize {
        self.reads.load(std::sync::atomic::Ordering::Relaxed)
    }
}

type Ends = [[u8; 4]; 256];

// Only a paged read needs its own stable copy of the validated counts.
pub(super) enum Fanout {
    Resident(usize),
    Saved(Box<Ends>),
}
impl Fanout {
    #[cfg(test)]
    pub(super) fn owned_bytes(&self) -> usize {
        match self {
            Self::Resident(_) => 0,
            Self::Saved(words) => size_of_val(&**words),
        }
    }

    fn resident(table: &Table, at: usize) -> Option<&Ends> {
        table.image()?.get(at..)?.as_chunks::<4>().0.first_chunk()
    }

    pub(super) fn parse(table: &Table, at: usize, bytes: &[u8]) -> Result<Self> {
        let words = bytes.as_chunks::<4>().0.first_chunk::<256>().ok_or_else(bad)?;
        // Big-endian unsigned words sort in byte order.
        if !words.is_sorted() {
            return Err(bad());
        }
        // A promotion racing a positional read need not contain those bytes.
        if Self::resident(table, at).is_some_and(|image| std::ptr::eq(image, words)) {
            Ok(Self::Resident(at))
        } else {
            Ok(Self::Saved(Box::new(*words)))
        }
    }

    fn words<'a>(&'a self, table: &'a Table) -> Result<&'a Ends> {
        match self {
            Self::Resident(at) => Self::resident(table, *at).ok_or_else(bad),
            Self::Saved(words) => Ok(words),
        }
    }

    pub(super) fn count(&self, table: &Table) -> Result<usize> {
        Ok(u32::from_be_bytes(self.words(table)?[255]) as usize)
    }

    pub(super) fn buckets<'a>(&'a self, table: &'a Table) -> Result<impl Iterator<Item = (u8, usize)> + 'a> {
        Ok((0..=u8::MAX).zip(self.words(table)?.iter().map(|&word| u32::from_be_bytes(word) as usize)))
    }

    fn bounds(words: &Ends, byte: u8) -> (usize, usize) {
        let i = usize::from(byte);
        let lo = if i == 0 { 0 } else { u32::from_be_bytes(words[i - 1]) };
        (lo as usize, u32::from_be_bytes(words[i]) as usize)
    }
    /// Skip the initial page reads only if the batch will cross the normal
    /// promotion threshold. Cap speculation at one cache worth of data, so
    /// every nonempty bucket here also fits the paged search path.
    pub(super) fn prepare(
        &self,
        data: &Table,
        buckets: impl ExactSizeIterator<Item = Option<u8>>,
    ) -> Result<Option<usize>> {
        if buckets.len() <= PROMOTE || data.resident() || data.len() > MAX_BUCKET {
            return Ok(None);
        }
        let words = self.words(data)?;
        let mut seen = [false; 256];
        let mut distinct = 0;
        for byte in buckets.take(2 * PROMOTE).flatten() {
            let (lo, hi) = Self::bounds(words, byte);
            if lo != hi && !std::mem::replace(&mut seen[usize::from(byte)], true) {
                distinct += 1;
                if distinct > PROMOTE {
                    return Ok(Some(data.all()?.len()));
                }
            }
        }
        Ok(None)
    }
    pub(super) fn search(&self, data: &Table, key: &[u8], first: usize, stride: usize) -> Result<(usize, bool)> {
        let (row, hit, _) = self.probe(data, key, first, stride)?;
        Ok((row, hit))
    }

    // V1 interleaves a four-byte offset before each name. Read whole rows
    // for both lookup and abbreviation so they share the same cached page.
    pub(super) fn probe(
        &self,
        data: &Table,
        key: &[u8],
        first: usize,
        stride: usize,
    ) -> Result<(usize, bool, Option<u32>)> {
        let (lo, hi) = Self::bounds(self.words(data)?, *key.first().ok_or_else(bad)?);
        if lo == hi {
            return Ok((lo, false, None));
        }
        let start = lo.checked_mul(stride).and_then(|n| first.checked_add(n)).ok_or_else(bad)?;
        let rows = hi.checked_sub(lo).ok_or_else(bad)?;
        let len = (rows - 1).checked_mul(stride).and_then(|n| n.checked_add(key.len())).ok_or_else(bad)?;
        let end = start.checked_add(len).filter(|&n| n <= data.len()).ok_or_else(bad)?;
        // Large or skewed buckets can be bigger than the entire cache.
        // Use scalar probes rather than reading the whole index for one ID.
        let inline = stride.checked_sub(key.len()) == Some(4) && first >= 4;
        let page = if inline { start - 4 } else { start };
        if key.len() < 8 || (end - page > MAX_BUCKET && !data.resident()) {
            let mut buf = [0u8; 32];
            let item = buf.get_mut(..key.len()).ok_or_else(bad)?;
            let (row, hit) = lower_bound(lo, hi, |row| {
                data.copy(start + (row - lo) * stride, item)?;
                Ok::<_, Error>((&*item).cmp(key))
            })?;
            return Ok((row, hit, None));
        }
        // Most probes differ in the first word. Keep the fanout byte in
        // the comparison too: an unchecked bucket can contain other names.
        let (word, suffix) = key.split_first_chunk::<8>().ok_or_else(bad)?;
        let prefix = u64::from_be_bytes(*word);
        data.with(page..end, |bytes| {
            let names = &bytes[start - page..];
            let (row, hit) = lower_bound(lo, hi, |row| {
                let item = names.get((row - lo) * stride..).and_then(|tail| tail.get(..key.len())).ok_or_else(bad)?;
                let (word, rest) = item.split_first_chunk::<8>().ok_or_else(bad)?;
                Ok::<_, Error>(u64::from_be_bytes(*word).cmp(&prefix).then_with(|| rest.cmp(suffix)))
            })?;
            let offset = if inline && hit {
                let word = bytes.get((row - lo) * stride..).and_then(|s| s.first_chunk()).ok_or_else(bad)?;
                Some(u32::from_be_bytes(*word))
            } else {
                None
            };
            Ok((row, hit, offset))
        })
    }
}

#[test]
fn fanout_uses_absolute_rows_for_packed_and_strided_names() -> Result<()> {
    let mut limits = [5u32.to_be_bytes(); 256];
    limits[0] = 1u32.to_be_bytes();
    let fan = Fanout::Saved(Box::new(limits));
    for padding in [0, 4] {
        let mut bytes = Vec::new();
        for name in [[0, 9], [1, 2], [1, 4], [1, 4], [1, 8]] {
            bytes.extend(std::iter::repeat_n(0xff, padding));
            bytes.extend(name);
        }
        let data = Table::memory(bytes);
        for (key, expected) in [
            ([1, 0], (1, false)),
            ([1, 4], (2, true)),
            ([1, 5], (4, false)),
            ([1, 8], (4, true)),
            ([1, 9], (5, false)),
            ([255, 0], (5, false)),
        ] {
            assert_eq!(fan.search(&data, &key, padding, 2 + padding)?, expected);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;

#[test]
fn first_match_without_a_second_probe() -> Result<()> {
    let names = [2, 4, 4, 8];
    for key in 0..=9 {
        let mut seen = [false; 4];
        let result = lower_bound(0, names.len(), |row| {
            assert!(!std::mem::replace(&mut seen[row], true));
            Ok::<_, Error>(names[row].cmp(&key))
        })?;
        assert_eq!(result, (names.partition_point(|&n| n < key), names.contains(&key)));
    }
    Ok(())
}
