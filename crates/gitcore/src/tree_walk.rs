//! Walking trees. Ported from tree-walk.c.

use crate::hash::{HashAlgo, ObjectId};
use crate::json_writer::JsonWriter;
use crate::object::{ObjectType, S_IFINVALID, canon_mode, parse_mode, s_isdir, s_isgitlink};
use crate::object_name::GetOidError;
use crate::pathspec::{
    PATHSPEC_ALL_MAGIC, PATHSPEC_EXCLUDE, PATHSPEC_GLOB, PATHSPEC_ICASE, PATHSPEC_MAXDEPTH, PATHSPEC_ONESTAR, Pathspec,
    PathspecItem,
};
use crate::repository::{Repository, the_repository};
use crate::trace2;
use crate::tree::name_compare;
use crate::usage::b;
use crate::wildmatch::{WM_CASEFOLD, WM_PATHNAME, wildmatch};
use std::cmp::Ordering;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering::Relaxed};

/// `struct name_entry`: an entry in a tree. The path borrows the buffer of the
/// tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NameEntry<'a> {
    pub oid: ObjectId,
    pub path: &'a [u8],
    pub mode: u32,
}

/// `TREE_DESC_RAW_MODES`: do not canonicalize the modes.
pub const TREE_DESC_RAW_MODES: u32 = 1 << 0;

/// `struct tree_desc`: the current state of the walk through a tree.
#[derive(Clone, Copy)]
pub struct TreeDesc<'a> {
    algo: HashAlgo,
    /// Starts at the current entry.
    buffer: &'a [u8],
    /// The size of the current entry.
    entry_size: usize,
    /// Only meaningful unless the walk is at its end.
    entry: NameEntry<'a>,
    flags: u32,
}

impl<'a> TreeDesc<'a> {
    fn init(algo: HashAlgo, buffer: &'a [u8], flags: u32) -> Result<TreeDesc<'a>, &'static str> {
        let entry = NameEntry { oid: algo.null_oid(), path: b"", mode: 0 };
        let mut desc = TreeDesc { algo, buffer, entry_size: 0, entry, flags };
        desc.decode()?;
        Ok(desc)
    }

    /// `init_tree_desc()`: decodes the first entry; dies if it is corrupt.
    /// `algo` is that of the name of the tree.
    pub fn new(algo: HashAlgo, buffer: &'a [u8]) -> TreeDesc<'a> {
        TreeDesc::init(algo, buffer, 0).unwrap_or_else(|err| die!("{}", err))
    }

    /// `init_tree_desc_gently()`: `None` after an error.
    pub fn new_gently(algo: HashAlgo, buffer: &'a [u8], flags: u32) -> Option<TreeDesc<'a>> {
        TreeDesc::init(algo, buffer, flags).inspect_err(|err| _ = error!("{}", err)).ok()
    }

    /// `decode_tree_entry()`
    fn decode(&mut self) -> Result<(), &'static str> {
        let (buf, hashsz) = (self.buffer, self.algo.rawsz());
        if buf.is_empty() {
            return Ok(());
        }
        if buf.len() < hashsz + 3 || buf[buf.len() - (hashsz + 1)] != 0 {
            return Err("too-short tree object");
        }
        let (mode, rest) = parse_mode(buf).ok_or("malformed mode in tree entry")?;
        // The check above ensures that there is a NUL which is followed by
        // enough data.
        let len = rest.iter().position(|&c| c == 0).ok_or("too-short tree object")?;
        if len == 0 {
            return Err("empty filename in tree entry");
        }
        let raw_oid = rest[len + 1..].get(..hashsz).ok_or("too-short tree object")?;
        let mode = u32::from(mode);
        self.entry = NameEntry {
            oid: ObjectId::from_raw(raw_oid, self.algo),
            path: &rest[..len],
            mode: if self.flags & TREE_DESC_RAW_MODES != 0 { mode } else { canon_mode(mode) },
        };
        self.entry_size = buf.len() - rest.len() + len + 1 + hashsz;
        Ok(())
    }

    /// The current entry; `None` at the end.
    pub fn entry(&self) -> Option<&NameEntry<'a>> {
        (!self.buffer.is_empty()).then_some(&self.entry)
    }

    /// The number of bytes left, including the current entry.
    pub fn size(&self) -> usize {
        self.buffer.len()
    }

    /// The rest of the tree, starting at the current entry.
    pub fn buffer(&self) -> &'a [u8] {
        self.buffer
    }

    fn advance(&mut self) -> Result<(), &'static str> {
        self.buffer = &self.buffer[self.entry_size..];
        self.decode()
    }

    /// `update_tree_entry()`: walks to the next entry; dies if it is corrupt.
    pub fn update(&mut self) {
        self.advance().unwrap_or_else(|err| die!("{}", err));
    }

    /// `update_tree_entry_gently()`: false after an error, which ends the walk.
    pub fn update_gently(&mut self) -> bool {
        let res = self.advance();
        if let Err(err) = res {
            error!("{}", err);
            self.buffer = &[];
        }
        res.is_ok()
    }

    /// `tree_entry()`: returns the current entry and walks to the next one.
    pub fn next_entry(&mut self) -> Option<NameEntry<'a>> {
        let entry = *self.entry()?;
        self.update();
        Some(entry)
    }

    /// `tree_entry_gently()`: like upstream, ends one entry early if the one
    /// after it is corrupt.
    pub fn next_entry_gently(&mut self) -> Option<NameEntry<'a>> {
        let entry = *self.entry()?;
        self.update_gently().then_some(entry)
    }
}

/// `fill_tree_descriptor()`: reads what a [`TreeDesc`] needs; empty without a
/// name. Dies if there is no such tree.
pub fn fill_tree_descriptor(r: &'static Repository, oid: Option<&ObjectId>) -> Vec<u8> {
    let Some(oid) = oid else { return Vec::new() };
    match r.objects().read_object_peeled(oid, ObjectType::Tree) {
        Some((_, buf)) => buf,
        None => die!("unable to read tree ({})", oid),
    }
}

/// `struct traverse_info`: the state of a traversal of one level.
#[derive(Default)]
pub struct TraverseInfo<'a> {
    /// The directory, with a trailing slash unless empty, during the traversal.
    pub traverse_path: Vec<u8>,
    /// The level above. Upstream has a dummy if the traversal starts at a named
    /// tree; check `pathlen` to find out whether this is the root.
    pub prev: Option<&'a TraverseInfo<'a>>,
    /// The entry for the current tree (if the tree is a subtree).
    pub name: &'a [u8],
    pub mode: u32,
    /// The length of the full path for the current tree, with the slash.
    pub pathlen: usize,
    pub pathspec: Option<&'a Pathspec>,
    /// Can be used by callbacks to maintain directory-file conflicts.
    pub df_conflicts: u64,
    /// Whether to go on after the first error.
    pub show_all_errors: bool,
}

/// `traverse_callback_t`: called with a mask of the trees that have an entry of
/// the current name, a mask of those where it is a directory, the entries and
/// the state. A negative result ends the traversal; otherwise it is a mask of
/// the trees to advance to their next entry.
pub type TraverseCallback<'a> =
    dyn for<'b> FnMut(u64, u64, &[Option<NameEntry<'b>>], &mut TraverseInfo<'_>) -> i32 + 'a;

static TRAVERSE_TREES_COUNT: AtomicI64 = AtomicI64::new(0);
static TRAVERSE_TREES_CUR_DEPTH: AtomicI64 = AtomicI64::new(0);
static TRAVERSE_TREES_MAX_DEPTH: AtomicI64 = AtomicI64::new(0);

fn trace2_traverse_trees_statistics_atexit() {
    let mut jw = JsonWriter::new();
    jw.object_begin(false);
    jw.object_intmax("traverse_trees_count", TRAVERSE_TREES_COUNT.load(Relaxed));
    jw.object_intmax("traverse_trees_max_depth", TRAVERSE_TREES_MAX_DEPTH.load(Relaxed));
    jw.end();
    trace2::data_json("traverse_trees", Some(the_repository()), "statistics", &jw);
}

impl<'a> TraverseInfo<'a> {
    /// `setup_traverse_info()`: for a traversal that starts at `base`.
    pub fn new(base: &'a [u8]) -> TraverseInfo<'a> {
        static REGISTERED: AtomicBool = AtomicBool::new(false);
        if trace2::is_enabled() && !REGISTERED.swap(true, Relaxed) {
            crate::stdio::atexit(trace2_traverse_trees_statistics_atexit);
        }
        let name = base.strip_suffix(b"/").unwrap_or(base);
        TraverseInfo { name, pathlen: if name.is_empty() { 0 } else { name.len() + 1 }, ..Default::default() }
    }
}

/// `traverse_path_len()`: the length of the result of [`make_traverse_path`].
pub fn traverse_path_len(info: Option<&TraverseInfo<'_>>, namelen: usize) -> usize {
    info.map_or(0, |i| i.pathlen) + namelen
}

/// `make_traverse_path()`, `strbuf_make_traverse_path()`: the full path of an
/// entry of the tree that `info` stands for.
pub fn make_traverse_path(info: Option<&TraverseInfo<'_>>, name: &[u8]) -> Vec<u8> {
    let (mut info, mut name) = (info, name);
    // Always points to the end of the name we're about to add
    let mut pos = traverse_path_len(info, name.len());
    let mut path = vec![0; pos];
    loop {
        if pos < name.len() {
            BUG!("traverse_info pathlen does not match strings");
        }
        path[pos - name.len()..pos].copy_from_slice(name);
        pos -= name.len();
        if pos == 0 {
            return path;
        }
        pos -= 1;
        path[pos] = b'/';
        let Some(level) = info else { BUG!("traverse_info ran out of list items") };
        name = level.name;
        info = level.prev;
    }
}

/// `struct tree_desc_x`
struct TreeDescX<'a> {
    d: TreeDesc<'a>,
    /// The addresses of the entries that were returned early.
    skip: Vec<*const u8>,
}

/// The caller wants to pick *a* from a tree or nothing.
/// We are looking at *b* in a tree.
///
/// (0) If a and b are the same name, we are trivially happy.
///
/// There are three possibilities where *a* could be hiding
/// behind *b*.
///
/// (1) *a* == "t",   *b* == "ab"  i.e. *b* sorts earlier than *a* no
///                                matter what.
/// (2) *a* == "t",   *b* == "t-2" and "t" is a subtree in the tree;
/// (3) *a* == "t-2", *b* == "t"   and "t-2" is a blob in the tree.
///
/// Otherwise we know *a* won't appear in the tree without
/// scanning further, and the result is `Less`.
fn check_entry_match(a: &[u8], b: &[u8]) -> Ordering {
    let cmp = name_compare(a, b);
    // b comes after a; are we looking at case (2)?
    if cmp.is_lt() && a.len() < b.len() && b.starts_with(a) && b[a.len()] < b'/' {
        return Ordering::Greater; // keep looking
    }
    cmp
}

impl<'a> TreeDescX<'a> {
    /// From the extended tree_desc, extract the first name entry, while
    /// paying attention to the candidate "first" name.  Most importantly,
    /// when looking for an entry, if there are entries that sorts earlier
    /// in the tree object representation than that name, skip them and
    /// process the named entry first.  We will remember that we haven't
    /// processed the first entry yet, and in the later call skip the
    /// entry we processed early when update_extended_entry() is called.
    ///
    /// E.g. if the underlying tree object has these entries:
    ///
    ///    blob    "t-1"
    ///    blob    "t-2"
    ///    tree    "t"
    ///    blob    "t=1"
    ///
    /// and the "first" asks for "t", remember that we still need to
    /// process "t-1" and "t-2" but extract "t".  After processing the
    /// entry "t" from this call, the caller will let us know by calling
    /// update_extended_entry() that we can remember "t" has been processed
    /// already.
    fn extended_entry_extract(&mut self, first: Option<&[u8]>) -> Option<NameEntry<'a>> {
        // Skip the entries that we already returned in earlier rounds.
        while self.skip.contains(&self.d.entry()?.path.as_ptr()) {
            self.d.update();
        }
        let Some(first) = first else { return self.d.entry().copied() };

        // The caller wants "first" from this tree, or nothing. If it may be
        // hiding behind the current entry, we need to look ahead.
        let mut probe = self.d;
        loop {
            let entry = *probe.entry()?;
            match check_entry_match(first, entry.path) {
                Ordering::Less => return None,
                Ordering::Equal => return Some(entry),
                Ordering::Greater => probe.update(),
            }
        }
    }

    fn update_extended_entry(&mut self, entry: &NameEntry<'_>) {
        if self.d.entry.path.as_ptr() == entry.path.as_ptr() {
            self.d.update();
        } else {
            // we have returned this entry early
            self.skip.push(entry.path.as_ptr());
        }
    }
}

/// `traverse_trees()`: walks up to 31 trees in parallel and calls `f` once for
/// each name.
pub fn traverse_trees(
    r: &'static Repository,
    trees: &[TreeDesc<'_>],
    info: &mut TraverseInfo<'_>,
    f: &mut TraverseCallback<'_>,
) -> i32 {
    if TRAVERSE_TREES_CUR_DEPTH.load(Relaxed) > i64::from(r.settings().max_allowed_tree_depth) {
        return error!("exceeded maximum allowed tree depth");
    }
    TRAVERSE_TREES_COUNT.fetch_add(1, Relaxed);
    let depth = TRAVERSE_TREES_CUR_DEPTH.fetch_add(1, Relaxed) + 1;
    TRAVERSE_TREES_MAX_DEPTH.fetch_max(depth, Relaxed);

    let mut ret = 0;
    let mut tx: Vec<_> = trees.iter().map(|d| TreeDescX { d: *d, skip: Vec::new() }).collect();
    let mut entry = vec![None; trees.len()];
    let mut base = Vec::new();
    if info.pathlen > 0 {
        base = make_traverse_path(info.prev, info.name);
        base.push(b'/');
    }
    info.traverse_path.clone_from(&base);
    let mut interesting = Interesting::Entry;
    loop {
        // A tree may have "t-2" at the current location even
        // though it may have "t" that is a subtree behind it,
        // and another tree may return "t".  We want to grab
        // all "t" from all trees to match in such a case.
        let mut first: Option<&[u8]> = None;
        for t in &mut tx {
            if let Some(e) = t.extended_entry_extract(None)
                && first.is_none_or(|first| name_compare(e.path, first).is_lt())
            {
                first = Some(e.path);
            }
        }
        let Some(first) = first else { break };

        // Get the earliest name from the trees
        let (mut mask, mut dirmask) = (0u64, 0u64);
        for (i, (t, e)) in tx.iter_mut().zip(&mut entry).enumerate() {
            *e = t.extended_entry_extract(Some(first));
            if let Some(e) = e {
                mask |= 1 << i;
                if s_isdir(e.mode) {
                    dirmask |= 1 << i;
                }
            }
        }
        // The last one that exists
        let Some(e) = entry.iter().rev().flatten().next() else { break };
        // `prune_traversal()`
        interesting = match info.pathspec {
            Some(ps) if !matches!(interesting, Interesting::AllEntries | Interesting::AllEntriesNot) => {
                tree_entry_interesting(r, e, &mut base, ps)
            }
            Some(_) => interesting,
            None => Interesting::AllEntries,
        };
        if interesting == Interesting::AllEntriesNot {
            break;
        }
        if interesting != Interesting::EntryNot {
            let trees_used = f(mask, dirmask, &entry, info);
            if trees_used < 0 {
                ret = trees_used;
                if !info.show_all_errors {
                    break;
                }
            }
            mask &= i64::from(trees_used) as u64;
        }
        for (i, (t, e)) in tx.iter_mut().zip(&entry).enumerate() {
            if let Some(e) = e.as_ref().filter(|_| mask & 1 << i != 0) {
                t.update_extended_entry(e);
            }
        }
    }
    info.traverse_path = Vec::new();

    TRAVERSE_TREES_CUR_DEPTH.fetch_sub(1, Relaxed);
    ret
}

fn find_tree_entry(r: &'static Repository, mut t: TreeDesc<'_>, name: &[u8]) -> Option<(ObjectId, u32)> {
    while let Some(entry) = t.next_entry() {
        let len = entry.path.len();
        if len > name.len() {
            continue;
        }
        match name[..len].cmp(entry.path) {
            Ordering::Greater => continue,
            Ordering::Less => break,
            Ordering::Equal => {}
        }
        let rest = &name[len..];
        if rest.is_empty() {
            return Some((entry.oid, entry.mode));
        }
        if rest[0] != b'/' {
            continue;
        }
        if !s_isdir(entry.mode) {
            break;
        }
        if rest.len() == 1 {
            return Some((entry.oid, entry.mode));
        }
        return get_tree_entry(r, &entry.oid, &rest[1..]);
    }
    None
}

/// `get_tree_entry()`: walks trees starting with `tree_oid` to find the name
/// and mode of the entry for `name`. An empty name stands for the tree itself,
/// with the mode `S_IFINVALID` (upstream does not touch the mode).
pub fn get_tree_entry(r: &'static Repository, tree_oid: &ObjectId, name: &[u8]) -> Option<(ObjectId, u32)> {
    let (root, tree) = r.objects().read_object_peeled(tree_oid, ObjectType::Tree)?;
    if name.is_empty() {
        return Some((root, S_IFINVALID));
    }
    find_tree_entry(r, TreeDesc::new(tree_oid.algo(), &tree), name)
}

/// This is Linux's built-in max for the number of symlinks to follow.
/// That limit, of course, does not affect git, but it's a reasonable
/// choice.
const GET_TREE_ENTRY_FOLLOW_SYMLINKS_MAX_LINKS: u32 = 40;

/// What [`get_tree_entry_follow_symlinks`] found.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum FollowedEntry {
    /// An object inside the repository, and its mode.
    Inside(ObjectId, u32),
    /// A symlink points to this path outside the repository.
    Outside(Vec<u8>),
}

/// `get_tree_entry_follow_symlinks()`: finds a tree entry by following symlinks
/// in `tree_oid` (which is assumed to be the root of the repository). In the
/// event that a symlink points outside the repository (e.g. a link to /foo or a
/// root-level link to ../foo), the portion of the link which is outside the
/// repository will be returned.
pub fn get_tree_entry_follow_symlinks(
    r: &'static Repository,
    tree_oid: &ObjectId,
    name: &[u8],
) -> Result<FollowedEntry, GetOidError> {
    let mut err = GetOidError::MissingObject;
    let mut mode = S_IFINVALID;
    let mut current_tree_oid = *tree_oid;
    let mut namebuf = name.to_vec();
    let mut follows_remaining = GET_TREE_ENTRY_FOLLOW_SYMLINKS_MAX_LINKS;
    // The trees above and including the current one. `descend` tells that the
    // current tree has to be read first.
    let mut parents: Vec<(ObjectId, Vec<u8>)> = Vec::new();
    let mut descend = true;
    loop {
        if descend {
            let (root, tree) = r.objects().read_object_peeled(&current_tree_oid, ObjectType::Tree).ok_or(err)?;
            let empty = tree.is_empty();
            parents.push((root, tree));
            if namebuf.is_empty() {
                return Ok(FollowedEntry::Inside(root, mode));
            }
            if empty {
                return Err(err);
            }
            descend = false;
        }

        // Handle symlinks to e.g. a//b by removing leading slashes
        let slashes = namebuf.iter().take_while(|&&c| c == b'/').count();
        namebuf.drain(..slashes);

        // Split namebuf into a first component and a remainder
        let first_slash = namebuf.iter().position(|&c| c == b'/');
        let len = first_slash.unwrap_or(namebuf.len());

        // We could end up with .. in the namebuf if it
        // appears in a symlink.
        if namebuf[..len] == *b".." {
            if parents.len() == 1 {
                return Ok(FollowedEntry::Outside(namebuf));
            }
            parents.pop();
            namebuf.drain(..if first_slash.is_some() { 3 } else { 2 });
            continue;
        }

        let (parent_oid, parent_tree) = parents.last().expect("starts with the root");
        // We could end up here via a symlink to dir/..
        if len == 0 {
            return Ok(FollowedEntry::Inside(*parent_oid, mode));
        }

        // Look up the first (or only) path component in the tree.
        let desc = TreeDesc::new(parent_oid.algo(), parent_tree);
        (current_tree_oid, mode) = find_tree_entry(r, desc, &namebuf[..len]).ok_or(err)?;
        match mode & crate::object::S_IFMT {
            crate::object::S_IFDIR => {
                if first_slash.is_none() {
                    return Ok(FollowedEntry::Inside(current_tree_oid, mode));
                }
                descend = true;
                namebuf.drain(..=len);
            }
            crate::object::S_IFREG => {
                return if first_slash.is_none() {
                    Ok(FollowedEntry::Inside(current_tree_oid, mode))
                } else {
                    Err(GetOidError::NotDir)
                };
            }
            crate::object::S_IFLNK => {
                // Follow a symlink
                if follows_remaining == 0 {
                    return Err(GetOidError::SymlinkLoop);
                }
                follows_remaining -= 1;

                // At this point, we have followed at a least
                // one symlink, so on error we need to report this.
                err = GetOidError::DanglingSymlink;
                let (_, mut contents) = r.objects().read_object(&current_tree_oid).ok_or(err)?;
                // Upstream continues with a C string.
                if let Some(nul) = contents.iter().position(|&c| c == 0) {
                    contents.truncate(nul);
                    namebuf.truncate(len);
                }
                if contents.first() == Some(&b'/') {
                    return Ok(FollowedEntry::Outside(contents));
                }
                namebuf.splice(..len, contents);
            }
            // Upstream looks for the same component further on in the tree,
            // where it cannot be.
            _ => return Err(err),
        }
    }
}

/// `enum interesting`
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Interesting {
    /// no, and no subsequent entries will be either
    AllEntriesNot = -1,
    EntryNot = 0,
    Entry = 1,
    /// yes, and all subsequent entries will be
    AllEntries = 2,
}

/// `git_fnmatch()` of dir.c, returning whether there is a match.
fn git_fnmatch(item: &PathspecItem, mut pattern: &[u8], mut string: &[u8], prefix: usize) -> bool {
    if prefix > 0 {
        if !item.eq_n(pattern, string, prefix) {
            return false;
        }
        pattern = &pattern[prefix..];
        string = &string[prefix..];
    }
    if item.flags & PATHSPEC_ONESTAR != 0 {
        pattern = &pattern[1..];
        return string.len() >= pattern.len() && item.eq(pattern, &string[string.len() - pattern.len()..]);
    }
    let casefold = if item.magic & PATHSPEC_ICASE != 0 { WM_CASEFOLD } else { 0 };
    // wildmatch has not learned no FNM_PATHNAME mode yet
    let pathname = if item.magic & PATHSPEC_GLOB != 0 { WM_PATHNAME } else { 0 };
    wildmatch(pattern, string, casefold | pathname)
}

/// `within_depth()` of dir.c
fn within_depth(name: &[u8], depth: usize, max_depth: i32) -> bool {
    let depth = depth + name.iter().filter(|&&c| c == b'/').count();
    i64::try_from(depth).is_ok_and(|depth| depth <= i64::from(max_depth))
}

/// `match_pathspec_attrs()` belongs to dir.c.
fn match_pathspec_attrs(_r: &'static Repository, name: &[u8], _item: &PathspecItem) -> bool {
    die!("not ported: matching the attributes of '{}' with a pathspec", b(name))
}

fn match_entry(item: &PathspecItem, entry: &NameEntry<'_>, match_: &[u8], never_interesting: &mut Interesting) -> bool {
    let (path, pathlen) = (entry.path, entry.path.len());
    let mut compared = false;
    if item.magic & PATHSPEC_ICASE != 0 {
        // "Never interesting" trick requires exact
        // matching. We could do something clever with inexact
        // matching, but it's trickier (and not to forget that
        // strcasecmp is locale-dependent, at least in
        // glibc). Just disable it for now. It can't be worse
        // than the wildcard's codepath of '[Tt][Hi][Is][Ss]'
        // pattern.
        *never_interesting = Interesting::EntryNot;
    } else if *never_interesting != Interesting::EntryNot {
        // We have not seen any match that sorts later
        // than the current path.

        // Does match sort strictly earlier than path
        // with their common parts?
        let common = match_.len().min(pathlen);
        let m = match_[..common].cmp(&path[..common]);
        if m.is_lt() {
            return false;
        }
        compared = true;

        // If we come here even once, that means there is at
        // least one pathspec that would sort equal to or
        // later than the path we are currently looking at.
        // In other words, if we have never reached this point
        // after iterating all pathspecs, it means all
        // pathspecs are either outside of base, or inside the
        // base but sorts strictly earlier than the current
        // one.  In either case, they will never match the
        // subsequent entries.  In such a case, we initialized
        // the variable to -1 and that is what will be
        // returned, allowing the caller to terminate early.
        *never_interesting = Interesting::EntryNot;
        if m.is_gt() {
            return false;
        }
    }

    if pathlen > match_.len() {
        return false;
    }
    if match_.len() > pathlen {
        if match_[pathlen] != b'/' {
            return false;
        }
        // Reject non-directories as partial pathnames, except
        // when match is a submodule with a trailing slash and
        // nothing else (to handle 'submod/' and 'submod'
        // uniformly).
        if !s_isdir(entry.mode) && (!s_isgitlink(entry.mode) || match_.len() > pathlen + 1) {
            return false;
        }
    }
    // If common part matched earlier then it is a hit,
    // because we rejected the case where path is not a
    // leading directory and is shorter than match.
    //
    // match_entry does not check if the prefix part is
    // matched case-sensitively. If the entry is a
    // directory and part of prefix, it'll be rematched
    // eventually by basecmp with special treatment for
    // the prefix.
    compared || item.eq_n(match_, path, pathlen)
}

/// `!basecmp()`: a comparison that respects `:(icase)`, except for the prefix.
fn base_eq(item: &PathspecItem, base: &[u8], match_: &[u8], len: usize) -> bool {
    let exact = if item.magic & PATHSPEC_ICASE != 0 { len.min(item.prefix) } else { 0 };
    base[..exact] == match_[..exact] && item.eq_n(&base[exact..], &match_[exact..], len - exact)
}

fn match_dir_prefix(item: &PathspecItem, base: &[u8]) -> bool {
    let match_ = &item.match_;
    // If the base is a subdirectory of a path which
    // was specified, all of them are interesting.
    base_eq(item, base, match_, match_.len())
        && (match_.is_empty() || base.get(match_.len()) == Some(&b'/') || match_.last() == Some(&b'/'))
}

/// `match_wildcard_base()`: matches the leading non-wildcard part of the
/// pathspec, which must not be empty, with the base.
fn match_wildcard_base(item: &PathspecItem, base: &[u8]) -> bool {
    // The wildcard part is not considered in this function. Note that base ends
    // with '/' so we are sure it really matches directory.
    //
    // We could have checked entry against the non-wildcard part
    // that is not in base and does similar never_interesting
    // optimization as in match_entry. For now just be happy with
    // base comparison.
    base_eq(item, base, &item.match_, base.len().min(item.nowildcard_len))
}

enum ItemMatch {
    No,
    /// Matches, provided that the attributes do.
    Yes,
    Return(Interesting),
}

fn match_item(
    entry: &NameEntry<'_>,
    base: &mut Vec<u8>,
    ps: &Pathspec,
    item: &PathspecItem,
    never_interesting: &mut Interesting,
) -> ItemMatch {
    let (baselen, matchlen) = (base.len(), item.match_.len());
    let isdir = s_isdir(entry.mode);
    let submodule = ps.recurse_submodules && s_isgitlink(entry.mode);
    if baselen >= matchlen {
        if match_dir_prefix(item, base) {
            if !ps.recursive || ps.magic & PATHSPEC_MAXDEPTH == 0 || ps.max_depth == -1 {
                return if item.attr_match.is_empty() {
                    ItemMatch::Return(Interesting::AllEntries)
                } else {
                    ItemMatch::Yes
                };
            }
            let below = base.get(matchlen + 1..).unwrap_or_default();
            return if within_depth(below, usize::from(isdir), ps.max_depth) {
                ItemMatch::Yes
            } else {
                ItemMatch::Return(Interesting::EntryNot)
            };
        }
    } else if baselen == 0 || base_eq(item, base, &item.match_, baselen) {
        // Either there must be no base, or the base must match.
        let match_ = &item.match_[baselen..];
        if match_entry(item, entry, match_, never_interesting) {
            return ItemMatch::Yes;
        }
        if item.nowildcard_len < matchlen {
            let prefix = item.nowildcard_len.saturating_sub(baselen);
            // In upstream this wraps around, so that everything is compared.
            let common = if item.nowildcard_len < baselen { usize::MAX } else { prefix };
            if git_fnmatch(item, match_, entry.path, prefix) {
                return ItemMatch::Yes;
            }
            // Match all directories. We'll try to
            // match files later on.
            if ps.recursive && isdir {
                return ItemMatch::Return(Interesting::Entry);
            }
            // When matching against submodules with
            // wildcard characters, ensure that the entry
            // at least matches up to the first wild
            // character.  More accurate matching can then
            // be performed in the submodule itself.
            if submodule && item.eq_n(match_, entry.path, common) {
                return ItemMatch::Yes;
            }
        }
        return ItemMatch::No;
    }

    // match_wildcards:
    if item.nowildcard_len == matchlen || (item.nowildcard_len > 0 && !match_wildcard_base(item, base)) {
        return ItemMatch::No;
    }

    // Concatenate base and entry->path into one and do
    // fnmatch() on it.
    base.extend_from_slice(entry.path);
    let matched = git_fnmatch(item, &item.match_, base, item.nowildcard_len)
        // As above, leave the rest to the submodule itself.
        || (submodule && item.eq_n(&item.match_, base, item.nowildcard_len));
    base.truncate(baselen);
    if matched {
        return ItemMatch::Yes;
    }
    // Match all directories. We'll try to match files
    // later on.
    // max_depth is ignored but we may consider support it
    // in future, see
    // https://lore.kernel.org/git/7vmxo5l2g4.fsf@alter.siamese.dyndns.org/
    if ps.recursive && isdir { ItemMatch::Return(Interesting::Entry) } else { ItemMatch::No }
}

fn do_match(
    r: &'static Repository,
    entry: &NameEntry<'_>,
    base: &mut Vec<u8>,
    ps: &Pathspec,
    exclude: bool,
) -> Interesting {
    let mut never_interesting = if ps.has_wildcard { Interesting::EntryNot } else { Interesting::AllEntriesNot };
    ps.guard(PATHSPEC_ALL_MAGIC);
    let isdir = s_isdir(entry.mode);
    if ps.items.is_empty() {
        if !ps.recursive || ps.magic & PATHSPEC_MAXDEPTH == 0 || ps.max_depth == -1 {
            return Interesting::AllEntries;
        }
        let within = within_depth(base, usize::from(isdir), ps.max_depth);
        return if within { Interesting::Entry } else { Interesting::EntryNot };
    }
    for item in ps.items.iter().rev().filter(|item| (item.magic & PATHSPEC_EXCLUDE != 0) == exclude) {
        match match_item(entry, base, ps, item, &mut never_interesting) {
            ItemMatch::No => continue,
            ItemMatch::Return(interesting) => return interesting,
            ItemMatch::Yes => {}
        }
        if !item.attr_match.is_empty() {
            // Must not return all_entries_not_interesting
            // prematurely. We do not know if all entries do not
            // match some attributes with current attr API.
            never_interesting = Interesting::EntryNot;

            // Consider all directories interesting (because some
            // of those files inside may match some attributes
            // even though the parent dir does not)
            //
            // FIXME: attributes _can_ match directories and we
            // can probably return all_entries_interesting or
            // all_entries_not_interesting here if matched.
            if isdir {
                return Interesting::Entry;
            }
            let baselen = base.len();
            base.extend_from_slice(entry.path);
            let matched = match_pathspec_attrs(r, base, item);
            base.truncate(baselen);
            if !matched {
                continue;
            }
        }
        return Interesting::Entry;
    }
    never_interesting // No matches
}

/// `tree_entry_interesting()`: is a tree entry interesting given the pathspec
/// we have?
///
/// `base` is either empty or ends with a slash; it is only changed temporarily.
/// Attributes are looked up in the index of `r`.
pub fn tree_entry_interesting(
    r: &'static Repository,
    entry: &NameEntry<'_>,
    base: &mut Vec<u8>,
    ps: &Pathspec,
) -> Interesting {
    use Interesting::*;
    let positive = do_match(r, entry, base, ps, false);

    // case | entry | positive | negative | result
    // -----+-------+----------+----------+-------
    //   1  |  file |   -1     |  -1..2   |  -1
    //   2  |  file |    0     |  -1..2   |   0
    //   3  |  file |    1     |   -1     |   1
    //   4  |  file |    1     |    0     |   1
    //   5  |  file |    1     |    1     |   0
    //   6  |  file |    1     |    2     |   0
    //   7  |  file |    2     |   -1     |   2
    //   8  |  file |    2     |    0     |   1
    //   9  |  file |    2     |    1     |   0
    //  10  |  file |    2     |    2     |  -1
    // -----+-------+----------+----------+-------
    //  11  |  dir  |   -1     |  -1..2   |  -1
    //  12  |  dir  |    0     |  -1..2   |   0
    //  13  |  dir  |    1     |   -1     |   1
    //  14  |  dir  |    1     |    0     |   1
    //  15  |  dir  |    1     |    1     |   1 (*)
    //  16  |  dir  |    1     |    2     |   0
    //  17  |  dir  |    2     |   -1     |   2
    //  18  |  dir  |    2     |    0     |   1
    //  19  |  dir  |    2     |    1     |   1 (*)
    //  20  |  dir  |    2     |    2     |  -1
    //
    // (*) An exclude pattern interested in a directory does not
    // necessarily mean it will exclude all of the directory. In
    // wildcard case, it can't decide until looking at individual
    // files inside. So don't write such directories off yet.

    // #1, #2, #11, #12
    if ps.magic & PATHSPEC_EXCLUDE == 0 || positive <= EntryNot {
        return positive;
    }
    match (positive, do_match(r, entry, base, ps, true)) {
        (AllEntries, EntryNot) => Entry,            // #8, #18
        (_, AllEntriesNot | EntryNot) => positive,  // #3, #4, #7, #13, #14, #17
        (_, Entry) if s_isdir(entry.mode) => Entry, // #15, #19
        (AllEntries, AllEntries) => AllEntriesNot,  // #10, #20
        _ => EntryNot,                              // #5, #6, #9, #16
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::{S_IFDIR, S_IFREG};

    fn tree(names: &[(&str, u32)]) -> Vec<u8> {
        let mut out = Vec::new();
        for (i, (name, mode)) in names.iter().enumerate() {
            addf!(out, "{:o} {}\0", mode, name);
            out.extend_from_slice(&[i as u8 + 1; 20]);
        }
        out
    }

    fn repo() -> &'static Repository {
        // Only the settings are needed, which must not read any configuration.
        let r = Repository::alloc();
        r.set_gitdir(b"/nonexistent", &Default::default());
        r
    }

    #[test]
    fn decodes_and_rejects() {
        let data = tree(&[("a", 0o100664), ("b", S_IFDIR)]);
        let mut desc = TreeDesc::new(HashAlgo::Sha1, &data);
        assert_eq!(desc.entry().map(|e| (e.path, e.mode)), Some((&b"a"[..], 0o100644)));
        assert_eq!(desc.next_entry().unwrap().oid.raw()[0], 1);
        assert_eq!(desc.next_entry().unwrap().path, b"b");
        assert!(desc.next_entry().is_none() && desc.entry().is_none());
        let raw = TreeDesc::new_gently(HashAlgo::Sha1, &data, TREE_DESC_RAW_MODES).unwrap();
        assert_eq!(raw.entry().unwrap().mode, 0o100664);

        let bad = |data: &[u8]| TreeDesc::init(HashAlgo::Sha1, data, 0).err();
        assert_eq!(bad(b""), None);
        assert_eq!(bad(&data[..20]), Some("too-short tree object"));
        assert_eq!(bad(&data[..data.len() - 1]), Some("too-short tree object"));
        assert_eq!(bad(&data[1..]), None);
        assert_eq!(bad(&data[6..]), Some("malformed mode in tree entry"));
        assert_eq!(bad(&tree(&[("", S_IFREG)])), Some("empty filename in tree entry"));
        let mut second_is_bad = tree(&[("a", S_IFREG)]);
        second_is_bad.extend_from_slice(b"x");
        assert!(TreeDesc::new_gently(HashAlgo::Sha1, &second_is_bad, 0).is_none());
    }

    #[test]
    fn paths() {
        let root = TraverseInfo::new(b"");
        let a = TraverseInfo { prev: Some(&root), name: b"a", pathlen: 2, ..Default::default() };
        let bb = TraverseInfo { prev: Some(&a), name: b"bb", pathlen: 5, ..Default::default() };
        assert_eq!(make_traverse_path(Some(&root), b"x"), b"x");
        assert_eq!(make_traverse_path(Some(&bb), b"x"), b"a/bb/x");
        assert_eq!(make_traverse_path(Some(&TraverseInfo::new(b"sub/dir/")), b"x"), b"sub/dir/x");
    }

    #[test]
    fn traverses_in_parallel() {
        let r = repo();
        let t1 = tree(&[("t-1", S_IFREG), ("t-2", S_IFREG), ("t", S_IFDIR), ("t=1", S_IFREG)]);
        let t2 = tree(&[("a", S_IFREG), ("t", S_IFREG), ("t-2", S_IFREG)]);
        let mut seen = Vec::new();
        let descs = [TreeDesc::new(HashAlgo::Sha1, &t1), TreeDesc::new(HashAlgo::Sha1, &t2)];
        let mut info = TraverseInfo::new(b"d");
        let ret = traverse_trees(r, &descs, &mut info, &mut |mask, dirmask, entries, info| {
            assert_eq!(info.traverse_path, b"d/");
            let e = entries.iter().flatten().next().unwrap();
            seen.push((String::from_utf8(e.path.to_vec()).unwrap(), mask, dirmask));
            mask as i32
        });
        assert_eq!(ret, 0);
        let seen: Vec<_> = seen.iter().map(|(p, m, d)| (p.as_str(), *m, *d)).collect();
        assert_eq!(seen, [("a", 2, 0), ("t", 3, 1), ("t-1", 1, 0), ("t-2", 3, 0), ("t=1", 1, 0)]);
        assert_eq!(traverse_trees(r, &descs, &mut info, &mut |_, _, _, _| -7), -7);
    }
}
