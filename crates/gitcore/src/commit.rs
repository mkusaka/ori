//! Commits. Ported from commit.c.

use crate::alloc::{CommitRef, TreeRef};
use crate::commit_graph::{
    commit_graph_generation, commit_graph_position, get_commit_tree_in_graph, load_commit_graph_info,
    parse_commit_in_graph,
};
use crate::commit_slab::CommitSlab;
use crate::ctype::isspace;
use crate::environment::GRAFTS_KEEP_TRUE_PARENTS;
use crate::hash::{HashAlgo, ObjectId};
use crate::hex::{get_oid_hex, parse_oid_hex};
use crate::object::{Object, ObjectType, PeelStatus};
use crate::odb::{
    OBJECT_INFO_DIE_IF_CORRUPT, OBJECT_INFO_LOOKUP_REPLACE, OBJECT_INFO_SKIP_FETCH_OBJECT, ObjectInfo, WANT_CONTENT,
    WANT_SIZE, WANT_TYPE,
};
use crate::parse::{git_env_bool, strtoumax};
use crate::prio_queue::PrioQueue;
use crate::repository::{Repository, the_repository};
use crate::tree::lookup_tree;
use crate::usage::b;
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

/// `lookup_commit_object()`: respects replacement objects; `None` if the object
/// is missing or not a commit.
pub fn lookup_commit_object(r: &'static Repository, oid: &ObjectId) -> Option<CommitRef> {
    r.parse_object(oid)?.as_type(ObjectType::Commit, false)?.as_commit()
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
        while let Some((&sep, rest)) = tail.split_first() {
            let (parent, rest) = parse_oid_hex(rest, algo).filter(|_| isspace(sep))?;
            parents.push(parent);
            tail = rest;
        }
        Some(CommitGraft { oid, parents: Some(parents) })
    };
    let graft = parse();
    if graft.is_none() {
        error!("bad graft data: {}", b(line));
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
        let tree_entry_len = algo.hexsz() + 5;
        let parent_entry_len = algo.hexsz() + 7;
        let name = &self.object.oid;
        if self.object.parsed() {
            return 0;
        }
        // Presumably this is leftover from an earlier failed parse;
        // clear it out in preparation for us re-parsing (we'll hit the
        // same error, but that's good, since it lets our caller know
        // the result cannot be trusted.
        list_free(self.parents_cell().take());

        if buffer.len() <= tree_entry_len + 1 || !buffer.starts_with(b"tree ") || buffer[tree_entry_len] != b'\n' {
            return error!("bogus commit object {}", name);
        }
        let Some(tree_oid) = get_oid_hex(&buffer[5..], algo) else {
            return error!("bad tree pointer in commit {}", name);
        };
        let Some(tree) = lookup_tree(r, &tree_oid) else {
            return error!("bad tree pointer {} in commit {}", tree_oid, name);
        };
        self.set_maybe_tree(Some(tree));
        let mut rest = &buffer[tree_entry_len + 1..];
        let mut tail = self.parents_cell();

        let graft = lookup_commit_graft(r, name);
        if graft.is_some() {
            r.parsed_objects.grafts.substituted_parent.set(true);
        }
        // The clone is shallow if the graft has no list of parents, and we
        // must not traverse its real parents even when we unhide them.
        let hide_parents = graft.as_ref().is_some_and(|g| g.parents.is_none() || !GRAFTS_KEEP_TRUE_PARENTS.get());
        while parent_entry_len < rest.len() && rest.starts_with(b"parent ") {
            let parent = get_oid_hex(&rest[7..], algo)
                .filter(|_| rest.len() > parent_entry_len + 1 && rest[parent_entry_len] == b'\n');
            let Some(parent) = parent else { return error!("bad parents in commit {}", name) };
            rest = &rest[parent_entry_len + 1..];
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
            die!("unable to parse commit {}", self.object.oid);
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
