//! Loose objects, packs, their indexes; writing and receiving packs.
#![forbid(unsafe_code)]

mod alternates;
mod batch;
pub use batch::StorageOrder;
mod binary_patch;
pub use binary_patch::BinaryPatch;
mod bitmap;
pub use bitmap::{
    BitmapEncoding, encode_bitmap, encode_bitmap_layer, encode_bitmap_rows, encode_grouped_bitmap,
    encode_grouped_bitmap_layer, encode_midx_bitmap_layer, verify_checksum as verify_bitmap_checksum,
};
mod compat;
pub use compat::CompatMap;
mod delta;
mod draft;
pub use draft::DraftWriter;
mod index;
pub use index::Index as PackIndex;
mod loose;
mod midx;
pub use midx::MultiPackPrefix;
mod oidset;
pub use oidset::OidSetOrder;
mod pack;
mod page;
mod probe;
mod produce;
mod table;
pub use pack::{ReadPack, Reader};
pub use page::{Batch, Body, Read};
pub use probe::{Abbreviations, LooseInventory, TreePresence};
pub use produce::{OpenPack, PackOptions, PackStats, RepackBlobs, RepackInputs, RepackReceipt};
pub use table::{open_pack_file, read_pack_index};
mod receive;
pub use receive::{
    Connectivity, Fsck, FsckScope, Inspection, KeepGuard, PackStat, ReceiveOptions, ReceivePhase, ReceiveProgress,
    Received, ReceivedPack, Verified, VerifiedIds, discard_pack_draft,
};
mod write;
pub use write::{Transaction, TreeDrafts};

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

const DEFAULT_DELTA_BASE_CACHE: usize = 96 << 20;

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

fn loose_path<H: HashKind>(root: &Path, id: &Id<H>) -> PathBuf {
    let mut path = PathBuf::new();
    set_loose_path(&mut path, root, id);
    path
}

fn set_loose_path<H: HashKind>(path: &mut PathBuf, root: &Path, id: &Id<H>) {
    let hex = id.hex();
    let (dir, name) = hex.as_str().split_at(2);
    path.clear();
    path.reserve(root.as_os_str().len() + 2 + hex.as_bytes().len());
    path.push(root);
    path.push(dir);
    path.push(name);
}

#[test]
fn loose_fanout_preserves_root_and_full_digest() {
    use std::os::unix::ffi::OsStrExt;
    let root = Path::new(std::ffi::OsStr::from_bytes(b"objects-\xff"));
    let id = Id::<fori_core::Sha256>::null();
    let expected = root.join("00").join("0".repeat(62));
    assert_eq!(loose_path(root, &id), expected);
}

#[test]
fn loose_path_storage_follows_the_longest_root_not_the_probe_count() {
    use std::os::unix::ffi::OsStrExt;
    let mut path = PathBuf::new();
    let longest = Path::new("objects/alternate/longer-root/");
    set_loose_path(&mut path, longest, &Id::<fori_core::Sha1>::null());
    let storage = (path.as_os_str().as_bytes().as_ptr(), path.capacity());
    for byte in 0..=u8::MAX {
        let id = Id::<fori_core::Sha1>::from_bytes(&[byte; 20]).expect("full id");
        let name = id.to_string();
        for root in [Path::new(""), Path::new("./objects//"), longest] {
            set_loose_path(&mut path, root, &id);
            let expected = root.join(&name[..2]).join(&name[2..]);
            assert_eq!(path.as_os_str().as_bytes(), expected.as_os_str().as_bytes());
            assert_eq!((path.as_os_str().as_bytes().as_ptr(), path.capacity()), storage);
        }
    }
}

impl<H: HashKind> ObjectStore<H> {
    pub fn open(objects_dir: impl AsRef<Path>, options: &StoreOptions) -> Result<Self> {
        let path = objects_dir.as_ref();
        let root = path.canonicalize().map_err(|e| Error::io("open object directory", path, e))?;
        if !(-1..=9).contains(&options.compression.unwrap_or(1)) {
            return Err(Error::invalid("invalid compression level"));
        }
        let alternates = alternates::collect(&root, &options.alternates)?;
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
            let store = self.store;
            let links_only = self.links_only;
            let (path, buf, state) = self.loose_scratch();
            for dir in store.dirs() {
                set_loose_path(path, dir, id);
                let file = match fs::File::open(&*path) {
                    Ok(file) => file,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(Error::io("open loose object", &*path, e)),
                };
                let result = loose::decode_with(
                    loose::Input::new(file, buf),
                    state,
                    path,
                    id,
                    output.as_deref_mut(),
                    links_only,
                    |out, kind, size| {
                        started = true;
                        prefix(out, kind, size).map(|()| !links_only || kind != ObjectKind::Blob)
                    },
                );
                let err = match result {
                    Ok(info) => return Ok(info),
                    Err(err) => err,
                };
                let Some(report) = store.packs.report.filter(|_| !started) else { return Err(err) };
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
            // Don't rebuild an unchanged catalog for every row of a rejected duplicate pack.
            if self.rejected_frame() && !self.catalog_moved() {
                break;
            }
        }
        Err(Reason::Missing(id.to_string()).into())
    }

    pub fn header(&mut self, id: &Id<H>) -> Result<(ObjectKind, u64)> {
        self.get::<false, _>(id, None::<&mut io::Sink>, |_, _, _| Ok(()))
    }
    /// Packed bodies are hashed before they are exposed, unless the store only shows them, as in Git.
    pub fn display<W: Write>(
        &mut self,
        id: &Id<H>,
        out: &mut W,
        prefix: impl FnMut(&mut W, ObjectKind, u64) -> Result<()>,
    ) -> Result<()> {
        if self.store.shows() {
            return self.get::<false, _>(id, Some(out), prefix).map(|_| ());
        }
        self.get::<true, _>(id, Some(out), prefix).map(|_| ())
    }
}
impl<H: HashKind> ObjectStore<H> {
    pub fn read(&self, id: &Id<H>, into: &mut Vec<u8>) -> Result<ObjectKind> {
        into.clear();
        self.stream(id, into)
    }
    pub fn stream(&self, id: &Id<H>, out: &mut impl Write) -> Result<ObjectKind> {
        self.with_reader(|reader| reader.stream(id, out))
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
        let packed = |catalog: &pack::Catalog<H>| -> Result<bool> {
            for idx in catalog.iter() {
                if idx.find(id)?.is_some() && (!require_stored || !temporary_pack(&idx.path)) {
                    return Ok(true);
                }
            }
            Ok(false)
        };
        let catalog = self.indexes(false)?;
        // Without a decision to come, a pack listed once is enough, as in Git.
        if self.shows() && !require_stored && packed(&catalog)? {
            return Ok(true);
        }
        if self.loose_exists(id, &mut PathBuf::new())? {
            return Ok(true);
        }
        packed(&if catalog.changed() { self.indexes(true)? } else { catalog })
    }

    /// Opened by Context::display_objects: nothing is written or removed because of an answer.
    fn shows(&self) -> bool {
        self.packs.report.is_some()
    }

    fn loose_exists(&self, id: &Id<H>, path: &mut PathBuf) -> Result<bool> {
        for dir in self.dirs() {
            set_loose_path(path, dir, id);
            if path.try_exists().map_err(|e| Error::io("stat", &*path, e))? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn find_prefix(&self, digits: &[u8]) -> Result<Prefix<H>> {
        if digits.len() < 4 {
            return Ok(Prefix::None);
        }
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
        if digits.len() < 4 {
            return Ok(Vec::new());
        }
        self.prefix_matches(digits)
    }

    /// Enumerate from a two-digit fanout prefix, even when too short to name an object.
    pub fn prefix_matches(&self, digits: &[u8]) -> Result<Vec<Id<H>>> {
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
        if !(2..=2 * H::LEN).contains(&digits.len()) || !digits.iter().all(u8::is_ascii_hexdigit) {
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
