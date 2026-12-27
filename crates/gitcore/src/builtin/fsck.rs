//! `git fsck`. Ported from builtin/fsck.c.

use crate::alloc::ObjectRef;
use crate::cache_tree::CacheTree;
use crate::commit::SAVE_COMMIT_BUFFER;
use crate::config::repo_config;
use crate::date::time_now;
use crate::fsck::{
    FsckMsgId, FsckMsgType, FsckOptions, FsckOptionsType, FsckReport, fsck_finish, fsck_object, fsck_walk,
    git_fsck_config,
};
use crate::gettext::Translated;
use crate::hash::ObjectId;
use crate::object::{ObjectType, S_IFMT, S_IFREG, s_isgitlink};
use crate::object_name::repo_get_oid;
use crate::odb::{self, ForEachObjectOptions, ODB_FSCK_FULL, ODB_FSCK_PROGRESS, ODB_FSCK_VERBOSE};
use crate::packfile::{has_object_pack, is_promisor_object};
use crate::pager::isatty;
use crate::parse_options::*;
use crate::path::{repo_git_path, safe_create_leading_directories, worktree_git_path};
use crate::progress::{start_delayed_progress, start_progress};
use crate::read_cache::{IndexState, VERIFY_CE_ORDER, VERIFY_INDEX_CHECKSUM};
use crate::refs::{
    REFS_FOR_EACH_INCLUDE_BROKEN, RefsForEachRefOptions, get_main_ref_store, get_worktree_ref_store, is_branch,
};
use crate::replace_object::disable_replace_refs;
use crate::repository::{Repository, the_repository};
use crate::run_command::{ChildProcess, run_command};
use crate::usage::b;
use crate::worktree::{Worktree, get_worktrees, worktree_ref};
use crate::wrapper::xfopen_write;
use std::cell::Cell;
use std::sync::atomic::Ordering::Relaxed;

const REACHABLE: u32 = 0x0001;
const SEEN: u32 = 0x0002;
const HAS_OBJ: u32 = 0x0004;
/// This flag is set if something points to this object.
const USED: u32 = 0x0008;

const ERROR_OBJECT: i32 = 0o1;
const ERROR_REACHABLE: i32 = 0o2;
const ERROR_REFS: i32 = 0o10;

const USAGE: &[&str] = &["git fsck [--tags] [--root] [--unreachable] [--cache] [--no-reflogs]
         [--[no-]full] [--strict] [--verbose] [--lost-found]
         [--[no-]dangling] [--[no-]progress] [--connectivity-only]
         [--[no-]name-objects] [--[no-]references] [<object>...]"];

/// The static variables of upstream but for `fsck_walk_options`, which
/// [`fsck_walk`] borrows together with this.
struct Fsck {
    repo: &'static Repository,
    show_root: bool,
    show_tags: bool,
    show_unreachable: bool,
    include_reflogs: bool,
    connectivity_only: bool,
    check_strict: bool,
    errors_found: i32,
    write_lost_and_found: bool,
    verbose: bool,
    show_progress: bool,
    show_dangling: bool,
    now: u64,
    default_refs: usize,
    pending: Vec<ObjectRef>,
}

type Snapshot = Vec<(Vec<u8>, ObjectId)>;

fn printable_type(repo: &'static Repository, oid: &ObjectId, type_: ObjectType) -> Translated {
    let type_ = if type_ == ObjectType::None { repo.objects().object_type(oid) } else { Some(type_) };
    type_.map_or_else(|| tr!("unknown"), |type_| Translated(type_.name().into()))
}

/// The names of `fsck_walk_options` are only given after all objects were
/// checked, so that they do not show up here.
fn fsck_objects_error_func(
    o: &FsckOptions,
    report: &FsckReport<'_>,
    msg_type: FsckMsgType,
    _msg_id: FsckMsgId,
    message: &[u8],
) -> i32 {
    let &FsckReport::Object { oid: Some(oid), type_ } = report else { BUG!("not a report about a named object") };
    let type_ = printable_type(o.repo, oid, type_);
    match msg_type {
        FsckMsgType::Warn => {
            eprintf_ln!(_("warning in {} {}: {}"), type_, oid, b(message));
            0
        }
        FsckMsgType::Error => {
            eprintf_ln!(_("error in {} {}: {}"), type_, oid, b(message));
            1
        }
        _ => BUG!("{:?} (FSCK_IGNORE?) should never trigger this callback", msg_type),
    }
}

fn mark_used(obj: Option<ObjectRef>) -> i32 {
    let Some(obj) = obj else { return 1 };
    obj.set_flags(USED);
    0
}

impl Fsck {
    fn objerror(&mut self, obj: ObjectRef, err: Translated, walk_options: &FsckOptions) -> i32 {
        self.errors_found |= ERROR_OBJECT;
        let type_ = printable_type(self.repo, &obj.oid, obj.type_());
        eprintf_ln!(_("error in {} {}: {}"), type_, b(&walk_options.describe_object(&obj.oid)), err);
        -1
    }

    /// `parent` is only absent if [`mark_object_reachable`] calls us.
    ///
    /// [`mark_object_reachable`]: Fsck::mark_object_reachable
    fn mark_object(
        &mut self,
        obj: Option<ObjectRef>,
        type_: ObjectType,
        parent: Option<ObjectRef>,
        options: &FsckOptions,
    ) -> i32 {
        let repo = self.repo;
        let type_of = |obj: ObjectRef| printable_type(repo, &obj.oid, obj.type_());
        let Some(obj) = obj else {
            let parent = parent.unwrap_or_else(|| BUG!("no object to mark"));
            printf!(
                "{}\n",
                tr!("broken link from {:>7} {}", type_of(parent), b(&options.describe_object(&parent.oid)))
            );
            let unknown = tr!("unknown");
            let type_ = if type_ == ObjectType::Any { &unknown.0 } else { type_.name().as_bytes() };
            printf!("{}\n", tr!("broken link from {:>7} {}", b(type_), unknown));
            self.errors_found |= ERROR_REACHABLE;
            return 1;
        };
        if type_ != ObjectType::Any
            && obj.type_() != type_
            && let Some(parent) = parent
        {
            self.objerror(parent, tr!("wrong object type in link"), options);
        }
        if obj.has(REACHABLE) {
            return 0;
        }
        obj.set_flags(REACHABLE);
        if is_promisor_object(repo, &obj.oid) {
            // Further recursion does not need to be performed on this
            // object since it is a promisor object (so it does not need to
            // be added to "pending").
            return 0;
        }
        if !obj.has(HAS_OBJ) {
            if let Some(parent) = parent
                && !repo.objects().has_object(&obj.oid, odb::ODB_HAS_OBJECT_RECHECK_PACKED)
            {
                let text = tr!(
                    "broken link from {:>7} {}\n              to {:>7} {}",
                    type_of(parent),
                    b(&options.describe_object(&parent.oid)),
                    type_of(obj),
                    b(&options.describe_object(&obj.oid))
                );
                printf!("{}\n", text);
                self.errors_found |= ERROR_REACHABLE;
            }
            return 1;
        }
        self.pending.push(obj);
        0
    }

    fn mark_object_reachable(&mut self, obj: ObjectRef, walk_options: &FsckOptions) {
        self.mark_object(Some(obj), ObjectType::Any, None, walk_options);
    }

    fn traverse_one_object(&mut self, obj: ObjectRef, walk_options: &mut FsckOptions) {
        fsck_walk(Some(obj), walk_options, &mut |child, type_, options| {
            self.mark_object(child, type_, Some(obj), options)
        });
        if let Some(tree) = obj.as_tree() {
            tree.free_buffer();
        }
    }

    fn traverse_reachable(&mut self, walk_options: &mut FsckOptions) {
        let mut progress =
            self.show_progress.then(|| start_delayed_progress(self.repo, tr!("Checking connectivity"), 0));
        let mut nr = 0;
        while let Some(obj) = self.pending.pop() {
            self.traverse_one_object(obj, walk_options);
            nr += 1;
            if let Some(progress) = &mut progress {
                progress.display(nr);
            }
        }
        if let Some(progress) = progress {
            progress.stop();
        }
    }

    fn mark_unreachable_referents(&self, oid: &ObjectId) -> i32 {
        let Some(obj) = self.repo.lookup_object(oid).filter(|obj| obj.has(HAS_OBJ)) else {
            return 0; // not part of our original set
        };
        if obj.has(REACHABLE) {
            return 0; // reachable objects already traversed
        }
        // Avoid passing OBJ_NONE to fsck_walk, which will parse the object
        // (and we want to avoid parsing blobs).
        if obj.type_() == ObjectType::None
            && let Some(type_) = self.repo.objects().object_type(&obj.oid)
        {
            obj.as_type(type_, false);
        }
        let mut options = FsckOptions::new(self.repo, FsckOptionsType::Default);
        fsck_walk(Some(obj), &mut options, &mut |child, _, _| mark_used(child));
        if let Some(tree) = obj.as_tree() {
            tree.free_buffer();
        }
        0
    }

    fn check_reachable_object(&mut self, obj: ObjectRef, walk_options: &FsckOptions) {
        // We obviously want the object to be parsed,
        // except if it was in a pack-file and we didn't
        // do a full fsck
        if obj.has(HAS_OBJ) || is_promisor_object(self.repo, &obj.oid) || has_object_pack(self.repo, &obj.oid) {
            return;
        }
        let type_ = printable_type(self.repo, &obj.oid, obj.type_());
        printf!("{}\n", tr!("missing {} {}", type_, b(&walk_options.describe_object(&obj.oid))));
        self.errors_found |= ERROR_REACHABLE;
    }

    fn check_unreachable_object(&self, obj: ObjectRef, walk_options: &FsckOptions) {
        // Missing unreachable object? Ignore it. It's not like
        // we miss it (since it can't be reached), nor do we want
        // to complain about it being unreachable (since it does
        // not exist).
        if !obj.has(HAS_OBJ) {
            return;
        }
        let repo = self.repo;
        let type_ = printable_type(repo, &obj.oid, obj.type_());
        // Unreachable object that exists? Show it if asked to,
        // since this is something that is prunable.
        if self.show_unreachable {
            printf!("{}\n", tr!("unreachable {} {}", type_, b(&walk_options.describe_object(&obj.oid))));
            return;
        }
        // "!USED" means that nothing at all points to it, including
        // other unreachable objects. In other words, it's the "tip"
        // of some set of unreachable objects, usually a commit that
        // got dropped.
        //
        // Such starting points are more interesting than some random
        // set of unreachable objects, so we show them even if the user
        // hasn't asked for _all_ unreachable objects. If you have
        // deleted a branch by mistake, this is a prime candidate to
        // start looking at, for example.
        if obj.has(USED) {
            return;
        }
        if self.show_dangling {
            printf!("{}\n", tr!("dangling {} {}", type_, b(&walk_options.describe_object(&obj.oid))));
        }
        if !self.write_lost_and_found {
            return;
        }
        let describe = walk_options.describe_object(&obj.oid);
        let dir = if obj.type_() == ObjectType::Commit { "commit" } else { "other" };
        let filename = repo_git_path(repo, xstrfmt!("lost-found/{}/{}", dir, b(&describe)));
        if safe_create_leading_directories(Some(repo), &filename).is_err() {
            error!("could not create lost-found");
            return;
        }
        let mut f = xfopen_write(&filename, false);
        if obj.type_() != ObjectType::Blob {
            f.printf(format_args!("{}\n", b(&describe)));
        } else if repo.objects().stream_blob_to_fd(f.fd(), &obj.oid, None, true) != 0 {
            die_errno!("could not write '{}'", b(&filename));
        }
        if !f.close() {
            die_errno!("could not finish '{}'", b(&filename));
        }
    }

    fn check_connectivity(&mut self, walk_options: &mut FsckOptions) {
        let repo = self.repo;
        // Traverse the pending reachable objects
        self.traverse_reachable(walk_options);

        // With --connectivity-only, we won't have actually opened and marked
        // unreachable objects with USED. Do that now to make --dangling, etc
        // accurate.
        if self.connectivity_only && (self.show_dangling || self.write_lost_and_found) {
            // Even though we already have a "struct object" for each of
            // these in memory, we must not iterate over the internal
            // object hash as we do below. Our loop would potentially
            // resize the hash, making our iteration invalid.
            //
            // Instead, we'll just go back to the source list of objects,
            // and ignore any that weren't present in our earlier
            // traversal.
            repo.objects().for_each_object(None, &ForEachObjectOptions::default(), &mut |oid, _| {
                self.mark_unreachable_referents(oid)
            });
        }

        // Look up all the requirements, warn about missing objects..
        let max = repo.parsed_objects.max_index();
        if self.verbose {
            let line = trn!(max as u64, "Checking connectivity ({} object)", "Checking connectivity ({} objects)", max);
            eprintf!("{}\n", line);
        }
        for i in 0..max {
            let Some(obj) = repo.parsed_objects.indexed(i) else { continue };
            if self.verbose {
                eprintf!("{}\n", tr!("Checking {}", b(&walk_options.describe_object(&obj.oid))));
            }
            if obj.has(REACHABLE) {
                self.check_reachable_object(obj, walk_options);
            } else {
                self.check_unreachable_object(obj, walk_options);
            }
        }
    }

    fn fsck_obj_buffer(
        &mut self,
        oid: &ObjectId,
        type_: ObjectType,
        buffer: Option<&[u8]>,
        obj_options: &mut FsckOptions,
        walk_options: &FsckOptions,
    ) -> i32 {
        let repo = self.repo;
        // The buffer may be absent for a blob; parsing one does not look at it.
        let contents = if type_ == ObjectType::Blob { Vec::new() } else { buffer.unwrap_or_default().to_vec() };
        let Some(obj) = repo.parse_object_buffer(oid, type_, contents) else {
            self.errors_found |= ERROR_OBJECT;
            return error!("{}: object corrupt or missing", oid);
        };
        obj.clear_flags(REACHABLE);
        obj.set_flags(HAS_OBJ | SEEN);
        if self.verbose {
            eprintf!("{}\n", tr!("Checking {} {}", printable_type(repo, &obj.oid, obj.type_()), obj.oid));
        }
        if fsck_walk(Some(obj), obj_options, &mut |child, _, _| mark_used(child)) != 0 {
            self.objerror(obj, tr!("broken links"), walk_options);
        }
        let err = fsck_object(obj, buffer, obj_options);
        if err == 0 {
            if self.show_root && obj.as_commit().is_some_and(|commit| commit.parents().is_none()) {
                printf!("{}\n", tr!("root {}", obj.oid));
            }
            if self.show_tags
                && let Some(tag) = obj.as_tag()
                && let Some(tagged) = tag.tagged()
            {
                let type_ = printable_type(repo, &tagged.oid, tagged.type_());
                printf!(
                    "{}\n",
                    tr!("tagged {} {} ({}) in {}", type_, tagged.oid, b(tag.tag().unwrap_or_default()), obj.oid)
                );
            }
        }
        if let Some(tree) = obj.as_tree() {
            tree.free_buffer();
        }
        err
    }

    fn fsck_handle_reflog_oid(
        &mut self,
        refname: &[u8],
        oid: &ObjectId,
        timestamp: u64,
        walk_options: &mut FsckOptions,
    ) {
        if oid.is_null() {
            return;
        }
        if let Some(obj) = self.repo.lookup_object(oid).filter(|obj| obj.has(HAS_OBJ)) {
            if timestamp != 0 {
                walk_options.put_object_name(oid, || xstrfmt!("{}@{{{}}}", b(refname), timestamp));
            }
            obj.set_flags(USED);
            self.mark_object_reachable(obj, walk_options);
        } else if !is_promisor_object(self.repo, oid) {
            error!("{}: invalid reflog entry {}", b(refname), oid);
            self.errors_found |= ERROR_REACHABLE;
        }
    }

    fn fsck_handle_reflog(&mut self, wt: &Worktree, logname: &[u8], walk_options: &mut FsckOptions) {
        let refname = worktree_ref(Some(wt), logname);
        get_main_ref_store(self.repo).for_each_reflog_ent(&refname, &mut |ent| {
            if self.now != 0 && ent.timestamp > self.now {
                return 0;
            }
            if self.verbose {
                eprintf!("{}\n", tr!("Checking reflog {}->{}", ent.old_oid, ent.new_oid));
            }
            self.fsck_handle_reflog_oid(ent.refname, &ent.old_oid, 0, walk_options);
            self.fsck_handle_reflog_oid(ent.refname, &ent.new_oid, ent.timestamp, walk_options);
            0
        });
    }

    fn snapshot_ref(&mut self, name: &[u8], oid: &ObjectId, snap: &mut Snapshot) {
        let Some(obj) = self.repo.parse_object(oid) else {
            if is_promisor_object(self.repo, oid) {
                // Increment default_refs anyway, because this is a valid ref.
                self.default_refs += 1;
                return;
            }
            error!("{}: invalid sha1 pointer {}", b(name), oid);
            self.errors_found |= ERROR_REACHABLE;
            // We'll continue with the rest despite the error..
            return;
        };
        if obj.type_() != ObjectType::Commit && is_branch(name) {
            error!("{}: not a commit", b(name));
            self.errors_found |= ERROR_REFS;
        }
        self.default_refs += 1;
        snap.push((name.to_vec(), *oid));
    }

    fn snapshot_refs(&mut self, args: &[Vec<u8>]) -> Snapshot {
        let repo = self.repo;
        let mut snap = Snapshot::new();
        for arg in args {
            if let Some(oid) = repo_get_oid(repo, arg) {
                self.snapshot_ref(arg, &oid, &mut snap);
                continue;
            }
            error!("invalid parameter: expected sha1, got '{}'", b(arg));
            self.errors_found |= ERROR_OBJECT;
        }
        if !args.is_empty() {
            self.include_reflogs = false;
            return snap;
        }

        let opts = RefsForEachRefOptions { flags: REFS_FOR_EACH_INCLUDE_BROKEN, ..Default::default() };
        get_main_ref_store(repo).for_each_ref_ext(&opts, &mut |ref_| {
            self.snapshot_ref(ref_.name, &ref_.oid, &mut snap);
            0
        });
        for wt in &get_worktrees(repo) {
            let refname = worktree_ref(Some(wt), b"HEAD");
            if let Ok(head) = get_main_ref_store(repo).resolve_ref_unsafe(&refname, 0)
                && !head.oid.is_null()
            {
                self.snapshot_ref(&refname, &head.oid, &mut snap);
            }
        }
        // Ignore reflogs newer than now
        self.now = time_now() as u64;
        snap
    }

    fn process_refs(&mut self, snap: &Snapshot, walk_options: &mut FsckOptions) {
        for (name, oid) in snap {
            let obj = self.repo.parse_object_or_die(oid, Some(name));
            obj.set_flags(USED);
            walk_options.put_object_name(oid, || name.clone());
            self.mark_object_reachable(obj, walk_options);
        }
        if self.include_reflogs {
            for wt in &get_worktrees(self.repo) {
                get_worktree_ref_store(wt).for_each_reflog(&mut |logname| {
                    self.fsck_handle_reflog(wt, logname, walk_options);
                    0
                });
            }
        }
        // Not having any default heads isn't really fatal, but
        // it does mean that "--unreachable" no longer makes any
        // sense (since in this case everything will obviously
        // be unreachable by definition.
        //
        // Showing dangling objects is valid, though (as those
        // dangling objects are likely lost heads).
        //
        // So we just print a warning about it, and clear the
        // "show_unreachable" flag.
        if self.default_refs == 0 {
            eprintf!("{}\n", tr!("notice: No default references"));
            self.show_unreachable = false;
        }
    }

    fn fsck_cache_tree(&mut self, it: &CacheTree, index_path: &[u8], walk_options: &mut FsckOptions) {
        if self.verbose {
            eprintf!("{}\n", tr!("Checking cache tree of {}", b(index_path)));
        }
        if it.entry_count >= 0 {
            let Some(obj) = self.repo.parse_object(&it.oid) else {
                error!("{}: invalid sha1 pointer in cache-tree of {}", it.oid, b(index_path));
                self.errors_found |= ERROR_REFS;
                return;
            };
            obj.set_flags(USED);
            walk_options.put_object_name(&it.oid, || b":".to_vec());
            self.mark_object_reachable(obj, walk_options);
            if obj.type_() != ObjectType::Tree {
                self.objerror(obj, tr!("non-tree in cache-tree"), walk_options);
            }
        }
        for down in &it.down {
            self.fsck_cache_tree(&down.cache_tree, index_path, walk_options);
        }
    }

    fn fsck_resolve_undo(&mut self, istate: &IndexState, index_path: &[u8], walk_options: &mut FsckOptions) {
        let resolve_undo = istate.resolve_undo.borrow();
        for item in resolve_undo.iter().flat_map(|list| list.iter()) {
            let Some(ru) = &item.util else { continue };
            for i in 0..3 {
                if ru.mode[i] & S_IFMT != S_IFREG {
                    continue;
                }
                let Some(obj) = self.repo.parse_object(&ru.oid[i]) else {
                    error!("{}: invalid sha1 pointer in resolve-undo of {}", ru.oid[i], b(index_path));
                    self.errors_found |= ERROR_REFS;
                    continue;
                };
                obj.set_flags(USED);
                walk_options.put_object_name(&ru.oid[i], || xstrfmt!(":({}):{}", i, b(&item.string)));
                self.mark_object_reachable(obj, walk_options);
            }
        }
    }

    fn fsck_index(
        &mut self,
        istate: &IndexState,
        index_path: &[u8],
        is_current_worktree: bool,
        walk_options: &mut FsckOptions,
    ) {
        // TODO: audit for interaction with sparse-index.
        istate.ensure_full_index();
        for ce in istate.entries().iter() {
            if s_isgitlink(ce.mode()) {
                continue;
            }
            let Some(blob) = crate::blob::lookup_blob(self.repo, &ce.oid()) else { continue };
            let obj = blob.obj();
            obj.set_flags(USED);
            let index = if is_current_worktree { &b""[..] } else { index_path };
            walk_options.put_object_name(&obj.oid, || xstrfmt!("{}:{}", b(index), b(ce.name())));
            self.mark_object_reachable(obj, walk_options);
        }
        if let Some(cache_tree) = &*istate.cache_tree.borrow() {
            self.fsck_cache_tree(cache_tree, index_path, walk_options);
        }
        self.fsck_resolve_undo(istate, index_path, walk_options);
    }

    fn fsck_refs(&mut self) {
        let mut progress = self.show_progress.then(|| start_progress(self.repo, tr!("Checking ref database"), 1));
        if self.verbose {
            eprintf_ln!(_("Checking ref database"));
        }
        let mut refs_verify = ChildProcess::new();
        refs_verify.git_cmd = true;
        refs_verify.args = vec![b"refs".to_vec(), b"verify".to_vec()];
        if self.verbose {
            refs_verify.args.push(b"--verbose".to_vec());
        }
        if self.check_strict {
            refs_verify.args.push(b"--strict".to_vec());
        }
        if run_command(&mut refs_verify) != 0 {
            self.errors_found |= ERROR_REFS;
        }
        if let Some(progress) = &mut progress {
            progress.display(1);
        }
        if let Some(progress) = progress {
            progress.stop();
        }
    }
}

pub fn cmd_fsck(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: Option<&'static Repository>) -> i32 {
    let repo = repo.unwrap_or_else(the_repository);
    let flag = |value| Cell::new(value);
    let (verbose, show_unreachable, show_dangling) = (flag(false), flag(false), flag(true));
    let (show_tags, show_root, keep_cache_objects) = (flag(false), flag(false), flag(false));
    let (include_reflogs, connectivity_only, check_strict) = (flag(true), flag(false), flag(false));
    let (write_lost_and_found, name_objects, check_references) = (flag(false), flag(false), flag(true));
    let show_progress = Cell::new(-1);
    let odb_flags = Cell::new(ODB_FSCK_FULL);
    let options = [
        opt_verbose(&verbose, "be verbose"),
        opt_bool(0, "unreachable", &show_unreachable, "show unreachable objects"),
        opt_bool(0, "dangling", &show_dangling, "show dangling objects"),
        opt_bool(0, "tags", &show_tags, "report tags"),
        opt_bool(0, "root", &show_root, "report root nodes"),
        opt_bool(0, "cache", &keep_cache_objects, "make index objects head nodes"),
        opt_bool(0, "reflogs", &include_reflogs, "make reflogs head nodes (default)"),
        opt_bit(0, "full", &odb_flags, "also consider packs and alternate objects", ODB_FSCK_FULL),
        opt_bool(0, "connectivity-only", &connectivity_only, "check only connectivity"),
        opt_bool(0, "strict", &check_strict, "enable more strict checking"),
        opt_bool(0, "lost-found", &write_lost_and_found, "write dangling objects in .git/lost-found"),
        opt_bool(0, "progress", &show_progress, "show progress"),
        opt_bool(0, "name-objects", &name_objects, "show verbose names for reachable objects"),
        opt_bool(0, "references", &check_references, "check reference database consistency"),
    ];

    disable_replace_refs();
    SAVE_COMMIT_BUFFER.store(false, Relaxed);
    let argc = parse_options(&mut args, prefix, &options, USAGE, 0);

    // fsck knows how to handle missing promisor objects
    repo.fetch_if_missing.set(false);

    let mut walk_options = FsckOptions::new(repo, FsckOptionsType::Default);
    let mut obj_options = FsckOptions::new(repo, FsckOptionsType::Default);
    obj_options.error_func = fsck_objects_error_func;
    obj_options.strict = check_strict.get();

    if show_progress.get() == -1 {
        show_progress.set(i32::from(isatty(2)));
    }
    let mut flags = odb_flags.get();
    if verbose.get() {
        show_progress.set(0);
        flags |= ODB_FSCK_VERBOSE;
    }
    if show_progress.get() != 0 {
        flags |= ODB_FSCK_PROGRESS;
    }
    if write_lost_and_found.get() {
        flags |= ODB_FSCK_FULL;
        include_reflogs.set(false);
    }
    if name_objects.get() {
        walk_options.enable_object_names();
    }

    let mut fsck = Fsck {
        repo,
        show_root: show_root.get(),
        show_tags: show_tags.get(),
        show_unreachable: show_unreachable.get(),
        include_reflogs: include_reflogs.get(),
        connectivity_only: connectivity_only.get(),
        check_strict: check_strict.get(),
        errors_found: 0,
        write_lost_and_found: write_lost_and_found.get(),
        verbose: verbose.get(),
        show_progress: show_progress.get() != 0,
        show_dangling: show_dangling.get(),
        now: 0,
        default_refs: 0,
        pending: Vec::new(),
    };
    repo_config(Some(repo), &mut |var, value, kvi| git_fsck_config(&mut obj_options, var, value, kvi));
    if check_references.get() {
        fsck.fsck_refs();
    }

    // Take a snapshot of the refs before walking objects to avoid looking
    // at a set of refs that may be changed by the user while we are walking
    // objects. We can still walk over new objects that are added during the
    // execution of fsck but won't miss any objects that were reachable.
    let snap = fsck.snapshot_refs(&args);

    // Ensure we get a "fresh" view of the odb
    repo.objects().reprepare();

    if fsck.connectivity_only {
        // mark_object_for_connectivity()
        repo.objects().for_each_object(None, &ForEachObjectOptions::default(), &mut |oid, _| {
            repo.lookup_unknown_object(oid).set_flags(HAS_OBJ);
            0
        });
    } else {
        let mut object_cb = |oid: &ObjectId, type_, _size, buffer: Option<Vec<u8>>| {
            fsck.fsck_obj_buffer(oid, type_, buffer.as_deref(), &mut obj_options, &walk_options)
        };
        let failed = repo.objects().fsck(&mut odb::FsckOptions { flags, object_cb: &mut object_cb }) < 0;
        if failed | (fsck_finish(&mut obj_options) != 0) {
            fsck.errors_found |= ERROR_OBJECT;
        }
    }

    // Process the snapshotted refs and the reflogs.
    fsck.process_refs(&snap, &mut walk_options);

    // If not given any explicit objects, process index files too.
    if argc == 0 || keep_cache_objects.get() {
        // TODO: Consider first walking these indexes in snapshot_refs,
        // to snapshot where the index entries used to point, and then
        // check those snapshotted locations here.
        VERIFY_INDEX_CHECKSUM.store(true, Relaxed);
        VERIFY_CE_ORDER.store(true, Relaxed);
        for wt in &get_worktrees(repo) {
            let istate = IndexState::new(repo);
            let path = worktree_git_path(wt.repo, wt.id.as_deref(), "index");
            istate.read_from(&path, &wt.git_dir());
            fsck.fsck_index(&istate, &path, wt.is_current, &mut walk_options);
        }
    }

    fsck.check_connectivity(&mut walk_options);
    fsck.errors_found
}
