//! BITM v1. Positions are physical pack order (pseudo-pack order for a MIDX),
//! but commit row headers use the lexicographic index.
use fori_core::{Error, FileDigest, HashKind, Id, ObjectKind, Result};
use fori_odb::{ObjectStore, PackIndex};
use std::{collections::BTreeMap, fs, path::Path};

#[cfg(test)]
mod tests;

fn invalid() -> Error {
    Error::corrupt("invalid reachability bitmap")
}

fn take<const N: usize>(data: &mut &[u8]) -> Result<[u8; N]> {
    let (value, rest) = data.split_first_chunk().ok_or_else(invalid)?;
    *data = rest;
    Ok(*value)
}

fn word(data: &mut &[u8]) -> Result<usize> {
    Ok(u32::from_be_bytes(take(data)?) as usize)
}

fn checked<H: HashKind>(path: &Path) -> Result<Vec<u8>> {
    let mut data = fs::read(path).map_err(|e| Error::io("read", path, e))?;
    let end = data.len().checked_sub(H::LEN).ok_or_else(invalid)?;
    let (body, tail) = data.split_at(end);
    let mut hash = H::File::default();
    hash.update(body);
    if hash.finish().as_bytes() != tail {
        if data.starts_with(b"BITM\0\x01") && data.get(7).is_some_and(|flags| flags & 0x34 == 0) {
            return Err(Error::corrupt("corrupt ewah bitmap"));
        }
        return Err(Error::corrupt("corrupted bitmap index"));
    }
    data.truncate(end);
    Ok(data)
}

// A row's declared size never controls allocation. Decode only the type
// masks and the requested commit's XOR chain, not every indexed closure.
fn row<'a>(data: &mut &'a [u8], limit: usize) -> Result<&'a [u8]> {
    let bits = word(data)?;
    let n = word(data)?;
    if bits.div_ceil(64) > limit || n == 0 {
        return Err(invalid());
    }
    let words = data.split_off(..n.checked_mul(8).ok_or_else(invalid)?).ok_or_else(invalid)?;
    if word(data)? >= n {
        return Err(invalid());
    }
    Ok(words)
}

fn nonzero(mut data: &[u8], limit: usize, mut visit: impl FnMut(usize, u64) -> Result<()>) -> Result<()> {
    let mut at = 0usize;
    while !data.is_empty() {
        let marker = u64::from_be_bytes(take(&mut data)?);
        let run = ((marker >> 1) & 0xffff_ffff) as usize;
        let literals = (marker >> 33) as usize;
        let end = at.checked_add(run).filter(|&n| n <= limit).ok_or_else(invalid)?;
        if marker & 1 != 0 {
            for i in at..end {
                visit(i, u64::MAX)?;
            }
        }
        at = end.checked_add(literals).filter(|&n| n <= limit).ok_or_else(invalid)?;
        for i in end..at {
            let word = u64::from_be_bytes(take(&mut data)?);
            if word != 0 {
                visit(i, word)?;
            }
        }
    }
    Ok(())
}

fn xor(data: &[u8], dest: &mut [u64]) -> Result<()> {
    nonzero(data, dest.len(), |i, word| {
        *dest.get_mut(i).ok_or_else(invalid)? ^= word;
        Ok(())
    })
}

type MidxOrder<H> = (Vec<Id<H>>, Vec<usize>);

fn midx<H: HashKind>(
    store: &ObjectStore<H>,
    dir: &Path,
    checksum: Id<H>,
    read_ridx: bool,
    data: &[u8],
) -> Result<Option<MidxOrder<H>>> {
    let pack = dir.join("pack");
    let mut count = None;
    let chunks = usize::from(*data.get(6).ok_or_else(invalid)?);
    let mut table = data.get(12..).ok_or_else(invalid)?;
    let mut reverse = None;
    for _ in 0..chunks {
        let tag = take::<4>(&mut table)?;
        let offset = usize::try_from(u64::from_be_bytes(take(&mut table)?)).map_err(|_| invalid())?;
        if &tag == b"OIDF" {
            let mut fanout = data.get(offset..).and_then(|s| s.get(1020..)).ok_or_else(invalid)?;
            count = Some(word(&mut fanout)?);
        }
        if read_ridx && &tag == b"RIDX" {
            let mut next = table.get(4..).ok_or_else(invalid)?;
            let end = usize::try_from(u64::from_be_bytes(take(&mut next)?)).map_err(|_| invalid())?;
            reverse = Some(data.get(offset..end).ok_or_else(invalid)?);
        }
    }
    // Check the chunk extent before the digest so a truncated RIDX can be
    // diagnosed. No order is consumed until the store verifies the MIDX.
    let expected = count.and_then(|n| n.checked_mul(4)).ok_or_else(invalid)?;
    if reverse.is_some_and(|bytes| bytes.len() != expected) {
        eprintln!("error: multi-pack-index reverse-index chunk is the wrong size");
        reverse = None;
    }
    let external;
    let (mut bytes, source) = if let Some(bytes) = reverse {
        (bytes, "midx")
    } else {
        let path = pack.join(format!("multi-pack-index-{checksum}.rev"));
        if !path.is_file() {
            eprintln!("warning: multi-pack bitmap is missing required reverse index");
            return Ok(None);
        }
        external = checked::<H>(&path)?;
        let mut input = external.as_slice();
        if &take::<8>(&mut input)? != b"RIDX\0\0\0\x01" || word(&mut input)? != if H::LEN == 20 { 1 } else { 2 } {
            return Err(invalid());
        }
        (input.strip_suffix(checksum.as_bytes()).ok_or_else(invalid)?, "rev")
    };
    let mut digest = H::File::default();
    digest.update(data.strip_suffix(checksum.as_bytes()).ok_or_else(invalid)?);
    if digest.finish() != checksum {
        return Err(invalid());
    }
    let names = store.bitmap_names(dir, checksum)?;
    if bytes.len() != names.len() * 4 {
        return Err(invalid());
    }
    let order = (0..names.len()).map(|_| word(&mut bytes)).collect::<Result<_>>()?;
    fori_core::trace::data("load_midx_revindex", "source", source);
    Ok(Some((names, order)))
}

fn header<H: HashKind>(input: &mut &[u8]) -> Result<(usize, Id<H>)> {
    if &take::<6>(input)? != b"BITM\0\x01" {
        return Err(invalid());
    }
    let flags = u16::from_be_bytes(take(input)?);
    if flags & !0x34 != 1 {
        return Err(Error::unsupported("bitmap extensions"));
    }
    let entries = word(input)?;
    let checksum = Id::from_bytes(input.split_off(..H::LEN).ok_or_else(invalid)?).ok_or_else(invalid)?;
    Ok((entries, checksum))
}

fn expand<T: AsRef<[u8]>>(
    rows: &[(usize, T)],
    mut cursor: usize,
    pos: usize,
    end: usize,
    words: &mut [u64],
) -> Result<()> {
    words.fill(0);
    loop {
        let (prev, bytes) = rows.get(cursor).ok_or_else(invalid)?;
        xor(bytes.as_ref(), words)?;
        if *prev == cursor {
            let tail = end % 64;
            if tail != 0 && words.last().is_some_and(|w| w >> tail != 0)
                || pos >= end
                || words.get(pos / 64).is_none_or(|w| w & (1 << (pos % 64)) == 0)
            {
                return Err(invalid());
            }
            return Ok(());
        }
        cursor = *prev;
    }
}

struct Group {
    members: Vec<usize>,
    closure: Vec<u8>,
    end: usize,
}

impl Group {
    fn visit(&self, mut visit: impl FnMut(usize, u64) -> Result<()>) -> Result<()> {
        // Check this closure, not the union: a previous hit must not
        // disguise an omitted member in this row.
        let mut members = self.members.iter().copied().peekable();
        nonzero(&self.closure, self.end.div_ceil(64), |n, bits| {
            if n == self.end / 64 && bits >> (self.end % 64) != 0 {
                return Err(invalid());
            }
            while let Some(pos) = members.next_if(|pos| pos / 64 == n) {
                if bits & (1 << (pos % 64)) == 0 {
                    return Err(invalid());
                }
            }
            visit(n, bits)
        })?;
        if members.next().is_some() {
            return Err(invalid());
        }
        Ok(())
    }
}

// Extension sizes use local counts, but both masks and the commit directory
// use global pseudo-pack positions. The closure may reach earlier layers.
fn groups(data: &[u8], base: usize, objects: usize, entries: usize) -> Result<(usize, Vec<Group>)> {
    let flags = *data.get(7).ok_or_else(invalid)?;
    let mut end = data.len();
    if flags & 4 != 0 {
        let fresh = objects.checked_sub(base).ok_or_else(invalid)?;
        end = end.checked_sub(fresh.checked_mul(4).ok_or_else(invalid)?).ok_or_else(invalid)?;
    }
    if flags & 16 != 0 {
        end = end.checked_sub(entries.checked_mul(16).ok_or_else(invalid)?).ok_or_else(invalid)?;
    }
    if flags & 32 == 0 {
        return Ok((end, Vec::new()));
    }
    let mut footer = data.get(end.checked_sub(24).ok_or_else(invalid)?..end).ok_or_else(invalid)?;
    let count = word(&mut footer)?;
    let commits = word(&mut footer)?;
    let offset = |bytes: &mut &[u8]| usize::try_from(u64::from_be_bytes(take(bytes)?)).map_err(|_| invalid());
    let table = offset(&mut footer)?;
    let start = end.checked_sub(offset(&mut footer)?).ok_or_else(invalid)?;
    let positions = (end - 24).checked_sub(count.checked_mul(8).ok_or_else(invalid)?).ok_or_else(invalid)?;
    let mut offsets = data.get(positions..end - 24).ok_or_else(invalid)?;
    let table = start.checked_add(table).filter(|&n| n <= positions).ok_or_else(invalid)?;
    let mut rows = data.get(start..table).ok_or_else(invalid)?;
    let mut starts = Vec::new();
    let mut masks = Vec::new();
    let mut result = Vec::new();
    for _ in 0..count {
        let at = offset(&mut offsets)?;
        if at != table - rows.len() {
            return Err(invalid());
        }
        starts.push(at);
        masks.push(row(&mut rows, objects.div_ceil(64))?);
        let closure = row(&mut rows, objects.div_ceil(64))?.to_vec();
        result.push(Group { members: Vec::new(), closure, end: objects });
    }
    if !rows.is_empty() {
        return Err(invalid());
    }
    let mut extra = data.get(table..positions).ok_or_else(invalid)?;
    let mut directory = extra.split_off(..commits.checked_mul(12).ok_or_else(invalid)?).ok_or_else(invalid)?;
    let mut next = base;
    while !directory.is_empty() {
        let pos = word(&mut directory)?;
        if !(next..objects).contains(&pos) {
            return Err(invalid());
        }
        next = pos + 1;
        let pointer = u64::from_be_bytes(take(&mut directory)?);
        let mut add = |at| {
            let index = starts.binary_search(&at).map_err(|_| invalid())?;
            let group = result.get_mut(index).ok_or_else(invalid)?;
            if group.members.last() == Some(&pos) {
                return Err(invalid());
            }
            group.members.push(pos);
            Ok(())
        };
        if pointer >> 63 == 0 {
            add(usize::try_from(pointer).map_err(|_| invalid())?)?;
        } else {
            // Shared members point to a packed list of absolute row offsets.
            if pointer & !(1 << 63) != (positions - extra.len()) as u64 {
                return Err(invalid());
            }
            let n = word(&mut extra)?;
            if n < 2 || n > count {
                return Err(invalid());
            }
            for _ in 0..n {
                add(offset(&mut extra)?)?;
            }
        }
    }
    if !extra.is_empty() {
        return Err(invalid());
    }
    // The directory bounds the expanded member lists even for a forged run.
    for (group, mask) in result.iter().zip(masks) {
        let mut positions = group.members.iter().copied();
        nonzero(mask, objects.div_ceil(64), |i, mut bits| {
            while bits != 0 {
                if positions.next() != Some(i * 64 + bits.trailing_zeros() as usize) {
                    return Err(invalid());
                }
                bits &= bits - 1;
            }
            Ok(())
        })?;
        if group.members.is_empty() || positions.next().is_some() {
            return Err(invalid());
        }
    }
    Ok((start, result))
}

/// Covered objects, then walked commits.
type Pair<H> = (Vec<Id<H>>, Vec<Id<H>>);

#[derive(Default)]
pub struct Bitmap<H: HashKind> {
    groups: Vec<Group>,
    newest: usize,
    positions: BTreeMap<Id<H>, (u8, usize)>,
    expected: Option<Vec<u64>>,
    roots: BTreeMap<Id<H>, (usize, usize)>,
    rows: Vec<(usize, Vec<u8>)>,
}

impl<H: HashKind> Bitmap<H> {
    /// Match a stored group in the caller's ID space, never by pack position.
    /// The caller must still prove the translated closure against its graph.
    pub fn group_candidate(
        path: &Path,
        index: &PackIndex<H>,
        mut position: impl FnMut(Id<H>) -> Option<usize>,
        size: usize,
        wanted: &[Vec<u32>],
    ) -> Option<(usize, Vec<u8>)> {
        let data = checked::<H>(path).ok()?;
        let (entries, checksum) = header::<H>(&mut data.as_slice()).ok()?;
        if checksum != index.checksum() {
            return None;
        }
        let (_, rows) = groups(&data, 0, index.count(), entries).ok()?;
        let order = index.reverse().ok()?;
        'groups: for group in rows {
            let mut ids = Vec::new();
            for &pos in &group.members {
                let name = index.id(order.get(pos)?.1).ok()?;
                let Some(mapped) = position(name) else { continue 'groups };
                ids.push(u32::try_from(mapped).ok()?);
            }
            ids.sort_unstable();
            let Some(which) = wanted.iter().position(|g| g == &ids) else { continue };
            let mut mask = vec![0u8; size];
            group
                .visit(|i, mut bits| {
                    while bits != 0 {
                        let row = order.get(i * 64 + bits.trailing_zeros() as usize).ok_or_else(invalid)?.1;
                        let pos = position(index.id(row)?).ok_or_else(invalid)?;
                        *mask.get_mut(pos).ok_or_else(invalid)? = 1;
                        bits &= bits - 1;
                    }
                    Ok(())
                })
                .ok()?;
            for pos in ids {
                *mask.get_mut(pos as usize)? |= 2;
            }
            return Some((which, mask));
        }
        None
    }

    pub fn open(
        store: &ObjectStore<H>,
        test: Option<Id<H>>,
        use_midx: bool,
        read_ridx: bool,
        frontier: bool,
    ) -> Result<Option<Self>> {
        for dir in store.dirs() {
            let pack = dir.join("pack");
            let layers = pack.join("multi-pack-index.d");
            let chain = layers.join("multi-pack-index-chain");
            if use_midx
                && !pack.join("multi-pack-index").is_file()
                && chain.is_file()
                && let Some(tip) = fs::read(&chain)
                    .map_err(|e| Error::io("read", &chain, e))?
                    .split(|&b| b == b'\n')
                    .map_while(Id::<H>::from_hex)
                    .take_while(|sum| layers.join(format!("multi-pack-index-{sum}.bitmap")).is_file())
                    .last()
            {
                let mut names = Vec::new();
                let mut order = Vec::new();
                let mut sums = Vec::new();
                store.visit_multi_pack_base(
                    dir,
                    Some(tip),
                    Some(&mut order),
                    |id, _| names.push(id),
                    |sum, count| sums.push((sum, count)),
                )?;
                let mut bitmap = Self::default();
                for (sum, count) in sums {
                    let path = layers.join(format!("multi-pack-index-{sum}.bitmap"));
                    if !path.is_file() {
                        break;
                    }
                    let data = checked::<H>(&path)?;
                    let mut input = data.as_slice();
                    let (entries, checksum) = header::<H>(&mut input)?;
                    if checksum != sum {
                        return Err(invalid());
                    }
                    let end = bitmap.positions.len().checked_add(count).ok_or_else(invalid)?;
                    bitmap.decode(
                        &data,
                        entries,
                        names.get(..end).ok_or_else(invalid)?,
                        |pos| order.get(pos).copied(),
                        test,
                        frontier,
                    )?;
                    if bitmap.indexed() {
                        break;
                    }
                }
                if !bitmap.positions.is_empty() {
                    return Ok(Some(bitmap));
                }
            }
            let entries = match fs::read_dir(&pack) {
                Ok(entries) => entries,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(Error::io("list", &pack, e)),
            };
            let mut candidates = Vec::new();
            for entry in entries {
                let path = entry.map_err(|e| Error::io("list", &pack, e))?.path();
                if path.extension().is_none_or(|ext| ext != "bitmap") {
                    continue;
                }
                let Some(name) = path.file_stem().and_then(|s| s.to_str()) else { continue };
                if use_midx && name.starts_with("multi-pack-index-") && pack.join("multi-pack-index").is_file() {
                    candidates.push((false, path));
                } else if name.starts_with("pack-") && path.with_extension("pack").is_file() {
                    candidates.push((true, path));
                }
            }
            candidates.sort();
            let mut candidates = candidates.into_iter();
            while let Some((single, path)) = candidates.next() {
                let data = checked::<H>(&path)?;
                let mut input = data.as_slice();
                let (entries, checksum) = header::<H>(&mut input)?;
                let (names, order) = if single {
                    let idx = path.with_extension("idx");
                    let index = PackIndex::<H>::parse(
                        path.with_extension("pack"),
                        fs::read(&idx).map_err(|e| Error::io("read", &idx, e))?,
                    )?;
                    index.verify_checksum()?;
                    if index.checksum() != checksum {
                        return Err(invalid());
                    }
                    let names = (0..index.count()).map(|i| index.id(i)).collect::<Result<_>>()?;
                    (names, index.reverse()?.iter().map(|&(_, i)| i).collect())
                } else {
                    let index = pack.join("multi-pack-index");
                    let bytes = fs::read(&index).map_err(|e| Error::io("read", &index, e))?;
                    if !bytes.ends_with(checksum.as_bytes()) {
                        continue;
                    }
                    let Some(index) = midx(store, dir, checksum, read_ridx, &bytes)? else { continue };
                    index
                };
                let mut bitmap = Self::default();
                bitmap.decode(&data, entries, &names, |pos| names.get(*order.get(pos)?).copied(), test, frontier)?;
                if single {
                    fori_core::trace::data("bitmap", "opened bitmap file", &path.to_string_lossy());
                    for (_, extra) in candidates {
                        fori_core::trace::data("bitmap", "ignoring extra bitmap file", &extra.to_string_lossy());
                    }
                }
                return Ok(Some(bitmap));
            }
        }
        Ok(None)
    }

    fn decode(
        &mut self,
        data: &[u8],
        entries: usize,
        names: &[Id<H>],
        physical: impl Fn(usize) -> Option<Id<H>>,
        test: Option<Id<H>>,
        frontier: bool,
    ) -> Result<()> {
        let positions = &mut self.positions;
        let start = positions.len();
        if entries > names.len().checked_sub(start).ok_or_else(invalid)? {
            return Err(invalid());
        }
        let (end, groups) = groups(data, start, names.len(), entries)?;
        let mut input = data.get(12 + H::LEN..end).ok_or_else(invalid)?;
        let limit = names.len().div_ceil(64);
        for kind in 0..4 {
            // Type masks on appended layers begin with a compressed zero run.
            nonzero(row(&mut input, limit)?, limit, |i, mut rest| {
                while rest != 0 {
                    let pos = 64 * i + rest.trailing_zeros() as usize;
                    if !(start..names.len()).contains(&pos) {
                        return Err(invalid());
                    }
                    let id = physical(pos).ok_or_else(invalid)?;
                    if positions.insert(id, (kind, pos)).is_some() {
                        return Err(invalid());
                    }
                    rest &= rest - 1;
                }
                Ok(())
            })?;
        }
        if positions.len() != names.len() {
            return Err(invalid());
        }
        if test.is_none() && !frontier {
            return Ok(());
        }
        if frontier {
            for group in &groups {
                for &pos in &group.members {
                    let id = physical(pos).ok_or_else(invalid)?;
                    if positions.get(&id) != Some(&(0, pos)) {
                        return Err(invalid());
                    }
                }
            }
            self.newest = self.groups.len();
            self.groups.extend(groups);
        }
        let mut rows = Vec::new();
        let first_row = self.rows.len();
        for i in 0..entries {
            let index = word(&mut input)?;
            let [delta, _] = take(&mut input)?;
            let base = i.checked_sub(usize::from(delta)).ok_or_else(invalid)?;
            rows.push((base, row(&mut input, limit)?));
            if index < start {
                return Err(invalid());
            }
            let id = *names.get(index).ok_or_else(invalid)?;
            let &(0, pos) = positions.get(&id).ok_or_else(invalid)? else { return Err(invalid()) };
            if frontier && self.roots.insert(id, (first_row + i, names.len())).is_some() {
                return Err(invalid());
            }
            if Some(id) == test {
                let mut words = vec![0u64; limit];
                expand(&rows, i, pos, names.len(), &mut words)?;
                self.expected = Some(words);
                return Ok(());
            }
        }
        if frontier {
            if !input.is_empty() {
                return Err(invalid());
            }
            // XOR distances never cross a layer, even though the mask can.
            self.rows.extend(rows.into_iter().map(|(base, bytes)| (first_row + base, bytes.to_vec())));
        }
        Ok(())
    }

    pub fn fill(
        &self,
        tips: &[Id<H>],
        store: &ObjectStore<H>,
        trees: &mut Vec<Id<H>>,
        mut include: impl FnMut(Id<H>, ObjectKind) -> Result<()>,
    ) -> Result<usize> {
        let (covered, walked) = self.cover(tips, store, trees)?;
        let visited: std::collections::HashSet<_> = walked.iter().collect();
        let mut count = walked.len();
        for (&id, &(kind, pos)) in &self.positions {
            if covered[pos / 64] & (1 << (pos % 64)) != 0 {
                match kind {
                    0 if !visited.contains(&id) => count += 1,
                    1 => include(id, ObjectKind::Tree)?,
                    2 => include(id, ObjectKind::Blob)?,
                    _ => (),
                }
            }
        }
        Ok(count)
    }

    /// The type of an object the bitmap has a position for.
    pub fn kind(&self, id: &Id<H>) -> Option<ObjectKind> {
        let &(kind, _) = self.positions.get(id)?;
        [ObjectKind::Commit, ObjectKind::Tree, ObjectKind::Blob, ObjectKind::Tag].get(usize::from(kind)).copied()
    }

    /// The closure of commits `tips`: the objects the bitmaps cover, in pack
    /// order within each type, and the commits that had to be walked. The
    /// trees of the walked commits are appended to `trees`, unexpanded.
    pub fn closure(&self, tips: &[Id<H>], store: &ObjectStore<H>, trees: &mut Vec<Id<H>>) -> Result<Pair<H>> {
        let (covered, walked) = self.cover(tips, store, trees)?;
        let mut found: Vec<_> = self
            .positions
            .iter()
            .filter(|&(_, &(_, pos))| covered[pos / 64] & (1 << (pos % 64)) != 0)
            .map(|(&id, &(kind, pos))| (kind, pos, id))
            .collect();
        found.sort_unstable_by_key(|&(kind, pos, _)| (kind, pos));
        Ok((found.into_iter().map(|(_, _, id)| id).collect(), walked))
    }

    fn cover(&self, tips: &[Id<H>], store: &ObjectStore<H>, trees: &mut Vec<Id<H>>) -> Result<(Vec<u64>, Vec<Id<H>>)> {
        let mut covered = vec![0u64; self.positions.len().div_ceil(64)];
        let mut mask = vec![0u64; covered.len()];
        // Each member releases its waiting groups once. Avoid scanning every
        // group again for each loose generation above the bitmap chain.
        let mut waiting = BTreeMap::<usize, Vec<usize>>::new();
        let mut remaining = Vec::new();
        for (i, group) in self.groups.iter().enumerate() {
            remaining.push(group.members.len());
            for &pos in &group.members {
                waiting.entry(pos).or_default().push(i);
            }
        }
        let mut ready = Vec::new();
        let mut satisfied = 0;
        let mut hits = 0;
        let mut cascades = 0;
        // Start with just the positive frontier. A group's closure can unlock
        // another group, or make a later commit bitmap redundant.
        let mut frontier: Vec<_> = tips.iter().rev().copied().collect();
        let mut visited = std::collections::HashSet::new();
        let mut walked = Vec::new();
        let mut initial = true;
        let mut buf = Vec::new();
        while !frontier.is_empty() {
            // Git cascades the newest layer over the initial roots. Older
            // layers participate when the fill-in walk reaches a bitmap miss.
            let mut reach = |pos, ready: &mut Vec<usize>| -> Result<()> {
                let Some(indices) = waiting.get(&pos) else { return Ok(()) };
                if initial && indices.first().is_some_and(|&i| i < self.newest) {
                    return Ok(());
                }
                for i in waiting.remove(&pos).into_iter().flatten() {
                    let left = remaining.get_mut(i).ok_or_else(invalid)?;
                    *left = left.checked_sub(1).ok_or_else(invalid)?;
                    if *left == 0 {
                        ready.push(i);
                    }
                }
                Ok(())
            };
            for id in &frontier {
                if (initial || !self.roots.contains_key(id))
                    && let Some(&(_, pos)) = self.positions.get(id)
                {
                    reach(pos, &mut ready)?;
                }
            }
            cascades += usize::from(initial && !ready.is_empty());
            while let Some(i) = ready.pop() {
                let group = self.groups.get(i).ok_or_else(invalid)?;
                group.visit(|n, bits| {
                    let word = covered.get_mut(n).ok_or_else(invalid)?;
                    let mut added = bits & !*word;
                    *word |= bits;
                    while added != 0 {
                        reach(64 * n + added.trailing_zeros() as usize, &mut ready)?;
                        added &= added - 1;
                    }
                    Ok(())
                })?;
                satisfied += 1;
            }
            for id in &frontier {
                let Some((cursor, end)) = self.roots.get(id).copied() else { continue };
                let &(_, pos) = self.positions.get(id).ok_or_else(invalid)?;
                if covered[pos / 64] & (1 << (pos % 64)) != 0 {
                    continue;
                }
                let words = mask.get_mut(..end.div_ceil(64)).ok_or_else(invalid)?;
                expand(&self.rows, cursor, pos, end, words)?;
                for (word, bits) in covered.iter_mut().zip(words.iter()) {
                    *word |= bits;
                }
                hits += 1;
            }
            if initial {
                initial = false;
                // Unmapped roots are also the first fill-in frontier. Only
                // these can still require groups from a previous layer.
                if self.newest != 0 && !waiting.is_empty() {
                    frontier.retain(|id| {
                        self.positions.get(id).is_none_or(|&(_, pos)| covered[pos / 64] & (1 << (pos % 64)) == 0)
                    });
                    continue;
                }
            }
            for id in std::mem::take(&mut frontier) {
                if self.positions.get(&id).is_some_and(|&(_, pos)| covered[pos / 64] & (1 << (pos % 64)) != 0)
                    || !visited.insert(id)
                {
                    continue;
                }
                if store.read(&id, &mut buf)? != ObjectKind::Commit {
                    return Err(invalid());
                }
                let commit = crate::Commit::<H>::parse(&buf)?;
                walked.push(id);
                trees.push(commit.tree);
                frontier.extend(commit.parents());
            }
        }
        fori_core::trace::number("bitmap", "bitmap/hits", hits);
        fori_core::trace::number("bitmap", "pseudo_merges_satisfied", satisfied);
        fori_core::trace::number("bitmap", "pseudo_merges_cascades", cascades);
        Ok((covered, walked))
    }

    pub fn indexed(&self) -> bool {
        self.expected.is_some()
    }

    fn selected(&self, objects: bool) -> Result<impl Iterator<Item = (u8, usize, Id<H>)> + '_> {
        let bits = self.expected.as_ref().ok_or_else(invalid)?;
        Ok(self.positions.iter().filter_map(move |(&id, &(kind, pos))| {
            ((objects || kind == 0) && bits[pos / 64] & (1 << (pos % 64)) != 0).then_some((kind, pos, id))
        }))
    }

    pub fn count(&self, objects: bool) -> Result<usize> {
        Ok(self.selected(objects)?.count())
    }

    pub fn reachable(&self, objects: bool) -> Result<Vec<Id<H>>> {
        let mut selected: Vec<_> = self.selected(objects)?.collect();
        selected.sort_unstable_by_key(|&(kind, pos, _)| (kind, pos));
        Ok(selected.into_iter().map(|(_, _, id)| id).collect())
    }

    pub fn finish(self, ids: &mut [Id<H>], store: &ObjectStore<H>) -> Result<()> {
        if let Some(mut bits) = self.expected {
            for id in ids {
                let &(kind, pos) = self.positions.get(id).ok_or_else(invalid)?;
                let actual = match store.header(id)?.0 {
                    ObjectKind::Commit => 0,
                    ObjectKind::Tree => 1,
                    ObjectKind::Blob => 2,
                    ObjectKind::Tag => 3,
                };
                if kind != actual {
                    return Err(invalid());
                }
                *bits.get_mut(pos / 64).ok_or_else(invalid)? ^= 1 << (pos % 64);
            }
            if bits.iter().any(|&w| w != 0) {
                return Err(Error::corrupt("mismatch in bitmap results"));
            }
        } else {
            // Git appends objects outside the index in discovery order.
            ids.sort_by_key(|id| self.positions.get(id).copied().unwrap_or((4, 0)));
        }
        Ok(())
    }
}
