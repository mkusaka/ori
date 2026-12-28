use super::{
    Entry, Index, StatData, Timestamp,
    decode::{self, bad},
    encode,
};
use fori_core::{Error, HashKind, RepoPath, Result};

#[derive(Clone, Copy, Debug)]
pub enum Edit<'a, H: HashKind> {
    Put(Entry<'a, H>),
    Remove(&'a [u8]),
    Stat(&'a [u8], StatData),
}
impl<'a, H: HashKind> Edit<'a, H> {
    fn path(&self) -> &'a [u8] {
        match self {
            Self::Put(e) => e.path,
            Self::Remove(p) | Self::Stat(p, _) => p,
        }
    }
}
#[derive(Clone, Copy, Default)]
pub struct WriteOptions<'a> {
    pub skip_hash: bool,
    pub timestamp: Timestamp,
    pub nanoseconds: bool,
    /// Sorted paths where basic stat matched but the caller compared content and found a difference.
    pub racily_dirty: &'a [&'a [u8]],
}
fn validate<H: HashKind>(edits: &[Edit<'_, H>]) -> Result<()> {
    let mut previous: Option<Edit<'_, H>> = None;
    for &edit in edits {
        RepoPath::new(edit.path())?;
        if let Edit::Put(e) = edit
            && (e.stage > 3 || !matches!(e.mode, 0o100644 | 0o100755 | 0o120000 | 0o160000) || e.id.is_null())
        {
            return Err(Error::invalid("invalid index entry"));
        }
        if let Some(p) = previous
            && !(p.path() < edit.path()
                || (p.path() == edit.path()
                    && matches!((p,edit),(Edit::Put(a),Edit::Put(b)) if a.stage>0 && a.stage<b.stage)))
        {
            return Err(Error::invalid("unsorted or duplicate index edit"));
        }
        previous = Some(edit);
    }
    Ok(())
}
fn displaced<H: HashKind>(path: &[u8], stage: u8, edits: &[Edit<'_, H>]) -> bool {
    for slash in memchr::memchr_iter(b'/', path) {
        let Some(prefix) = path.get(..slash) else { continue };
        let start = edits.partition_point(|e| e.path() < prefix);
        if edits
            .get(start..)
            .into_iter()
            .flatten()
            .take_while(|e| e.path() == prefix)
            .any(|e| matches!(e,Edit::Put(p) if p.stage==stage))
        {
            return true;
        }
    }
    let i = edits.partition_point(|e| e.path().iter().copied().cmp(path.iter().copied().chain(*b"/")).is_lt());
    edits
        .get(i..)
        .into_iter()
        .flatten()
        .take_while(|e| e.path().strip_prefix(path).is_some_and(|s| s.starts_with(b"/")))
        .any(|e| matches!(e, Edit::Put(p) if p.stage==stage))
}
struct Writer<'a> {
    out: &'a mut Vec<u8>,
    source: &'a [u8],
    run: Option<std::ops::Range<usize>>,
    previous: Vec<u8>,
    compressed: bool,
    extended: bool,
    count: u32,
    restart: bool,
    dirty: Option<Vec<u64>>,
}
impl Writer<'_> {
    fn flush(&mut self) -> Result<()> {
        if let Some(range) = self.run.take() {
            self.out.extend_from_slice(self.source.get(range).ok_or_else(bad)?);
        }
        Ok(())
    }
    fn push<H: HashKind>(&mut self, e: Entry<'_, H>, raw: Option<std::ops::Range<usize>>) -> Result<()> {
        if let Some(words) = &mut self.dirty
            && !e.flags.fsmonitor_valid
        {
            words.resize((self.count / 64) as usize + 1, 0);
            *words.last_mut().ok_or_else(bad)? |= 1u64 << (self.count % 64);
        }
        self.count = self.count.checked_add(1).ok_or_else(bad)?;
        self.extended |= e.flags.skip_worktree || e.flags.intent_to_add;
        if let Some(range) = raw.filter(|_| !self.restart || !self.compressed) {
            if let Some(run) = &mut self.run
                && run.end == range.start
            {
                run.end = range.end;
            } else {
                self.flush()?;
                self.run = Some(range);
            }
        } else {
            self.flush()?;
            encode::entry(self.out, e, self.compressed, &self.previous)?;
        }
        if self.compressed {
            self.previous.clear();
            self.previous.extend_from_slice(e.path);
        }
        self.restart = false;
        Ok(())
    }
    fn insert<H: HashKind>(&mut self, edit: Edit<'_, H>) -> Result<()> {
        match edit {
            Edit::Put(e) => {
                self.push(e, None)?;
                self.restart = true;
            }
            Edit::Remove(_) => (),
            Edit::Stat(..) => return Err(Error::invalid("stat edit for missing entry")),
        }
        Ok(())
    }
}
impl<H: HashKind> Index<H> {
    pub fn write(&self, edits: &[Edit<'_, H>], opts: &WriteOptions<'_>, out: &mut Vec<u8>) -> Result<()> {
        if edits.is_empty() && opts.racily_dirty.is_empty() {
            return self.rewrite(opts.skip_hash, out);
        }
        validate(edits)?;
        for edit in edits {
            let stage = match edit {
                Edit::Put(e) => e.stage,
                Edit::Stat(..) => 0,
                Edit::Remove(_) => continue,
            };
            if displaced(edit.path(), stage, edits) {
                return Err(Error::invalid("file/directory conflict in edits"));
            }
        }
        if !opts.racily_dirty.is_sorted() {
            return Err(Error::invalid("unsorted racy paths"));
        }
        if self.extension(b"link").is_some() || self.extension(b"sdir").is_some() {
            return Err(Error::unsupported("editing split or sparse index"));
        }
        let start = out.len();
        let result = self.merge(edits, opts, out, start);
        if result.is_err() {
            out.truncate(start);
        }
        result
    }
    fn write_extensions(&self, edits: &[Edit<'_, H>], out: &mut Vec<u8>) -> Result<()> {
        if let Some(mut cache) = self.cache_tree()? {
            for edit in edits {
                if !matches!(edit, Edit::Stat(..)) {
                    cache.invalidate(edit.path());
                }
            }
            out.extend_from_slice(b"TREE");
            let size = out.len();
            out.extend_from_slice(&[0; 4]);
            let begin = out.len();
            cache.encode(out)?;
            let len = u32::try_from(out.len() - begin).map_err(|_| bad())?;
            out.get_mut(size..begin).ok_or_else(bad)?.copy_from_slice(&len.to_be_bytes());
        }

        Ok(())
    }
    fn merge(&self, edits: &[Edit<'_, H>], opts: &WriteOptions<'_>, out: &mut Vec<u8>, start: usize) -> Result<()> {
        out.extend_from_slice(b"DIRC");
        let header = out.len();
        out.extend_from_slice(&[0; 8]);
        let mut w = Writer {
            out,
            source: &self.bytes,
            run: None,
            previous: Vec::with_capacity(if self.version == 4 {
                self.scratch_len.max(edits.iter().map(|e| e.path().len()).max().unwrap_or_default())
            } else {
                0
            }),
            compressed: self.version == 4,
            extended: false,
            count: 0,
            restart: false,
            dirty: self.monitor.as_ref().map(|_| Vec::new()),
        };
        let mut undo = super::undo::Undo::<H>::new(self.extension(b"REUC"));
        let mut remaining = edits.iter().copied().peekable();
        let mut scratch = Vec::with_capacity(self.scratch_len);
        let mut data = self.bytes.get(12..self.end).ok_or_else(bad)?;
        let mut replaced: Option<&[u8]> = None;
        for position in 0..self.count {
            let from = self.end - data.len();
            let mut e = decode::entry::<H>(&mut data, self.version, &mut scratch)?;
            e.flags.fsmonitor_valid = self.monitor.as_ref().is_some_and(|m| m.valid(position));
            let to = self.end - data.len();
            if replaced == Some(e.path) {
                undo.record(e)?;
                continue;
            }
            while remaining.peek().is_some_and(|edit| {
                edit.path() < e.path || matches!(edit, Edit::Put(p) if p.path==e.path && p.stage>0 && p.stage<e.stage)
            }) {
                w.insert(remaining.next().ok_or_else(bad)?)?;
            }
            let mut changed = false;
            if let Some(edit) = remaining
                .peek()
                .copied()
                .filter(|edit| edit.path() == e.path && !matches!(edit, Edit::Put(p) if e.stage!=0 && p.stage>e.stage))
            {
                if let Edit::Stat(_, stat) = edit {
                    if e.stage != 0 {
                        return Err(Error::invalid("stat edit on conflict"));
                    }
                    remaining.next();
                    e.stat = stat;
                    changed = true;
                } else if let Edit::Put(p) = edit
                    && p.stage != 0
                {
                    // Only a merged entry resolves all outstanding stages.
                    remaining.next();
                    e = p;
                    changed = true;
                } else {
                    undo.record(e)?;
                    replaced = Some(edit.path());
                    w.restart = true;
                    continue;
                }
            } else if displaced(e.path, e.stage, edits) {
                undo.record(e)?;
                w.restart = true;
                continue;
            }
            if e.stat.is_racy(e.mode, opts.timestamp, opts.nanoseconds)
                && opts.racily_dirty.binary_search(&e.path).is_ok()
            {
                e.stat.size = 0;
                changed = true;
            }
            w.push(e, (!changed).then_some(from..to))?;
        }
        for edit in remaining {
            w.insert(edit)?;
        }
        w.flush()?;
        let version: u32 = if w.compressed {
            4
        } else if w.extended {
            3
        } else {
            2
        };
        let count = w.count;
        let dirty = w.dirty;
        let (v, n) = out.get_mut(header..).and_then(|s| s.first_chunk_mut::<8>()).ok_or_else(bad)?.split_at_mut(4);
        v.copy_from_slice(&version.to_be_bytes());
        n.copy_from_slice(&count.to_be_bytes());
        self.write_extensions(edits, out)?;
        undo.write(out)?;
        if let Some(data) = self.extension(b"UNTR") {
            // Without worktree access we cannot refresh individual directories.
            // Keep the settings and use Git's no-root form (dir.c:write_untracked_extension).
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
        }
        if let (Some(m), Some(words)) = (&self.monitor, dirty) {
            m.write(out, &words)?;
        }
        encode::finish::<H>(out, start, opts.skip_hash)
    }
}
