use super::{
    HashKind, Index, Splice, UntrackedBuilder, UntrackedCache, decode::bad, encode, splice::Source, undo::Undo,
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
        let tree = tree.filter(|_| !self.has_null);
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
        let version = if self.compressed { 4 } else { self.plain_version };
        out.extend_from_slice(&version.to_be_bytes());
        out.extend_from_slice(&(self.len() as u32).to_be_bytes());
        let mut previous: &[u8] = b"";
        let mut dirty = Vec::new();
        let mut blocks = super::offsets::Blocks::new(self.len(), self.blocks);
        for piece in &self.pieces {
            match &piece.source {
                Source::Changed(e) => {
                    if self.monitor.is_some() && !e.flags.fsmonitor_valid {
                        dirty.resize(piece.first / 64 + 1, 0);
                        *dirty.last_mut().ok_or_else(bad)? |= 1u64 << (piece.first % 64);
                    }
                    if let Some(v) = &mut offsets {
                        v.push(u32::try_from(out.len() - start).map_err(|_| bad())?);
                    }
                    let (_, restart) = blocks.run(piece.first, 1, out.len() - start)?;
                    encode::entry_at(out, *e, self.compressed, previous, restart)?;
                    previous = e.path;
                }
                Source::Raw(range) => {
                    if let Some(m) = self.monitor {
                        m.copy(&mut dirty, range.start, piece.first, range.len());
                    }
                    let mut cursor = range.start;
                    while cursor < range.end {
                        let ordinal = piece.first + (cursor - range.start);
                        let mut end = range.end;
                        let mut was_restart = false;
                        if self.compressed && index.version == 4 && !self.old_blocks.is_empty() {
                            let i = self.old_blocks.partition_point(|&n| n <= cursor);
                            was_restart = i > 0 && self.old_blocks.get(i - 1) == Some(&cursor);
                            if let Some(&next) = self.old_blocks.get(i) {
                                end = end.min(next);
                            }
                        }
                        let (len, restart) = blocks.run(ordinal, end - cursor, out.len() - start)?;
                        let mut first = cursor;
                        cursor += len;
                        if self.compressed != (index.version == 4) {
                            for n in first..cursor {
                                if let Some(v) = &mut offsets {
                                    v.push(u32::try_from(out.len() - start).map_err(|_| bad())?);
                                }
                                let e = index.row(n)?;
                                encode::entry_at(out, e, self.compressed, previous, restart && n == first)?;
                                previous = e.path;
                            }
                            continue;
                        }
                        if self.compressed {
                            let old = if first == 0 { b"".as_slice() } else { index.row(first - 1)?.path };
                            // A changed predecessor or a thread boundary needs a fresh prefix.
                            if old != previous || (restart != was_restart && first != 0) {
                                if let Some(v) = &mut offsets {
                                    v.push(u32::try_from(out.len() - start).map_err(|_| bad())?);
                                }
                                encode::entry_at(out, index.row(first)?, true, previous, restart)?;
                                first += 1;
                            }
                            previous = index.row(cursor - 1)?.path;
                        }
                        let from = index.offset(first)?;
                        let to = index.offset(cursor)?;
                        if let Some(v) = &mut offsets {
                            let base = out.len() - start;
                            for span in index.layout.rows.get(first..cursor).ok_or_else(bad)? {
                                let rel = (span.offset as usize).checked_sub(from).ok_or_else(bad)?;
                                v.push(u32::try_from(base.checked_add(rel).ok_or_else(bad)?).map_err(|_| bad())?);
                            }
                        }
                        out.extend_from_slice(index.bytes.get(from..to).ok_or_else(bad)?);
                    }
                }
            }
        }
        let end = out.len();
        blocks.write(out)?;
        self.extensions(tree, out, &dirty)?;
        if self.eoie {
            Index::<H>::eoie(out, start, end)?;
        }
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
        if let Some(stages) = &self.undo {
            let restored = if self.consume_undo { self.edits } else { &[] };
            let mut undo = Undo::<H>::new(self.index.extension(b"REUC"), restored);
            for &n in stages {
                undo.record(self.index.row(n)?)?;
            }
            undo.write(out)?;
        }
        if let Some(data) = self.untracked.unwrap_or_else(|| self.index.extension(b"UNTR")) {
            let revised;
            let mut paths = self.edits.iter().filter(|&&e| self.index.invalidates_listing(e)).peekable();
            let payload = if paths.peek().is_some() {
                let mut cache = UntrackedCache::<H>::parse(data)?;
                for edit in paths {
                    cache.invalidate(edit.path());
                }
                let mut builder = UntrackedBuilder::new(cache.header)?;
                for dir in cache.directories {
                    builder.push(dir)?;
                }
                revised = builder.finish()?;
                &revised
            } else {
                data
            };
            out.extend_from_slice(b"UNTR");
            out.extend_from_slice(&u32::try_from(payload.len()).map_err(|_| bad())?.to_be_bytes());
            out.extend_from_slice(payload);
        }
        if let Some(m) = self.monitor {
            m.write(out, dirty)?;
        }
        if self.index.extension(b"sdir").is_some() {
            out.extend_from_slice(b"sdir\0\0\0\0");
        }
        Ok(())
    }
}
