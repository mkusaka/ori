//! Loose objects, packs, their indexes; writing and receiving packs.
#![forbid(unsafe_code)]

mod batch;
mod binary_patch;
pub use binary_patch::BinaryPatch;
mod bitmap;
pub use bitmap::{
    encode_bitmap, encode_bitmap_layer, encode_grouped_bitmap, verify_checksum as verify_bitmap_checksum,
};
mod compat;
pub use compat::CompatMap;
mod delta;
mod index;
pub use index::Index as PackIndex;
mod loose;
mod midx;
mod pack;
mod page;
mod probe;
mod produce;
mod table;
pub use pack::Reader;
pub use page::{Batch, Body};
pub use probe::Abbreviations;
pub use produce::{OpenPack, PackOptions, PackStats, RepackBlobs, RepackReceipt};
mod receive;
pub use receive::{
    Connectivity, Fsck, FsckScope, Inspection, KeepGuard, PackStat, ReceiveOptions, Received, ReceivedPack, Verified,
};
mod write;
pub use write::Transaction;

use fori_core::{Error, HashKind, Id, ObjectKind, Reason, Result};
use std::fs;
use std::io::{self, Write};

use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// A repacker's staging files can disappear without a replacement. They
/// are readable, but cannot prove that another copy is safe to omit.
pub fn temporary_pack(path: &Path) -> bool {
    path.file_name().is_some_and(|name| name.as_bytes().starts_with(b".tmp-"))
}

#[derive(Clone, Debug, Default)]
pub struct StoreOptions {
    pub alternates: Vec<PathBuf>,
    /// None chooses Git's fast default; -1 selects the zlib default.
    pub compression: Option<i32>,
    pub fsync_method: fori_core::FsyncMethod,
    pub fsync_loose: bool,
    /// Positive modes add permissions, negative modes replace them.
    pub shared_repository: i32,
    pub delta_cache_bytes: Option<usize>,
    /// Derive object positions from .idx without consulting .rev. Verification remains strict.
    pub in_memory_reverse_index: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Prefix<H: HashKind> {
    None,
    One(Id<H>),
    Ambiguous,
}

pub struct ObjectStore<H: HashKind> {
    root: PathBuf,
    alternates: Vec<PathBuf>,
    options: StoreOptions,
    packs: pack::Packs<H>,
    // Git's in-memory object source supplies this tree even before the
    // first write. It does not add a physical entry to enumeration.
    empty_tree: Id<H>,
}

fn unquote(line: &[u8]) -> Option<Vec<u8>> {
    let mut input = line.strip_prefix(b"\"")?.strip_suffix(b"\"")?.iter().copied();
    let mut path = Vec::new();
    while let Some(ch) = input.next() {
        if ch != b'\\' {
            path.push(ch);
            continue;
        }
        let value = match input.next()? {
            b'a' => 7,
            b'b' => 8,
            b't' => 9,
            b'n' => 10,
            b'v' => 11,
            b'f' => 12,
            b'r' => 13,
            c @ (b'\\' | b'"') => c,
            a @ b'0'..=b'3' => {
                let b = input.next()?;
                let c = input.next()?;
                if !(b'0'..=b'7').contains(&b) || !(b'0'..=b'7').contains(&c) {
                    return None;
                }
                ((a - b'0') << 6) | ((b - b'0') << 3) | (c - b'0')
            }
            _ => return None,
        };
        path.push(value);
    }
    Some(path)
}

fn alternatives(root: &Path, dirs: &mut Vec<PathBuf>, parent: &Path, depth: usize) -> Result<()> {
    if depth > 5 {
        return Ok(());
    }
    let path = parent.join("info/alternates");
    let data = match fs::read(&path) {
        Ok(data) => data,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(Error::io("read", path, e)),
    };
    for line in data.split(|b| *b == b'\n') {
        if line.is_empty() || line.starts_with(b"#") {
            continue;
        }
        let decoded = unquote(line);
        let candidate = parent.join(std::ffi::OsStr::from_bytes(decoded.as_deref().unwrap_or(line)));
        let Ok(dir) = candidate.canonicalize() else { continue };
        if dir != root && !dirs.contains(&dir) && dir.is_dir() {
            dirs.push(dir.clone());
            alternatives(root, dirs, &dir, depth + 1)?;
        }
    }
    Ok(())
}

fn loose_path<H: HashKind>(root: &Path, id: &Id<H>) -> PathBuf {
    let hex = id.hex();
    let (dir, name) = hex.as_str().split_at(2);
    let mut path = PathBuf::with_capacity(root.as_os_str().len() + 2 + hex.as_bytes().len());
    path.push(root);
    path.push(dir);
    path.push(name);
    path
}

#[test]
fn loose_fanout_preserves_root_and_full_digest() {
    use std::os::unix::ffi::OsStrExt;
    let root = Path::new(std::ffi::OsStr::from_bytes(b"objects-\xff"));
    let id = Id::<fori_core::Sha256>::null();
    let expected = root.join("00").join("0".repeat(62));
    assert_eq!(loose_path(root, &id), expected);
}

impl<H: HashKind> ObjectStore<H> {
    pub fn open(objects_dir: impl AsRef<Path>, options: &StoreOptions) -> Result<Self> {
        let path = objects_dir.as_ref();
        let root = path.canonicalize().map_err(|e| Error::io("open object directory", path, e))?;
        if !(-1..=9).contains(&options.compression.unwrap_or(1)) {
            return Err(Error::invalid("invalid compression level"));
        }
        let mut alternates = Vec::new();
        for dir in &options.alternates {
            let Ok(dir) = dir.canonicalize() else { continue };
            if dir != root && !alternates.contains(&dir) && dir.is_dir() {
                alternates.push(dir.clone());
                alternatives(&root, &mut alternates, &dir, 1)?;
            }
        }
        alternatives(&root, &mut alternates, &root, 0)?;
        let empty_tree = fori_core::hash_object(ObjectKind::Tree, b"")?;
        Ok(Self { root, alternates, options: options.clone(), packs: pack::Packs::default(), empty_tree })
    }

    /// No object sources; only a caller-supplied pack path can be indexed.
    pub fn standalone() -> Result<Self> {
        Ok(Self {
            // Never interpret a relative path in the working directory as an object store.
            root: PathBuf::from("/dev/null"),
            alternates: Vec::new(),
            options: StoreOptions::default(),
            packs: pack::Packs::default(),
            empty_tree: fori_core::hash_object(ObjectKind::Tree, b"")?,
        })
    }

    pub fn dirs(&self) -> impl Iterator<Item = &Path> {
        std::iter::once(self.root.as_path())
            .filter(|dir| *dir != Path::new("/dev/null"))
            .chain(self.alternates.iter().map(PathBuf::as_path))
    }
}
impl<H: HashKind> Reader<'_, H> {
    fn get<const VERIFY: bool, W: Write>(
        &mut self,
        id: &Id<H>,
        mut output: Option<&mut W>,
        mut prefix: impl FnMut(&mut W, ObjectKind, u64) -> Result<()>,
    ) -> Result<(ObjectKind, u64)> {
        if *id == self.store.empty_tree {
            if let Some(out) = output {
                prefix(out, ObjectKind::Tree, 0)?;
            }
            return Ok((ObjectKind::Tree, 0));
        }
        // Always reprepare once on a miss. If that snapshot itself moved
        // (loose -> incremental pack -> consolidated pack), take one final
        // snapshot. A busy writer must not keep a missing lookup spinning.
        for attempt in 0..3 {
            if attempt == 2 && !self.catalog_moved() {
                break;
            }
            let refresh = attempt != 0;
            // Once the caller has seen a prefix or any bytes, retrying would
            // splice two answers into one (or repeat a failed output write).
            let mut started = false;
            let mut failure = match self.packed::<VERIFY, _>(id, refresh, output.as_deref_mut(), |out, kind, size| {
                started = true;
                prefix(out, kind, size)
            }) {
                Ok(Some(info)) => return Ok(info),
                Ok(None) => None,
                Err(e) if !started && matches!(e.reason(), Reason::Corrupt(_) | Reason::Io { .. }) => Some(e),
                Err(e) => return Err(e),
            };
            for dir in self.store.dirs() {
                let path = loose_path(dir, id);
                let file = match fs::File::open(&path) {
                    Ok(file) => file,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(Error::io("open loose object", path, e)),
                };
                let result = loose::decode_with(
                    io::BufReader::new(file),
                    self.inflate_state(),
                    &path,
                    id,
                    output.as_deref_mut(),
                    |out, kind, size| {
                        started = true;
                        prefix(out, kind, size).map(|()| true)
                    },
                );
                let err = match result {
                    Ok(info) => return Ok(info),
                    Err(err) => err,
                };
                let Some(report) = self.store.packs.report.filter(|_| !started) else { return Err(err) };
                match err.reason() {
                    Reason::Io { source, .. } if source.kind() == io::ErrorKind::InvalidData => {
                        report(&format!("inflate: data stream error reading loose object {id}"));
                    }
                    Reason::Corrupt(_) => report(&format!("bad loose object {id}: {err}")),
                    Reason::Io { source, .. } if source.kind() == io::ErrorKind::UnexpectedEof => {
                        report(&format!("truncated loose object {id}"));
                    }
                    _ => return Err(err),
                }
                failure = Some(err);
            }
            if let Some(err) = failure {
                return Err(err);
            }
        }
        Err(Reason::Missing(id.to_string()).into())
    }

    pub fn header(&mut self, id: &Id<H>) -> Result<(ObjectKind, u64)> {
        self.get::<false, _>(id, None::<&mut io::Sink>, |_, _, _| Ok(()))
    }
    /// Verify packed bodies before exposing a display answer, including deltas.
    pub fn display<W: Write>(
        &mut self,
        id: &Id<H>,
        out: &mut W,
        prefix: impl FnMut(&mut W, ObjectKind, u64) -> Result<()>,
    ) -> Result<()> {
        self.get::<true, _>(id, Some(out), prefix).map(|_| ())
    }
}
impl<H: HashKind> ObjectStore<H> {
    pub fn read(&self, id: &Id<H>, into: &mut Vec<u8>) -> Result<ObjectKind> {
        into.clear();
        self.stream(id, into)
    }
    pub fn stream(&self, id: &Id<H>, out: &mut impl Write) -> Result<ObjectKind> {
        self.with_reader(|reader| reader.get::<true, _>(id, Some(out), |_, _, _| Ok(()))).map(|(kind, _)| kind)
    }
    pub fn header(&self, id: &Id<H>) -> Result<(ObjectKind, u64)> {
        self.with_reader(|reader| reader.header(id))
    }
    /// Packed entries, including alternates. Deliberately does not walk loose fanout directories.
    pub fn approximate_count(&self) -> Result<usize> {
        Ok(self.indexes(false)?.iter().fold(0usize, |n, index| n.saturating_add(index.count)))
    }
    pub fn contains(&self, id: &Id<H>) -> Result<bool> {
        self.present(id, false)
    }
    /// Use for negotiation and decisions to skip a write, not for display.
    pub fn stored(&self, id: &Id<H>) -> Result<bool> {
        self.present(id, true)
    }
    fn present(&self, id: &Id<H>, require_stored: bool) -> Result<bool> {
        if !require_stored && *id == self.empty_tree {
            return Ok(true);
        }
        for dir in self.dirs() {
            let path = loose_path(dir, id);
            if path.try_exists().map_err(|e| Error::io("stat", &path, e))? {
                return Ok(true);
            }
        }
        let catalog = self.indexes(false)?;
        let catalog = if catalog.changed() { self.indexes(true)? } else { catalog };
        for idx in catalog.iter() {
            if idx.find(id)?.is_some() && (!require_stored || !temporary_pack(&idx.path)) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn find_prefix(&self, digits: &[u8]) -> Result<Prefix<H>> {
        let mut found = Prefix::None;
        self.visit_prefix(digits, |id| {
            if matches!(found, Prefix::One(other) if other != id) {
                found = Prefix::Ambiguous;
                return false;
            }
            found = Prefix::One(id);
            true
        })?;
        Ok(found)
    }

    /// All distinct matches in object ID order, including alternates.
    pub fn prefix_ids(&self, digits: &[u8]) -> Result<Vec<Id<H>>> {
        let mut ids = Vec::new();
        self.visit_prefix(digits, |id| {
            ids.push(id);
            true
        })?;
        ids.sort_unstable();
        ids.dedup();
        Ok(ids)
    }

    fn visit_prefix(&self, digits: &[u8], mut visit: impl FnMut(Id<H>) -> bool) -> Result<()> {
        if !(4..=2 * H::LEN).contains(&digits.len()) || !digits.iter().all(u8::is_ascii_hexdigit) {
            return Ok(());
        }
        let lower = digits.to_ascii_lowercase();
        let (dir, prefix) = lower.split_at(2);
        let mut hex = [0; 64];
        let full = hex.get_mut(..2 * H::LEN).ok_or_else(|| Error::unsupported("object hash length"))?;
        full.split_at_mut(2).0.copy_from_slice(dir);
        for root in self.dirs() {
            let path = root.join(std::ffi::OsStr::from_bytes(dir));
            let entries = match fs::read_dir(&path) {
                Ok(entries) => entries,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(Error::io("list", path, e)),
            };
            for entry in entries {
                let name = entry.map_err(|e| Error::io("list", &path, e))?.file_name();
                let bytes = name.as_bytes();
                if bytes.len() != full.len() - 2 || !bytes.starts_with(prefix) {
                    continue;
                }
                full.split_at_mut(2).1.copy_from_slice(bytes);
                if let Some(id) = Id::from_hex(full)
                    && !visit(id)
                {
                    return Ok(());
                }
            }
        }
        full.fill(b'0');
        full.get_mut(..lower.len()).ok_or_else(|| Error::invalid("prefix"))?.copy_from_slice(&lower);
        let start = Id::parse(full)?;
        let catalog = self.indexes(false)?;
        let catalog = if catalog.changed() { self.indexes(true)? } else { catalog };
        for idx in catalog.iter() {
            for i in idx.lower_bound(&start)?.0..idx.count {
                let id = idx.id(i)?;
                if !id.hex().as_str().as_bytes().starts_with(&lower) {
                    break;
                }
                if !visit(id) {
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}
