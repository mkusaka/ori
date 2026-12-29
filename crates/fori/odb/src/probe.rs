use super::{ObjectStore, loose_path};
use fori_core::{Error, HashKind, Id, Result};
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;

fn bucket<H: HashKind>(id: &Id<H>) -> u8 {
    id.as_bytes().first().copied().unwrap_or_default()
}

/// A read-only walk can share the loose directory inventory across pages.
/// Keep only a bitmap: even repositories with millions of loose objects
/// still release each bucket's names once the page has been rendered.
pub struct Abbreviations<'a, H: HashKind> {
    store: &'a ObjectStore<H>,
    directories: Option<[bool; 256]>,
}

impl<H: HashKind> Abbreviations<'_, H> {
    pub fn widths(&mut self, ids: &[Id<H>], minimum: usize, widths: &mut [usize]) -> Result<()> {
        if self.directories.is_none() && ids.len() > 1 && minimum < H::LEN * 2 {
            self.directories = Some(self.store.fanout()?);
        }
        self.store.measure_widths(ids, minimum, widths, self.directories.as_ref())
    }
}

impl<H: HashKind> ObjectStore<H> {
    pub fn abbreviation_reader(&self) -> Abbreviations<'_, H> {
        Abbreviations { store: self, directories: None }
    }

    pub(super) fn fanout(&self) -> Result<[bool; 256]> {
        let mut dirs = [false; 256];
        for root in self.dirs() {
            let entries = fs::read_dir(root).map_err(|e| Error::io("list", root, e))?;
            for entry in entries {
                let name = entry.map_err(|e| Error::io("list", root, e))?.file_name();
                if let Some(name) = name.to_str()
                    && name.len() == 2
                    && let Ok(byte) = u8::from_str_radix(name, 16)
                {
                    dirs[usize::from(byte)] = true;
                }
            }
        }
        Ok(dirs)
    }

    /// One catalog observation for the whole question. Only stored copies
    /// count toward negotiation. Does not read object bodies.
    pub fn probe(&self, ids: &[Id<H>], present: &mut Vec<bool>) -> Result<()> {
        present.clear();
        if ids.is_empty() {
            return Ok(());
        }
        let catalog = self.indexes(false)?;
        let catalog = if catalog.changed() { self.indexes(true)? } else { catalog };
        if ids.len() >= 64 {
            for index in catalog.iter() {
                index.bulk()?;
            }
        }
        let mut loose = None;
        'id: for id in ids {
            for index in catalog.iter() {
                if index.find(id)?.is_some() && !super::temporary_pack(&index.path) {
                    present.push(true);
                    continue 'id;
                }
            }
            if ids.len() >= 32 && loose.is_none() {
                loose = Some(self.fanout()?);
            }
            if loose.as_ref().is_none_or(|dirs| dirs[usize::from(bucket(id))]) {
                for root in self.dirs() {
                    let path = loose_path(root, id);
                    if path.try_exists().map_err(|e| Error::io("stat", path, e))? {
                        present.push(true);
                        continue 'id;
                    }
                }
            }
            present.push(false);
        }
        Ok(())
    }

    /// Hex widths in request order. The caller supplies the configured or automatic minimum.
    pub fn abbreviations(&self, ids: &[Id<H>], minimum: usize, widths: &mut [usize]) -> Result<()> {
        self.measure_widths(ids, minimum, widths, None)
    }

    fn measure_widths(
        &self,
        ids: &[Id<H>],
        minimum: usize,
        widths: &mut [usize],
        directories: Option<&[bool; 256]>,
    ) -> Result<()> {
        if ids.len() != widths.len() {
            return Err(Error::invalid("wrong abbreviation count"));
        }
        let full = H::LEN * 2;
        widths.fill(minimum.clamp(4, full));
        if ids.is_empty() || minimum >= full {
            return Ok(());
        }
        let catalog = self.indexes(false)?;
        let catalog = if catalog.changed() { self.indexes(true)? } else { catalog };
        let mut plan: Vec<_> = ids.iter().zip(widths).filter(|(id, _)| !id.is_null()).collect();
        plan.sort_unstable_by_key(|(id, _)| bucket(id));
        let mut loose = Vec::new();
        for group in plan.chunk_by_mut(|a, b| bucket(a.0) == bucket(b.0)) {
            let Some((first, _)) = group.first() else { continue };
            loose.clear();
            let hex = first.hex();
            let prefix = hex.as_bytes().get(..2).ok_or_else(|| Error::unsupported("hash length"))?;
            let mut buf = [0; 64];
            let name = buf.get_mut(..full).ok_or_else(|| Error::unsupported("hash length"))?;
            name.split_at_mut(2).0.copy_from_slice(prefix);
            let absent = directories.and_then(|dirs| dirs.get(usize::from(bucket(first)))) == Some(&false);
            for root in self.dirs().take_while(|_| !absent) {
                let path = root.join(std::ffi::OsStr::from_bytes(prefix));
                let entries = match fs::read_dir(&path) {
                    Ok(entries) => entries,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(Error::io("list", path, e)),
                };
                for entry in entries {
                    let file = entry.map_err(|e| Error::io("list", &path, e))?.file_name();
                    if file.as_bytes().len() == full - 2 {
                        name.split_at_mut(2).1.copy_from_slice(file.as_bytes());
                        if let Some(id) = Id::<H>::from_hex(name) {
                            loose.push(id);
                        }
                    }
                }
            }
            loose.sort_unstable();
            loose.dedup();
            for (id, width) in group {
                let i = loose.partition_point(|other| other < *id);
                neighbors(id, width, (i, loose.get(i) == Some(*id)), loose.len(), |i| {
                    loose.get(i).copied().ok_or_else(|| Error::corrupt("loose position"))
                })?;
                for index in catalog.iter() {
                    neighbors(id, width, index.lower_bound(id)?, index.count, |i| index.id(i))?;
                }
            }
        }
        Ok(())
    }
}

// Only the predecessor and successor can share the longest prefix.
fn neighbors<H: HashKind>(
    id: &Id<H>,
    width: &mut usize,
    (mut at, matched): (usize, bool),
    count: usize,
    get: impl Fn(usize) -> Result<Id<H>>,
) -> Result<()> {
    let mut extend = |other: Id<H>| {
        for (i, (a, b)) in id.as_bytes().iter().zip(other.as_bytes()).enumerate() {
            if a != b {
                *width = (*width).max(2 * i + if a >> 4 == b >> 4 { 2 } else { 1 });
                break;
            }
        }
    };
    if at > 0 {
        extend(get(at - 1)?);
    }
    if matched {
        at += 1;
    }
    if at < count {
        extend(get(at)?);
    }
    Ok(())
}

#[test]
fn abbreviations_read_only_the_neighbors() -> Result<()> {
    let id = Id::<fori_core::Sha1>::null();
    let mut next = [0; 20];
    next[2] = 1;
    for matched in [true, false] {
        let mut width = 4;
        neighbors(&id, &mut width, (0, matched), 2, |row| {
            assert_eq!(row, usize::from(matched));
            Ok(Id::from_bytes(&next).unwrap())
        })?;
        assert_eq!(width, 6);
    }
    Ok(())
}
