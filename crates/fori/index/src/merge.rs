//! Compile sorted edits to cuts in the original ordinal space. The only
//! entries a cut inspects are its boundaries and displaced conflict stages.
use super::{
    Entry, Index, StatData, Timestamp,
    decode::bad,
    splice::{Cut, Splice},
};
use fori_core::{Error, HashKind, RepoPath, Result};
use std::ops::Range;

#[derive(Clone, Copy, Debug)]
pub enum Edit<'a, H: HashKind> {
    Put(Entry<'a, H>),
    Remove(&'a [u8]),
    Stat(&'a [u8], StatData),
}
impl<'a, H: HashKind> Edit<'a, H> {
    pub(super) fn path(&self) -> &'a [u8] {
        match self {
            Self::Put(e) => e.path,
            Self::Remove(p) | Self::Stat(p, _) => p,
        }
    }
    fn stage(&self) -> Option<u8> {
        match self {
            Self::Put(e) => Some(e.stage),
            Self::Remove(_) => None,
            Self::Stat(..) => Some(0),
        }
    }
}
#[derive(Clone, Copy, Default)]
pub struct WriteOptions<'a> {
    pub skip_hash: bool,
    pub allow_null: bool,
    pub timestamp: Timestamp,
    pub nanoseconds: bool,
    /// Sorted paths where basic stat matched but the caller compared content and found a difference.
    pub racily_dirty: &'a [&'a [u8]],
}
impl WriteOptions<'_> {
    fn smudge<H: HashKind>(&self, e: &mut Entry<'_, H>) {
        if e.stat.is_racy(e.mode, self.timestamp, self.nanoseconds) && self.racily_dirty.binary_search(&e.path).is_ok()
        {
            e.stat.size = 0;
        }
    }
}
fn validate<H: HashKind>(edits: &[Edit<'_, H>], sparse: bool) -> Result<()> {
    let mut previous: Option<Edit<'_, H>> = None;
    for &edit in edits {
        let path = edit.path();
        let directory = sparse
            && matches!(edit, Edit::Put(e) if e.mode == 0o040000 && e.stage == 0 && e.flags.skip_worktree && path.ends_with(b"/"));
        if directory || sparse && matches!(edit, Edit::Remove(_)) {
            RepoPath::new(path.strip_suffix(b"/").unwrap_or(path))?;
        } else {
            RepoPath::new(path)?;
        }
        if let Edit::Put(e) = edit
            && !directory
            && (e.stage > 3 || !matches!(e.mode, 0o100644 | 0o100755 | 0o120000 | 0o160000))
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

mod range;

impl<T> Cut<T> {
    fn delete(range: Range<usize>) -> Self {
        Self { range, entry: None, smudge: false }
    }
    fn put(range: Range<usize>, entry: T) -> Self {
        Self { range, entry: Some(entry), smudge: false }
    }
}

impl<H: HashKind> Index<H> {
    // Replacing an existing entry leaves the untracked listing intact,
    // unless the monitor explicitly marks the path stale (read-cache.c).
    pub(super) fn invalidates_listing(&self, edit: Edit<'_, H>) -> bool {
        match edit {
            Edit::Remove(_) => true,
            Edit::Put(e) => self.monitor.is_some() || !self.matches(self.lower(e.path, e.stage), e.path, e.stage),
            Edit::Stat(..) => self.monitor.is_some(),
        }
    }
    fn matches(&self, pos: usize, path: &[u8], stage: u8) -> bool {
        self.layout
            .rows
            .get(pos)
            .is_some_and(|s| super::cursor::exact(s.stage(), stage, || s.path(self.names()).is_ok_and(|p| p == path)))
    }
    /// Check a new leaf before object creation. A collapsed `dir/` sorts
    /// separately from `dir`, so check both spellings at each ancestor.
    pub fn check_sparse_addition(&self, path: &[u8]) -> Result<()> {
        RepoPath::new(path)?;
        let expansion = || Error::unsupported("sparse index edit needs expansion");
        if self.lower(path, 0) != self.lower(path, 4) || !self.layout.directory(self.names(), path).is_empty() {
            return Err(expansion());
        }
        for (depth, slash) in memchr::memchr_iter(b'/', path).enumerate() {
            let file = path.get(..slash).ok_or_else(bad)?;
            let dir = path.get(..=slash).ok_or_else(bad)?;
            if depth >= 128 || self.lower(file, 0) != self.lower(file, 4) || self.matches(self.lower(dir, 0), dir, 0) {
                return Err(expansion());
            }
        }
        Ok(())
    }
    fn conflicts(&self, range: Range<usize>) -> impl Iterator<Item = usize> + '_ {
        let start = self.layout.conflicts.partition_point(|&n| (n as usize) < range.start);
        self.layout.conflicts.iter().skip(start).map(|&n| n as usize).take_while(move |&n| n < range.end)
    }
    fn displace(&self, e: Entry<'_, H>, cuts: &mut Vec<Cut<Entry<'_, H>>>, undo: &mut Vec<usize>) -> Result<()> {
        // Only the matching stage is displaced by a file/directory change.
        // Ordinals of unmerged entries were collected during validation.
        let range = self.layout.directory(self.names(), e.path);
        let mut start = range.start;
        for n in self.conflicts(range.clone()) {
            if e.stage == 0 {
                if start < n {
                    cuts.push(Cut::delete(start..n));
                }
                start = n + 1;
            } else if self.layout.rows.get(n).ok_or_else(bad)?.stage() == e.stage {
                cuts.push(Cut::delete(n..n + 1));
                undo.push(n);
            }
        }
        if e.stage == 0 && start < range.end {
            cuts.push(Cut::delete(start..range.end));
        }
        Ok(())
    }
    fn ancestors(
        &self,
        edit: Edit<'_, H>,
        edits: &[Edit<'_, H>],
        cuts: &mut Vec<Cut<Entry<'_, H>>>,
        undo: &mut Vec<usize>,
    ) -> Result<()> {
        let Some(stage) = edit.stage() else { return Ok(()) };
        for (depth, slash) in memchr::memchr_iter(b'/', edit.path()).enumerate() {
            if depth >= 128 {
                return Err(Error::unsupported("index nesting exceeds 128 levels"));
            }
            let prefix = edit.path().get(..slash).ok_or_else(bad)?;
            let i = edits.partition_point(|x| x.path() < prefix);
            if edits.iter().skip(i).take_while(|x| x.path() == prefix).any(|x| x.stage() == Some(stage)) {
                return Err(Error::invalid("file/directory conflict in edits"));
            }
            if matches!(edit, Edit::Put(_)) {
                let n = self.lower(prefix, stage);
                if self.matches(n, prefix, stage) {
                    cuts.push(Cut::delete(n..n + 1));
                    if stage != 0 {
                        undo.push(n);
                    }
                }
            }
        }
        Ok(())
    }
    /// Replace the entire entry list, retaining the index's encoding options.
    /// The caller handles extensions that track old paths and slot numbers.
    pub fn replace_entries<'a>(&'a self, edits: &'a [Edit<'a, H>], opts: &WriteOptions<'_>) -> Result<Splice<'a, H>> {
        if self.extension(b"sdir").is_some() || self.extension(b"link").is_some() {
            return Err(Error::unsupported("replacing sparse or unresolved split index"));
        }
        validate(edits, false)?;
        let mut parent = b"".as_slice();
        let mut has_null = false;
        for edit in edits {
            let Edit::Put(row) = *edit else { return Err(Error::invalid("replacement requires index entries")) };
            if row.stage != 0 {
                return Err(Error::invalid("replacement requires stage zero"));
            }
            let dir = memchr::memrchr(b'/', row.path).map_or(b"".as_slice(), |slash| &row.path[..slash + 1]);
            if dir != parent {
                // Adjacent leaves share these directory checks. A file such
                // as `a.b` can sort between `a` and `a/child`.
                for (depth, slash) in memchr::memchr_iter(b'/', dir).enumerate() {
                    if depth >= 128 {
                        return Err(Error::unsupported("index nesting exceeds 128 levels"));
                    }
                    if edits.binary_search_by(|entry| entry.path().cmp(&dir[..slash])).is_ok() {
                        return Err(Error::invalid("file/directory conflict in edits"));
                    }
                }
                parent = dir;
            }
            if row.id.is_null() {
                if !opts.allow_null {
                    return Err(Error::invalid(format!(
                        "cache entry has null sha1: {}",
                        String::from_utf8_lossy(row.path)
                    )));
                }
                has_null = true;
            }
        }
        let mut plan = Splice::replacement(self, edits, opts.skip_hash)?;
        if has_null {
            plan = plan.discard_tree();
            plan.has_null = true;
        }
        Ok(plan)
    }

    /// Validate and plan once. Both the tree builder and the writer read this
    /// same result; neither has to serialize and reopen an intermediate index.
    pub fn splice<'a>(&'a self, edits: &'a [Edit<'a, H>], opts: &WriteOptions<'_>) -> Result<Splice<'a, H>> {
        let sparse = self.extension(b"sdir").is_some();
        validate(edits, sparse)?;
        if !opts.racily_dirty.is_sorted() {
            return Err(Error::invalid("unsorted racy paths"));
        }
        if self.extension(b"link").is_some() {
            return Err(Error::unsupported("editing unresolved split index"));
        }
        let mut cuts = Vec::with_capacity(edits.len());
        let mut undo = Vec::new();
        for &edit in edits {
            self.ancestors(edit, edits, &mut cuts, &mut undo)?;
            let path = edit.path();
            let first = self.lower(path, 0);
            if sparse {
                let expansion = || Error::unsupported("sparse index edit needs expansion");
                if let Edit::Put(e) = edit
                    && e.mode == 0o040000
                {
                    if !self.matches(first, path, 0)
                        || self.row(first)?.mode != e.mode
                        || self.row(first)?.flags != e.flags
                    {
                        return Err(expansion());
                    }
                    cuts.push(Cut::put(first..first + 1, e));
                    continue;
                }
                if matches!(edit, Edit::Put(e) if e.stage != 0 && (e.flags.skip_worktree || e.flags.intent_to_add)) {
                    return Err(expansion());
                }
                // Numbered rows are explicit leaves, never a collapsed subtree.
                if first == self.lower(path, 4) {
                    if !matches!(edit, Edit::Put(e) if !e.flags.skip_worktree) {
                        return Err(expansion());
                    }
                    self.check_sparse_addition(path)?;
                } else if let old = self.row(first)?
                    && old.stage != 0
                {
                    if matches!(edit, Edit::Put(e) if e.flags.skip_worktree) {
                        return Err(expansion());
                    }
                } else if let old = self.row(first)?
                    && old.flags.skip_worktree
                    && !(old.mode == 0o040000 && matches!(edit, Edit::Remove(_)))
                {
                    // Refresh may clear skip-worktree on a leaf that appeared
                    // next to a staged change. No subtree is displaced.
                    let Edit::Put(new) = edit else { return Err(expansion()) };
                    let flags = super::Flags { skip_worktree: false, ..old.flags };
                    if old.mode == 0o040000 || (new.mode, new.id, new.flags) != (old.mode, old.id, flags) {
                        return Err(expansion());
                    }
                }
            }
            match edit {
                Edit::Stat(_, stat) => {
                    if !self.matches(first, path, 0) {
                        return Err(Error::invalid("stat edit for missing or unmerged entry"));
                    }
                    let mut e = self.row(first)?;
                    e.stat = stat;
                    // Replacing a stat entry invalidates the old FSMN bit,
                    // even if refresh found the same contents.
                    e.flags.fsmonitor_valid = false;
                    opts.smudge(&mut e);
                    cuts.push(Cut::put(first..first + 1, e));
                }
                Edit::Put(e) if e.stage != 0 => {
                    self.displace(e, &mut cuts, &mut undo)?;
                    let merged = self.matches(first, path, 0);
                    let cut = range::numbered(
                        first,
                        merged,
                        || self.lower(path, e.stage),
                        |n| self.matches(n, path, e.stage),
                    );
                    cuts.push(Cut::put(cut, e));
                }
                Edit::Remove(_) | Edit::Put(_) => {
                    let range = first..self.lower(path, 4);
                    undo.extend(self.conflicts(range.clone()));
                    if let Edit::Put(e) = edit {
                        self.displace(e, &mut cuts, &mut undo)?;
                        cuts.push(Cut::put(range, e));
                    } else {
                        cuts.push(Cut::delete(range));
                    }
                }
            }
        }
        for &path in opts.racily_dirty {
            let n = self.lower(path, 0);
            if self.matches(n, path, 0) {
                let mut e = self.row(n)?;
                if !e.flags.skip_worktree && e.stat.is_racy(e.mode, opts.timestamp, opts.nanoseconds) {
                    e.stat.size = 0;
                    e.flags.fsmonitor_valid = false;
                    cuts.push(Cut { range: n..n + 1, entry: Some(e), smudge: true });
                }
            }
        }
        // Equal insertion points keep the order of the edits. Smudges come
        // last so they cannot resurrect removed or replaced entries.
        cuts.sort_by_key(|c| c.range.start);
        undo.sort_unstable();
        undo.dedup();
        let mut plan = Splice::compile(self, edits, opts.skip_hash, cuts, undo)?;
        // Validate retained rows too, but allow repairs that remove the last null ID.
        if self.layout.has_null || edits.iter().any(|e| matches!(e, Edit::Put(row) if row.id.is_null())) {
            for n in 0..plan.len() {
                let row = plan.entry(n)?;
                if row.id.is_null() {
                    if !opts.allow_null {
                        return Err(Error::invalid(format!(
                            "cache entry has null sha1: {}",
                            String::from_utf8_lossy(row.path)
                        )));
                    }
                    plan = plan.discard_tree();
                    plan.has_null = true;
                    break;
                }
            }
        }
        Ok(plan)
    }
}
