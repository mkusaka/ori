//! Loose objects, packs, their indexes; writing and receiving packs.
#![forbid(unsafe_code)]

mod batch;
mod delta;
mod index;
mod loose;
mod midx;
mod pack;
mod receive;
pub use receive::{ReceiveOptions, ReceivedPack};
mod write;

use fori_core::{Error, HashKind, Id, ObjectKind, Reason, Result};
use std::fs;
use std::io::{self, Write};

use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default)]
pub struct StoreOptions {
    pub alternates: Vec<PathBuf>,
    /// None chooses Git's fast default; -1 selects the zlib default.
    pub compression: Option<i32>,
    pub fsync_loose: bool,
    /// Positive modes add permissions, negative modes replace them.
    pub shared_repository: i32,
    pub delta_cache_bytes: Option<usize>,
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
        if line.starts_with(b"\"") {
            return Err(Error::unsupported("quoted alternate path"));
        }
        let candidate = parent.join(std::ffi::OsStr::from_bytes(line));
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
    root.join(dir).join(name)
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
        Ok(Self { root, alternates, options: options.clone(), packs: pack::Packs::default() })
    }

    fn dirs(&self) -> impl Iterator<Item = &Path> {
        std::iter::once(self.root.as_path()).chain(self.alternates.iter().map(PathBuf::as_path))
    }

    fn get(&self, id: &Id<H>, mut output: Option<&mut impl Write>) -> Result<(ObjectKind, u64)> {
        for refresh in [false, true] {
            if let Some((kind, data)) = self.packed(id, refresh)? {
                if let Some(output) = output {
                    output.write_all(&data).map_err(|e| Error::io("write object", &self.root, e))?;
                }
                return Ok((kind, data.len() as u64));
            }
            for dir in self.dirs() {
                match loose::read(&loose_path(dir, id), id, output.as_deref_mut()) {
                    Err(e) if e.is_not_found() => continue,
                    other => return other,
                }
            }
        }
        Err(Reason::Missing(id.to_string()).into())
    }

    pub fn read(&self, id: &Id<H>, into: &mut Vec<u8>) -> Result<ObjectKind> {
        into.clear();
        self.stream(id, into)
    }
    pub fn stream(&self, id: &Id<H>, out: &mut impl Write) -> Result<ObjectKind> {
        self.get(id, Some(out)).map(|(kind, _)| kind)
    }
    pub fn header(&self, id: &Id<H>) -> Result<(ObjectKind, u64)> {
        self.get(id, None::<&mut io::Sink>)
    }
    pub fn contains(&self, id: &Id<H>) -> Result<bool> {
        for dir in self.dirs() {
            let path = loose_path(dir, id);
            if path.try_exists().map_err(|e| Error::io("stat", &path, e))? {
                return Ok(true);
            }
        }
        for idx in self.indexes(true)?.iter() {
            if idx.find(id)?.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn find_prefix(&self, digits: &[u8]) -> Result<Prefix<H>> {
        if !(4..=2 * H::LEN).contains(&digits.len()) || !digits.iter().all(u8::is_ascii_hexdigit) {
            return Ok(Prefix::None);
        }
        let lower = digits.to_ascii_lowercase();
        let (dir, prefix) = lower.split_at(2);
        let mut found = Prefix::None;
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
                if let Some(id) = Id::from_hex(full) {
                    if matches!(found,Prefix::One(other) if other!=id) {
                        return Ok(Prefix::Ambiguous);
                    }
                    found = Prefix::One(id);
                }
            }
        }
        full.fill(b'0');
        full.get_mut(..lower.len()).ok_or_else(|| Error::invalid("prefix"))?.copy_from_slice(&lower);
        let start = Id::parse(full)?;
        for idx in self.indexes(true)?.iter() {
            for i in idx.lower_bound(&start)?..idx.count {
                let id = idx.id(i)?;
                if !id.hex().as_str().as_bytes().starts_with(&lower) {
                    break;
                }
                if matches!(found,Prefix::One(other) if other!=id) {
                    return Ok(Prefix::Ambiguous);
                }
                found = Prefix::One(id);
            }
        }
        Ok(found)
    }
}
