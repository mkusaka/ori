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
        return Err(invalid());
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

fn midx<H: HashKind>(store: &ObjectStore<H>, dir: &Path, checksum: Id<H>) -> Result<(Vec<Id<H>>, Vec<usize>)> {
    let pack = dir.join("pack");
    let data = checked::<H>(&pack.join("multi-pack-index"))?;
    let mut names = Vec::new();
    store.visit_multi_pack_index(dir, |id, _| names.push(id))?;
    let chunks = usize::from(*data.get(6).ok_or_else(invalid)?);
    let mut table = data.get(12..).ok_or_else(invalid)?;
    let mut reverse = None;
    for _ in 0..chunks {
        let tag = take::<4>(&mut table)?;
        let offset = usize::try_from(u64::from_be_bytes(take(&mut table)?)).map_err(|_| invalid())?;
        if &tag == b"RIDX" {
            let mut next = table.get(4..).ok_or_else(invalid)?;
            let end = usize::try_from(u64::from_be_bytes(take(&mut next)?)).map_err(|_| invalid())?;
            reverse = Some(data.get(offset..end).ok_or_else(invalid)?);
        }
    }
    let external;
    let mut bytes = if let Some(bytes) = reverse {
        bytes
    } else {
        external = checked::<H>(&pack.join(format!("multi-pack-index-{checksum}.rev")))?;
        external.get(12..).and_then(|s| s.strip_suffix(checksum.as_bytes())).ok_or_else(invalid)?
    };
    if bytes.len() != names.len() * 4 {
        return Err(invalid());
    }
    let order = (0..names.len()).map(|_| word(&mut bytes)).collect::<Result<_>>()?;
    Ok((names, order))
}

pub struct Bitmap<H: HashKind> {
    positions: BTreeMap<Id<H>, (u8, usize)>,
    expected: Option<Vec<u64>>,
}

impl<H: HashKind> Bitmap<H> {
    pub fn open(store: &ObjectStore<H>, test: Option<Id<H>>, use_midx: bool) -> Result<Option<Self>> {
        for dir in store.dirs() {
            let pack = dir.join("pack");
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
            for (single, path) in candidates {
                let data = checked::<H>(&path)?;
                let mut input = data.as_slice();
                if &take::<6>(&mut input)? != b"BITM\0\x01" {
                    return Err(invalid());
                }
                let flags = u16::from_be_bytes(take(&mut input)?);
                if flags & !0x34 != 1 {
                    return Err(Error::unsupported("bitmap extensions"));
                }
                let entries = word(&mut input)?;
                let checksum =
                    Id::<H>::from_bytes(input.split_off(..H::LEN).ok_or_else(invalid)?).ok_or_else(invalid)?;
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
                    midx(store, dir, checksum)?
                };
                if entries > names.len() {
                    return Err(invalid());
                }
                let mut positions = BTreeMap::new();
                let mut words = vec![0u64; names.len().div_ceil(64)];
                for kind in 0..4 {
                    words.fill(0);
                    xor(row(&mut input, words.len())?, &mut words)?;
                    for (i, &bits) in words.iter().enumerate() {
                        let mut rest = bits;
                        while rest != 0 {
                            let pos = 64 * i + rest.trailing_zeros() as usize;
                            let index = *order.get(pos).ok_or_else(invalid)?;
                            let id = *names.get(index).ok_or_else(invalid)?;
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
                let Some(tip) = test else { return Ok(Some(Self { positions, expected: None })) };
                let mut rows = Vec::new();
                for i in 0..entries {
                    let index = word(&mut input)?;
                    let [delta, _] = take(&mut input)?;
                    let base = i.checked_sub(usize::from(delta)).ok_or_else(invalid)?;
                    rows.push((base, row(&mut input, words.len())?));
                    if names.get(index).ok_or_else(invalid)? == &tip {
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
                        return Ok(Some(Self { positions, expected: Some(words) }));
                    }
                }
                return Ok(Some(Self { positions, expected: None }));
            }
        }
        Ok(None)
    }

    pub fn indexed(&self) -> bool {
        self.expected.is_some()
    }

    pub fn reachable(&self, objects: bool) -> Result<Vec<Id<H>>> {
        let bits = self.expected.as_ref().ok_or_else(invalid)?;
        let mut selected = Vec::new();
        for (&id, &(kind, pos)) in &self.positions {
            if (objects || kind == 0) && bits.get(pos / 64).ok_or_else(invalid)? & (1 << (pos % 64)) != 0 {
                selected.push((kind, pos, id));
            }
        }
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
