//! BITM v1. Positions are physical pack order (pseudo-pack order for a MIDX),
//! but commit row headers use the lexicographic index.
use fori_core::{Error, FileDigest, HashKind, Id, ObjectKind, Result};
use fori_odb::{ObjectStore, PackIndex};
use std::{collections::BTreeMap, fs, path::Path};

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

fn xor(mut data: &[u8], mut dest: &mut [u64]) -> Result<()> {
    while !data.is_empty() {
        let marker = u64::from_be_bytes(take(&mut data)?);
        let run = ((marker >> 1) & 0xffff_ffff) as usize;
        let literals = (marker >> 33) as usize;
        let fill = dest.split_off_mut(..run).ok_or_else(invalid)?;
        if marker & 1 != 0 {
            for w in fill {
                *w = !*w;
            }
        }
        for w in dest.split_off_mut(..literals).ok_or_else(invalid)? {
            *w ^= u64::from_be_bytes(take(&mut data)?);
        }
    }
    Ok(())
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

// The footer indexes each pair of EWAHs by absolute file offset. Keep
// compressed rows until all of a group's commits have been reached.
fn groups(data: &[u8], flags: u16, objects: usize, entries: usize) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
    let mut end = data.len();
    if flags & 4 != 0 {
        end = end.checked_sub(objects * 4).ok_or_else(invalid)?;
    }
    if flags & 16 != 0 {
        end = end.checked_sub(entries * 16).ok_or_else(invalid)?;
    }
    if flags & 32 == 0 {
        return Ok(Vec::new());
    }
    let mut footer = data.get(end.checked_sub(24).ok_or_else(invalid)?..end).ok_or_else(invalid)?;
    let count = word(&mut footer)?;
    let _commits = word(&mut footer)?;
    let offset = |bytes: &mut &[u8]| usize::try_from(u64::from_be_bytes(take(bytes)?)).map_err(|_| invalid());
    let table = offset(&mut footer)?;
    let start = end.checked_sub(offset(&mut footer)?).ok_or_else(invalid)?;
    let positions = (end - 24).checked_sub(count * 8).ok_or_else(invalid)?;
    let mut offsets = data.get(positions..end - 24).ok_or_else(invalid)?;
    let mut rows = data
        .get(start..start.checked_add(table).filter(|&n| n <= positions).ok_or_else(invalid)?)
        .ok_or_else(invalid)?;
    let mut result = Vec::new();
    for _ in 0..count {
        if offset(&mut offsets)? != start + table - rows.len() {
            return Err(invalid());
        }
        result.push((row(&mut rows, objects.div_ceil(64))?.to_vec(), row(&mut rows, objects.div_ceil(64))?.to_vec()));
    }
    Ok(result)
}

#[derive(Default)]
pub struct Bitmap<H: HashKind> {
    // Only single-layer indexes; incremental layers use the ordinary walk.
    groups: Vec<(Vec<u8>, Vec<u8>)>,
    positions: BTreeMap<Id<H>, (u8, usize)>,
    expected: Option<Vec<u64>>,
    roots: BTreeMap<Id<H>, usize>,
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
        let rows = groups(&data, u16::from(*data.get(7)?), index.count(), entries).ok()?;
        let order = index.reverse().ok()?;
        let mut words = vec![0u64; order.len().div_ceil(64)];
        let mut translate = |bytes: &[u8], visit: &mut dyn FnMut(usize) -> Option<()>| {
            words.fill(0);
            xor(bytes, &mut words).ok()?;
            for (i, &word) in words.iter().enumerate() {
                let mut bits = word;
                while bits != 0 {
                    let row = order.get(i * 64 + bits.trailing_zeros() as usize)?.1;
                    visit(position(index.id(row).ok()?)?)?;
                    bits &= bits - 1;
                }
            }
            Some(())
        };
        for (members, closure) in rows {
            let mut ids = Vec::new();
            if translate(&members, &mut |pos| {
                ids.push(u32::try_from(pos).ok()?);
                Some(())
            })
            .is_none()
            {
                continue;
            }
            ids.sort_unstable();
            let Some(group) = wanted.iter().position(|g| g == &ids) else { continue };
            let mut mask = vec![0u8; size];
            translate(&closure, &mut |pos| {
                *mask.get_mut(pos)? = 1;
                Some(())
            })?;
            for pos in ids {
                *mask.get_mut(pos as usize)? |= 2;
            }
            return Some((group, mask));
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
                        input,
                        entries,
                        names.get(..end).ok_or_else(invalid)?,
                        |pos| order.get(pos).copied(),
                        test,
                        false,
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
                let flags = u16::from_be_bytes(take(&mut data.get(6..).ok_or_else(invalid)?)?);
                bitmap.groups = groups(&data, flags, names.len(), entries)?;
                bitmap.decode(input, entries, &names, |pos| names.get(*order.get(pos)?).copied(), test, frontier)?;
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
        mut input: &[u8],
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
        let mut words = vec![0u64; names.len().div_ceil(64)];
        for kind in 0..4 {
            words.fill(0);
            xor(row(&mut input, words.len())?, &mut words)?;
            for (i, &bits) in words.iter().enumerate() {
                let mut rest = bits;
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
            }
        }
        if positions.len() != names.len() {
            return Err(invalid());
        }
        if test.is_none() && !frontier {
            return Ok(());
        }
        let mut rows = Vec::new();
        for i in 0..entries {
            let index = word(&mut input)?;
            let [delta, _] = take(&mut input)?;
            let base = i.checked_sub(usize::from(delta)).ok_or_else(invalid)?;
            rows.push((base, row(&mut input, words.len())?));
            if index < start {
                return Err(invalid());
            }
            let id = *names.get(index).ok_or_else(invalid)?;
            if frontier {
                self.roots.insert(id, i);
            }
            if Some(id) == test {
                words.fill(0);
                let mut cursor = i;
                loop {
                    let &(prev, data) = rows.get(cursor).ok_or_else(invalid)?;
                    xor(data, &mut words)?;
                    if prev == cursor {
                        break;
                    }
                    cursor = prev;
                }
                self.expected = Some(words);
                return Ok(());
            }
        }
        if frontier {
            self.rows = rows.into_iter().map(|(base, bytes)| (base, bytes.to_vec())).collect();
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
        let mut covered = vec![0u64; self.positions.len().div_ceil(64)];
        let mut mask = vec![0u64; covered.len()];
        let mut used = vec![false; self.groups.len()];
        let mut hits = 0;
        let mut cascades = 0;
        // Start with just the positive frontier. A group's closure can unlock
        // another group, or make a later commit bitmap redundant.
        let mut frontier = tips.to_vec();
        let mut visited = std::collections::HashSet::new();
        let mut reached = covered.clone();
        let mut buf = Vec::new();
        while !frontier.is_empty() {
            for id in &frontier {
                if let Some(&(_, pos)) = self.positions.get(id) {
                    reached[pos / 64] |= 1 << (pos % 64);
                }
            }
            let mut changed = false;
            loop {
                let mut progress = false;
                for ((members, closure), done) in self.groups.iter().zip(&mut used) {
                    if *done {
                        continue;
                    }
                    mask.fill(0);
                    xor(members, &mut mask)?;
                    if mask.iter().zip(&reached).any(|(m, r)| m & !r != 0) {
                        continue;
                    }
                    mask.fill(0);
                    xor(closure, &mut mask)?;
                    for ((word, known), bits) in covered.iter_mut().zip(&mut reached).zip(&mask) {
                        *word |= bits;
                        *known |= bits;
                    }
                    *done = true;
                    progress = true;
                }
                if !progress {
                    break;
                }
                changed = true;
            }
            cascades += usize::from(changed);
            for id in &frontier {
                let Some(mut cursor) = self.roots.get(id).copied() else { continue };
                let &(_, pos) = self.positions.get(id).ok_or_else(invalid)?;
                if covered[pos / 64] & (1 << (pos % 64)) != 0 {
                    continue;
                }
                mask.fill(0);
                loop {
                    let (prev, bytes) = self.rows.get(cursor).ok_or_else(invalid)?;
                    xor(bytes, &mut mask)?;
                    if *prev == cursor {
                        break;
                    }
                    cursor = *prev;
                }
                if mask[pos / 64] & (1 << (pos % 64)) == 0 {
                    return Err(invalid());
                }
                for ((word, known), bits) in covered.iter_mut().zip(&mut reached).zip(&mask) {
                    *word |= bits;
                    *known |= bits;
                }
                hits += 1;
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
                trees.push(commit.tree);
                frontier.extend(commit.parents());
            }
        }
        let mut count = visited.len();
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
        fori_core::trace::number("bitmap", "bitmap/hits", hits);
        fori_core::trace::number("bitmap", "pseudo_merges_satisfied", used.into_iter().filter(|v| *v).count());
        fori_core::trace::number("bitmap", "pseudo_merges_cascades", cascades);
        Ok(count)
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
