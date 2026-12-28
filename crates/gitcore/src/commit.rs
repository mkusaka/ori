//! Commits. Ported from commit.c.

use crate::alloc::{CommitRef, ObjectRef, TreeRef};
use crate::commit_graph::{
    commit_graph_generation, commit_graph_position, get_commit_tree_in_graph, load_commit_graph_info,
    parse_commit_in_graph,
};
use crate::commit_reach::repo_get_merge_bases_many;
use crate::commit_slab::CommitSlab;
use crate::cstdlib::c_str;
use crate::ctype::isspace;
use crate::environment::{DEFAULT_ABBREV, GIT_COMMIT_ENCODING, GRAFTS_KEEP_TRUE_PARENTS, comment_line_str};
use crate::gettext::translated;
use crate::gpg_interface::{
    PayloadType, SIGN_BUFFER_USE_DEFAULT_KEY, SignatureCheck, TrustLevel, parse_signature, sign_buffer,
};
use crate::hash::{HASH_ALGOS, HashAlgo, MAX_HEXSZ, ObjectId};
use crate::hex::{get_oid_hex, parse_oid_hex, to_hex};
use crate::hook::{RunHooksOpt, run_hooks_opt};
use crate::ident::{IDENT_STRICT, git_author_info, git_committer_info};
use crate::object::{Object, ObjectType, PeelStatus};
use crate::object_file::hash_object_file;
use crate::object_file_convert::{convert_object_file, repo_oid_to_algop};
use crate::object_name::{repo_find_unique_abbrev, repo_get_oid, repo_get_oid_committish, repo_peel_to_type};
use crate::odb::{
    OBJECT_INFO_DIE_IF_CORRUPT, OBJECT_INFO_LOOKUP_REPLACE, OBJECT_INFO_SKIP_FETCH_OBJECT, ObjectInfo, WANT_CONTENT,
    WANT_SIZE, WANT_TYPE,
};
use crate::parse::{git_env_bool, strtoumax};
use crate::prio_queue::PrioQueue;
use crate::refs::{get_main_ref_store, repo_dwim_ref};
use crate::repository::{Repository, the_repository};
use crate::strbuf;
use crate::tree::lookup_tree;
use crate::usage::b;
use crate::utf8::is_encoding_utf8;
use crate::wt_status::wt_status_locate_end;
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::rc::Rc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

pub const COMMIT_NOT_FROM_GRAPH: u32 = 0xFFFF_FFFF;
pub const GENERATION_NUMBER_INFINITY: u64 = (1 << 63) - 1;
pub const GENERATION_NUMBER_V1_MAX: u64 = 0x3FFF_FFFF;
pub const GENERATION_NUMBER_ZERO: u64 = 0;
pub const GENERATION_NUMBER_V2_OFFSET_MAX: u64 = (1 << 31) - 1;
pub const INFINITE_DEPTH: i32 = 0x7fff_ffff;

#[repr(C)]
pub struct Commit {
    pub object: Object,
    pub(crate) body: CommitBody,
}

pub struct CommitBody {
    index: u32,
    date: Cell<u64>,
    parents: Cell<CommitList>,
    maybe_tree: Cell<Option<TreeRef>>,
}

impl Default for CommitBody {
    fn default() -> Self {
        // Not per repository, as slabs are not either.
        static PARSED_COMMITS_COUNT: AtomicU32 = AtomicU32::new(0);
        CommitBody {
            index: PARSED_COMMITS_COUNT.fetch_add(1, Relaxed),
            date: Cell::new(0),
            parents: Cell::new(None),
            maybe_tree: Cell::new(None),
        }
    }
}

impl Commit {
    /// Index into commit slabs, unique per in-core commit.
    pub fn index(&self) -> u32 {
        self.body.index
    }

    /// The committer date, without any adjustment.
    pub fn date(&self) -> u64 {
        self.body.date.get()
    }

    pub fn set_date(&self, date: u64) {
        self.body.date.set(date);
    }

    pub fn parents(&self) -> CommitList {
        self.body.parents.get()
    }

    /// `&commit->parents`, for code that edits the list in place.
    pub fn parents_cell(&self) -> &Cell<CommitList> {
        &self.body.parents
    }

    pub fn set_parents(&self, parents: CommitList) {
        self.body.parents.set(parents);
    }

    /// `None` if the commit was loaded from the commit-graph; use
    /// `repo_get_commit_tree()` instead.
    pub fn maybe_tree(&self) -> Option<TreeRef> {
        self.body.maybe_tree.get()
    }

    pub fn set_maybe_tree(&self, tree: Option<TreeRef>) {
        self.body.maybe_tree.set(tree);
    }
}

/// `struct commit_list *`: a singly linked list that may share its tail with
/// other lists. Nodes are never returned to the allocator, but [`list_free`] and
/// [`pop_commit`] make them available for new lists, as `free()` does in C.
pub type CommitList = Option<&'static CommitListNode>;

pub struct CommitListNode {
    pub item: Cell<CommitRef>,
    pub next: Cell<CommitList>,
}

thread_local! {
    static FREE_NODES: Cell<CommitList> = const { Cell::new(None) };
    static NEW_NODES: RefCell<Vec<&'static CommitListNode>> = const { RefCell::new(Vec::new()) };
}

fn node(item: CommitRef, next: CommitList) -> &'static CommitListNode {
    if let Some(n) = FREE_NODES.get() {
        FREE_NODES.set(n.next.get());
        n.item.set(item);
        n.next.set(next);
        return n;
    }
    NEW_NODES.with_borrow_mut(|free| {
        if free.is_empty() {
            let slab: Vec<_> =
                (0..1024).map(|_| CommitListNode { item: Cell::new(item), next: Cell::new(None) }).collect();
            free.extend(slab.leak().iter());
        }
        let n = free.pop().expect("nodes were just added");
        n.item.set(item);
        n.next.set(next);
        n
    })
}

fn free_node(n: &'static CommitListNode) {
    n.next.set(FREE_NODES.replace(Some(n)));
}

/// The commits of a list. The list must not be freed while iterating.
pub fn list_iter(list: CommitList) -> impl Iterator<Item = CommitRef> + Clone {
    std::iter::successors(list, |n| n.next.get()).map(|n| n.item.get())
}

/// `commit_list_insert()`: prepends.
pub fn list_insert(item: CommitRef, list: &Cell<CommitList>) {
    list.set(Some(node(item, list.get())));
}

/// `commit_list_append()`: `next` is the end of the list; returns the new end.
pub fn list_append(item: CommitRef, next: &Cell<CommitList>) -> &'static Cell<CommitList> {
    let n = node(item, None);
    next.set(Some(n));
    &n.next
}

/// `&commit_list_insert(item, next)->next`: keeps what follows `next`; returns the place after `item`.
pub fn list_insert_at(item: CommitRef, next: &Cell<CommitList>) -> &'static Cell<CommitList> {
    let n = node(item, next.get());
    next.set(Some(n));
    &n.next
}

pub fn list_contains(item: CommitRef, list: CommitList) -> bool {
    list_iter(list).any(|c| c == item)
}

pub fn list_count(list: CommitList) -> usize {
    list_iter(list).count()
}

pub fn list_from(items: impl IntoIterator<Item = CommitRef>) -> CommitList {
    let head = Cell::new(None);
    let mut tail = None::<&'static Cell<CommitList>>;
    for c in items {
        tail = Some(list_append(c, tail.unwrap_or(&head)));
    }
    head.get()
}

/// `commit_list_copy()`
pub fn list_copy(list: CommitList) -> CommitList {
    list_from(list_iter(list))
}

/// `commit_list_reverse()`: reverses in place.
pub fn list_reverse(mut list: CommitList) -> CommitList {
    let mut next = None;
    while let Some(n) = list {
        list = n.next.replace(next);
        next = Some(n);
    }
    next
}

/// `commit_list_free()`: no other list may still use the nodes.
pub fn list_free(mut list: CommitList) {
    while let Some(n) = list {
        list = n.next.get();
        free_node(n);
    }
}

/// `commit_list_sort_by_date()`: newest first, stable.
pub fn list_sort_by_date(list: &Cell<CommitList>) {
    let mut nodes: Vec<_> = std::iter::successors(list.get(), |n| n.next.get()).collect();
    nodes.sort_by_key(|n| std::cmp::Reverse(n.item.get().date()));
    let mut next = None;
    for n in nodes.into_iter().rev() {
        n.next.set(next);
        next = Some(n);
    }
    list.set(next);
}

/// `commit_list_insert_by_date()`
pub fn list_insert_by_date(item: CommitRef, list: &Cell<CommitList>) {
    let mut pp = list;
    while let Some(p) = pp.get() {
        if p.item.get().date() < item.date() {
            break;
        }
        pp = &p.next;
    }
    list_insert(item, pp);
}

/// `pop_commit()`
pub fn pop_commit(stack: &Cell<CommitList>) -> Option<CommitRef> {
    let top = stack.get()?;
    let item = top.item.get();
    stack.set(top.next.get());
    free_node(top);
    Some(item)
}

pub fn lookup_commit(r: &'static Repository, oid: &ObjectId) -> Option<CommitRef> {
    match r.lookup_object(oid) {
        None => Some(r.parsed_objects.create(|a| a.alloc_commit_node(oid).obj()).as_commit().expect("new commit")),
        Some(obj) => obj.as_type(ObjectType::Commit, false)?.as_commit(),
    }
}

/// `lookup_commit_reference_gently()`: follows tags; `None` if the result is not
/// a commit that can be parsed.
pub fn lookup_commit_reference_gently(r: &'static Repository, oid: &ObjectId, quiet: bool) -> Option<CommitRef> {
    let (peeled, ty) = match r.peel_object(oid, 0) {
        PeelStatus::NonTag(ty) => (*oid, ty),
        PeelStatus::Peeled(peeled, ty) => (peeled, ty),
        _ => return None,
    };
    if ty != ObjectType::Commit {
        if !quiet {
            error!("object {} is a {}, not a {}", oid, ty.name(), ObjectType::Commit.name());
        }
        return None;
    }
    lookup_commit(r, &peeled).filter(|c| c.parse_gently(r, quiet) >= 0)
}

pub fn lookup_commit_reference(r: &'static Repository, oid: &ObjectId) -> Option<CommitRef> {
    lookup_commit_reference_gently(r, oid, false)
}

pub fn lookup_commit_or_die(oid: &ObjectId, ref_name: &[u8]) -> CommitRef {
    let Some(c) = lookup_commit_reference(the_repository(), oid) else { die!("could not parse {}", b(ref_name)) };
    if *oid != c.object.oid {
        warning!("{} {} is not a commit!", b(ref_name), oid);
    }
    c
}

pub fn lookup_commit_reference_by_name(name: &[u8]) -> Option<CommitRef> {
    lookup_commit_reference_by_name_gently(name, false)
}

pub fn lookup_commit_reference_by_name_gently(name: &[u8], quiet: bool) -> Option<CommitRef> {
    let r = the_repository();
    let oid = repo_get_oid_committish(r, name)?;
    lookup_commit_reference_gently(r, &oid, quiet).filter(|c| c.parse(r) == 0)
}

/// `lookup_commit_object()`: respects replacement objects; `None` if the object
/// is missing or not a commit.
pub fn lookup_commit_object(r: &'static Repository, oid: &ObjectId) -> Option<CommitRef> {
    r.parse_object(oid)?.as_type(ObjectType::Commit, false)?.as_commit()
}

/// Why the first line of a commit cannot be read.
#[derive(PartialEq, Eq)]
enum BadTreeLine {
    Format,
    Pointer,
}

/// Reads the line "tree <name>" at the start of a commit, behind which there has to be more. Also returns the rest.
fn parse_tree_line(buffer: &[u8], algo: HashAlgo) -> Result<(ObjectId, &[u8]), BadTreeLine> {
    let tree_entry_len = algo.hexsz() + 5;
    if buffer.len() <= tree_entry_len + 1 || !buffer.starts_with(b"tree ") || buffer[tree_entry_len] != b'\n' {
        return Err(BadTreeLine::Format);
    }
    let tree = get_oid_hex(&buffer[5..], algo).ok_or(BadTreeLine::Pointer)?;
    Ok((tree, &buffer[tree_entry_len + 1..]))
}

/// The line "parent <name>" at the start of `rest` is not one, although it begins like it.
struct BadParentLine;

/// Reads the line "parent <name>" if there is another one. Also returns the rest.
fn parse_parent_line(rest: &[u8], algo: HashAlgo) -> Result<Option<(ObjectId, &[u8])>, BadParentLine> {
    let parent_entry_len = algo.hexsz() + 7;
    if rest.len() <= parent_entry_len || !rest.starts_with(b"parent ") {
        return Ok(None);
    }
    let parent = get_oid_hex(&rest[7..], algo)
        .filter(|_| rest.len() > parent_entry_len + 1 && rest[parent_entry_len] == b'\n')
        .ok_or(BadParentLine)?;
    Ok(Some((parent, &rest[parent_entry_len + 1..])))
}

fn parse_commit_date(buf: &[u8]) -> u64 {
    if buf.len() <= 6 || !buf.starts_with(b"author") {
        return 0;
    }
    let Some(nl) = buf.iter().position(|&c| c == b'\n') else { return 0 };
    let buf = &buf[nl + 1..];
    if buf.len() <= 9 || !buf.starts_with(b"committer") {
        return 0;
    }
    // Jump to end-of-line so that we can walk backwards to find the
    // end-of-email ">". This is more forgiving of malformed cases
    // because unexpected characters tend to be in the name and email
    // fields.
    let Some(eol) = buf.iter().position(|&c| c == b'\n') else { return 0 };
    let Some(gt) = buf[..eol].iter().rposition(|&c| c == b'>') else { return 0 };
    let date = &buf[gt + 1..eol];
    let date = &date[date.iter().take_while(|&&c| isspace(c)).count()..];
    // Make sure that parsing starts at a digit, as it would otherwise skip
    // exotic whitespace. What follows the number is ignored: such syntactic
    // errors may be baked into history and are hard to correct now.
    if !date.first().is_some_and(|&c| c.is_ascii_digit() || c == b'-') {
        return 0;
    }
    strtoumax(date, 10).0
}

/// `struct commit_graft`
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitGraft {
    pub oid: ObjectId,
    /// `None` for a shallow commit, which upstream marks with `nr_parent < 0`.
    pub parents: Option<Vec<ObjectId>>,
}

/// The grafts of a repository, which upstream keeps in `struct
/// parsed_object_pool`.
#[derive(Default)]
pub struct CommitGrafts {
    /// Sorted by name.
    list: RefCell<Vec<Rc<CommitGraft>>>,
    prepared: Cell<bool>,
    /// Whether the parents of any parsed commit were replaced.
    pub substituted_parent: Cell<bool>,
}

impl CommitGrafts {
    /// `parsed_object_pool_reset_commit_grafts()`
    pub fn reset(&self) {
        self.list.borrow_mut().clear();
        self.prepared.set(false);
    }

    pub fn is_empty(&self) -> bool {
        self.list.borrow().is_empty()
    }

    /// `commit_graft_pos()`
    fn pos(&self, oid: &ObjectId) -> Result<usize, usize> {
        self.list.borrow().binary_search_by(|g| g.oid.cmp(oid))
    }

    /// Removes a graft; false if there is none.
    pub(crate) fn remove(&self, oid: &ObjectId) -> bool {
        self.pos(oid).map(|pos| self.list.borrow_mut().remove(pos)).is_ok()
    }
}

/// `unparse_commit()`
pub fn unparse_commit(r: &'static Repository, oid: &ObjectId) {
    if let Some(c) = lookup_commit(r, oid).filter(|c| c.object.parsed()) {
        list_free(c.parents_cell().take());
        c.object.set_parsed(false);
    }
}

/// `register_commit_graft()`: returns whether there was a graft for the commit,
/// which is replaced unless `ignore_dups`.
pub fn register_commit_graft(r: &'static Repository, graft: CommitGraft, ignore_dups: bool) -> bool {
    let grafts = &r.parsed_objects.grafts;
    match grafts.pos(&graft.oid) {
        Ok(pos) => {
            if !ignore_dups {
                grafts.list.borrow_mut()[pos] = Rc::new(graft);
            }
            true
        }
        Err(pos) => {
            let oid = graft.oid;
            grafts.list.borrow_mut().insert(pos, Rc::new(graft));
            unparse_commit(r, &oid);
            false
        }
    }
}

/// `read_graft_line()`: `None` for a comment, and for bad data after an error.
pub fn read_graft_line(line: &mut Vec<u8>, algo: HashAlgo) -> Option<CommitGraft> {
    // The format is just "Commit Parent1 Parent2 ...\n"
    crate::strbuf::rtrim(line);
    if line.is_empty() || line[0] == b'#' {
        return None;
    }
    let parse = || {
        let (oid, mut tail) = parse_oid_hex(line, algo)?;
        let mut parents = Vec::new();
        while let Some((&sep, rest)) = tail.split_first().filter(|(c, _)| **c != 0) {
            let (parent, rest) = parse_oid_hex(rest, algo).filter(|_| isspace(sep))?;
            parents.push(parent);
            tail = rest;
        }
        Some(CommitGraft { oid, parents: Some(parents) })
    };
    let graft = parse();
    if graft.is_none() {
        error!("bad graft data: {}", b(c_str(line)));
    }
    graft
}

/// `no_graft_file_deprecated_advice`
pub static NO_GRAFT_FILE_DEPRECATED_ADVICE: AtomicBool = AtomicBool::new(false);

fn read_graft_file(r: &'static Repository, graft_file: &[u8]) {
    let Some(mut fp) = crate::wrapper::fopen_or_warn(graft_file) else { return };
    if !NO_GRAFT_FILE_DEPRECATED_ADVICE.load(Relaxed)
        && crate::advice::advice_enabled(crate::advice::Advice::GraftFileDeprecated)
    {
        advise!(
            "Support for <GIT_DIR>/info/grafts is deprecated\nand will be removed in a future Git version.\n\nPlease use \"git replace --convert-graft-file\"\nto convert the grafts into replace refs.\n\nTurn this message off by running\n\"git config set advice.graftFileDeprecated false\""
        );
    }
    let mut buf = Vec::new();
    while crate::strbuf::getwholeline(&mut buf, &mut fp, b'\n') {
        if let Some(graft) = read_graft_line(&mut buf, r.hash_algo())
            && register_commit_graft(r, graft, true)
        {
            error!("duplicate graft data: {}", b(&buf));
        }
    }
    fp.close();
}

pub fn prepare_commit_graft(r: &'static Repository) {
    let grafts = &r.parsed_objects.grafts;
    if grafts.prepared.get() || !crate::setup::have_repository() {
        return;
    }
    read_graft_file(r, r.graft_file());
    // make sure shallows are read
    crate::shallow::is_repository_shallow(r);
    grafts.prepared.set(true);
}

pub fn lookup_commit_graft(r: &'static Repository, oid: &ObjectId) -> Option<Rc<CommitGraft>> {
    prepare_commit_graft(r);
    let grafts = &r.parsed_objects.grafts;
    grafts.pos(oid).ok().map(|pos| grafts.list.borrow()[pos].clone())
}

/// `for_each_commit_graft()`: in the order of the names, until `f` returns
/// nonzero.
pub fn for_each_commit_graft(r: &'static Repository, f: &mut dyn FnMut(&CommitGraft) -> i32) -> i32 {
    let grafts = r.parsed_objects.grafts.list.borrow().clone();
    grafts.iter().map(|g| f(g)).find(|&ret| ret != 0).unwrap_or(0)
}

/// Whether to keep the contents of parsed commits; `save_commit_buffer`.
pub static SAVE_COMMIT_BUFFER: AtomicBool = AtomicBool::new(true);

thread_local! {
    // Upstream has one per repository, but the index of a commit is unique in
    // the process.
    static BUFFERS: RefCell<CommitSlab<Option<Rc<Vec<u8>>>>> = const { RefCell::new(CommitSlab::new()) };
}

/// `set_commit_buffer()`; `None` is `free_commit_buffer()`.
pub fn set_commit_buffer(c: CommitRef, buffer: Option<Rc<Vec<u8>>>) {
    BUFFERS.with_borrow_mut(|s| *s.at(c) = buffer);
}

/// `get_cached_commit_buffer()`
pub fn get_cached_commit_buffer(c: CommitRef) -> Option<Rc<Vec<u8>>> {
    BUFFERS.with_borrow(|s| s.peek(c).cloned().flatten())
}

/// `detach_commit_buffer()`: takes the cached contents.
pub fn detach_commit_buffer(c: CommitRef) -> Option<Rc<Vec<u8>>> {
    get_cached_commit_buffer(c).inspect(|_| set_commit_buffer(c, None))
}

/// Keeps the contents of a commit that was just parsed, if they are wanted.
pub(crate) fn save_buffer(c: CommitRef, buffer: Vec<u8>) {
    if SAVE_COMMIT_BUFFER.load(Relaxed) && get_cached_commit_buffer(c).is_none() {
        set_commit_buffer(c, Some(Rc::new(buffer)));
    }
}

fn load_tree_from_commit_contents(r: &'static Repository, commit: CommitRef) {
    if let Some((ObjectType::Commit, buf)) = r.objects().read_object(&commit.object.oid)
        && let Some(hex) = buf.strip_prefix(b"tree ")
        && let Some((tree_oid, [b'\n', ..])) = parse_oid_hex(hex, r.hash_algo())
    {
        commit.set_maybe_tree(lookup_tree(r, &tree_oid));
    }
}

static COMMIT_GRAPH_PARANOIA: OnceLock<bool> = OnceLock::new();

impl CommitRef {
    /// `parse_commit_buffer()`
    pub fn parse_buffer(self, r: &'static Repository, buffer: &[u8], check_graph: bool) -> i32 {
        let algo = r.hash_algo();
        let name = &self.object.oid;
        if self.object.parsed() {
            return 0;
        }
        // Presumably this is leftover from an earlier failed parse;
        // clear it out in preparation for us re-parsing (we'll hit the
        // same error, but that's good, since it lets our caller know
        // the result cannot be trusted.
        list_free(self.parents_cell().take());

        let (tree_oid, mut rest) = match parse_tree_line(buffer, algo) {
            Ok(line) => line,
            Err(BadTreeLine::Format) => return error!("bogus commit object {}", name),
            Err(BadTreeLine::Pointer) => return error!("bad tree pointer in commit {}", name),
        };
        let Some(tree) = lookup_tree(r, &tree_oid) else {
            return error!("bad tree pointer {} in commit {}", tree_oid, name);
        };
        self.set_maybe_tree(Some(tree));
        let mut tail = self.parents_cell();

        let graft = lookup_commit_graft(r, name);
        if graft.is_some() {
            r.parsed_objects.grafts.substituted_parent.set(true);
        }
        // The clone is shallow if the graft has no list of parents, and we
        // must not traverse its real parents even when we unhide them.
        let hide_parents = graft.as_ref().is_some_and(|g| g.parents.is_none() || !GRAFTS_KEEP_TRUE_PARENTS.get());
        loop {
            let parent = match parse_parent_line(rest, algo) {
                Ok(Some((parent, next))) => {
                    rest = next;
                    parent
                }
                Ok(None) => break,
                Err(BadParentLine) => return error!("bad parents in commit {}", name),
            };
            if hide_parents {
                continue;
            }
            let Some(new_parent) = lookup_commit(r, &parent) else {
                return error!("bad parent {} in commit {}", parent, name);
            };
            tail = list_append(new_parent, tail);
        }
        for parent in graft.iter().filter_map(|g| g.parents.as_ref()).flatten() {
            let Some(new_parent) = lookup_commit(r, parent) else {
                return error!("bad graft parent {} in commit {}", parent, name);
            };
            tail = list_append(new_parent, tail);
        }
        self.set_date(parse_commit_date(rest));

        if check_graph {
            load_commit_graph_info(r, self);
        }
        self.object.set_parsed(true);
        0
    }

    /// `repo_parse_commit_internal()`
    pub fn parse_internal(self, r: &'static Repository, quiet_on_missing: bool, use_commit_graph: bool) -> i32 {
        let oid = &self.object.oid;
        if self.object.parsed() {
            return 0;
        }
        if use_commit_graph && parse_commit_in_graph(r, self) {
            let paranoia = *COMMIT_GRAPH_PARANOIA.get_or_init(|| git_env_bool("GIT_COMMIT_GRAPH_PARANOIA", false));
            if paranoia && !r.objects().has_object(oid, 0) {
                unparse_commit(r, oid);
                if !quiet_on_missing {
                    error!("commit {} exists in commit-graph but not in the object database", oid);
                }
                return -1;
            }
            return 0;
        }

        // Git does not support partial clones that exclude commits, so
        // fail fast when an object is missing.
        let flags = OBJECT_INFO_LOOKUP_REPLACE | OBJECT_INFO_SKIP_FETCH_OBJECT | OBJECT_INFO_DIE_IF_CORRUPT;
        let mut oi = ObjectInfo::new(WANT_TYPE | WANT_SIZE | WANT_CONTENT);
        if r.objects().read_object_info(oid, Some(&mut oi), flags).is_err() {
            if !quiet_on_missing {
                error!("Could not read {}", oid);
            }
            return -1;
        }
        if oi.type_ != ObjectType::Commit {
            return error!("Object {} not a commit", oid);
        }
        let buffer = oi.content.expect("requested");
        let ret = self.parse_buffer(r, &buffer, false);
        if ret == 0 {
            save_buffer(self, buffer);
        }
        ret
    }

    /// `repo_parse_commit_gently()`
    pub fn parse_gently(self, r: &'static Repository, quiet_on_missing: bool) -> i32 {
        self.parse_internal(r, quiet_on_missing, true)
    }

    /// `repo_parse_commit()`
    pub fn parse(self, r: &'static Repository) -> i32 {
        self.parse_gently(r, false)
    }

    /// `repo_parse_commit_no_graph()`
    pub fn parse_no_graph(self, r: &'static Repository) -> i32 {
        // When the commit has been parsed but its tree wasn't populated then
        // this is an indicator that it has been parsed via the commit-graph.
        // We cannot read the tree via the commit-graph, as we're explicitly
        // told not to use it. We thus have to first un-parse the object so
        // that we can re-parse it without the graph.
        if self.object.parsed() && self.maybe_tree().is_none() {
            unparse_commit(r, &self.object.oid);
        }
        self.parse_internal(r, false, false)
    }

    /// `parse_commit_or_die()`
    pub fn parse_or_die(self) {
        if self.parse(the_repository()) != 0 {
            die!(raw "unable to parse commit {}", self.object.oid);
        }
    }

    /// `repo_get_commit_buffer()`: the contents, from the cache or the object
    /// database.
    pub fn buffer(self, r: &'static Repository) -> Rc<Vec<u8>> {
        if let Some(buffer) = get_cached_commit_buffer(self) {
            return buffer;
        }
        match r.objects().read_object(&self.object.oid) {
            None => die!("cannot read commit object {}", self.object.oid),
            Some((ObjectType::Commit, buffer)) => Rc::new(buffer),
            Some((ty, _)) => die!("expected commit for {}, got {}", self.object.oid, ty.name()),
        }
    }

    /// `repo_get_commit_tree()`
    pub fn tree(self, r: &'static Repository) -> Option<TreeRef> {
        if self.maybe_tree().is_some() || !self.object.parsed() {
            return self.maybe_tree();
        }
        if commit_graph_position(self) != COMMIT_NOT_FROM_GRAPH {
            return get_commit_tree_in_graph(r, self);
        }
        // This is either a corrupt commit, or one which we partially loaded
        // from a graph file but then subsequently threw away the graph data.
        //
        // Optimistically assume it's the latter and try to reload from
        // scratch. This gives a performance penalty if it really is a corrupt
        // commit, but presumably that happens rarely (and only once per
        // process).
        load_tree_from_commit_contents(r, self);
        self.maybe_tree()
    }

    /// `get_commit_tree_oid()`
    pub fn tree_oid(self, r: &'static Repository) -> Option<ObjectId> {
        self.tree(r).map(|t| t.object.oid)
    }

    /// `release_commit_memory()`
    pub fn release_memory(self) {
        self.set_maybe_tree(None);
        set_commit_buffer(self, None);
        list_free(self.parents_cell().take());
        self.object.set_parsed(false);
    }
}

fn first_line(s: &[u8]) -> &[u8] {
    &s[..s.iter().position(|&c| c == b'\n' || c == 0).unwrap_or(s.len())]
}

/// `skip_blank_lines()` of pretty.c.
pub fn skip_blank_lines(mut msg: &[u8]) -> &[u8] {
    loop {
        let line = first_line(msg);
        let len = line.len() + usize::from(msg.get(line.len()) == Some(&b'\n'));
        if len == 0 || !line.iter().all(|&c| isspace(c)) {
            return msg;
        }
        msg = &msg[len..];
    }
}

/// `find_commit_subject()`: the message from the subject on, and the length of
/// the subject.
pub fn find_commit_subject(commit_buffer: &[u8]) -> (&[u8], usize) {
    let end = commit_buffer.iter().position(|&c| c == 0).unwrap_or(commit_buffer.len());
    let text = &commit_buffer[..end];
    let Some(p) = text.windows(2).position(|w| w == b"\n\n") else { return (&text[end..], 0) };
    let subject = skip_blank_lines(&text[p + 2..]);
    (subject, first_line(subject).len())
}

/// `commit_subject_length()`: the length of the subject of a log message.
pub fn commit_subject_length(body: &[u8]) -> usize {
    let mut p = body;
    while !first_line(p).is_empty() || p.first() == Some(&b'\n') {
        if skip_blank_lines(p).len() != p.len() {
            break;
        }
        let len = first_line(p).len();
        p = &p[len + usize::from(p.get(len) == Some(&b'\n'))..];
    }
    body.len() - p.len()
}

/// `pop_most_recent_commit()`: takes the first commit and adds its parents,
/// marking them.
pub fn pop_most_recent_commit(r: &'static Repository, queue: &mut PrioQueue<'_, CommitRef>, mark: u32) -> CommitRef {
    let ret = queue.get().expect("the queue is not empty");
    for commit in list_iter(ret.parents()) {
        if commit.parse(r) == 0 && !commit.object.has(mark) {
            commit.object.set_flags(mark);
            queue.put(commit);
        }
    }
    ret
}

/// `clear_commit_marks()`
pub fn clear_commit_marks(commit: CommitRef, mark: u32) {
    let mut pending = vec![commit];
    while let Some(c) = pending.pop() {
        let mut next = Some(c);
        while let Some(c) = next.filter(|c| c.object.has(mark)) {
            c.object.clear_flags(mark);
            let mut parents = list_iter(c.parents());
            next = parents.next();
            pending.extend(parents.filter(|p| p.object.has(mark)));
        }
    }
}

/// `clear_commit_marks_many()`
pub fn clear_commit_marks_many(commits: &[CommitRef], mark: u32) {
    commits.iter().for_each(|&c| clear_commit_marks(c, mark));
}

/// `struct author_date_slab`
pub type AuthorDateSlab = CommitSlab<u64>;

/// `record_author_date()`: leaves the date alone if the commit is malformed.
pub fn record_author_date(r: &'static Repository, author_date: &mut AuthorDateSlab, commit: CommitRef) {
    let buffer = commit.buffer(r);
    if let Some(line) = find_commit_header(&buffer, "author")
        && let Some((digits, _)) = crate::ident::split_ident_line(line).and_then(|ident| ident.date)
    {
        let (date, len) = strtoumax(digits, 10);
        if len == digits.len() {
            *author_date.at(commit) = date;
        }
    }
}

/// `compare_commits_by_author_date()`: newer commits first.
pub fn compare_commits_by_author_date(dates: &AuthorDateSlab, a: CommitRef, b: CommitRef) -> Ordering {
    let date = |c| dates.peek(c).copied().unwrap_or(0);
    date(b).cmp(&date(a))
}

/// `compare_commits_by_gen_then_commit_date()`: newer commits first; the date is
/// a heuristic when the generations are equal.
pub fn compare_commits_by_gen_then_commit_date(a: CommitRef, b: CommitRef) -> Ordering {
    commit_graph_generation(b).cmp(&commit_graph_generation(a)).then_with(|| compare_commits_by_commit_date(a, b))
}

/// `compare_commits_by_commit_date()`: newer commits first.
pub fn compare_commits_by_commit_date(a: CommitRef, b: CommitRef) -> Ordering {
    b.date().cmp(&a.date())
}

/// `enum rev_sort_order`
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum RevSortOrder {
    /// Try to show a commit on a single-parent chain together.
    #[default]
    InGraphOrder,
    ByCommitDate,
    ByAuthorDate,
}

/// `sort_in_topological_order()`: no parent comes before all of its children.
pub fn sort_in_topological_order(r: &'static Repository, list: &Cell<CommitList>, sort_order: RevSortOrder) {
    let orig = list.take();
    if orig.is_none() {
        return;
    }
    // The number of children that have not been emitted, plus one; zero for
    // commits that are not in the list.
    let mut indegree: CommitSlab<u32> = CommitSlab::new();
    let mut author_date = AuthorDateSlab::new();
    for commit in list_iter(orig) {
        *indegree.at(commit) = 1;
        // also record the author dates, if needed
        if sort_order == RevSortOrder::ByAuthorDate {
            record_author_date(r, &mut author_date, commit);
        }
    }
    let mut queue = match sort_order {
        RevSortOrder::InGraphOrder => PrioQueue::new_lifo(),
        RevSortOrder::ByCommitDate => PrioQueue::new(|a, b| compare_commits_by_commit_date(*a, *b)),
        RevSortOrder::ByAuthorDate => PrioQueue::new(|a, b| compare_commits_by_author_date(&author_date, *a, *b)),
    };

    // update the indegree
    for parent in list_iter(orig).flat_map(|c| list_iter(c.parents())) {
        let pi = indegree.at(parent);
        if *pi != 0 {
            *pi += 1;
        }
    }

    // Tips are nodes not reachable from any other node in the list. They
    // serve as a starting set for the work queue.
    for commit in list_iter(orig) {
        if *indegree.at(commit) == 1 {
            queue.put(commit);
        }
    }

    // This is unfortunate; the initial tips need to be shown
    // in the order given from the revision traversal machinery.
    if sort_order == RevSortOrder::InGraphOrder {
        queue.reverse();
    }
    // We no longer need the commit list
    list_free(orig);

    let mut tail = list;
    while let Some(commit) = queue.get() {
        for parent in list_iter(commit.parents()) {
            let pi = indegree.at(parent);
            if *pi == 0 {
                continue;
            }
            // Parents are only enqueued for emission when all their children
            // have been emitted thereby guaranteeing topological order.
            *pi -= 1;
            if *pi == 1 {
                queue.put(parent);
            }
        }
        // All children of the commit have already been emitted. We can emit
        // it now.
        *indegree.at(commit) = 0;
        tail = list_append(commit, tail);
    }
}

/// `find_commit_header()`: the contents of the header up to the first newline.
/// Some headers (like mergetag) may be multi-line.
pub fn find_commit_header<'a>(msg: &'a [u8], key: &str) -> Option<&'a [u8]> {
    let mut rest = msg;
    loop {
        let line = first_line(rest);
        if line.is_empty() {
            return None;
        }
        if let Some(value) = line.strip_prefix(key.as_bytes()).and_then(|v| v.strip_prefix(b" ")) {
            return Some(value);
        }
        if rest.get(line.len()) != Some(&b'\n') {
            return None;
        }
        rest = &rest[line.len() + 1..];
    }
}

/// `struct commit_extra_header`; the linked list is a `Vec`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitExtraHeader {
    pub key: Vec<u8>,
    pub value: Vec<u8>,
}

fn read_commit_extra_header_lines(buffer: &[u8], exclude: &[&str]) -> Vec<CommitExtraHeader> {
    const STANDARD: [&str; 5] = ["tree", "parent", "author", "committer", "encoding"];
    let mut extra: Vec<CommitExtraHeader> = Vec::new();
    // Whether continuation lines belong to the last header in `extra`.
    let mut it = false;
    for line in buffer.split_inclusive(|&c| c == b'\n') {
        match line[0] {
            b'\n' => break,
            b' ' => {
                if it && let Some(last) = extra.last_mut() {
                    last.value.extend_from_slice(&line[1..]);
                }
                continue;
            }
            _ => {}
        }
        let eof = line.iter().position(|&c| c == b' ');
        let key = &line[..eof.unwrap_or(line.len())];
        it = eof.is_none() || !STANDARD.iter().chain(exclude).any(|name| name.as_bytes() == key);
        if it {
            let value = eof.map_or(&[][..], |eof| &line[eof + 1..]);
            extra.push(CommitExtraHeader { key: key.to_vec(), value: value.to_vec() });
        }
    }
    extra
}

/// `read_commit_extra_headers()`: all but the standard headers and those in
/// `exclude`.
pub fn read_commit_extra_headers(
    r: &'static Repository,
    commit: CommitRef,
    exclude: &[&str],
) -> Vec<CommitExtraHeader> {
    read_commit_extra_header_lines(&commit.buffer(r), exclude)
}

/// `for_each_mergetag()`: until `f` returns nonzero.
pub fn for_each_mergetag(
    r: &'static Repository,
    commit: CommitRef,
    f: &mut dyn FnMut(CommitRef, &CommitExtraHeader) -> i32,
) -> i32 {
    let extra = read_commit_extra_headers(r, commit, &[]);
    let mut tags = extra.iter().filter(|e| e.key == b"mergetag");
    tags.find_map(|e| Some(f(commit, e)).filter(|&res| res != 0)).unwrap_or(0)
}

/// The header with the signature for the hash algorithm.
fn gpg_sig_header(algo: HashAlgo) -> &'static [u8] {
    match algo {
        HashAlgo::Sha1 => b"gpgsig",
        HashAlgo::Sha256 => b"gpgsig-sha256",
    }
}

/// `add_header_signature()`: inserts the signature at the end of the header.
pub fn add_header_signature(buf: &mut Vec<u8>, sig: &[u8], algo: HashAlgo) {
    // find the end of the header
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let inspos = buf[..end].windows(2).position(|w| w == b"\n\n").map_or(buf.len(), |eoh| eoh + 1);
    let mut header = Vec::new();
    for line in sig.split_inclusive(|&c| c == b'\n') {
        if header.is_empty() {
            header.extend_from_slice(gpg_sig_header(algo));
        }
        header.push(b' ');
        header.extend_from_slice(line);
    }
    buf.splice(inspos..inspos, header);
}

/// `parse_buffer_signed_by_header()`: splits a commit; false if there is no
/// signature for the algorithm. Other signatures belong to neither part.
pub fn parse_buffer_signed_by_header(
    buffer: &[u8],
    payload: &mut Vec<u8>,
    signature: &mut Vec<u8>,
    algo: HashAlgo,
) -> bool {
    let header = gpg_sig_header(algo);
    let (mut in_signature, mut saw_signature, mut other_signature) = (false, false, false);
    let mut rest = buffer;
    while !rest.is_empty() {
        let (line, next) = rest.split_at(rest.iter().position(|&c| c == b'\n').map_or(rest.len(), |i| i + 1));
        let mut sig = None;
        if in_signature && line[0] == b' ' {
            sig = Some(&line[1..]);
        } else if let Some(value) = line.strip_prefix(header).and_then(|v| v.strip_prefix(b" ")) {
            sig = Some(value);
            other_signature = false;
        } else if line.starts_with(b"gpgsig") {
            other_signature = true;
        } else if other_signature && line[0] != b' ' {
            other_signature = false;
        }
        in_signature = sig.is_some();
        if let Some(sig) = sig {
            signature.extend_from_slice(sig);
            saw_signature = true;
        } else if line[0] == b'\n' {
            // dump the whole remainder of the buffer
            payload.extend_from_slice(rest);
            break;
        } else if !other_signature {
            payload.extend_from_slice(line);
        }
        rest = next;
    }
    saw_signature
}

/// `parse_signed_commit()`: the payload and the signature.
pub fn parse_signed_commit(commit: CommitRef, algo: HashAlgo) -> Option<(Vec<u8>, Vec<u8>)> {
    let (mut payload, mut signature) = (Vec::new(), Vec::new());
    let buffer = commit.buffer(the_repository());
    parse_buffer_signed_by_header(&buffer, &mut payload, &mut signature, algo).then_some((payload, signature))
}

/// `remove_signature()`: whether there were signatures in the header.
pub fn remove_signature(buf: &mut Vec<u8>) -> bool {
    let (mut signature_found, mut in_signature) = (false, false);
    let mut out = Vec::with_capacity(buf.len());
    let mut rest = &buf[..];
    while !rest.is_empty() {
        let (line, next) = rest.split_at(rest.iter().position(|&c| c == b'\n').map_or(rest.len(), |i| i + 1));
        if in_signature && line[0] == b' ' {
            // Still inside a signature, ignore the content.
        } else if line.starts_with(b"gpgsig") {
            let known = |algo| line.strip_prefix(gpg_sig_header(algo)).is_some_and(|v| v.starts_with(b" "));
            if HASH_ALGOS.into_iter().any(known) {
                signature_found = true;
                in_signature = true;
            }
        } else if line[0] == b'\n' {
            // dump the whole remainder of the buffer
            out.extend_from_slice(rest);
            break;
        } else {
            in_signature = false;
            out.extend_from_slice(line);
        }
        rest = next;
    }
    *buf = out;
    signature_found
}

/// `handle_signed_tag()`: the header for a merged signed tag.
fn handle_signed_tag(parent: CommitRef) -> Option<CommitExtraHeader> {
    let tag = merge_remote_util(parent)?.obj?;
    // We could verify this signature and either omit the tag when
    // it does not validate, but the integrator may not have the
    // public key of the signer of the tag being merged, while a
    // later auditor may have it while auditing, so let's not run
    // the verification here for now...
    match the_repository().objects().read_object(&tag.oid) {
        Some((ObjectType::Tag, buf)) if parse_signature(&buf).is_some() => {
            Some(CommitExtraHeader { key: b"mergetag".to_vec(), value: buf })
        }
        _ => None,
    }
}

/// `append_merge_tag_headers()`
pub fn append_merge_tag_headers(parents: CommitList, extra: &mut Vec<CommitExtraHeader>) {
    extra.extend(list_iter(parents).filter_map(handle_signed_tag));
}

/// `verify_commit_buffer()`: whether the commit has a good signature.
pub fn verify_commit_buffer(buffer: &[u8], sigc: &mut SignatureCheck) -> bool {
    let (mut payload, mut signature) = (Vec::new(), Vec::new());
    sigc.result = b'N';
    if !parse_buffer_signed_by_header(buffer, &mut payload, &mut signature, the_repository().hash_algo()) {
        return false;
    }
    sigc.payload_type = PayloadType::Commit;
    sigc.payload = payload;
    sigc.check(&signature)
}

/// `check_commit_signature()`
pub fn check_commit_signature(commit: CommitRef, sigc: &mut SignatureCheck) -> bool {
    verify_commit_buffer(&commit.buffer(the_repository()), sigc)
}

/// `verify_merge_signature()`: dies unless the commit has a good signature.
pub fn verify_merge_signature(commit: CommitRef, verbosity: i32, check_trust: bool) {
    let mut sigc = SignatureCheck::default();
    let good = check_commit_signature(commit, &mut sigc);
    let hex = repo_find_unique_abbrev(the_repository(), &commit.object.oid, DEFAULT_ABBREV.get());
    let signer = sigc.signer.as_deref().unwrap_or(b"(null)");
    match sigc.result {
        b'G' => {
            if !good || (check_trust && sigc.trust_level < TrustLevel::Marginal) {
                die!("Commit {} has an untrusted GPG signature, allegedly by {}.", hex, b(signer));
            }
        }
        b'B' => die!("Commit {} has a bad GPG signature allegedly by {}.", hex, b(signer)),
        _ => die!("Commit {} does not have a GPG signature.", hex),
    }
    if verbosity >= 0 {
        printf!(_("Commit {} has a good GPG signature by {}\n"), hex, b(signer));
    }
}

/// `convert_commit_extra_headers()`
fn convert_commit_extra_headers(orig: &[CommitExtraHeader], compat: HashAlgo) -> Option<Vec<CommitExtraHeader>> {
    let r = the_repository();
    let convert = |h: &CommitExtraHeader| {
        let mut h = h.clone();
        if h.key == b"mergetag" {
            h.value = convert_object_file(r, r.hash_algo(), compat, &h.value, ObjectType::Tag, true)?;
        }
        Some(h)
    };
    orig.iter().map(convert).collect()
}

/// `commit_tree()`: see [`commit_tree_extended`].
pub fn commit_tree(
    msg: &[u8],
    tree: &ObjectId,
    parents: CommitList,
    author: Option<&[u8]>,
    sign_commit: Option<&[u8]>,
) -> Option<ObjectId> {
    let mut extra = Vec::new();
    append_merge_tag_headers(parents, &mut extra);
    commit_tree_extended(msg, tree, parents, author, None, sign_commit, &extra)
}

/// `has_invalid_utf8()`: the offset of the first invalid sequence.
fn has_invalid_utf8(buf: &[u8]) -> Option<usize> {
    const MAX_CODEPOINT: [u32; 4] = [0x7f, 0x7ff, 0xffff, 0x10ffff];
    let mut offset = 0;
    while let Some(&c) = buf.get(offset) {
        // Simple US-ASCII? No worries.
        if c < 0x80 {
            offset += 1;
            continue;
        }
        // Count how many more high bits set: that's how
        // many more bytes this sequence should have.
        //
        // Must be between 1 and 3 more bytes. Longer sequences result in
        // codepoints beyond U+10FFFF, which are guaranteed never to exist.
        let bytes = c.leading_ones() as usize - 1;
        if !(1..=3).contains(&bytes) {
            return Some(offset);
        }
        // Do we *have* that many bytes?
        let Some(rest) = buf.get(offset + 1..offset + 1 + bytes) else { return Some(offset) };
        let mut codepoint = u32::from(c) & (0x3f >> bytes);
        // And verify that they are good continuation bytes
        for &c in rest {
            codepoint = codepoint << 6 | u32::from(c & 0x3f);
            if c & 0xc0 != 0x80 {
                return Some(offset);
            }
        }
        // Reject codepoints that are out of range for the sequence length.
        if codepoint <= MAX_CODEPOINT[bytes - 1] || codepoint > MAX_CODEPOINT[bytes]
            // Surrogates are only for UTF-16 and cannot be encoded in UTF-8.
            || codepoint & 0x1f_f800 == 0xd800
            // U+xxFFFE and U+xxFFFF are guaranteed non-characters.
            || codepoint & 0xfffe == 0xfffe
            // So are anything in the range U+FDD0..U+FDEF.
            || (0xfdd0..=0xfdef).contains(&codepoint)
        {
            return Some(offset);
        }
        offset += 1 + bytes;
    }
    None
}

/// `ensure_utf8()`: false if the buffer was not in proper utf8 format. In that
/// case any non-utf8 characters are assumed to be Latin1 and converted.
fn ensure_utf8(buf: &mut Vec<u8>) -> bool {
    let mut ok = true;
    let mut pos = 0;
    while let Some(bad) = has_invalid_utf8(&buf[pos..]) {
        pos += bad;
        ok = false;
        // We know 'c' must be in the range 128-255
        let c = buf[pos];
        buf.splice(pos..=pos, [0xc0 + (c >> 6), 0x80 + (c & 0x3f)]);
        pos += 2;
    }
    ok
}

const COMMIT_UTF8_WARN: &str = "Warning: commit message did not conform to UTF-8.\n\
    You may want to amend it after fixing the message, or set the config\n\
    variable i18n.commitEncoding to the encoding your project uses.\n";

/// Appends the lines of the header that each commit has, in this order. NOTE! This means that the same exact tree merged with a
/// different order of parents will be a _different_ changeset even if everything else stays the same.
fn append_commit_header(buffer: &mut Vec<u8>, tree: &ObjectId, parents: &[ObjectId], author: &[u8], committer: &[u8]) {
    let mut append = |key: &[u8], value: &[u8]| {
        buffer.extend_from_slice(key);
        buffer.push(b' ');
        buffer.extend_from_slice(value);
        buffer.push(b'\n');
    };
    let mut hex = [0; MAX_HEXSZ];
    append(b"tree", to_hex(tree.raw(), &mut hex).as_bytes());
    for parent in parents {
        append(b"parent", to_hex(parent.raw(), &mut hex).as_bytes());
    }
    // Person/date information
    append(b"author", author);
    append(b"committer", committer);
}

fn write_commit_tree(
    msg: &[u8],
    tree: &ObjectId,
    parents: &[ObjectId],
    author: Option<&[u8]>,
    committer: Option<&[u8]>,
    extra: &[CommitExtraHeader],
) -> Vec<u8> {
    let mut buffer = Vec::with_capacity(8192);
    let author = author.map_or_else(|| git_author_info(IDENT_STRICT), <[u8]>::to_vec);
    let committer = committer.map_or_else(|| git_committer_info(IDENT_STRICT), <[u8]>::to_vec);
    append_commit_header(&mut buffer, tree, parents, &author, &committer);
    // Not having i18n.commitencoding is the same as having utf-8
    if let Some(encoding) = GIT_COMMIT_ENCODING.get().filter(|e| !is_encoding_utf8(Some(e))) {
        addf!(buffer, "encoding {}\n", b(&encoding));
    }
    for h in extra {
        buffer.extend_from_slice(&h.key);
        if h.value.is_empty() {
            buffer.push(b'\n');
        } else {
            strbuf::add_lines(&mut buffer, b" ", &h.value);
        }
    }
    buffer.push(b'\n');
    // And add the comment
    buffer.extend_from_slice(msg);
    buffer
}

/// `commit_tree_extended()`: writes a commit. Without `author` or `committer`,
/// uses the configured identities; signs if there is a `sign_commit`, which may
/// be empty for the default key. `None` after an error.
pub fn commit_tree_extended(
    msg: &[u8],
    tree: &ObjectId,
    parents: CommitList,
    author: Option<&[u8]>,
    committer: Option<&[u8]>,
    sign_commit: Option<&[u8]>,
    extra: &[CommitExtraHeader],
) -> Option<ObjectId> {
    let r = the_repository();
    // Not having i18n.commitencoding is the same as having utf-8
    let encoding_is_utf8 = is_encoding_utf8(GIT_COMMIT_ENCODING.get().as_deref());
    r.objects().assert_oid_type(tree, ObjectType::Tree);
    if msg.contains(&0) {
        error!("a NUL byte in commit log message not allowed.");
        return None;
    }
    let sign = |buffer: &[u8]| {
        let mut sig = Vec::new();
        if sign_commit.is_some() && sign_buffer(buffer, &mut sig, sign_commit, SIGN_BUFFER_USE_DEFAULT_KEY) != 0 {
            return None;
        }
        Some(sig)
    };

    let parents: Vec<ObjectId> = list_iter(parents).map(|p| p.object.oid).collect();
    let mut buffer = write_commit_tree(msg, tree, &parents, author, committer, extra);
    // And check the encoding.
    let warned = encoding_is_utf8 && !ensure_utf8(&mut buffer);
    if warned {
        eprintf!("{}", translated(COMMIT_UTF8_WARN));
    }
    let sig = sign(&buffer)?;

    let Some(compat) = r.compat_hash_algo() else {
        add_header_signature(&mut buffer, &sig, r.hash_algo());
        return r.objects().write_object(&buffer, ObjectType::Commit);
    };
    let map = |oid: &ObjectId| repo_oid_to_algop(r, oid, compat);
    let mapped_tree = map(tree)?;
    let mapped_parents = parents.iter().map(map).collect::<Option<Vec<_>>>()?;
    let compat_extra = convert_commit_extra_headers(extra, compat)?;
    let mut compat_buffer = write_commit_tree(msg, &mapped_tree, &mapped_parents, author, committer, &compat_extra);
    if encoding_is_utf8 && !ensure_utf8(&mut compat_buffer) && !warned {
        eprintf!("{}", translated(COMMIT_UTF8_WARN));
    }
    let compat_sig = sign(&compat_buffer)?;

    // We write algorithms in the order they were implemented in
    // Git to produce a stable hash when multiple algorithms are
    // used.
    let mut sigs = [(compat, &compat_sig), (r.hash_algo(), &sig)];
    sigs.sort_by_key(|(algo, _)| *algo);
    for (algo, sig) in sigs {
        add_header_signature(&mut buffer, sig, algo);
        add_header_signature(&mut compat_buffer, sig, algo);
    }
    let compat_oid = hash_object_file(compat, &compat_buffer, ObjectType::Commit);
    r.objects().write_object_ext(&buffer, ObjectType::Commit, Some(&compat_oid), 0)
}

/// `struct merge_remote_desc`: what the user called a merged commit.
#[derive(Clone, Debug)]
pub struct MergeRemoteDesc {
    /// The named object, which is a tag or the commit itself.
    pub obj: Option<ObjectRef>,
    pub name: Vec<u8>,
}

thread_local! {
    static MERGE_DESC_SLAB: RefCell<CommitSlab<Option<Rc<MergeRemoteDesc>>>> = const { RefCell::new(CommitSlab::new()) };
}

/// `merge_remote_util()`
pub fn merge_remote_util(commit: CommitRef) -> Option<Rc<MergeRemoteDesc>> {
    MERGE_DESC_SLAB.with_borrow(|slab| slab.peek(commit).cloned().flatten())
}

/// `set_merge_remote_desc()`
pub fn set_merge_remote_desc(commit: CommitRef, name: &[u8], obj: Option<ObjectRef>) {
    let desc = Rc::new(MergeRemoteDesc { obj, name: name.to_vec() });
    MERGE_DESC_SLAB.with_borrow_mut(|slab| *slab.at(commit) = Some(desc));
}

/// `get_merge_parent()`: the commit with the name, which is remembered for
/// [`append_merge_tag_headers`].
pub fn get_merge_parent(name: &[u8]) -> Option<CommitRef> {
    let r = the_repository();
    let obj = r.parse_object(&repo_get_oid(r, name)?);
    let commit = repo_peel_to_type(r, Some(name), obj, ObjectType::Commit)?.as_commit()?;
    if merge_remote_util(commit).is_none() {
        set_merge_remote_desc(commit, name, obj);
    }
    Some(commit)
}

/// `get_fork_point()`: the commit at which the history of `commit` forked from
/// what the reference has been, according to its reflog.
pub fn get_fork_point(refname: &[u8], commit: Option<CommitRef>) -> Option<CommitRef> {
    /// Of revision.h
    const TMP_MARK: u32 = 1 << 4;
    let r = the_repository();
    let (oid, full_refname) = match repo_dwim_ref(r, refname, false) {
        (1, Some(found)) => found,
        (0, _) => die!("No such ref: '{}'", b(refname)),
        _ => die!("Ambiguous refname: '{}'", b(refname)),
    };

    let mut revs: Vec<CommitRef> = Vec::new();
    let add_one_commit = |oid: &ObjectId, revs: &mut Vec<CommitRef>| {
        if oid.is_null() {
            return;
        }
        if let Some(commit) = lookup_commit(r, oid).filter(|c| !c.object.has(TMP_MARK) && c.parse(r) == 0) {
            revs.push(commit);
            commit.object.set_flags(TMP_MARK);
        }
    };
    let mut initial = true;
    get_main_ref_store(r).for_each_reflog_ent(&full_refname, &mut |ent| {
        if std::mem::take(&mut initial) {
            add_one_commit(&ent.old_oid, &mut revs);
        }
        add_one_commit(&ent.new_oid, &mut revs);
        0
    });
    if revs.is_empty() {
        add_one_commit(&oid, &mut revs);
    }
    for commit in &revs {
        commit.object.clear_flags(TMP_MARK);
    }

    let Some(bases) = commit.and_then(|commit| repo_get_merge_bases_many(r, commit, &revs)) else {
        crate::stdio::exit(128)
    };
    // There should be one and only one merge base, when we found
    // a common ancestor among reflog entries.
    // And the found one must be one of the reflog entries
    match bases.as_slice() {
        [base] if revs.contains(base) => Some(*base),
        _ => None,
    }
}

/// Inspect the given commit message buffer to determine the number of bytes at
/// its end that are not part of the message proper: blank lines, comments, an
/// old-style "Conflicts:" block, and anything below a cut line.
pub fn ignored_log_message_bytes(buf: &[u8]) -> usize {
    let len = buf.len();
    let comment = comment_line_str();
    let mut boc = 0;
    let mut bol = 0;
    let mut in_old_conflicts_block = false;
    let cutoff = wt_status_locate_end(buf);

    while bol < cutoff {
        let next_line = buf[bol..].iter().position(|&c| c == b'\n').map_or(len, |eol| bol + eol + 1);
        if buf[bol..cutoff].starts_with(&comment) || buf[bol] == b'\n' {
            // is this the first of the run of comments?
            if boc == 0 {
                boc = bol;
            }
            // otherwise, it is just continuing
        } else if buf[bol..].starts_with(b"Conflicts:\n") {
            in_old_conflicts_block = true;
            if boc == 0 {
                boc = bol;
            }
        } else if in_old_conflicts_block && buf[bol] == b'\t' {
            // a pathname in the conflicts block
        } else if boc != 0 {
            // the previous was not trailing comment
            boc = 0;
            in_old_conflicts_block = false;
        }
        bol = next_line;
    }
    if boc != 0 { len - boc } else { len - cutoff }
}

/// `run_commit_hook()`; `invoked_hook` tells whether there was a hook.
pub fn run_commit_hook(
    editor_is_used: bool,
    index_file: &[u8],
    invoked_hook: Option<&Cell<bool>>,
    name: &str,
    args: &[&[u8]],
) -> i32 {
    let mut opt = RunHooksOpt { invoked_hook, ..RunHooksOpt::force_serial() };
    opt.env.push([b"GIT_INDEX_FILE=", index_file].concat());
    // Let the hook know that no editor will be launched.
    if !editor_is_used {
        opt.env.push(b"GIT_EDITOR=:".to_vec());
    }
    opt.args.extend(args.iter().map(|arg| arg.to_vec()));
    run_hooks_opt(Some(the_repository()), name, opt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alloc::AllocState;
    use crate::hash::HashAlgo;

    #[test]
    fn dates() {
        let date = |line: &str| parse_commit_date(format!("author A <a> 1 +0000\n{line}").as_bytes());
        assert_eq!(date("committer A <a> 123 +0100\n"), 123);
        assert_eq!(date("committer A <a>  123foo\n"), 123);
        assert_eq!(date("committer A <a> b> 7 +0100\n"), 7);
        assert_eq!(date("committer A <a> foo\n99"), 0);
        assert_eq!(date("committer A <a>\n99"), 0);
        assert_eq!(date("committer A <a> 123 +0100"), 0);
        assert_eq!(date("committer A <a> 99999999999999999999 +0000\n"), u64::MAX);
    }

    #[test]
    fn messages() {
        let c =
            b"tree x\nauthor A\nmergetag object 1\n type 2\n \nfoo\nencoding x\n y\n\n\n  \nsub ject\nmore\n\nbody\n";
        let (rest, len) = find_commit_subject(c);
        assert_eq!(&rest[..len], b"sub ject");
        assert!(rest.ends_with(b"body\n"));
        assert_eq!(commit_subject_length(rest), b"sub ject\nmore\n".len());
        assert_eq!(find_commit_subject(b"tree x\n"), (&b""[..], 0));
        assert_eq!(find_commit_header(c, "author"), Some(&b"A"[..]));
        assert_eq!(find_commit_header(c, "sub"), None);
        let extra = read_commit_extra_header_lines(c, &[]);
        let extra: Vec<_> = extra.iter().map(|e| (&e.key[..], &e.value[..])).collect();
        assert_eq!(extra, [(&b"mergetag"[..], &b"object 1\ntype 2\n\n"[..]), (b"foo\n", b"")]);
        assert_eq!(read_commit_extra_header_lines(c, &["mergetag"]).len(), 1);
    }

    #[test]
    fn lists() {
        let a = AllocState::default();
        let c: Vec<_> = (0..5).map(|_| a.alloc_commit_node(&HashAlgo::Sha1.null_oid())).collect();
        for (c, date) in c.iter().zip([3, 5, 3, 9, 1]) {
            c.set_date(date);
        }
        let v = |l: CommitList| list_iter(l).collect::<Vec<_>>();
        let list = Cell::new(list_from(c.iter().copied()));
        assert_eq!(v(list.get()), c);
        list_sort_by_date(&list);
        assert_eq!(v(list.get()), [c[3], c[1], c[0], c[2], c[4]]);
        let other = a.alloc_commit_node(&HashAlgo::Sha1.null_oid());
        other.set_date(3);
        list_insert_by_date(other, &list);
        assert_eq!(v(list.get()), [c[3], c[1], c[0], c[2], other, c[4]]);
        assert_eq!(pop_commit(&list), Some(c[3]));
        list.set(list_reverse(list.get()));
        assert_eq!(v(list.get()), [c[4], other, c[2], c[0], c[1]]);
        assert!(list_contains(other, list.get()) && !list_contains(c[3], list.get()));
        let copy = list_copy(list.get());
        list_free(list.take());
        assert_eq!(list_count(copy), 5);
        assert_eq!(v(list_from([c[0]])), [c[0]]);
        assert_eq!(v(copy), [c[4], other, c[2], c[0], c[1]]);
    }
}

/// Harnesses for functions that are private here, see proofs.rs.
#[cfg(kani)]
mod proofs {
    use super::*;

    /// A function of its own, since the compiler makes copies of a cover property for the ways that lead to it, of which some are dead.
    #[inline(never)]
    fn seen(accepted: bool, other: bool, refused: bool) {
        kani::cover!(accepted, "accepted");
        kani::cover!(other, "another line");
        kani::cover!(refused, "refused");
    }

    fn tree_line<const SIZE: usize>(algo: HashAlgo) {
        let buf: [u8; SIZE] = kani::any();
        let end: usize = kani::any_where(|&end| end <= SIZE);
        let got = parse_tree_line(&buf[..end], algo);
        if let Ok((_, rest)) = got {
            let used = algo.hexsz() + 6;
            assert!(!rest.is_empty() && used + rest.len() == end, "the rest");
            assert!(rest.as_ptr() == buf[used..].as_ptr() && buf[used - 1] == b'\n', "it begins behind the line");
        }
        let accepted = got.as_ref().is_ok_and(|(_, rest)| rest.len() == 2);
        seen(accepted, matches!(got, Err(BadTreeLine::Format)), matches!(got, Err(BadTreeLine::Pointer)));
    }

    /// One step: as each of them goes on, the lines end.
    fn parent_line<const SIZE: usize>(algo: HashAlgo) {
        let buf: [u8; SIZE] = kani::any();
        let end: usize = kani::any_where(|&end| end <= SIZE);
        let got = parse_parent_line(&buf[..end], algo);
        if let Ok(Some((_, rest))) = got {
            let used = algo.hexsz() + 8;
            assert!(!rest.is_empty() && used + rest.len() == end, "the rest");
            assert!(rest.as_ptr() == buf[used..].as_ptr() && buf[used - 1] == b'\n', "it begins behind the line");
        }
        assert!(got.is_ok() || end > algo.hexsz() + 7, "what is too short is another line");
        let accepted = matches!(got, Ok(Some((_, rest))) if rest.len() == 2);
        seen(accepted, matches!(got, Ok(None)) && end == SIZE, got.is_err());
    }

    /// Stand for the tables of objects: a new object for each name.
    fn lookup_tree(_r: &'static Repository, oid: &ObjectId) -> Option<TreeRef> {
        Some(TreeRef::leak(oid))
    }

    fn lookup_commit(_r: &'static Repository, oid: &ObjectId) -> Option<CommitRef> {
        Some(CommitRef::leak(oid))
    }

    fn no_graft(_r: &'static Repository, _oid: &ObjectId) -> Option<Rc<CommitGraft>> {
        None
    }

    fn sha256_of_repository(_r: &Repository) -> HashAlgo {
        HashAlgo::Sha256
    }

    fn any_oid(algo: HashAlgo) -> ObjectId {
        ObjectId::from_raw(&kani::any::<[u8; 32]>(), algo)
    }

    fn same(a: &ObjectId, b: &ObjectId, algo: HashAlgo) -> bool {
        let i: usize = kani::any_where(|&i| i < algo.rawsz());
        a.raw()[i] == b.raw()[i]
    }

    /// Any names of the objects: each line is read as it was written, wherever the one before it ends.
    fn names<const SIZE: usize>(algo: HashAlgo) {
        let (tree, parents) = (any_oid(algo), [any_oid(algo), any_oid(algo)]);
        let mut buffer = Vec::with_capacity(SIZE);
        append_commit_header(&mut buffer, &tree, &parents, b"a", b"c");
        assert!(buffer.len() == SIZE, "length");
        let mut at = algo.hexsz() + 6;
        let Ok((got, rest)) = parse_tree_line(&buffer, algo) else { panic!("it is read") };
        assert!(same(&got, &tree, algo), "the tree");
        assert!(rest.len() == SIZE - at, "the rest");
        for parent in &parents {
            let Ok(Some((got, rest))) = parse_parent_line(&buffer[at..], algo) else { panic!("it is read") };
            at += algo.hexsz() + 8;
            assert!(same(&got, parent, algo), "the parent");
            assert!(rest.len() == SIZE - at, "the rest");
        }
        assert!(matches!(parse_parent_line(&buffer[at..], algo), Ok(None)), "no other parents");
        std::mem::forget(buffer);
    }

    /// A commit with `PARENTS` parents and `DIGITS` digits of the date, of `SIZE` bytes, is written and read. The names of the objects are
    /// fixed, the persons and the date are any.
    fn header<const PARENTS: usize, const DIGITS: usize, const SIZE: usize>(algo: HashAlgo) {
        const START: usize = 7;
        let name: [u8; 2] = kani::any();
        kani::assume(name[0] != b'\n' && name[1] != b'\n');
        let digits: [u8; DIGITS] = kani::any();
        for digit in digits {
            kani::assume(digit.is_ascii_digit());
        }
        // "N <E> 1234567890 +0130"
        let mut committer = [b' '; 24];
        (committer[0], committer[2], committer[3], committer[4]) = (name[0], b'<', name[1], b'>');
        committer[START - 1..START - 1 + DIGITS].copy_from_slice(&digits);
        committer[START + DIGITS..START + DIGITS + 5].copy_from_slice(b"+0130");
        let committer = &committer[..START + DIGITS + 5];

        let oid = |i: u8| ObjectId::from_raw(&[i; 32], algo);
        let (tree, parents) = (oid(1), [oid(2), oid(3)]);
        let parents = &parents[..PARENTS];
        let author: [u8; 2] = kani::any();
        kani::assume(author[0] != b'\n' && author[1] != b'\n');
        let mut buffer = Vec::with_capacity(SIZE);
        append_commit_header(&mut buffer, &tree, parents, &author, committer);
        // The end of the header, and one byte of the message.
        buffer.push(b'\n');
        buffer.push(kani::any());
        assert!(buffer.len() == SIZE, "length");

        let commit = CommitRef::leak(&algo.null_oid());
        assert!(commit.parse_buffer(crate::proofs::never_read(), &buffer, false) == 0, "it is read");
        assert!(commit.maybe_tree().is_some_and(|t| same(&t.object.oid, &tree, algo)), "the tree");
        let mut rest = commit.parents();
        for parent in parents {
            let Some(node) = rest else { panic!("a parent is missing") };
            assert!(same(&node.item.get().object.oid, parent, algo), "the parent");
            rest = node.next.get();
        }
        assert!(rest.is_none(), "no other parents");
        let date = digits.iter().fold(0u64, |date, digit| date * 10 + u64::from(digit - b'0'));
        assert!(commit.date() == date, "the date");
        std::mem::forget(buffer);
    }

    /// Stands for the allocation of nodes in blocks, whose list has a destructor, which Kani does not know on macOS.
    fn node(item: CommitRef, next: CommitList) -> &'static CommitListNode {
        Box::leak(Box::new(CommitListNode { item: Cell::new(item), next: Cell::new(next) }))
    }

    fn no_commit_graph(_r: &'static Repository, _item: CommitRef) {}

    macro_rules! headers {
        ($($(#[$attr:meta])* $algo:path: fn $name:ident() $body:block)*) => {crate::proofs::reporting! {$(
            $(#[$attr])*
            #[kani::unwind(34)]
            #[kani::stub(crate::repository::Repository::hash_algo, $algo)]
            #[kani::stub(super::node, node)]
            #[kani::stub(crate::tree::lookup_tree, lookup_tree)]
            #[kani::stub(super::lookup_commit, lookup_commit)]
            #[kani::stub(super::lookup_commit_graft, no_graft)]
            #[kani::stub(crate::commit_graph::load_commit_graph_info, no_commit_graph)]
            #[kani::stub(std::str::from_utf8, crate::proofs::hex::from_utf8)]
            fn $name() $body
        )*}};
    }

    headers! {
        crate::proofs::sha1_of_repository: fn e11_names_sha1() {
            names::<163>(HashAlgo::Sha1);
            kani::cover!(true, "the end is reached");
        }

        sha256_of_repository: fn e11_names_sha256() {
            names::<235>(HashAlgo::Sha256);
            kani::cover!(true, "the end is reached");
        }

        crate::proofs::sha1_of_repository: fn e11_commit_without_parents() {
            header::<0, 1, 82>(HashAlgo::Sha1);
            kani::cover!(true, "the end is reached");
        }

        crate::proofs::sha1_of_repository: fn e11_merge() {
            header::<2, 10, 187>(HashAlgo::Sha1);
            kani::cover!(true, "the end is reached");
        }

        sha256_of_repository: fn e11_commit_sha256() {
            header::<1, 1, 178>(HashAlgo::Sha256);
            kani::cover!(true, "the end is reached");
        }
    }

    #[kani::proof]
    #[kani::unwind(34)]
    fn e12_tree_line_is_total() {
        tree_line::<48>(HashAlgo::Sha1);
        tree_line::<72>(HashAlgo::Sha256);
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(34)]
    fn e12_parent_line_is_total() {
        parent_line::<50>(HashAlgo::Sha1);
        parent_line::<74>(HashAlgo::Sha256);
        kani::cover!(true, "the end is reached");
    }

    /// Where the solver would seldom get by itself: both lines have their first words.
    #[kani::proof]
    #[kani::unwind(28)]
    fn e12_date_is_total() {
        const START: &[u8; 16] = b"author\ncommitter";
        let mut buf: [u8; 26] = kani::any();
        buf[..16].copy_from_slice(START);
        let end: usize = kani::any_where(|&end| end <= 26);
        let date = parse_commit_date(&buf[..end]);
        assert!(date == 0 || end > 16 + 2, "a date needs a digit and the end of the line");
        kani::cover!(date == 1234, "a date");
        kani::cover!(date > 1 << 63, "a negative one");
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(18)]
    fn e12_date_of_anything_is_total() {
        let buf: [u8; 16] = kani::any();
        let end: usize = kani::any_where(|&end| end <= 16);
        assert!(parse_commit_date(&buf[..end]) == 0, "too short for both lines");
        kani::cover!(true, "the end is reached");
    }

    /// Stand for the functions that need a repository, or whose result is any that they can give, as shown for them by themselves.
    mod lookups {
        use super::*;

        /// The objects that are found, and how many nodes the list of parents took. A harness has one thread.
        pub static mut TREE: Option<TreeRef> = None;
        pub static mut PARENT: Option<CommitRef> = None;
        pub static mut GRAFT: u8 = 0;

        pub fn hash_algo(_r: &Repository) -> HashAlgo {
            HashAlgo::Sha1
        }

        pub fn null() -> ObjectId {
            ObjectId::from_raw(&[0; 20], HashAlgo::Sha1)
        }

        pub fn any_name(_hex: &[u8], _algo: HashAlgo) -> Option<ObjectId> {
            if kani::any() { Some(null()) } else { None }
        }

        /// `None` if the object is known as one of another type.
        pub fn tree(_r: &'static Repository, _oid: &ObjectId) -> Option<TreeRef> {
            // SAFETY: as above.
            if kani::any() { unsafe { TREE } } else { None }
        }

        pub fn commit(_r: &'static Repository, _oid: &ObjectId) -> Option<CommitRef> {
            // SAFETY: as above.
            if kani::any() { unsafe { PARENT } } else { None }
        }

        /// Absent, shallow, empty or one parent.
        pub fn graft(_r: &'static Repository, _oid: &ObjectId) -> Option<Rc<CommitGraft>> {
            // SAFETY: the harness has one thread.
            let parents = match unsafe { GRAFT } {
                0 => return None,
                1 => None,
                2 => Some(vec![]),
                _ => Some(vec![null()]),
            };
            Some(Rc::new(CommitGraft { oid: null(), parents }))
        }

        pub fn date(_buf: &[u8]) -> u64 {
            kani::any()
        }

        pub fn graph(_r: &'static Repository, _item: CommitRef) {}

        /// From the allocator, without the reserve of nodes.
        pub fn node(item: CommitRef, next: CommitList) -> &'static CommitListNode {
            Box::leak(Box::new(CommitListNode { item: Cell::new(item), next: Cell::new(next) }))
        }
    }

    // As for `seen`, keep the covers out of the parser's branches.
    #[inline(never)]
    fn graft_cases(three: bool, shallow: bool, retained: bool, replaced: bool) {
        kani::cover!(three, "two true parents plus graft");
        kani::cover!(shallow, "shallow hides both");
        kani::cover!(retained, "empty graft retains both");
        kani::cover!(replaced, "empty graft replaces both");
    }

    /// The functions above, put together.
    #[kani::proof]
    #[kani::unwind(9)]
    #[kani::stub(crate::usage::error_msg, crate::proofs::reports::error_msg)]
    #[kani::stub(crate::gettext::tr_msg, crate::proofs::tr_msg)]
    #[kani::stub(crate::repository::Repository::hash_algo, lookups::hash_algo)]
    #[kani::stub(crate::hex::get_oid_hex, lookups::any_name)]
    #[kani::stub(crate::tree::lookup_tree, lookups::tree)]
    #[kani::stub(super::lookup_commit, lookups::commit)]
    #[kani::stub(super::lookup_commit_graft, lookups::graft)]
    #[kani::stub(super::parse_commit_date, lookups::date)]
    #[kani::stub(crate::commit_graph::load_commit_graph_info, lookups::graph)]
    #[kani::stub(super::node, lookups::node)]
    fn e12_buffer_is_total() {
        // Room for the lines of a tree and of two parents, and the beginning of a third.
        const SIZE: usize = 46 + 2 * 48 + 8;
        let repo = Box::leak(Box::new(std::mem::MaybeUninit::<Repository>::zeroed()));
        // SAFETY: only the flag for grafts is used, for which zero is valid; what stands for the other functions does not look at it.
        let repo: &'static Repository = unsafe { &*repo.as_ptr() };
        let nodes = crate::alloc::AllocState::default();
        let commit = nodes.alloc_commit_node(&lookups::null());
        // SAFETY: a harness has one thread.
        unsafe {
            lookups::TREE = Some(nodes.alloc_tree_node(&lookups::null()));
            lookups::PARENT = Some(nodes.alloc_commit_node(&lookups::null()));
        }
        let buf: [u8; SIZE] = kani::any();
        let end: usize = kani::any_where(|&end| end <= SIZE);
        let keep = kani::any();
        GRAFTS_KEEP_TRUE_PARENTS.set(keep);
        let graft: u8 = kani::any_where(|&g| g <= 3);
        // SAFETY: as above.
        unsafe { lookups::GRAFT = graft };
        let ret = commit.parse_buffer(repo, &buf[..end], kani::any());
        let mut parents = 0usize;
        let mut link = commit.parents();
        while let Some(node) = link {
            parents += 1;
            link = node.next.get();
        }
        assert!(ret == 0 || ret == -1, "a result");
        assert!(commit.object.parsed() == (ret == 0), "parsed exactly if there was no error");
        assert!(ret != 0 || end > 46 && commit.maybe_tree().is_some(), "a tree");
        if ret == 0 {
            // A successful SHA-1 parse has at most two 48-byte parent lines after the 46-byte tree.
            let first = end > 94 && buf[46..].starts_with(b"parent ");
            let second = first && end > 142 && buf[94..].starts_with(b"parent ");
            let lines = usize::from(first) + usize::from(second);
            let visible = graft == 0 || (keep && graft != 1);
            let expected = if visible { lines } else { 0 };
            assert!(parents == expected + usize::from(graft == 3), "exact parent list length");
            graft_cases(
                parents == 3,
                keep && lines == 2 && graft == 1,
                keep && lines == 2 && graft == 2,
                !keep && lines == 2 && graft == 2,
            );
        }
        // With parents, without them, and refused.
        seen(ret == 0 && parents == 2, ret == 0 && parents == 0, ret != 0 && end == SIZE);
        kani::cover!(true, "the end is reached");
    }
}
