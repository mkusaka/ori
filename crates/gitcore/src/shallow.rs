//! Shallow repositories. Ported from shallow.c.

use crate::alloc::CommitRef;
use crate::commit::SAVE_COMMIT_BUFFER;
use crate::commit::{
    CommitGraft, CommitList, for_each_commit_graft, list_free, list_insert, list_iter, lookup_commit,
    lookup_commit_graft, lookup_commit_reference_gently, pop_commit, register_commit_graft,
};
use crate::commit_reach::repo_in_merge_bases_many;
use crate::commit_slab::CommitSlab;
use crate::hash::ObjectId;
use crate::hex::get_oid_hex;
use crate::list_objects::traverse_commit_list;
use crate::lockfile::{LOCK_DIE_ON_ERROR, LockFile};
use crate::object::ObjectArray;
use crate::odb::{ODB_HAS_OBJECT_FETCH_PROMISOR, ODB_HAS_OBJECT_RECHECK_PACKED};
use crate::oid_array::OidArray;
use crate::path::repo_git_path;
use crate::pkt_line::{packet_buf_write, packet_write_fmt};
use crate::refs::{Reference, get_main_ref_store};
use crate::repository::{Repository, git_path_shallow, leak, the_repository};
use crate::revision::{RevInfo, setup_revisions};
use crate::statinfo::StatValidity;
use crate::tag::deref_tag;
use crate::tempfile::xmks_tempfile;
use crate::trace::TraceKey;
use crate::usage::b;
use crate::wrapper::{unlink, write_in_full};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::Ordering::Relaxed;

// Flags of revision.h
const SEEN: u32 = 1 << 0;
const UNINTERESTING: u32 = 1 << 1;
const BOTTOM: u32 = 1 << 10;

pub static TRACE_SHALLOW: TraceKey = TraceKey::new("GIT_TRACE_SHALLOW");

/// The shallow state, which upstream keeps in `struct parsed_object_pool`.
#[derive(Default)]
pub struct ShallowState {
    is_shallow: Cell<Option<bool>>,
    stat: RefCell<StatValidity>,
}

pub fn set_alternate_shallow_file(r: &'static Repository, path: Option<&[u8]>) {
    if r.parsed_objects.shallow.is_shallow.get().is_some() {
        BUG!("is_repository_shallow must not be called before set_alternate_shallow_file");
    }
    r.alternate_shallow_file.set(path.map(leak));
}

/// `register_shallow()`: returns whether there was a graft for the commit.
pub fn register_shallow(r: &'static Repository, oid: &ObjectId) -> bool {
    if let Some(commit) = lookup_commit(r, oid).filter(|c| c.object.parsed()) {
        list_free(commit.parents_cell().take());
    }
    register_commit_graft(r, CommitGraft { oid: *oid, parents: None }, false)
}

/// `unregister_shallow()`: false if there is no graft for the commit.
pub fn unregister_shallow(r: &'static Repository, oid: &ObjectId) -> bool {
    r.parsed_objects.grafts.remove(oid)
}

pub fn is_repository_shallow(r: &'static Repository) -> bool {
    let state = &r.parsed_objects.shallow;
    if let Some(shallow) = state.is_shallow.get() {
        return shallow;
    }
    let path = r.alternate_shallow_file.get().unwrap_or_else(|| git_path_shallow(r));
    // fetch-pack sets '--shallow-file ""' as an indicator that no
    // shallow file should be used. We could just open it and it
    // will likely fail. But let's do an explicit check instead.
    let fp = if path.is_empty() { None } else { crate::wrapper::fopen_read(path) };
    let Some(mut fp) = fp else {
        state.stat.borrow_mut().clear();
        state.is_shallow.set(Some(false));
        return false;
    };
    state.stat.borrow_mut().update(fp.fd());
    state.is_shallow.set(Some(true));

    let mut line = Vec::new();
    while crate::strbuf::getwholeline(&mut line, &mut fp, b'\n') {
        // Upstream reads up to 1023 bytes at a time.
        for part in line.chunks(1023) {
            let Some(oid) = get_oid_hex(part, r.hash_algo()) else { die!("bad shallow line: {}", b(part)) };
            register_shallow(r, &oid);
        }
    }
    fp.close();
    true
}

fn reset_repository_shallow(r: &'static Repository) {
    r.parsed_objects.shallow.is_shallow.set(None);
    r.parsed_objects.shallow.stat.borrow_mut().clear();
    r.parsed_objects.grafts.reset();
}

/// `commit_shallow_file()`: replaces the file that `lock` protects and forgets
/// what was known about shallow commits.
pub fn commit_shallow_file(r: &'static Repository, lock: &mut LockFile) -> bool {
    let res = lock.commit();
    reset_repository_shallow(r);
    // Update in-memory data structures with the new shallow information,
    // including unparsing all commits that now have grafts.
    is_repository_shallow(r);
    res
}

pub fn rollback_shallow_file(r: &'static Repository, lock: &mut LockFile) {
    lock.rollback();
    reset_repository_shallow(r);
}

/// No limit for the depth of [`get_shallow_commits`].
pub const INFINITE_DEPTH: i32 = 0x7fff_ffff;

/// `commit` is where the history of the repository was cut off.
fn is_shallow_commit(commit: CommitRef) -> bool {
    let r = the_repository();
    is_repository_shallow(r)
        && commit.parents().is_none()
        && lookup_commit_graft(r, &commit.object.oid).is_some_and(|graft| graft.parents.is_none())
}

/// What [`walk_depths`] does with a commit of the given depth, which starts at
/// 1: whether to go on with its parents.
type DepthFn<'a> = dyn FnMut(CommitRef, i32) -> bool + 'a;

/// The traversal of `get_shallows_or_depth()`. A commit may be visited again if
/// it is found at a smaller depth.
fn walk_depths(heads: &ObjectArray, visit: &mut DepthFn<'_>) {
    let mut heads = heads.iter();
    let mut stack = Vec::new();
    let mut depths: CommitSlab<Option<i32>> = CommitSlab::new();
    let mut next: Option<CommitRef> = None;
    loop {
        let commit = match next.take() {
            Some(commit) => commit,
            None => match heads.next() {
                Some(head) => {
                    let head = deref_tag(the_repository(), Some(head.item), None);
                    let Some(commit) = head.and_then(|o| o.as_commit()) else { continue };
                    *depths.at(commit) = Some(0);
                    commit
                }
                None => match stack.pop() {
                    Some(commit) => commit,
                    None => return,
                },
            },
        };
        let cur_depth = depths.at(commit).unwrap_or(0) + 1;
        commit.parse_or_die();
        if !visit(commit, cur_depth) {
            continue;
        }
        let mut parents = list_iter(commit.parents()).peekable();
        while let Some(parent) = parents.next() {
            let depth = depths.at(parent);
            if depth.is_some_and(|depth| cur_depth >= depth) {
                continue;
            }
            *depth = Some(cur_depth);
            if parents.peek().is_some() {
                stack.push(parent);
            } else {
                next = Some(parent);
            }
        }
    }
}

/// The smallest depth of one of `shallows`, or 0 if none is found.
pub fn get_shallows_depth(heads: &ObjectArray, shallows: &ObjectArray) -> i32 {
    let mut cur_depth_shallow = 0;
    walk_depths(heads, &mut |commit, cur_depth| {
        if shallows.iter().any(|shallow| shallow.item.oid == commit.object.oid)
            && (cur_depth_shallow == 0 || cur_depth < cur_depth_shallow)
        {
            cur_depth_shallow = cur_depth;
        }
        !is_shallow_commit(commit)
    });
    cur_depth_shallow
}

/// Finds the commits that are the last ones of a history of the given depth, and
/// gives them `shallow_flag`. The commits above get `not_shallow_flag`.
pub fn get_shallow_commits(
    heads: &ObjectArray,
    shallows: Option<&ObjectArray>,
    deepen_relative: bool,
    mut depth: i32,
    shallow_flag: u32,
    not_shallow_flag: u32,
) -> CommitList {
    if let Some(shallows) = shallows.filter(|_| deepen_relative) {
        match get_shallows_depth(heads, shallows) {
            0 => return None,
            cur_shallow_depth => depth = depth.wrapping_add(cur_shallow_depth),
        }
    }
    let result = Cell::new(None);
    walk_depths(heads, &mut |commit, cur_depth| {
        if (depth != INFINITE_DEPTH && cur_depth >= depth) || is_shallow_commit(commit) {
            list_insert(commit, &result);
            commit.object.set_flags(shallow_flag);
            return false;
        }
        commit.object.set_flags(not_shallow_flag);
        true
    });
    result.get()
}

/// Given rev-list arguments, run rev-list. All reachable commits
/// except border ones are marked with not_shallow_flag. Border commits
/// are marked with shallow_flag. The list of border/shallow commits
/// are also returned.
pub fn get_shallow_commits_by_rev_list(argv: Vec<Vec<u8>>, shallow_flag: u32, not_shallow_flag: u32) -> CommitList {
    let r = the_repository();
    let both_flags = shallow_flag | not_shallow_flag;

    // SHALLOW (excluded) and NOT_SHALLOW (included) should not be
    // set at this point. But better be safe than sorry.
    r.parsed_objects.clear_flags(both_flags);

    is_repository_shallow(r); // make sure shallows are read

    let mut revs = RevInfo::new(r, None);
    SAVE_COMMIT_BUFFER.store(false, Relaxed);
    setup_revisions(argv, &mut revs, None);

    if !revs.prepare_walk() {
        die!(raw "revision walk setup failed");
    }
    let mut not_shallow_list = Vec::new();
    traverse_commit_list(&mut revs, &mut not_shallow_list);
    not_shallow_list.reverse();

    if not_shallow_list.is_empty() {
        die!("no commits selected for shallow requests");
    }

    // Mark all reachable commits as NOT_SHALLOW
    for c in &not_shallow_list {
        c.object.set_flags(not_shallow_flag);
    }

    // mark border commits SHALLOW + NOT_SHALLOW.
    // We cannot clear NOT_SHALLOW right now. Imagine border
    // commit A is processed first, then commit B, whose parent is
    // A, later. If NOT_SHALLOW on A is cleared at step 1, B
    // itself is considered border at step 2, which is incorrect.
    let result = Cell::new(None);
    for c in not_shallow_list {
        if c.parse(r) != 0 {
            die!(raw "unable to parse commit {}", c.object.oid);
        }
        if list_iter(c.parents()).any(|parent| !parent.object.has(not_shallow_flag)) {
            c.object.set_flags(shallow_flag);
            list_insert(c, &result);
        }
    }

    // Now we can clean up NOT_SHALLOW on border commits. Having
    // both flags set can confuse the caller.
    for c in list_iter(result.get()) {
        if c.object.has(shallow_flag) && c.object.has(not_shallow_flag) {
            c.object.clear_flags(not_shallow_flag);
        }
    }
    result.get()
}

fn check_shallow_file_for_update(r: &'static Repository) {
    let state = &r.parsed_objects.shallow;
    if state.is_shallow.get().is_none() {
        BUG!("shallow must be initialized by now");
    }
    if !state.stat.borrow().check(git_path_shallow(r)) {
        die!("shallow file has changed since we read it");
    }
}

const SEEN_ONLY: u32 = 1;
const VERBOSE: u32 = 2;
const QUICK: u32 = 4;

/// Returns how many commits were written.
fn write_shallow_commits_1(out: &mut Vec<u8>, use_pack_protocol: bool, extra: Option<&OidArray>, flags: u32) -> usize {
    let r = the_repository();
    let mut count = 0;
    for_each_commit_graft(r, &mut |graft| {
        if graft.parents.is_some() {
            return 0;
        }
        if flags & QUICK != 0 {
            let has_flags = ODB_HAS_OBJECT_RECHECK_PACKED | ODB_HAS_OBJECT_FETCH_PROMISOR;
            if !r.objects().has_object(&graft.oid, has_flags) {
                return 0;
            }
        } else if flags & SEEN_ONLY != 0 && !lookup_commit(r, &graft.oid).is_some_and(|c| c.object.has(SEEN)) {
            if flags & VERBOSE != 0 {
                printf!("Removing {} from .git/shallow\n", graft.oid);
            }
            return 0;
        }
        count += 1;
        if use_pack_protocol {
            packet_buf_write(out, format_args!("shallow {}", graft.oid));
        } else {
            addf!(*out, "{}\n", graft.oid);
        }
        0
    });
    for oid in extra.into_iter().flat_map(|extra| extra.oid.iter()) {
        addf!(*out, "{}\n", oid);
        count += 1;
    }
    count
}

/// Appends the shallow commits, one per line or packet; returns their number.
pub fn write_shallow_commits(out: &mut Vec<u8>, use_pack_protocol: bool, extra: Option<&OidArray>) -> usize {
    write_shallow_commits_1(out, use_pack_protocol, extra, 0)
}

/// Writes the shallow commits to a file that exists until the end of the
/// process, and returns its path. It is empty if there are none, which
/// [`is_repository_shallow`] takes as "no shallow file".
pub fn setup_temporary_shallow(extra: Option<&OidArray>) -> Vec<u8> {
    let mut sb = Vec::new();
    if write_shallow_commits(&mut sb, false, extra) == 0 {
        return Vec::new();
    }
    let mut temp = xmks_tempfile(&repo_git_path(the_repository(), "shallow_XXXXXX"));
    if !write_in_full(temp.fd(), &sb) || !temp.close() {
        die_errno!("failed to write to {}", b(temp.path()));
    }
    let path = temp.path().to_vec();
    std::mem::forget(temp);
    path
}

/// Locks the shallow file and writes a new one; returns the path of the lock
/// file, or an empty one like [`setup_temporary_shallow`].
pub fn setup_alternate_shallow(shallow_lock: &mut LockFile, extra: Option<&OidArray>) -> Vec<u8> {
    let r = the_repository();
    let fd = shallow_lock.hold(r, git_path_shallow(r), LOCK_DIE_ON_ERROR);
    check_shallow_file_for_update(r);
    let mut sb = Vec::new();
    if write_shallow_commits(&mut sb, false, extra) == 0 {
        return Vec::new();
    }
    if !write_in_full(fd, &sb) {
        die_errno!("failed to write to {}", b(shallow_lock.path()));
    }
    shallow_lock.path().to_vec()
}

pub fn advertise_shallow_grafts(fd: i32) {
    let r = the_repository();
    if !is_repository_shallow(r) {
        return;
    }
    for_each_commit_graft(r, &mut |graft| {
        if graft.parents.is_none() {
            packet_write_fmt(fd, format_args!("shallow {}\n", graft.oid));
        }
        0
    });
}

pub const PRUNE_SHOW_ONLY: u32 = 1;
pub const PRUNE_QUICK: u32 = 2;

/// mark_reachable_objects() should have been run prior to this and all
/// reachable commits marked as "SEEN", except when quick_prune is non-zero,
/// in which case lines are excised from the shallow file if they refer to
/// commits that do not exist (any longer).
pub fn prune_shallow(options: u32) {
    let r = the_repository();
    let mut sb = Vec::new();
    let mut flags = SEEN_ONLY;
    if options & PRUNE_QUICK != 0 {
        flags |= QUICK;
    }
    if options & PRUNE_SHOW_ONLY != 0 {
        write_shallow_commits_1(&mut sb, false, None, flags | VERBOSE);
        return;
    }
    let mut shallow_lock = LockFile::default();
    let fd = shallow_lock.hold(r, git_path_shallow(r), LOCK_DIE_ON_ERROR);
    check_shallow_file_for_update(r);
    if write_shallow_commits_1(&mut sb, false, None, flags) != 0 {
        if !write_in_full(fd, &sb) {
            die_errno!("failed to write to {}", b(shallow_lock.path()));
        }
        commit_shallow_file(r, &mut shallow_lock);
    } else {
        unlink(git_path_shallow(r));
        rollback_shallow_file(r, &mut shallow_lock);
    }
}

/// `struct shallow_info`: the shallow commits of the other side of a transfer.
#[derive(Default)]
pub struct ShallowInfo {
    pub shallow: Option<OidArray>,
    /// Indices of those in `shallow` that exist here, and that do not.
    pub ours: Vec<usize>,
    pub theirs: Vec<usize>,
    /// The new values of references; to be set before
    /// [`assign_shallow_commits_to_refs`].
    pub refs: OidArray,

    // for receive-pack
    pub used_shallow: Vec<Option<Vec<u32>>>,
    pub need_reachability_test: Vec<bool>,
    pub reachable: Vec<bool>,
    pub shallow_ref: Vec<i32>,
    commits: Vec<CommitRef>,
}

fn has_object(oid: &ObjectId) -> bool {
    the_repository().objects().has_object(oid, ODB_HAS_OBJECT_RECHECK_PACKED | ODB_HAS_OBJECT_FETCH_PROMISOR)
}

impl ShallowInfo {
    /// `prepare_shallow_info()`:
    ///
    /// Step 1, split sender shallow commits into "ours" and "theirs"
    /// Step 2, clean "ours" based on .git/shallow
    pub fn new(shallow: Option<OidArray>) -> ShallowInfo {
        trace_printf_key!(&TRACE_SHALLOW, "shallow: prepare_shallow_info");
        let mut info = ShallowInfo { shallow, ..Default::default() };
        for (i, oid) in info.shallow.iter().flat_map(|sa| sa.oid.iter()).enumerate() {
            if !has_object(oid) {
                info.theirs.push(i);
            } else if lookup_commit_graft(the_repository(), oid).is_none_or(|graft| graft.parents.is_some()) {
                info.ours.push(i);
            }
        }
        info
    }

    fn oid(&self, i: usize) -> &ObjectId {
        &self.shallow.as_ref().unwrap_or_else(|| BUG!("no shallow commits")).oid[i]
    }

    /// `lookup_commit()`, which is an object that was found to be one before.
    fn commit(&self, i: usize) -> CommitRef {
        let oid = self.oid(i);
        lookup_commit(the_repository(), oid).unwrap_or_else(|| die!("shallow object {} is not a commit", oid))
    }
}

/// Step 4, remove non-existent ones in "theirs" after getting the pack
pub fn remove_nonexistent_theirs_shallow(info: &mut ShallowInfo) {
    trace_printf_key!(&TRACE_SHALLOW, "shallow: remove_nonexistent_theirs_shallow");
    let mut theirs = std::mem::take(&mut info.theirs);
    theirs.retain(|&i| has_object(info.oid(i)));
    info.theirs = theirs;
}

/// Sets of indices of references. Commits share those that are equal because of
/// how they were found.
type RefBitmap = CommitSlab<Option<Rc<[u32]>>>;

fn clear_commit_flags(flags: u32) {
    the_repository().parsed_objects.clear_commit_marks(flags);
}

/// Given a commit SHA-1, walk down to parents until either SEEN,
/// UNINTERESTING or BOTTOM is hit. Set the id-th bit in ref_bitmap for
/// all walked commits.
fn paint_down(ref_bitmap: &mut RefBitmap, nr_bits: usize, oid: &ObjectId, id: usize) {
    let r = the_repository();
    let Some(c) = lookup_commit_reference_gently(r, oid, true) else { return };
    let mut bitmap = vec![0u32; nr_bits.div_ceil(32)];
    bitmap[id / 32] |= 1 << (id % 32);
    let bitmap: Rc<[u32]> = bitmap.into();
    let head = Cell::new(None);
    list_insert(c, &head);
    while let Some(c) = pop_commit(&head) {
        // XXX check "UNINTERESTING" from pack bitmaps if available
        if c.object.has(SEEN | UNINTERESTING) {
            continue;
        }
        c.object.set_flags(SEEN);

        let refs = ref_bitmap.at(c);
        match refs {
            None => *refs = Some(bitmap.clone()),
            Some(old) if old[id / 32] & bitmap[id / 32] == 0 => {
                *refs = Some(old.iter().zip(&*bitmap).map(|(a, b)| a | b).collect());
            }
            Some(_) => {}
        }

        if c.object.has(BOTTOM) {
            continue;
        }
        if c.parse(r) != 0 {
            die!(raw "unable to parse commit {}", c.object.oid);
        }
        for p in list_iter(c.parents()).filter(|p| !p.object.has(SEEN)) {
            list_insert(p, &head);
        }
    }
    clear_commit_flags(SEEN);
}

/// `mark_parents_uninteresting(NULL, commit)` of revision.c
fn mark_parents_uninteresting(commit: CommitRef) {
    let mut pending: Vec<CommitRef> = list_iter(commit.parents()).collect();
    while let Some(commit) = pending.pop() {
        if !commit.object.has(UNINTERESTING) {
            commit.object.set_flags(UNINTERESTING);
            // Normally we haven't parsed the parent yet, so it has none.
            pending.extend(list_iter(commit.parents()));
        }
    }
}

/// Calls `f` for the commits that `HEAD` and all references point to.
fn for_each_ref_commit(f: &mut dyn FnMut(CommitRef)) {
    let r = the_repository();
    let mut each = |ref_: &Reference<'_>| {
        if let Some(commit) = lookup_commit_reference_gently(r, &ref_.oid, true) {
            f(commit);
        }
        0
    };
    get_main_ref_store(r).head_ref(&mut each);
    get_main_ref_store(r).for_each_ref(&mut each);
}

/// Step 6(+7), associate shallow commits with new refs
///
/// `info.refs` must be initialized before calling this function.
///
/// If used is not `None`, it's an array of as many
/// bitmaps as there are shallow commits. The n-th bit set in the m-th bitmap if
/// ref[n] needs the m-th shallow commit from `info.shallow`.
///
/// If used is `None`, "ours" and "theirs" are updated. And if ref_status
/// is given it's an array of as many numbers as there are refs. `ref_status[i]`
/// is not 0 if the ref needs some shallow commits from either `info.ours` or
/// `info.theirs`.
pub fn assign_shallow_commits_to_refs(
    info: &mut ShallowInfo,
    used: Option<&mut [Option<Vec<u32>>]>,
    ref_status: Option<&mut [i32]>,
) {
    trace_printf_key!(&TRACE_SHALLOW, "shallow: assign_shallow_commits_to_refs");
    let shallow: Vec<usize> = info.ours.iter().chain(&info.theirs).copied().collect();

    // Prepare the commit graph to track what refs can reach what
    // (new) shallow commits.
    clear_commit_flags(UNINTERESTING | BOTTOM | SEEN);

    // "--not --all" to cut short the traversal if new refs
    // connect to old refs. If not (e.g. force ref updates) it'll
    // have to go down to the current shallow commits.
    for_each_ref_commit(&mut |commit| {
        commit.object.set_flags(UNINTERESTING);
        mark_parents_uninteresting(commit);
    });

    // Mark potential bottoms so we won't go out of bound
    for &i in &shallow {
        info.commit(i).object.set_flags(BOTTOM);
    }

    let mut ref_bitmap = RefBitmap::new();
    for (i, oid) in info.refs.oid.iter().enumerate() {
        paint_down(&mut ref_bitmap, info.refs.len(), oid, i);
    }

    let Some(used) = used else {
        post_assign_shallow(info, &mut ref_bitmap, ref_status);
        return;
    };
    used.fill(None);
    // unreachable shallow commits are not removed from
    // "ours" and "theirs". The user is supposed to run
    // step 7 on every ref separately and not trust "ours"
    // and "theirs" any more.
    for &i in &shallow {
        used[i] = ref_bitmap.at(info.commit(i)).as_ref().map(|map| map.to_vec());
    }
}

/// Step 7, reachability test on "ours" at commit level
fn post_assign_shallow(info: &mut ShallowInfo, ref_bitmap: &mut RefBitmap, mut ref_status: Option<&mut [i32]>) {
    trace_printf_key!(&TRACE_SHALLOW, "shallow: post_assign_shallow");
    if let Some(ref_status) = &mut ref_status {
        ref_status.fill(0);
    }
    let mut update_refstatus = |bitmap: &[u32]| {
        for (i, status) in ref_status.iter_mut().flat_map(|s| s.iter_mut()).enumerate() {
            *status += i32::from(bitmap[i / 32] & 1 << (i % 32) != 0);
        }
    };

    // Remove unreachable shallow commits from "theirs"
    let mut theirs = std::mem::take(&mut info.theirs);
    theirs.retain(|&i| {
        let bitmap = ref_bitmap.at(info.commit(i)).clone().filter(|bitmap| bitmap.iter().any(|&word| word != 0));
        bitmap.inspect(|bitmap| update_refstatus(bitmap)).is_some()
    });
    info.theirs = theirs;

    let mut commits = Vec::new();
    for_each_ref_commit(&mut |commit| commits.push(commit));

    // Remove unreachable shallow commits from "ours"
    let mut ours = std::mem::take(&mut info.ours);
    ours.retain(|&i| {
        let c = info.commit(i);
        let bitmap = ref_bitmap.at(c).clone().filter(|bitmap| bitmap.iter().any(|&word| word != 0));
        let Some(bitmap) = bitmap else { return false };
        // Step 7, reachability test at commit level
        if is_reachable(c, &commits) {
            return false;
        }
        update_refstatus(&bitmap);
        true
    });
    info.ours = ours;
}

fn is_reachable(commit: CommitRef, commits: &[CommitRef]) -> bool {
    repo_in_merge_bases_many(the_repository(), commit, commits, true).unwrap_or_else(|| crate::stdio::exit(128))
}

/// (Delayed) step 7, reachability test at commit level
pub fn delayed_reachability_test(si: &mut ShallowInfo, c: usize) -> bool {
    if si.need_reachability_test[c] {
        let commit = si.commit(c);
        if si.commits.is_empty() {
            let commits = &mut si.commits;
            for_each_ref_commit(&mut |commit| commits.push(commit));
        }
        si.reachable[c] = is_reachable(commit, &si.commits);
        si.need_reachability_test[c] = false;
    }
    si.reachable[c]
}
