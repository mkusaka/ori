use super::{Layer, Load, MultiIndex, MultiPackPrefix, PackSlots, bytes, invalid, wide, word};
use crate::{ObjectStore, PackIndex};
use fori_core::{Error, FileDigest, HashKind, Id, Result};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

enum LayerUse<'a> {
    Storage,
    Inspect(&'a mut Option<PathBuf>),
}

fn reverse_marks(count: usize) -> Vec<u64> {
    vec![0; count.div_ceil(64)]
}

// RIDX entries are global, but each layer must permute only its own rows.
fn visit_reverse(reverse: &[u8], base: usize, mut visit: impl FnMut(usize) -> Result<()>) -> Result<()> {
    let (rows, tail) = reverse.as_chunks::<4>();
    if !tail.is_empty() {
        return Err(invalid());
    }
    let mut seen = reverse_marks(rows.len());
    for row in rows {
        let local = (u32::from_be_bytes(*row) as usize).checked_sub(base).ok_or_else(invalid)?;
        if local >= rows.len() {
            return Err(invalid());
        }
        let word = seen.get_mut(local / 64).ok_or_else(invalid)?;
        let bit = 1u64 << (local % 64);
        if *word & bit != 0 {
            return Err(invalid());
        }
        *word |= bit;
        visit(local)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;

impl<H: HashKind> ObjectStore<H> {
    /// Verify the on-disk MIDX against its constituent pack indexes, not
    /// against global object lookups (which might hit another copy).
    pub fn verify_multi_pack_index(&self, object_dir: &Path) -> Result<()> {
        self.visit_multi_pack_index(object_dir, |_, _| ()).map(|_| ())
    }

    /// Explicit verification also opens the packs selected by object rows.
    /// A duplicate name with no rows needs its index checked, but not its body.
    /// Report the active optional bitmap for fsck without opening it. Storage
    /// consumers instead validate every associated bitmap before using a layer.
    pub fn verify_multi_pack_entries(&self, object_dir: &Path) -> Result<(usize, u64, Option<PathBuf>)> {
        let mut checked = std::collections::HashSet::new();
        let mut count = 0u64;
        let mut frames = Ok(());
        let mut bitmap = None;
        let packs = self.visit_layers(
            object_dir,
            None,
            LayerUse::Inspect(&mut bitmap),
            |_, index, slot| {
                count += 1;
                if frames.is_ok() && checked.insert(slot) {
                    frames = crate::pack::frame_end(index).map(|_| ());
                }
            },
            |_, _, _| Ok(()),
            |_| (),
        )?;
        frames?;
        Ok((packs.len(), count, bitmap))
    }

    /// Return pack checksums in MIDX order and report each selected object
    /// with the checksum of its pack. Callers must discard partial results
    /// on error; these rows do not authorize retiring any pack by themselves.
    pub fn visit_multi_pack_index(&self, object_dir: &Path, visit: impl FnMut(Id<H>, Id<H>)) -> Result<Vec<Id<H>>> {
        self.visit_multi_pack_base(object_dir, None, None, visit, |_, _| {})
    }

    /// Return every pack path in MIDX order, including packs with no selected
    /// rows. Sidecars belong to names, not checksums. Discard partial results on error.
    pub fn visit_multi_pack_paths(
        &self,
        object_dir: &Path,
        visit: impl FnMut(Id<H>, &Path),
    ) -> Result<Vec<std::path::PathBuf>> {
        Ok(self.visit_multi_pack_prefix_paths(object_dir, None, false, |_, _| Ok(None), visit)?.paths)
    }

    /// As for visit_multi_pack_paths, stopping at a detached writer's base.
    /// When collecting order, request a pinned .rev only for layers without RIDX.
    pub fn visit_multi_pack_prefix_paths(
        &self,
        object_dir: &Path,
        through: Option<Id<H>>,
        bitmap: bool,
        mut external: impl FnMut(Id<H>, usize) -> Result<Option<Vec<u8>>>,
        mut visit: impl FnMut(Id<H>, &Path),
    ) -> Result<MultiPackPrefix<H>> {
        let mut order = Vec::new();
        let mut missing = None;
        let paths = self.visit_layers(
            object_dir,
            through,
            LayerUse::Storage,
            |id, index, _| visit(id, &index.path),
            |sum, layer, base| {
                // Git checks newest first. Keep validating newer layers at their
                // actual global offsets, never the length of a partial order.
                if bitmap && !layer.append_order(sum, base, &mut order, &mut external)? {
                    missing = Some(sum);
                }
                Ok(())
            },
            |index| index.path.clone(),
        )?;
        Ok(MultiPackPrefix { paths, order: missing.map_or(Ok(order), Err) })
    }

    /// Verified physical paths in chain order, including zero-row members.
    /// Report the checksum, object count and pack count of each layer.
    pub fn multi_pack_layout(
        &self,
        object_dir: &Path,
        mut layer_end: impl FnMut(Id<H>, usize, usize),
    ) -> Result<Vec<std::path::PathBuf>> {
        self.visit_layers(
            object_dir,
            None,
            LayerUse::Storage,
            |_, _, _| {},
            |sum, layer, _| {
                layer_end(sum, layer.count, layer.packs.len());
                Ok(())
            },
            |index| index.path.clone(),
        )
    }

    /// As for multi_pack_layout, also resolve each absorbed layer's preferred
    /// physical pack slot. Request the pinned .rev by checksum and expected
    /// byte length only if an absorbed layer has no embedded RIDX.
    pub fn multi_pack_rollup(
        &self,
        object_dir: &Path,
        tip: Id<H>,
        mut external: impl FnMut(Id<H>, usize) -> Result<Option<Vec<u8>>>,
        mut layer_end: impl FnMut(Id<H>, usize, usize, Option<usize>),
    ) -> Result<Vec<std::path::PathBuf>> {
        self.visit_layers(
            object_dir,
            None,
            LayerUse::Storage,
            |_, _, _| {},
            |sum, layer, base| {
                let preferred = if sum == tip {
                    None
                } else {
                    layer
                        .visit_order(sum, base, &mut external, |_| Ok(()))?
                        .map(|row| layer.owner_slot(row))
                        .transpose()?
                };
                layer_end(sum, layer.count, layer.packs.len(), preferred);
                Ok(())
            },
            |index| index.path.clone(),
        )
    }

    /// Verify a prefix and optionally recover its global pseudo-pack order.
    pub fn visit_multi_pack_base(
        &self,
        object_dir: &Path,
        through: Option<Id<H>>,
        mut order: Option<&mut Vec<Id<H>>>,
        mut visit: impl FnMut(Id<H>, Id<H>),
        mut layer_end: impl FnMut(Id<H>, usize),
    ) -> Result<Vec<Id<H>>> {
        self.visit_layers(
            object_dir,
            through,
            LayerUse::Storage,
            |id, index, _| visit(id, index.checksum()),
            |sum, layer, _| {
                if let Some(order) = order.as_deref_mut()
                    && !layer.append_order(sum, order.len(), order, |_, _| Ok(None))?
                {
                    return Err(invalid());
                }
                layer_end(sum, layer.count);
                Ok(())
            },
            PackIndex::checksum,
        )
    }

    fn visit_layers<T>(
        &self,
        object_dir: &Path,
        through: Option<Id<H>>,
        mut usage: LayerUse<'_>,
        mut visit: impl FnMut(Id<H>, &PackIndex<H>, usize),
        mut layer_end: impl FnMut(Id<H>, &Layer, usize) -> Result<()>,
        member: impl Fn(&PackIndex<H>) -> T,
    ) -> Result<Vec<T>> {
        // Catalog paths are canonical even if the caller opened the repository
        // via a symlink (for example a system temporary directory).
        let root = object_dir.canonicalize().map_err(|e| Error::io("open object directory", object_dir, e))?;
        let dir = root.join("pack");
        let exists = |name: &str| {
            let path = dir.join(name);
            path.try_exists().map_err(|e| Error::io("stat", &path, e))
        };
        if !exists("multi-pack-index")? && !exists("multi-pack-index.d/multi-pack-index-chain")? {
            return Ok(Vec::new());
        }
        let catalog = self.indexes(false)?;
        let indexes = &catalog.indexes;
        let midx = match usage {
            LayerUse::Storage => MultiIndex::load(&dir, indexes),
            LayerUse::Inspect(_) => MultiIndex::read(&dir, indexes, &mut PackSlots::default(), None, Load::Inspect),
        }?
        .ok_or_else(invalid)?;
        let dir = if midx.incremental { dir.join("multi-pack-index.d") } else { dir };
        let mut packs = Vec::new();
        let mut prefix = 0usize;
        for layer in &midx.layers {
            packs.extend(Self::verify_layer(layer, indexes, &dir, &mut usage, &mut visit)?.into_iter().map(&member));
            let data = layer.data.all()?;
            let checksum = Id::from_bytes(data.get(data.len().saturating_sub(H::LEN)..).ok_or_else(invalid)?)
                .ok_or_else(invalid)?;
            layer_end(checksum, layer, prefix)?;
            prefix = prefix.checked_add(layer.count).ok_or_else(invalid)?;
            if through == Some(checksum) {
                return Ok(packs);
            }
        }
        if through.is_some() {
            return Err(Error::invalid("could not find base MIDX"));
        }
        Ok(packs)
    }

    /// A bitmap requires every pack, unlike an individual object lookup.
    /// Retry once with a fresh catalog if publication raced the directory scan.
    pub fn bitmap_names(&self, root: &Path, checksum: Id<H>) -> Result<Vec<Id<H>>> {
        let dir = root.join("pack");
        for refresh in [false, true] {
            let catalog = self.indexes(refresh)?;
            let indexes = &catalog.indexes;
            let midx = MultiIndex::load(&dir, indexes)?.ok_or_else(invalid)?;
            let [layer] = midx.layers.as_slice() else { return Err(invalid()) };
            if midx.incremental || !layer.data.all()?.ends_with(checksum.as_bytes()) {
                return Err(invalid());
            }
            if let Some(pack) = &layer.first_missing {
                let _ = writeln!(std::io::stderr().lock(), "warning: could not open pack {}", pack.to_string_lossy());
                continue;
            }
            let mut names = Vec::new();
            Self::verify_layer(layer, indexes, &dir, &mut LayerUse::Storage, &mut |id, _, _| names.push(id))?;
            return Ok(names);
        }
        Err(invalid())
    }

    /// Visit the actual owner of each flat MIDX row. The first pseudo-pack
    /// position identifies the preferred pack, not the first PNAM slot.
    pub fn visit_bitmap_sources(
        &self,
        dir: &Path,
        mut visit: impl FnMut(Id<H>, Id<H>, bool),
    ) -> Result<(Id<H>, usize)> {
        let catalog = self.indexes(false)?;
        let indexes = &catalog.indexes;
        let midx = MultiIndex::load(dir, indexes)?.ok_or_else(invalid)?;
        let [layer] = midx.layers.as_slice() else { return Err(invalid()) };
        if midx.incremental {
            return Err(invalid());
        }
        let slot = layer.preferred_slot(0)?.ok_or_else(invalid)?;
        let data = layer.data.all()?;
        let first = layer.packs.get(slot).copied().flatten().ok_or_else(invalid)?;
        indexes.get(first).ok_or_else(invalid)?;
        Self::verify_layer(layer, indexes, dir, &mut LayerUse::Storage, &mut |id, index, pack| {
            visit(id, index.checksum(), pack == first);
        })?;
        let binding =
            Id::from_bytes(data.get(data.len().saturating_sub(H::LEN)..).ok_or_else(invalid)?).ok_or_else(invalid)?;
        Ok((binding, layer.count))
    }

    /// Expiry is by pack name, not checksum: two names may have identical bytes.
    pub fn unused_multi_pack_paths(
        &self,
        dir: &Path,
    ) -> Result<(usize, std::collections::HashSet<std::path::PathBuf>)> {
        let catalog = self.indexes(false)?;
        let indexes = &catalog.indexes;
        let midx = MultiIndex::load(dir, indexes)?.ok_or_else(invalid)?;
        let [layer] = midx.layers.as_slice() else { return Err(invalid()) };
        if midx.incremental {
            return Err(invalid());
        }
        // Equal full paths share the first catalog slot, even for duplicate PNAM entries.
        let mut unused = std::collections::HashSet::with_capacity(layer.packs.len());
        for slot in &layer.packs {
            let pack = slot.ok_or_else(invalid)?;
            indexes.get(pack).ok_or_else(invalid)?;
            unused.insert(pack);
        }
        Self::verify_layer(layer, indexes, dir, &mut LayerUse::Storage, &mut |_, _, pack| {
            unused.remove(&pack);
        })?;
        let paths = unused.into_iter().map(|pack| Ok(indexes.get(pack).ok_or_else(invalid)?.path.clone()));
        Ok((layer.packs.len(), paths.collect::<Result<_>>()?))
    }

    fn verify_layer<'a>(
        midx: &Layer,
        indexes: &'a [super::Slot<H>],
        dir: &Path,
        usage: &mut LayerUse<'_>,
        visit: &mut impl FnMut(Id<H>, &PackIndex<H>, usize),
    ) -> Result<Vec<&'a PackIndex<H>>> {
        let end = midx.data.len().checked_sub(H::LEN).ok_or_else(invalid)?;
        let (body, checksum) = midx.data.all()?.split_at(end);
        let mut digest = H::File::default();
        digest.update(body);
        let sum = digest.finish();
        if midx.count == 0 {
            return Err(Error::corrupt("the midx contains no oid"));
        }
        if let Some(slot) = midx.packs.iter().position(Option::is_none) {
            return Err(Error::corrupt(format!("failed to load pack in position {slot}")));
        }
        let offsets = body.get(midx.offsets.clone()).ok_or_else(invalid)?;
        let large = body.get(midx.large.clone()).ok_or_else(invalid)?;
        let fan = midx.chunk(b"OIDF", 1024)?;
        let names = body.get(midx.names.clone()).ok_or_else(invalid)?;
        let mut next_rows = vec![None; indexes.len()];
        let mut last = None;
        let mut cursor = 0;
        for bucket in 0..256 {
            let stop = word(fan, bucket * 4)?;
            if stop < cursor || stop > midx.count {
                return Err(invalid());
            }
            while cursor < stop {
                let at = cursor.checked_mul(H::LEN).ok_or_else(invalid)?;
                let digits = names.get(at..).and_then(|s| s.get(..H::LEN)).ok_or_else(invalid)?;
                let id = Id::<H>::from_bytes(digits).ok_or_else(invalid)?;
                if digits.first().copied().map(usize::from) != Some(bucket) || last.is_some_and(|old| old >= id) {
                    return Err(Error::corrupt(format!("oid lookup out of order at oid[{cursor}] = {id}")));
                }
                // Read the row being checked directly. A binary search for
                // this ID would assume the rest of the table is sorted.
                let at = cursor.checked_mul(8).ok_or_else(invalid)?;
                let slot = word(offsets, at)?;
                let pack = midx.packs.get(slot).copied().flatten().ok_or_else(|| {
                    Error::corrupt(format!("bad pack-int-id: {slot} ({} total packs)", midx.packs.len()))
                })?;
                let offset = object_offset(offsets, large, at)?;
                let index = indexes.get(pack).and_then(super::Slot::loaded).ok_or_else(invalid)?;
                let next = next_rows.get_mut(pack).ok_or_else(invalid)?;
                // Dense MIDX runs have the same order as their pack index.
                // A misplaced or unsorted name must still use the normal lookup.
                let row = next.get_or_insert_with(|| if index.verify_names().is_ok() { 0 } else { usize::MAX });
                let actual = if *row < index.count() && index.id(*row)? == id {
                    let actual = index.offset(*row)?;
                    *row += 1;
                    actual
                } else if let Some((found, actual)) = index.find_row(&id)? {
                    if *row != usize::MAX {
                        *row = found + 1;
                    }
                    actual
                } else {
                    0
                };
                if actual != offset || actual == 0 {
                    return Err(Error::corrupt(format!(
                        "incorrect object offset for oid[{cursor}] = {id}: {offset:x} != {actual:x}"
                    )));
                }
                visit(id, index, pack);
                last = Some(id);
                cursor += 1;
            }
        }
        if checksum != sum.as_bytes() {
            return Err(Error::corrupt("incorrect checksum"));
        }
        let bitmap = format!("multi-pack-index-{sum}.bitmap");
        match usage {
            LayerUse::Storage => {
                crate::bitmap::verify_checksum::<H>(&dir.join(&bitmap)).map_err(|err| match err.reason() {
                    fori_core::Reason::Corrupt(_) => Error::corrupt(format!("invalid bitmap checksum: {bitmap}")),
                    _ => err,
                })?
            }
            // Layers are visited oldest first. Only the last bitmap is active.
            LayerUse::Inspect(tip) => **tip = Some(dir.join(bitmap)),
        }
        midx.packs
            .iter()
            .map(|slot| {
                let index = indexes.get(slot.ok_or_else(invalid)?).and_then(super::Slot::loaded).ok_or_else(invalid)?;
                index.verify_checksum()?;
                Ok(index)
            })
            .collect()
    }
}

fn object_offset(offsets: &[u8], large: &[u8], at: usize) -> Result<u64> {
    let raw = word(offsets, at + 4)?;
    if !large.is_empty() && raw >= 0x8000_0000 {
        wide(large, (raw & 0x7fff_ffff).checked_mul(8).ok_or_else(invalid)?)
    } else {
        Ok(raw as u64)
    }
}

fn put(out: &mut Vec<u8>, value: usize) -> Result<()> {
    out.extend_from_slice(&u32::try_from(value).map_err(|_| invalid())?.to_be_bytes());
    Ok(())
}

enum RowUse<'a, H: HashKind> {
    Ordinary,
    Count(&'a mut Vec<(PathBuf, usize)>),
    Compact(&'a HashMap<Id<H>, usize>),
}

impl<H: HashKind> PackIndex<H> {
    /// Merge sorted pack indexes. The heap holds just one cursor per pack;
    /// copies of the same object are resolved before appending a row.
    pub fn encode_multi_pack_index<'a>(
        indexes: impl Iterator<Item = &'a Self>,
        version: u8,
        preferred: Option<&[u8]>,
        counts: Option<&mut Vec<(PathBuf, usize)>>,
    ) -> Result<Vec<u8>> {
        Self::encode_index(
            indexes,
            version,
            preferred,
            None,
            |_| false,
            |_| false,
            counts.map_or(RowUse::Ordinary, RowUse::Count),
        )
    }

    /// A layer has its own pack slots, but cannot repeat an object in its base.
    pub fn encode_multi_pack_layer<'a>(
        indexes: impl Iterator<Item = &'a Self>,
        version: u8,
        preferred: Option<&[u8]>,
        in_base: impl Fn(Id<H>) -> bool,
    ) -> Result<Vec<u8>> {
        Self::encode_index(indexes, version, preferred, None, |_| false, in_base, RowUse::Ordinary)
    }

    /// Prefer fresh copies over rows inherited from the last index, even
    /// when the packs have identical timestamps. An explicit preference wins.
    pub fn encode_updated_multi_pack_index<'a>(
        indexes: impl Iterator<Item = &'a Self>,
        version: u8,
        preferred: Option<&[u8]>,
        inherited: impl Fn(&Path) -> bool,
    ) -> Result<Vec<u8>> {
        Self::encode_index(indexes, version, preferred, None, inherited, |_| false, RowUse::Ordinary)
    }

    /// Return the exact pseudo-pack permutation encoded in RIDX alongside
    /// the MIDX. A bitmap must use this order, not index or filesystem order.
    pub fn encode_bitmapped_multi_pack_index<'a>(
        indexes: impl Iterator<Item = &'a Self>,
        version: u8,
        preferred: &[u8],
    ) -> Result<(Vec<u8>, Vec<usize>)> {
        Self::encode_bitmapped_multi_pack_layer(indexes, version, preferred, &std::collections::HashSet::new())
    }

    pub fn encode_bitmapped_multi_pack_layer<'a>(
        indexes: impl Iterator<Item = &'a Self>,
        version: u8,
        preferred: &[u8],
        base: &std::collections::HashSet<Id<H>>,
    ) -> Result<(Vec<u8>, Vec<usize>)> {
        let mut inverse = Vec::new();
        let bytes = Self::encode_index(
            indexes,
            version,
            Some(preferred),
            Some((base.len(), &mut inverse)),
            |_| false,
            |id| base.contains(&id),
            RowUse::Ordinary,
        )?;
        Ok((bytes, inverse))
    }

    /// Preserve the supplied pack order and each verified row's original owner.
    /// Objects not selected in the compacted layers must not enter the output.
    pub fn encode_compacted_layer<'a>(
        indexes: impl Iterator<Item = &'a Self>,
        owners: &HashMap<Id<H>, usize>,
        inverse: Option<(usize, &mut Vec<usize>)>,
    ) -> Result<Vec<u8>> {
        Self::encode_index(indexes, 2, None, inverse, |_| false, |_| false, RowUse::Compact(owners))
    }

    fn encode_index<'a>(
        indexes: impl Iterator<Item = &'a Self>,
        version: u8,
        preferred: Option<&[u8]>,
        inverse: Option<(usize, &mut Vec<usize>)>,
        inherited: impl Fn(&Path) -> bool,
        in_base: impl Fn(Id<H>) -> bool,
        row_use: RowUse<'_, H>,
    ) -> Result<Vec<u8>> {
        if !matches!(version, 1 | 2) {
            return Err(Error::invalid("unknown MIDX version"));
        }
        let mut packs = indexes.collect::<Vec<_>>();
        if packs.is_empty() {
            return Err(Error::invalid("no pack files to index"));
        }
        let (owners, mut counts) = match row_use {
            RowUse::Ordinary => (None, None),
            RowUse::Count(counts) => (None, Some(counts)),
            RowUse::Compact(owners) => (Some(owners), None),
        };
        if owners.is_none() {
            packs.sort_unstable_by_key(|p| p.path.file_name());
        }
        if let Some(counts) = &mut counts {
            counts.clear();
            counts.extend(packs.iter().map(|pack| (pack.path.clone(), 0)));
        }
        let mut queue = BinaryHeap::new();
        let mut filenames = Vec::new();
        let mut found = preferred.is_none();
        let mut previous = None;
        for (slot, pack) in packs.iter().enumerate() {
            pack.verify_checksum()?;
            let path = &pack.path;
            let name = path.file_name().ok_or_else(invalid)?.as_bytes();
            let stem = name.strip_suffix(b".pack").ok_or_else(invalid)?;
            if previous == Some(stem) {
                return Err(invalid());
            }
            previous = Some(stem);
            filenames.extend_from_slice(stem);
            filenames.extend_from_slice(b".idx\0");
            let chosen = preferred == Some(stem);
            found |= chosen;
            if pack.count() != 0 {
                let mtime = path.metadata().map_err(|e| Error::io("stat", path, e))?.mtime();
                let priority = (!chosen, inherited(path));
                queue.push(Reverse((pack.id(0)?, priority, Reverse(mtime), slot, 0usize)));
            } else if chosen {
                return Err(Error::invalid("preferred pack is empty"));
            }
        }
        if !found {
            return Err(Error::invalid("preferred pack not found"));
        }
        while !filenames.len().is_multiple_of(4) {
            filenames.push(0);
        }
        let mut names = Vec::new();
        let mut fan = [0usize; 256];
        let mut offsets = Vec::new();
        let mut high = Vec::new();
        let mut high_positions = Vec::new();
        let mut order = Vec::new();
        let mut need_high = false;
        let mut last = None;
        while let Some(Reverse((id, secondary, time, slot, row))) = queue.pop() {
            let pack = packs.get(slot).ok_or_else(invalid)?;
            if last != Some(id) && !in_base(id) && owners.is_none_or(|map| map.get(&id) == Some(&slot)) {
                let bucket = usize::from(*id.as_bytes().first().ok_or_else(invalid)?);
                *fan.get_mut(bucket).ok_or_else(invalid)? += 1;
                names.extend_from_slice(id.as_bytes());
                if let Some(counts) = &mut counts {
                    counts.get_mut(slot).ok_or_else(invalid)?.1 += 1;
                }
                put(&mut offsets, slot)?;
                let offset = pack.offset(row)?;
                if inverse.is_some() {
                    order.push((secondary, slot, offset, order.len()));
                }
                if offset >= 1 << 31 {
                    need_high |= offset > u64::from(u32::MAX);
                    high_positions.push(offsets.len());
                    high.extend_from_slice(&offset.to_be_bytes());
                }
                offsets.extend_from_slice(&(offset as u32).to_be_bytes());
                last = Some(id);
            }
            let next = row.checked_add(1).ok_or_else(invalid)?;
            if next < pack.count() {
                let following = pack.id(next)?;
                if following <= id {
                    return Err(invalid());
                }
                queue.push(Reverse((following, secondary, time, slot, next)));
            }
        }
        let mut fanout = Vec::with_capacity(1024);
        let mut total = 0usize;
        for n in fan {
            total = total.checked_add(n).ok_or_else(invalid)?;
            put(&mut fanout, total)?;
        }
        if owners.is_some_and(|map| map.len() != total) {
            return Err(invalid());
        }
        if need_high {
            // LOFF changes the meaning of every offset with bit 31 set.
            for (j, pos) in high_positions.into_iter().enumerate() {
                let index = u32::try_from(j).map_err(|_| invalid())?;
                if index >= 1 << 31 {
                    return Err(invalid());
                }
                let dest = offsets.get_mut(pos..).and_then(|tail| tail.first_chunk_mut::<4>()).ok_or_else(invalid)?;
                *dest = (index | 1 << 31).to_be_bytes();
            }
        }
        let mut chunks = vec![(*b"PNAM", filenames), (*b"OIDF", fanout), (*b"OIDL", names), (*b"OOFF", offsets)];
        if need_high {
            chunks.push((*b"LOFF", high));
        }
        if let Some((base, inverse)) = inverse {
            order.sort_unstable();
            let mut reverse = Vec::new();
            let mut ranges = vec![(0usize, 0usize); packs.len()];
            for (_, slot, _, row) in order {
                let (first, count) = ranges.get_mut(slot).ok_or_else(invalid)?;
                if *count == 0 {
                    *first = base.checked_add(inverse.len()).ok_or_else(invalid)?;
                }
                *count += 1;
                inverse.push(row);
                put(&mut reverse, base.checked_add(row).ok_or_else(invalid)?)?;
            }
            let mut bitmapped = Vec::new();
            for (first, count) in ranges {
                put(&mut bitmapped, first)?;
                put(&mut bitmapped, count)?;
            }
            chunks.push((*b"RIDX", reverse));
            chunks.push((*b"BTMP", bitmapped));
        }
        let mut out = b"MIDX".to_vec();
        out.extend_from_slice(&[version, if H::LEN == 20 { 1 } else { 2 }, chunks.len() as u8, 0]);
        put(&mut out, packs.len())?;
        let mut cursor = 24 + chunks.len() * 12;
        for (key, data) in &chunks {
            out.extend_from_slice(key);
            out.extend_from_slice(&(cursor as u64).to_be_bytes());
            cursor = cursor.checked_add(data.len()).ok_or_else(invalid)?;
        }
        put(&mut out, 0)?;
        out.extend_from_slice(&(cursor as u64).to_be_bytes());
        out.try_reserve_exact(cursor.checked_sub(out.len()).and_then(|n| n.checked_add(H::LEN)).ok_or_else(invalid)?)
            .map_err(|_| invalid())?;
        for (_, bytes) in chunks {
            out.extend_from_slice(&bytes);
        }
        let mut digest = H::File::default();
        digest.update(&out);
        out.extend_from_slice(digest.finish().as_bytes());
        Ok(out)
    }
}

impl Layer {
    fn visit_reverse(&self, base: usize, visit: impl FnMut(usize) -> Result<()>) -> Result<Option<usize>> {
        let Some(reverse) = self.optional_chunk(b"RIDX", self.count.checked_mul(4).ok_or_else(invalid)?)? else {
            return Ok(None);
        };
        // RIDX rows are global, but OOFF and pack slots are layer-local.
        visit_reverse(reverse, base, visit)?;
        Ok(Some(word(reverse, 0)?.checked_sub(base).ok_or_else(invalid)?))
    }

    fn preferred_slot(&self, base: usize) -> Result<Option<usize>> {
        self.visit_reverse(base, |_| Ok(()))?.map(|row| self.owner_slot(row)).transpose()
    }

    fn append_order<H: HashKind>(
        &self,
        sum: Id<H>,
        base: usize,
        order: &mut Vec<Id<H>>,
        external: impl FnMut(Id<H>, usize) -> Result<Option<Vec<u8>>>,
    ) -> Result<bool> {
        let names = self.data.all()?.get(self.names.clone()).ok_or_else(invalid)?;
        Ok(self
            .visit_order(sum, base, external, |row| {
                let at = row * H::LEN;
                order.push(Id::from_bytes(names.get(at..at + H::LEN).ok_or_else(invalid)?).ok_or_else(invalid)?);
                Ok(())
            })?
            .is_some())
    }

    fn visit_order<H: HashKind>(
        &self,
        sum: Id<H>,
        base: usize,
        mut external: impl FnMut(Id<H>, usize) -> Result<Option<Vec<u8>>>,
        mut visit: impl FnMut(usize) -> Result<()>,
    ) -> Result<Option<usize>> {
        if let Some(first) = self.visit_reverse(base, &mut visit)? {
            return Ok(Some(first));
        }
        let len = self.count.checked_mul(4).and_then(|n| n.checked_add(12 + 2 * H::LEN)).ok_or_else(invalid)?;
        let Some(data) = external(sum, len)? else { return Ok(None) };
        if data.len() != len {
            return Err(invalid());
        }
        // Unreadable headers give Git's missing-preference status. Never
        // authorize retirement with an unbound or damaged permutation.
        if !data.starts_with(b"RIDX\0\0\0\x01") || word(&data, 8)? != if H::LEN == 20 { 1 } else { 2 } {
            return Ok(None);
        }
        let (body, trailer) = data.split_at(data.len() - H::LEN);
        let (table, binding) = body.split_at(body.len() - H::LEN);
        let mut digest = H::File::default();
        digest.update(body);
        if binding != sum.as_bytes() || trailer != digest.finish().as_bytes() {
            return Err(Error::corrupt("invalid MIDX reverse index checksum"));
        }
        // External rows are local. Each pack must form one contiguous run
        // in increasing physical offset order, even with a valid checksum.
        let index = self.data.all()?;
        let offsets = index.get(self.offsets.clone()).ok_or_else(invalid)?;
        let large = index.get(self.large.clone()).ok_or_else(invalid)?;
        let mut started = vec![false; self.packs.len()];
        let mut previous = None;
        let reverse = table.get(12..).ok_or_else(invalid)?;
        visit_reverse(reverse, 0, |row| {
            let at = row.checked_mul(8).ok_or_else(invalid)?;
            let slot = word(offsets, at)?;
            let offset = object_offset(offsets, large, at)?;
            if std::mem::replace(started.get_mut(slot).ok_or_else(invalid)?, true)
                && !previous.is_some_and(|(pack, last)| pack == slot && last < offset)
            {
                return Err(Error::corrupt("invalid MIDX reverse index order"));
            }
            previous = Some((slot, offset));
            visit(row)
        })?;
        word(reverse, 0).map(Some)
    }

    fn owner_slot(&self, first: usize) -> Result<usize> {
        let offsets = self.data.all()?.get(self.offsets.clone()).ok_or_else(invalid)?;
        word(offsets, first.checked_mul(8).ok_or_else(invalid)?)
    }

    fn chunk(&self, name: &[u8; 4], len: usize) -> Result<&[u8]> {
        self.optional_chunk(name, len)?.ok_or_else(invalid)
    }

    fn optional_chunk(&self, name: &[u8; 4], len: usize) -> Result<Option<&[u8]>> {
        let mut fan = None;
        let data = self.data.all()?;
        let count = usize::from(*data.get(6).ok_or_else(invalid)?);
        for i in 0..count {
            let at = 12 + 12 * i;
            if bytes::<4>(data, at)? == *name {
                let start = usize::try_from(wide(data, at + 4)?).map_err(|_| invalid())?;
                let end = usize::try_from(wide(data, at + 16)?).map_err(|_| invalid())?;
                if end.checked_sub(start) != Some(len) || fan.is_some() {
                    return Err(invalid());
                }
                fan = Some(data.get(start..end).ok_or_else(invalid)?);
            }
        }
        Ok(fan)
    }
}
