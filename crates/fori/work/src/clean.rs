mod racy;
use crate::{
    FileStat,
    scan::{child, flags, path},
};
use fori_core::Id;
use fori_core::{Error, HashKind, ObjectHasher, ObjectKind, RepoPath, Result};
use fori_index::{Cursor, Index};
use fori_repo::{Attributes, Repository};
pub use racy::compare_racy;
use rustix::{
    fd::OwnedFd,
    fs::{self, AtFlags, Mode, OFlags},
    io::Errno,
};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{Read, Write},
};

pub struct Cleaned {
    pub filter_ran: bool,
    pub stat: FileStat,
}

pub enum ObservedRead {
    Content(Cleaned),
    Missing,
    Changed(FileStat),
}

type Previous<'a> = (&'a crate::checkout::Worktree, &'a HashSet<Vec<u8>>);
type Reader<'a, H> = Box<dyn FnMut(&Id<H>, &mut Vec<u8>) -> Result<()> + 'a>;
type ObjectReader<'a, H> = &'a (dyn Fn(&Id<H>, &mut Vec<u8>) -> Result<fori_core::ObjectKind> + Sync);
struct RuleLookup<'a, H: HashKind> {
    source: crate::snapshot::Source<'a, H>,
    read: ObjectReader<'a, H>,
}
struct Directory {
    end: usize,
    fd: OwnedFd,
    identity: Option<fs::Stat>,
}
pub struct Cleaner<'a, H: HashKind, F = Reader<'a, H>> {
    blobs: F,
    scratch: Vec<u8>,
    filters: crate::process::Filters,
    conversion: &'a fori_repo::Conversion,
    writing: bool,
    index_first: bool,
    incoming: Option<&'a HashMap<Vec<u8>, Id<H>>>,
    previous: Option<Previous<'a>>,
    rule_lookup: Option<Box<RuleLookup<'a, H>>>,
    missing_layers: usize,
    symlinks: Vec<std::path::PathBuf>,
    repo: &'a Repository,
    index: Cursor<'a, H>,
    attrs: Attributes,
    dirs: Vec<Directory>,
    base: Vec<u8>,
}
impl<'a, H: HashKind> Cleaner<'a, H> {
    pub fn new(repo: &'a Repository, index: &'a Index<H>) -> Result<Self> {
        Self::with_blobs(repo, index, Box::new(|_, _| Err(Error::unsupported("index blob reader required"))))
    }
}
impl<'a, H: HashKind, F: FnMut(&Id<H>, &mut Vec<u8>) -> Result<()>> Cleaner<'a, H, F> {
    /// Hand the live process conversations to the checkout phase, including
    /// negotiated capabilities and any aborts from the clean pass.
    pub fn into_smudge_filters(self) -> crate::SmudgeFilters {
        crate::SmudgeFilters(self.filters)
    }

    /// Continue the same command's filter conversations after checkout.
    pub fn resume_filters(&mut self, filters: crate::SmudgeFilters) {
        self.filters = filters.0;
    }

    pub fn with_blobs(repo: &'a Repository, index: &'a Index<H>, blobs: F) -> Result<Self> {
        Self::open(repo, index, blobs, false, None, None, None)
    }
    /// A path checkout unlinks each file before its first conversion query. If that
    /// query loads a layer while replacing its rule file, it sees the incoming blob.
    pub fn for_path_checkout(
        repo: &'a Repository,
        index: &'a Index<H>,
        blobs: F,
        incoming: &'a HashMap<Vec<u8>, Id<H>>,
        previous: Option<Previous<'a>>,
    ) -> Result<Self> {
        Self::open(repo, index, blobs, false, None, Some(incoming), previous)
    }
    /// Worktree-first queries can fall back to sparse trees and unmerged stage two.
    pub fn for_query(
        repo: &'a Repository,
        index: &'a fori_index::Image<H>,
        blobs: F,
        read: ObjectReader<'a, H>,
    ) -> Result<Self> {
        if index.extension(b"sdir").is_none() && index.conflicts().len() == 0 {
            return Self::with_blobs(repo, index, blobs);
        }
        let lookup = Box::new(RuleLookup { source: crate::snapshot::Source::index(index, true), read });
        Self::open(repo, index, blobs, false, Some(lookup), None, None)
    }
    /// Freeze the parent rules for additions under an empty prefix. Unpack-trees
    /// consults the index first, even below a missing worktree directory.
    pub fn prefix_attributes(
        repo: &'a Repository,
        index: &'a Index<H>,
        blobs: F,
        prefix: RepoPath<'_>,
    ) -> Result<Attributes> {
        let mut this = Self::open(repo, index, blobs, true, None, None, None)?;
        this.indexed_parents(prefix.as_bytes())?;
        Ok(this.attrs)
    }
    fn open(
        repo: &'a Repository,
        index: &'a Index<H>,
        blobs: F,
        index_first: bool,
        rule_lookup: Option<Box<RuleLookup<'a, H>>>,
        incoming: Option<&'a HashMap<Vec<u8>, Id<H>>>,
        previous: Option<Previous<'a>>,
    ) -> Result<Self> {
        let root = repo.layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing worktree"))?;
        let fd = fs::open(root, flags() | OFlags::DIRECTORY, Mode::empty())
            .map_err(|e| Error::io("open worktree", root, e.into()))?;
        let mut this = Self {
            blobs,
            scratch: Vec::new(),
            filters: Default::default(),
            conversion: &repo.policies()?.conversion,
            writing: false,
            index_first,
            incoming,
            previous,
            rule_lookup,
            missing_layers: 0,
            symlinks: Vec::new(),
            repo,
            index: index.cursor(),
            attrs: Attributes::open(repo)?,
            dirs: Vec::new(),
            base: Vec::new(),
        };
        this.enter(fd, b"")?;
        Ok(this)
    }
    fn enter(&mut self, fd: OwnedFd, base: &[u8]) -> Result<()> {
        if !self.attrs.resume(base) {
            self.load(&fd, base)?;
        }
        self.base.clear();
        self.base.extend_from_slice(base);
        self.dirs.push(Directory { end: base.len(), fd, identity: None });
        Ok(())
    }
    fn read_index_rules(&mut self, base: &[u8], data: &mut Vec<u8>) -> Result<bool> {
        let blob = if let Some(id) = self.incoming.and_then(|rules| rules.get(base)) {
            Some(*id)
        } else if let Some(lookup) = &mut self.rule_lookup {
            let blob = lookup.source.lookup(base, data, &mut lookup.read)?;
            data.clear();
            blob
        } else {
            let file = path(base).join(".gitattributes");
            self.index.get(file.as_os_str().as_encoded_bytes(), 0)?.map(|entry| entry.id)
        };
        let Some(id) = blob else { return Ok(false) };
        (self.blobs)(&id, data)?;
        Ok(true)
    }
    fn load_index(&mut self, base: &[u8]) -> Result<bool> {
        let mut data = Vec::new();
        if !self.read_index_rules(base, &mut data)? {
            return Ok(false);
        }
        self.attrs.push(base, &data);
        Ok(true)
    }
    fn load(&mut self, fd: &OwnedFd, base: &[u8]) -> Result<()> {
        if (self.index_first || self.incoming.is_some_and(|rules| rules.contains_key(base))) && self.load_index(base)? {
            return Ok(());
        }
        let file = if let Some((tree, edited)) = self.previous
            && edited.contains(base)
        {
            tree.saved_attributes(base)?
        } else {
            match fs::openat(fd, ".gitattributes", flags() | OFlags::NONBLOCK, Mode::empty()) {
                Ok(file) => Some(File::from(file)),
                Err(err @ (Errno::NOENT | Errno::LOOP)) => {
                    if err == Errno::LOOP {
                        self.symlinks.push(path(base).join(".gitattributes"));
                    }
                    None
                }
                Err(e) => return Err(Error::io("open", ".gitattributes", e.into())),
            }
        };
        let mut data = Vec::new();
        if let Some(file) = file {
            const LIMIT: u64 = 100 * 1024 * 1024;
            let size = file.metadata().map_err(|e| Error::io("stat", ".gitattributes", e))?.len();
            if size < LIMIT {
                data.reserve(size.min(8192) as usize);
                file.take(LIMIT).read_to_end(&mut data).map_err(|e| Error::io("read", ".gitattributes", e))?;
            }
        } else {
            self.read_index_rules(base, &mut data)?;
        }
        self.attrs.push(base, &data);
        if self.writing {
            self.warn_attributes();
        }
        Ok(())
    }
    fn fd(&self) -> Result<&OwnedFd> {
        self.dirs.last().map(|dir| &dir.fd).ok_or_else(|| Error::invalid("missing worktree directory"))
    }
    fn parent<'b>(&mut self, name: &'b [u8]) -> Result<&'b [u8]> {
        self.find_parent(name)?.ok_or_else(changed)
    }
    // Index-only layers have no corresponding open directory. Remove them
    // before walking physical parents, keeping compiled rules for sibling queries.
    fn clear_missing(&mut self) {
        for _ in 0..std::mem::take(&mut self.missing_layers) {
            self.attrs.pop();
        }
    }
    fn indexed_parents(&mut self, name: &[u8]) -> Result<()> {
        if self.find_parent(name)?.is_none() {
            let loaded = self.base.len();
            for end in memchr::memchr_iter(b'/', name).filter(|&i| i > loaded) {
                let base = name.split_at(end).0;
                if self.attrs.resume(base) || self.load_index(base)? {
                    self.missing_layers += 1;
                }
            }
        }
        Ok(())
    }
    fn retain_parents(&mut self, name: &[u8]) {
        self.clear_missing();
        while !self.base.is_empty() && !name.strip_prefix(self.base.as_slice()).is_some_and(|r| r.starts_with(b"/")) {
            self.dirs.pop();
            self.attrs.pop();
            self.base.truncate(self.dirs.last().map_or(0, |dir| dir.end));
        }
    }
    fn find_parent<'b>(&mut self, name: &'b [u8]) -> Result<Option<&'b [u8]>> {
        RepoPath::new(name)?;
        self.retain_parents(name);
        let mut start = if self.base.is_empty() { 0 } else { self.base.len() + 1 };
        while let Some(i) = memchr::memchr(b'/', name.get(start..).ok_or_else(changed)?) {
            let end = start + i;
            let Some(fd) = child(self.fd()?, name.get(start..end).ok_or_else(changed)?)? else { return Ok(None) };
            self.enter(fd, name.get(..end).ok_or_else(changed)?)?;
            start = end + 1
        }
        Ok(Some(name.get(start..).ok_or_else(changed)?))
    }
    /// Read a regular worktree file without filters or normalization, retaining
    /// the directory and attribute layers for subsequent queries. Missing paths,
    /// symlinks and other nonregular files leave the output empty.
    pub fn read_raw(&mut self, name: &[u8], out: &mut Vec<u8>) -> Result<bool> {
        Ok(self.read_raw_stat(name, out)?.is_some_and(|stat| stat.mode & 0o170000 == 0o100000))
    }
    /// Like `read_raw`, but report the observed type even when the file was
    /// skipped. Callers can diagnose a symlink without a second lookup.
    pub fn read_raw_stat(&mut self, name: &[u8], out: &mut Vec<u8>) -> Result<Option<FileStat>> {
        Ok(self.read_raw_inner(name, out)?)
    }
    /// A raw read used only to decide whether an index stat still describes the input.
    pub fn read_raw_observed(&mut self, name: &[u8], out: &mut Vec<u8>) -> Result<Option<FileStat>> {
        match self.read_raw_inner(name, out) {
            Ok(Some(stat)) if self.rooted(name, stat)? => Ok(Some(stat)),
            Ok(_) | Err(ReadError::Raced(_)) => {
                out.clear();
                Ok(None)
            }
            Err(ReadError::Other(e)) => Err(e),
        }
    }
    fn read_raw_inner(&mut self, name: &[u8], out: &mut Vec<u8>) -> Result<Option<FileStat>, ReadError> {
        out.clear();
        let Some(leaf) = self.find_parent(name)? else { return Ok(None) };
        let fd = self.fd()?;
        let Some(stat) = crate::tracked::measure(fd, leaf)? else { return Ok(None) };
        if stat.mode & 0o170000 == 0o100000 {
            stable_read(fd, leaf, name, stat.mode, |file| file.mode == stat.mode, out)?;
        }
        Ok(Some(stat))
    }
    fn warn_attributes(&mut self) {
        for diagnostic in self.attrs.take_diagnostics() {
            let _ = writeln!(std::io::stderr(), "{diagnostic}");
        }
    }
    pub fn take_attribute_symlinks(&mut self) -> Vec<std::path::PathBuf> {
        std::mem::take(&mut self.symlinks)
    }
    #[must_use]
    pub fn for_add(mut self) -> Self {
        self.writing = true;
        self.warn_attributes();
        self
    }
    pub fn attributes(&mut self, name: &[u8], directory: bool) -> Result<fori_repo::Resolved<'_>> {
        self.parent(name)?;
        Ok(self.attrs.query(name, directory))
    }
    /// A path being checked out may not have a parent yet. Retain the
    /// attribute stack of its nearest existing ancestor without creating it.
    pub fn checkout_attributes(&mut self, name: &[u8]) -> Result<fori_repo::Resolved<'_>> {
        self.find_parent(name)?;
        Ok(self.attrs.query(name, false))
    }
    /// Like checkout_attributes, but callers with a loaded index also consult
    /// tracked rules beneath directories missing from the worktree.
    pub fn indexed_attributes(&mut self, name: &[u8]) -> Result<fori_repo::Resolved<'_>> {
        self.indexed_path_attributes(name, false)
    }
    /// `name` excludes the trailing slash, even for a directory query.
    pub fn indexed_path_attributes(&mut self, name: &[u8], directory: bool) -> Result<fori_repo::Resolved<'_>> {
        if name.is_empty() {
            self.retain_parents(name);
        } else {
            self.indexed_parents(name)?;
        }
        Ok(self.attrs.query(name, directory))
    }
    pub fn preflight(&mut self, name: &[u8]) -> Result<()> {
        crate::encoding::Encoding::select(&self.attributes(name, false)?).map(|_| ())
    }
    pub fn preflight_input(&mut self, name: &[u8]) -> Result<()> {
        crate::encoding::Encoding::select(&self.checkout_attributes(name)?).map(|_| ())
    }
    /// For index refresh only: zero may be a smudged stat and conversion can change the byte count.
    pub fn changed_size(&mut self, entry: &fori_index::Entry<'_, H>, file: &FileStat, observing: bool) -> Result<bool> {
        if entry.stat.size == 0 || entry.stat.size == file.stat.size {
            return Ok(false);
        }
        let converts =
            if observing { self.would_convert_observed(entry.path)? } else { self.would_convert(entry.path)? };
        Ok(!converts)
    }
    pub fn would_convert(&mut self, name: &[u8]) -> Result<bool> {
        self.parent(name)?;
        Ok(self.converts(name))
    }
    pub fn would_convert_observed(&mut self, name: &[u8]) -> Result<bool> {
        self.indexed_parents(name)?;
        Ok(self.converts(name))
    }
    fn converts(&mut self, name: &[u8]) -> bool {
        use fori_repo::Attribute;
        let attrs = self.attrs.query(name, false);
        if attrs.get(b"ident") == Attribute::Set
            || matches!(attrs.get(b"filter"), Attribute::Value(_))
            || attrs.get(b"working-tree-encoding") != Attribute::Unspecified
        {
            return true;
        }
        for key in [b"text".as_slice(), b"crlf"] {
            match attrs.get(key) {
                Attribute::Unset => return false,
                Attribute::Set | Attribute::Value(b"auto" | b"input") => return true,
                _ => (),
            }
        }
        matches!(attrs.get(b"eol"), Attribute::Value(b"lf" | b"crlf")) || self.conversion.input || self.conversion.auto
    }
    /// For a sorted pass with no intervening filters or worktree edits.
    /// A sibling can reuse both the open directory and its attributes.
    pub fn stat_cached(&mut self, name: &[u8]) -> Result<Option<FileStat>> {
        let Some(leaf) = self.find_parent(name)? else { return Ok(None) };
        crate::tracked::measure(self.fd()?, leaf)
    }
    /// Filters can replace later files. Reopen ancestors rather than trusting
    /// the descriptor cached before the child ran.
    pub fn stat(&mut self, name: &[u8]) -> Result<Option<FileStat>> {
        RepoPath::new(name)?;
        self.clear_missing();
        while self.dirs.len() > 1 {
            self.dirs.pop();
            self.attrs.pop();
        }
        self.base.clear();
        let mut tail = name;
        while let Some(i) = memchr::memchr(b'/', tail) {
            let Some(next) = child(self.fd()?, &tail[..i])? else { return Ok(None) };
            let end = name.len() - tail.len() + i;
            self.enter(next, &name[..end])?;
            tail = &tail[i + 1..];
        }
        crate::tracked::measure(self.fd()?, tail)
    }
    /// Convert already-read bytes with the attributes of a virtual path.
    /// Neither the named file nor its parent directory has to exist.
    pub fn convert_input(&mut self, name: &[u8], out: &mut Vec<u8>) -> Result<bool> {
        self.find_parent(name)?;
        self.convert(name, out)
    }
    /// A worktree-only patch never consults the index for line-ending conversion.
    pub fn convert_patch_input(&mut self, name: &[u8], out: &mut Vec<u8>, keep_crlf: bool) -> Result<bool> {
        self.find_parent(name)?;
        self.convert_with_eol(name, out, Some(keep_crlf))
    }
    /// Check the rules for a prospective checkout, including indexed rules below missing
    /// directories. Do not reopen parents between approving the rules and converting.
    pub fn convert_indexed_if(
        &mut self,
        name: &[u8],
        out: &mut Vec<u8>,
        accept: impl FnOnce(&fori_repo::Resolved<'_>) -> Result<bool>,
    ) -> Result<bool> {
        self.indexed_parents(name)?;
        if !accept(&self.attrs.query(name, false))? {
            return Ok(false);
        }
        self.convert(name, out)?;
        Ok(true)
    }
    fn convert(&mut self, name: &[u8], out: &mut Vec<u8>) -> Result<bool> {
        self.convert_with_eol(name, out, None)
    }
    fn convert_with_eol(&mut self, name: &[u8], out: &mut Vec<u8>, patch_eol: Option<bool>) -> Result<bool> {
        let attrs = self.attrs.query(name, false);
        let encoding = crate::encoding::Encoding::select(&attrs)?;
        let ran = crate::filter::clean(&mut self.filters, self.repo, attrs.get(b"filter"), name, out)?;
        encoding.encode(out, name, self.writing.then_some(self.conversion))?;
        crate::convert::normalize(
            self.conversion,
            &attrs,
            out,
            self.writing.then_some(name),
            patch_eol == Some(true),
            || {
                if patch_eol.is_some() {
                    return Ok(false);
                }
                let Some(entry) = self.index.get(name, 0)? else { return Ok(false) };
                self.scratch.clear();
                (self.blobs)(&entry.id, &mut self.scratch)?;
                Ok(crate::convert::contains_crlf(&self.scratch))
            },
        )?;
        Ok(ran)
    }
    pub fn read(&mut self, name: &[u8], expected: &FileStat, out: &mut Vec<u8>) -> Result<Cleaned> {
        self.read_for_refresh(name, expected, out, false).map(|(read, _)| read)
    }

    /// Retain a digest of the exact filter input, not a second read after conversion.
    pub fn read_for_refresh(
        &mut self,
        name: &[u8],
        expected: &FileStat,
        out: &mut Vec<u8>,
        prove: bool,
    ) -> Result<(Cleaned, Option<Id<H>>)> {
        let leaf = self.parent(name)?;
        let accept = |file: &FileStat| self.writing || file.mode == expected.mode;
        let stat = stable_read(self.fd()?, leaf, name, expected.mode, accept, out)?;
        self.convert_read(name, stat, out, prove)
    }

    /// A comparison need not keep the bytes of a large unconverted regular file.
    pub fn hash_large_raw(
        &mut self,
        name: &[u8],
        expected: &FileStat,
        observing: bool,
    ) -> Result<Option<(Cleaned, Id<H>)>> {
        self.large_raw(name, expected, observing, |fd, size| {
            hash_chunks::<H>(size, name, |buf| rustix::io::read(fd, buf))
        })
    }

    /// Lend a stable unconverted input to a private object writer. Its caller
    /// still owns publication and must not publish if the final stat fails.
    pub fn stage_large_raw(
        &mut self,
        name: &[u8],
        expected: &FileStat,
        mut write: impl FnMut(&File, u64) -> Result<Id<H>>,
    ) -> Result<Option<(Cleaned, Id<H>)>> {
        self.large_raw(name, expected, false, |fd, size| Ok(Some(write(fd, size as u64)?)))
    }

    fn large_raw(
        &mut self,
        name: &[u8],
        expected: &FileStat,
        observing: bool,
        read: impl FnMut(&File, usize) -> Result<Option<Id<H>>, ReadError>,
    ) -> Result<Option<(Cleaned, Id<H>)>> {
        if expected.mode & 0o170000 != 0o100000 || expected.stat.size < 16 << 20 {
            return Ok(None);
        }
        let Some(leaf) = self.find_parent(name)? else { return Ok(None) };
        if self.converts(name) {
            return Ok(None);
        }
        let accept = |file: &FileStat| file.mode == expected.mode;
        let result = if observing {
            self.observe_regular(leaf, name, accept, read)
        } else {
            let fd = self.fd()?;
            stable_regular(fd, leaf, name, accept, read, || fs::statat(fd, leaf, AtFlags::SYMLINK_NOFOLLOW))
        };
        match result {
            Ok((stat, id)) => Ok(Some((Cleaned { stat, filter_ran: false }, id))),
            Err(ReadError::Raced(_)) if observing => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    // A cached parent descriptor may still lead into a renamed directory.
    fn rooted(&mut self, name: &[u8], stat: FileStat) -> Result<bool> {
        if self.base.is_empty() {
            return Ok(true);
        }
        let (root, dirs) = self.dirs.split_first_mut().ok_or_else(changed)?;
        if cfg!(target_os = "linux") {
            // Walk the same nofollow path, using a cached descriptor only
            // after checking that its directory is still named by its parent.
            let mut parent = &root.fd;
            let mut start = 0;
            for dir in dirs {
                let component = name.get(start..dir.end).ok_or_else(changed)?;
                let live = match fs::statat(parent, component, AtFlags::SYMLINK_NOFOLLOW) {
                    Ok(s) => s,
                    Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => return Ok(false),
                    Err(err) => return Err(Error::io("stat", path(name), err.into())),
                };
                if fs::FileType::from_raw_mode(live.st_mode) != fs::FileType::Directory {
                    return Ok(false);
                }
                let pinned = match dir.identity {
                    Some(s) => s,
                    None => {
                        let s = fs::fstat(&dir.fd).map_err(|err| Error::io("stat", path(name), err.into()))?;
                        dir.identity = Some(s);
                        s
                    }
                };
                if (pinned.st_dev, pinned.st_ino) != (live.st_dev, live.st_ino) {
                    return Ok(false);
                }
                parent = &dir.fd;
                start = dir.end + 1;
            }
            Ok(crate::tracked::measure(parent, name.get(start..).ok_or_else(changed)?)? == Some(stat))
        } else {
            Ok(crate::tracked::Parents::default().stat(&root.fd, name)? == Some(stat))
        }
    }

    fn stable_observation(
        &mut self,
        leaf: &[u8],
        name: &[u8],
        mode: u32,
        accept: impl Fn(&FileStat) -> bool,
        out: &mut Vec<u8>,
    ) -> Result<FileStat, ReadError> {
        if mode & 0o170000 == 0o100000 {
            return self
                .observe_regular(leaf, name, accept, |fd, size| read_bytes(fd, name, size, out))
                .map(|(stat, ())| stat);
        }
        let stat = stable_read(self.fd()?, leaf, name, mode, accept, out)?;
        if self.rooted(name, stat)? { Ok(stat) } else { Err(ReadError::Raced(changed())) }
    }

    fn observe_regular<T>(
        &mut self,
        leaf: &[u8],
        name: &[u8],
        accept: impl Fn(&FileStat) -> bool,
        read: impl FnMut(&File, usize) -> Result<Option<T>, ReadError>,
    ) -> Result<(FileStat, T), ReadError> {
        let fd = self.fd()?;
        #[cfg(target_os = "macos")]
        if !self.base.is_empty()
            && let Some(flags) = crate::scan::nofollow_any()
        {
            let root = &self.dirs.first().ok_or_else(changed)?.fd;
            // One rooted stat checks both the live path and the opened inode.
            return stable_regular(fd, leaf, name, accept, read, || fs::statat(root, name, flags));
        }
        let (stat, value) =
            stable_regular(fd, leaf, name, accept, read, || fs::statat(fd, leaf, AtFlags::SYMLINK_NOFOLLOW))?;
        if self.rooted(name, stat)? { Ok((stat, value)) } else { Err(ReadError::Raced(changed())) }
    }

    /// Observe a file for comparison, not as proof for a destructive write.
    /// Reopen from the root once when the scan no longer describes the path.
    pub fn read_observed(&mut self, name: &[u8], expected: &FileStat, out: &mut Vec<u8>) -> Result<ObservedRead> {
        self.read_observed_for_refresh(name, expected, out, false).map(|(read, _)| read)
    }

    pub fn read_observed_for_refresh(
        &mut self,
        name: &[u8],
        expected: &FileStat,
        out: &mut Vec<u8>,
        prove: bool,
    ) -> Result<(ObservedRead, Option<Id<H>>)> {
        let mut expected = *expected;
        let mut retry = true;
        loop {
            if matches!(expected.mode & 0o170000, 0o100000 | 0o120000)
                && let Some(leaf) = self.find_parent(name)?
            {
                match self.stable_observation(leaf, name, expected.mode, |f| f.mode == expected.mode, out) {
                    Ok(stat) => {
                        let (read, raw) = self.convert_read(name, stat, out, prove)?;
                        return Ok((ObservedRead::Content(read), raw));
                    }
                    Err(ReadError::Raced(_)) => (),
                    Err(ReadError::Other(e)) => return Err(e),
                }
            }
            out.clear();
            let Some(now) = self.stat(name)?.filter(|f| matches!(f.mode & 0o170000, 0o100000 | 0o120000)) else {
                return Ok((ObservedRead::Missing, None));
            };
            if !std::mem::take(&mut retry) {
                return Ok((ObservedRead::Changed(now), None));
            }
            expected = now;
        }
    }

    fn convert_read(
        &mut self,
        name: &[u8],
        mut stat: FileStat,
        out: &mut Vec<u8>,
        prove: bool,
    ) -> Result<(Cleaned, Option<Id<H>>)> {
        let raw = prove.then(|| fori_core::hash_object(fori_core::ObjectKind::Blob, out)).transpose()?;
        let filter_ran = stat.mode & 0o170000 == 0o100000 && self.convert(name, out)?;
        // A filter can rewrite its own input and restore its mtime. Compare
        // the full timestamps, even if index matching ignores nanoseconds.
        // Keep the bytes already filtered, but don't certify the new file.
        if filter_ran && self.stat(name)? != Some(stat) {
            stat.stat.size = 0;
        }
        Ok((Cleaned { filter_ran, stat }, raw))
    }
}
fn changed() -> Error {
    Error::invalid("worktree file changed during read")
}
enum ReadError {
    Raced(Error),
    Other(Error),
}
impl From<ReadError> for Error {
    fn from(value: ReadError) -> Self {
        match value {
            ReadError::Raced(e) | ReadError::Other(e) => e,
        }
    }
}
impl From<Error> for ReadError {
    fn from(value: Error) -> Self {
        Self::Other(value)
    }
}
impl ReadError {
    fn lookup(op: &'static str, name: &[u8], cause: Errno) -> Self {
        let err = Error::io(op, path(name), cause.into());
        if matches!(cause, Errno::NOENT | Errno::NOTDIR | Errno::LOOP | Errno::ISDIR)
            || op == "readlink" && cause == Errno::INVAL
            || op == "open" && matches!(cause, Errno::NXIO | Errno::NODEV)
        {
            Self::Raced(err)
        } else {
            Self::Other(err)
        }
    }
}

// Retry only before a filter can observe the input. Add takes executable
// permissions from the stable descriptor, not the earlier scan.
fn stable_read(
    fd: &OwnedFd,
    leaf: &[u8],
    name: &[u8],
    mode: u32,
    accept: impl Fn(&FileStat) -> bool,
    out: &mut Vec<u8>,
) -> Result<FileStat, ReadError> {
    stable_read_checked(fd, leaf, name, mode, accept, out, || fs::statat(fd, leaf, AtFlags::SYMLINK_NOFOLLOW))
}

fn stable_read_checked(
    fd: &OwnedFd,
    leaf: &[u8],
    name: &[u8],
    mode: u32,
    accept: impl Fn(&FileStat) -> bool,
    out: &mut Vec<u8>,
    after: impl Fn() -> rustix::io::Result<fs::Stat>,
) -> Result<FileStat, ReadError> {
    if mode & 0o170000 == 0o100000 {
        return stable_regular(fd, leaf, name, accept, |file, size| read_bytes(file, name, size, out), after)
            .map(|(stat, ())| stat);
    }
    if mode & 0o170000 != 0o120000 {
        return Err(Error::invalid("not a regular file or symlink").into());
    }
    let current = || fs::statat(fd, leaf, AtFlags::SYMLINK_NOFOLLOW).map_err(|e| ReadError::lookup("stat", name, e));
    for _ in 0..3 {
        out.clear();
        let before = current()?;
        if FileStat::from(before).mode != mode {
            return Err(ReadError::Raced(changed()));
        }
        *out = fs::readlinkat(fd, leaf, std::mem::take(out))
            .map_err(|e| ReadError::lookup("readlink", name, e))?
            .into_bytes();
        if unchanged(before, current()?) {
            return Ok(before.into());
        }
    }
    Err(ReadError::Raced(changed()))
}

fn stable_regular<T>(
    fd: &OwnedFd,
    leaf: &[u8],
    name: &[u8],
    accept: impl Fn(&FileStat) -> bool,
    mut read: impl FnMut(&File, usize) -> Result<Option<T>, ReadError>,
    after: impl Fn() -> rustix::io::Result<fs::Stat>,
) -> Result<(FileStat, T), ReadError> {
    for _ in 0..3 {
        let file = File::from(
            fs::openat(fd, leaf, flags() | OFlags::NONBLOCK, Mode::empty())
                .map_err(|e| ReadError::lookup("open", name, e))?,
        );
        let raw = fs::fstat(&file).map_err(|e| Error::io("stat", path(name), e.into()))?;
        let size = usize::try_from(raw.st_size).map_err(|_| Error::invalid("invalid worktree file size"))?;
        let before = FileStat::from(raw);
        if before.mode & 0o170000 != 0o100000 || !accept(&before) {
            return Err(ReadError::Raced(changed()));
        }
        // A final name check also verifies the pinned inode's metadata.
        if let Some(out) = read(&file, size)?
            && unchanged(raw, after().map_err(|e| ReadError::lookup("stat", name, e))?)
        {
            return Ok((before, out));
        }
    }
    Err(ReadError::Raced(changed()))
}

fn read_bytes(file: &File, name: &[u8], size: usize, out: &mut Vec<u8>) -> Result<Option<()>, ReadError> {
    out.clear();
    while out.len() < size {
        if out.len() == out.capacity() {
            out.try_reserve((size - out.len()).min(1024 * 1024))
                .map_err(|_| Error::invalid("cannot allocate worktree file buffer"))?;
        }
        match rustix::io::read(file, rustix::buffer::spare_capacity(out)) {
            Ok(0) => break,
            Ok(_) | Err(Errno::INTR) => (),
            Err(e) => return Err(ReadError::lookup("read", name, e)),
        }
    }
    Ok((out.len() == size).then_some(()))
}

const HASH_BLOCK: usize = 64 * 1024;

fn hash_chunks<H: HashKind>(
    size: usize,
    name: &[u8],
    mut read: impl FnMut(&mut [u8]) -> rustix::io::Result<usize>,
) -> Result<Option<Id<H>>, ReadError> {
    let mut digest = ObjectHasher::<H>::new(ObjectKind::Blob, size as u64);
    let mut buf = vec![0; HASH_BLOCK];
    let mut left = size;
    while left != 0 {
        fori_core::check_interrupt();
        match read(&mut buf[..left.min(HASH_BLOCK)]) {
            Ok(0) => return Ok(None),
            Ok(n) => {
                digest.update(&buf[..n]);
                left -= n;
            }
            Err(Errno::INTR) => (),
            Err(e) => return Err(ReadError::lookup("read", name, e)),
        }
    }
    Ok(Some(digest.finish()?))
}

#[test]
fn hash_reads_in_bounded_blocks() -> Result<()> {
    let size = 2 * HASH_BLOCK + 1;
    let mut calls = 0;
    let sha = hash_chunks::<fori_core::Sha1>(size, b"fixture", |out| {
        calls += 1;
        assert!(out.len() <= HASH_BLOCK);
        out.fill(b'a');
        Ok(out.len())
    })?;
    assert_eq!(calls, 3);
    assert_eq!(sha, Some(fori_core::hash_object(ObjectKind::Blob, &vec![b'a'; size])?));
    Ok(())
}
#[cfg(test)]
#[test]
fn shortening_after_fstat_retries_the_read() -> Result<()> {
    let dir = std::env::temp_dir();
    let mut temp = fori_core::TempFile::new(&dir, fori_core::FileMode::Private)?;
    temp.write_all(b"original").map_err(|e| Error::io("write fixture", temp.path(), e))?;
    let root = fs::open(&dir, OFlags::RDONLY | OFlags::DIRECTORY, Mode::empty())
        .map_err(|e| Error::io("open fixture", &dir, e.into()))?;
    let leaf = temp.path().file_name().ok_or_else(changed)?.as_encoded_bytes();
    let first = std::cell::Cell::new(true);
    let mut bytes = Vec::new();
    let stat = stable_read(
        &root,
        leaf,
        leaf,
        0o100000,
        |_| {
            if first.replace(false) {
                temp.file().set_len(3).expect("shorten after fstat");
            }
            true
        },
        &mut bytes,
    )?;
    assert_eq!(stat.stat.size, 3);
    assert_eq!(bytes, b"ori");
    let read = stable_read_checked(
        &root,
        leaf,
        leaf,
        0o100000,
        |_| true,
        &mut bytes,
        || {
            let mut replaced = fs::statat(&root, leaf, AtFlags::SYMLINK_NOFOLLOW)?;
            replaced.st_ino ^= 1;
            Ok(replaced)
        },
    );
    assert!(matches!(read, Err(ReadError::Raced(_))));
    Ok(())
}

#[test]
fn rooted_observation_rejects_a_replaced_parent() -> std::result::Result<(), Box<dyn std::error::Error>> {
    use std::fs;
    let unique = fori_core::TempFile::new(&std::env::temp_dir(), fori_core::FileMode::Private)?;
    let root = unique.path().with_extension("worktree");
    fs::create_dir(&root)?;
    let result = (|| -> std::result::Result<_, Box<dyn std::error::Error>> {
        fs::create_dir_all(root.join(".git/objects"))?;
        fs::create_dir(root.join(".git/refs"))?;
        fs::write(root.join(".git/HEAD"), b"ref: refs/heads/main\n")?;
        fs::write(root.join(".git/config"), b"[core]\nignorecase = false\n")?;
        fs::create_dir(root.join("parent"))?;
        fs::write(root.join("parent/file"), b"old")?;
        let repo = Repository::discover(&root, &[])?;
        let image = Index::<fori_core::Sha1>::empty();
        let mut cleaner = Cleaner::new(&repo, &image)?;
        let name = b"parent/file";
        let leaf = cleaner.parent(name)?;
        let mode = crate::tracked::measure(cleaner.fd()?, leaf)?.ok_or_else(changed)?.mode;
        let moved = std::cell::Cell::new(false);
        let read = cleaner.stable_observation(
            leaf,
            name,
            mode,
            |_| {
                if !moved.replace(true) {
                    fs::rename(root.join("parent"), root.join("old-parent")).unwrap();
                    fs::create_dir(root.join("parent")).unwrap();
                    fs::write(root.join("parent/file"), b"new").unwrap();
                }
                true
            },
            &mut Vec::new(),
        );
        assert!(matches!(read, Err(ReadError::Raced(_))));
        assert_eq!(fs::read(root.join("parent/file"))?, b"new");
        Ok(())
    })();
    fs::remove_dir_all(root)?;
    result
}

fn unchanged(a: fs::Stat, b: fs::Stat) -> bool {
    a.st_dev == b.st_dev
        && a.st_ino == b.st_ino
        && a.st_size == b.st_size
        && a.st_mtime == b.st_mtime
        && a.st_ctime == b.st_ctime
        && FileStat::from(a) == FileStat::from(b)
}
