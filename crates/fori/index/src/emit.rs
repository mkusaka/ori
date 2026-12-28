use super::{
    HashKind, Index, Splice,
    decode::{self, bad},
    encode,
    splice::Source,
    undo::Undo,
};
use fori_core::Result;

impl<H: HashKind> Splice<'_, H> {
    /// Append a single DIRC image with an optional completed TREE. On error
    /// discard the entire candidate, including any bytes preceding the error.
    pub fn write(&self, tree: Option<&[u8]>, out: &mut Vec<u8>) -> Result<()> {
        self.append(tree, out, None)
    }
    /// Also return the start offset of every result slot, relative to DIRC.
    pub fn write_with_offsets(&self, tree: Option<&[u8]>, out: &mut Vec<u8>) -> Result<Vec<u32>> {
        let mut offsets = Vec::with_capacity(self.len());
        self.append(tree, out, Some(&mut offsets))?;
        Ok(offsets)
    }
    fn append(&self, tree: Option<&[u8]>, out: &mut Vec<u8>, offsets: Option<&mut Vec<u32>>) -> Result<()> {
        let start = out.len();
        let result = self.emit(tree, out, offsets);
        if result.is_err() {
            out.truncate(start);
        }
        result
    }
    fn emit(&self, tree: Option<&[u8]>, out: &mut Vec<u8>, mut offsets: Option<&mut Vec<u32>>) -> Result<()> {
        let index = self.index;
        if !self.changed {
            if let Some(offsets) = offsets {
                offsets.extend(index.layout.rows.iter().map(|s| s.offset));
            }
            return match tree {
                Some(data) => index.replace_cache(data, self.skip_hash, out),
                None => index.rewrite(self.skip_hash, out),
            };
        }
        let start = out.len();
        out.extend_from_slice(b"DIRC");
        out.extend_from_slice(&self.version.to_be_bytes());
        out.extend_from_slice(&(self.len() as u32).to_be_bytes());
        let mut previous: &[u8] = b"";
        let mut dirty = Vec::new();
        for piece in &self.pieces {
            match &piece.source {
                Source::Changed(e) => {
                    if index.monitor.is_some() && !e.flags.fsmonitor_valid {
                        dirty.resize(piece.first / 64 + 1, 0);
                        *dirty.last_mut().ok_or_else(bad)? |= 1u64 << (piece.first % 64);
                    }
                    if let Some(v) = &mut offsets {
                        v.push(u32::try_from(out.len() - start).map_err(|_| bad())?);
                    }
                    encode::entry(out, *e, self.version == 4, previous)?;
                    previous = e.path;
                }
                Source::Raw(range) => {
                    if let Some(m) = &index.monitor {
                        m.copy(&mut dirty, range.start, piece.first, range.len());
                    }
                    let mut first = range.start;
                    if self.version == 4 {
                        let old = if first == 0 { b"".as_slice() } else { index.row(first - 1)?.path };
                        // Only the first path depends on bytes outside this run.
                        if old != previous {
                            if let Some(v) = &mut offsets {
                                v.push(u32::try_from(out.len() - start).map_err(|_| bad())?);
                            }
                            encode::entry(out, index.row(first)?, true, previous)?;
                            first += 1;
                        }
                        previous = index.row(range.end - 1)?.path;
                    }
                    let from = index.offset(first)?;
                    let to = index.offset(range.end)?;
                    if let Some(v) = &mut offsets {
                        let base = out.len() - start;
                        for span in index.layout.rows.get(first..range.end).ok_or_else(bad)? {
                            let rel = (span.offset as usize).checked_sub(from).ok_or_else(bad)?;
                            v.push(u32::try_from(base.checked_add(rel).ok_or_else(bad)?).map_err(|_| bad())?);
                        }
                    }
                    out.extend_from_slice(index.bytes.get(from..to).ok_or_else(bad)?);
                }
            }
        }
        self.extensions(tree, out, &dirty)?;
        encode::finish::<H>(out, start, self.skip_hash)
    }
    fn extensions(&self, tree: Option<&[u8]>, out: &mut Vec<u8>, dirty: &[u64]) -> Result<()> {
        if let Some(payload) = tree {
            Index::<H>::decode_cache(payload, self.len())?;
            out.extend_from_slice(b"TREE");
            out.extend_from_slice(&u32::try_from(payload.len()).map_err(|_| bad())?.to_be_bytes());
            out.extend_from_slice(payload);
        } else if let Some(cache) = self.cache_tree()? {
            out.extend_from_slice(b"TREE");
            let size = out.len();
            out.extend_from_slice(&[0; 4]);
            let begin = out.len();
            cache.encode(out)?;
            let len = u32::try_from(out.len() - begin).map_err(|_| bad())?;
            out.get_mut(size..begin).ok_or_else(bad)?.copy_from_slice(&len.to_be_bytes());
        }
        let mut undo = Undo::<H>::new(self.index.extension(b"REUC"));
        for &n in &self.undo {
            undo.record(self.index.row(n)?)?;
        }
        undo.write(out)?;
        if let Some(data) = self.index.extension(b"UNTR") {
            untracked::<H>(data, out)?;
        }
        if let Some(m) = &self.index.monitor {
            m.write(out, dirty)?;
        }
        if self.index.extension(b"sdir").is_some() {
            out.extend_from_slice(b"sdir\0\0\0\0");
        }
        Ok(())
    }
}

// Keep the settings and use Git's no-root form (dir.c:write_untracked_extension).
fn untracked<H: HashKind>(data: &[u8], out: &mut Vec<u8>) -> Result<()> {
    let mut rest = data;
    let ident = decode::varint(&mut rest)?;
    decode::take(&mut rest, ident)?;
    decode::take(&mut rest, 2 * 36 + 4)?;
    for _ in 0..2 {
        decode::take(&mut rest, H::LEN)?;
    }
    let name = memchr::memchr(0, rest).ok_or_else(bad)?;
    decode::take(&mut rest, name + 1)?;
    let header = data.get(..data.len() - rest.len()).ok_or_else(bad)?;
    let size = u32::try_from(header.len() + 1).map_err(|_| bad())?;
    out.extend_from_slice(b"UNTR");
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(header);
    out.push(0);
    Ok(())
}
