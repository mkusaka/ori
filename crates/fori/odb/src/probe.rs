use super::ObjectStore;
use fori_core::{Error, HashKind, Id, Result};
use std::collections::hash_map::Entry;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;

/// Negative filter for the loose names already enumerated by read-only fsck.
/// A hit is not proof of a copy. Never used to authorize writes or pruning.
pub struct LooseInventory([u64; 1024]);

impl Default for LooseInventory {
    fn default() -> Self {
        Self([0; 1024])
    }
}
impl LooseInventory {
    fn bit<H: HashKind>(id: &Id<H>) -> (usize, u64) {
        let bytes = id.as_bytes();
        let prefix = usize::from(u16::from_be_bytes([bytes[0], bytes[1]]));
        (prefix / 64, 1 << (prefix % 64))
    }
    pub fn record<H: HashKind>(&mut self, id: &Id<H>) {
        let (word, bit) = Self::bit(id);
        self.0[word] |= bit;
    }
    pub(super) fn possible<H: HashKind>(&self, id: &Id<H>) -> bool {
        let (word, bit) = Self::bit(id);
        self.0[word] & bit != 0
    }
}

fn bucket<H: HashKind>(id: &Id<H>) -> u8 {
    id.as_bytes().first().copied().unwrap_or_default()
}

/// A read-only walk shares the loose directory inventory across pages. Like
/// Git, it lists each directory once; most have few names or none.
pub struct Abbreviations<'a, H: HashKind> {
    store: &'a ObjectStore<H>,
    loose: Loose<H>,
}
pub(super) type Loose<H> = std::collections::HashMap<u8, Vec<Id<H>>>;

/// Pack evidence scoped to a single tree build. Loose objects are still
/// checked by name and the caller retries misses immediately by object ID.
pub struct TreePresence<'a, H: HashKind> {
    store: &'a ObjectStore<H>,
    catalog: Option<super::pack::Catalog<H>>,
    packed: Vec<Id<H>>,
}

impl<H: HashKind> TreePresence<'_, H> {
    pub fn probe(&mut self, ids: &[Id<H>], present: &mut Vec<bool>) -> Result<()> {
        if self.catalog.is_none() && !ids.is_empty() {
            self.catalog = Some(self.store.current_indexes()?);
        }
        present.clear();
        if let Some(catalog) = &self.catalog {
            self.store.probe_with(catalog, ids, present, |id| self.packed.push(id))?;
        }
        Ok(())
    }

    pub(super) fn same_store(&self, store: &ObjectStore<H>) -> bool {
        std::ptr::eq(self.store, store)
    }

    pub(super) fn finish(&self) -> Result<()> {
        if !self.packed.is_empty() && self.catalog.as_ref().is_some_and(|snapshot| snapshot.changed()) {
            let catalog = self.store.indexes(true)?;
            let mut present = Vec::new();
            self.store.probe_with(&catalog, &self.packed, &mut present, |_| {})?;
            for (id, found) in self.packed.iter().zip(present) {
                if !found {
                    self.store.require_stored(id)?;
                }
            }
        }
        Ok(())
    }
}

impl<H: HashKind> Abbreviations<'_, H> {
    pub fn widths(&mut self, ids: &[Id<H>], minimum: usize, widths: &mut [usize]) -> Result<()> {
        if self.store.shows() {
            return self.store.abbreviations(ids, minimum, widths);
        }
        self.store.measure_widths(ids, minimum, widths, &mut self.loose)
    }
}

impl<H: HashKind> ObjectStore<H> {
    /// Retry a presence miss by name; the object may now live in another pack.
    pub fn require_stored(&self, id: &Id<H>) -> Result<()> {
        let info = self.reader().stored_header(id)?;
        if info == (fori_core::ObjectKind::Tree, 0) && !self.stored(id)? {
            return Err(id.missing());
        }
        Ok(())
    }

    pub fn tree_presence(&self) -> TreePresence<'_, H> {
        TreePresence { store: self, catalog: None, packed: Vec::new() }
    }

    pub fn abbreviation_reader(&self) -> Abbreviations<'_, H> {
        Abbreviations { store: self, loose: Loose::new() }
    }

    pub(super) fn fanout(&self) -> Result<[bool; 256]> {
        fori_core::trace::count("odb", "fanout-inventory");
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
        let catalog = self.current_indexes()?;
        self.probe_with(&catalog, ids, present, |_| {})
    }

    fn current_indexes(&self) -> Result<super::pack::Catalog<H>> {
        let catalog = self.indexes(false)?;
        if catalog.changed() { self.indexes(true) } else { Ok(catalog) }
    }

    fn probe_with(
        &self,
        catalog: &super::pack::Catalog<H>,
        ids: &[Id<H>],
        present: &mut Vec<bool>,
        mut packed: impl FnMut(Id<H>),
    ) -> Result<()> {
        if ids.len() >= 64 {
            for index in catalog.iter() {
                index.bulk()?;
            }
        }
        let mut loose = None;
        let mut unpacked = 0;
        let mut path = std::path::PathBuf::new();
        'id: for (n, id) in ids.iter().enumerate() {
            for index in catalog.iter() {
                if index.find(id)?.is_some() && !super::temporary_pack(&index.path) {
                    packed(*id);
                    present.push(true);
                    continue 'id;
                }
            }
            // A rebuilt tree often has only one new loose blob among many
            // packed entries. Don't list the object root for that one lookup.
            if ids.len() - n >= 24 && loose.is_none() {
                unpacked += 1;
                if unpacked == 8 {
                    loose = Some(self.fanout()?);
                }
            }
            present.push(
                loose.as_ref().is_none_or(|dirs| dirs[usize::from(bucket(id))]) && self.loose_exists(id, &mut path)?,
            );
        }
        Ok(())
    }

    /// Hex widths in request order. The caller supplies the configured or automatic minimum.
    pub fn abbreviations(&self, ids: &[Id<H>], minimum: usize, widths: &mut [usize]) -> Result<()> {
        // As in Git, a command that only shows lists each directory once, however
        // many commits it prints.
        if self.shows()
            && let Ok(mut listed) = self.packs.listed.lock()
        {
            return self.measure_widths(ids, minimum, widths, &mut listed);
        }
        self.measure_widths(ids, minimum, widths, &mut Loose::new())
    }

    fn measure_widths(&self, ids: &[Id<H>], minimum: usize, widths: &mut [usize], known: &mut Loose<H>) -> Result<()> {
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
        // Git extends the null ID as any other absent name. From seven digits
        // on, an object that begins with seven zeros is not looked for.
        let mut plan: Vec<_> = ids.iter().zip(widths).filter(|(id, _)| !id.is_null() || minimum < 7).collect();
        plan.sort_unstable_by_key(|(id, _)| bucket(id));
        for group in plan.chunk_by_mut(|a, b| bucket(a.0) == bucket(b.0)) {
            let Some((first, _)) = group.first() else { continue };
            let loose = match known.entry(bucket(first)) {
                Entry::Occupied(listed) => listed.into_mut(),
                Entry::Vacant(place) => place.insert(self.list_loose(first)?),
            };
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

    /// Sorted names in the directory of this object, of every object root.
    fn list_loose(&self, first: &Id<H>) -> Result<Vec<Id<H>>> {
        let (full, mut loose) = (H::LEN * 2, Vec::new());
        let hex = first.hex();
        let prefix = hex.as_bytes().get(..2).ok_or_else(|| Error::unsupported("hash length"))?;
        let mut buf = [0; 64];
        let name = buf.get_mut(..full).ok_or_else(|| Error::unsupported("hash length"))?;
        name.split_at_mut(2).0.copy_from_slice(prefix);
        for root in self.dirs() {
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
        Ok(loose)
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
