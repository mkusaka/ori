//! Marking what is reachable from anywhere in the repository. Ported from
//! reachable.c.

use crate::alloc::{CommitRef, ObjectRef};
use crate::blob::lookup_blob;
use crate::cstdlib::c_str;
use crate::hex::{get_oid_hex, parse_oid_hex};
use crate::list_objects::{ShowObjects, traverse_commit_list};
use crate::object::ObjectType;
use crate::odb::source_packed::KEPT_PACK_IN_CORE;
use crate::odb::{
    ForEachObjectOptions, ODB_FOR_EACH_OBJECT_LOCAL_ONLY, ODB_FOR_EACH_OBJECT_PACK_ORDER,
    ODB_FOR_EACH_OBJECT_SKIP_IN_CORE_KEPT_PACKS, ObjectInfo, WANT_MTIME, WANT_SOURCE, WANT_TYPE,
};
use crate::oidset::OidSet;
use crate::pack_bitmap::prepare_bitmap_walk;
use crate::packfile::{PackedGit, has_object_kept_pack};
use crate::progress::Progress;
use crate::refs::{REF_ISBROKEN, REF_ISSYMREF, Reference, get_main_ref_store};
use crate::repository::{Repository, the_repository};
use crate::revision::{RevInfo, SEEN};
use crate::run_command::{ChildProcess, finish_command, start_command};
use crate::stdio::Stream;
use crate::strbuf;
use crate::tree::lookup_tree;
use crate::usage::{b, errno};
use crate::worktree::{get_worktrees, other_head_refs};

mod roots;

struct Pending<'a> {
    repo: &'static Repository,
    revs: &'a mut RevInfo,
}

impl roots::Roots for Pending<'_> {
    type Store = crate::refs::Refs;

    fn indexes(&mut self) {
        self.revs.add_index_objects_to_pending(0);
    }

    fn store(&self) -> Self::Store {
        get_main_ref_store(self.repo)
    }

    fn refs(&mut self, store: &Self::Store) {
        store.for_each_ref(&mut |reference| add_one_ref(reference, self.revs));
    }

    fn head(&mut self, store: Self::Store) {
        // Detached HEAD is not included in the list above.
        store.head_ref(&mut |reference| add_one_ref(reference, self.revs));
    }

    fn other_heads(&mut self) {
        other_head_refs(self.repo, &mut |reference| add_one_ref(reference, self.revs));
    }

    fn rebase(&mut self) {
        add_rebase_files(self.revs);
    }

    fn reflogs(&mut self) {
        self.revs.add_reflogs_to_pending(0);
    }
}

/// `struct connectivity_progress`
struct ConnectivityProgress<'a> {
    progress: Option<&'a mut Progress>,
    count: u64,
}

impl ConnectivityProgress<'_> {
    fn display(&mut self) {
        if let Some(progress) = &mut self.progress {
            progress.display(self.count);
        }
    }
}

/// The traversal will have already marked the objects as SEEN, so we
/// only need to handle any progress reporting here.
impl ShowObjects for ConnectivityProgress<'_> {
    fn show_commit(&mut self, revs: &mut RevInfo, commit: CommitRef) {
        self.show_object(revs, commit.obj(), b"");
    }

    fn show_object(&mut self, _revs: &mut RevInfo, _obj: ObjectRef, _name: &[u8]) {
        self.count += 1;
        if self.count & 1023 == 0 {
            self.display();
        }
    }
}

fn add_one_file(path: &[u8], revs: &mut RevInfo) {
    let r = the_repository();
    let mut buf = Vec::new();
    if strbuf::read_file(&mut buf, path) < 0 {
        if errno() != libc::ENOENT && errno() != libc::ENOTDIR {
            warning_errno!("could not read '{}'", b(path));
        }
        return;
    }
    strbuf::trim(&mut buf);
    let name = c_str(&buf);
    if let Some(oid) = get_oid_hex(name, r.hash_algo()) {
        let object = r.parse_object_or_die(&oid, Some(name));
        revs.add_pending_object(Some(object), b"");
    }
}

/// Mark objects recorded in rebase state files as reachable.
fn add_rebase_files(revs: &mut RevInfo) {
    for wt in get_worktrees(the_repository()) {
        let mut buf = wt.git_dir();
        strbuf::complete(&mut buf, b'/');
        for path in
            ["rebase-apply/autostash", "rebase-apply/orig-head", "rebase-merge/autostash", "rebase-merge/orig-head"]
        {
            add_one_file(&[&buf[..], path.as_bytes()].concat(), revs);
        }
    }
}

fn add_one_ref(reference: &Reference<'_>, revs: &mut RevInfo) -> i32 {
    if reference.flags & REF_ISSYMREF != 0 && reference.flags & REF_ISBROKEN != 0 {
        warning!("symbolic ref is dangling: {}", b(reference.name));
        return 0;
    }
    let object = the_repository().parse_object_or_die(&reference.oid, Some(reference.name));
    revs.add_pending_object(Some(object), b"");
    0
}

/// Told about each recent object, where it is packed, and its time.
pub type ReportRecentObjectFn<'a> = dyn FnMut(ObjectRef, Option<(&'static PackedGit, i64)>, i64) + 'a;

fn run_one_gc_recent_objects_hook(r: &'static Repository, set: &mut OidSet, args: &[u8]) -> i32 {
    let mut cmd = ChildProcess { use_shell: true, out: -1, ..ChildProcess::new() };
    cmd.arg(args);
    if start_command(&mut cmd) != 0 {
        return -1;
    }

    let mut ret = 0;
    let mut out = Stream::from_fd(cmd.out);
    let mut buf = Vec::new();
    while strbuf::getline(&mut buf, &mut out) {
        let line = c_str(&buf);
        let Some((oid, [])) = parse_oid_hex(line, r.hash_algo()) else {
            ret = error!("invalid extra cruft tip: '{}'", b(line));
            break;
        };
        set.insert(oid);
    }
    drop(out);
    ret | finish_command(&mut cmd)
}

fn load_gc_recent_objects(r: &'static Repository) -> OidSet {
    let mut set = OidSet::default();
    for program in r.config().get_string_multi("gc.recentobjectshook").ok().flatten().unwrap_or_default() {
        if run_one_gc_recent_objects_hook(r, &mut set, &program) != 0 {
            die!("unable to enumerate additional recent objects");
        }
    }
    set
}

pub fn add_unseen_recent_objects_to_traversal(
    revs: &mut RevInfo,
    timestamp: u64,
    mut cb: Option<&mut ReportRecentObjectFn<'_>>,
    ignore_in_core_kept_packs: bool,
) -> i32 {
    let r = the_repository();
    let repo = revs.repo;
    let mut extra_recent_oids = None;
    let mut flags = ODB_FOR_EACH_OBJECT_LOCAL_ONLY | ODB_FOR_EACH_OBJECT_PACK_ORDER;
    if ignore_in_core_kept_packs {
        flags |= ODB_FOR_EACH_OBJECT_SKIP_IN_CORE_KEPT_PACKS;
    }

    let request = ObjectInfo::new(WANT_MTIME | WANT_TYPE | WANT_SOURCE);
    let opts = ForEachObjectOptions { flags, ..Default::default() };
    repo.objects().for_each_object(Some(&request), &opts, &mut |oid, oi| {
        let oi = oi.expect("it was requested");
        if ignore_in_core_kept_packs && has_object_kept_pack(repo, oid, KEPT_PACK_IN_CORE) {
            return 0;
        }
        let is_recent = oi.mtime as u64 > timestamp
            || extra_recent_oids.get_or_insert_with(|| load_gc_recent_objects(r)).contains(oid);
        if !is_recent {
            return 0;
        }

        let obj = match oi.type_ {
            ObjectType::Tag | ObjectType::Commit => Some(r.parse_object_or_die(oid, None)),
            ObjectType::Tree => lookup_tree(r, oid).map(|t| t.obj()),
            ObjectType::Blob => lookup_blob(r, oid).map(|b| b.obj()),
            ty => die!("unknown object type for {}: {}", oid, ty.name()),
        };
        let Some(obj) = obj else { die!("unable to lookup {}", oid) };
        if obj.has(SEEN) {
            return 0;
        }

        revs.add_pending_object(Some(obj), b"");
        if let Some(cb) = &mut cb {
            let packed = oi.source.and_then(|source| source.packed).map(|(pack, offset, _)| (pack, offset));
            cb(obj, packed, oi.mtime);
        }
        0
    })
}

/// `progress` is not stopped.
pub fn mark_reachable_objects(
    revs: &mut RevInfo,
    mark_reflog: bool,
    mark_recent: u64,
    progress: Option<&mut Progress>,
) {
    let r = the_repository();

    // Set up revision parsing, and mark us as being interested
    // in all object types, not just commits.
    revs.tag_objects = true;
    revs.blob_objects = true;
    revs.tree_objects = true;

    roots::collect(&mut Pending { repo: r, revs }, mark_reflog);

    let mut cp = ConnectivityProgress { progress, count: 0 };
    if let Some(bitmap_git) = prepare_bitmap_walk(revs, false) {
        bitmap_git.traverse_bitmap_commit_list(revs, &mut |oid, ty, _, _, _| {
            let Some(obj) = r.lookup_object_by_type(oid, ty) else { die!("unable to create object '{}'", oid) };
            obj.set_flags(SEEN);
            0
        });
    } else {
        if !revs.prepare_walk() {
            die!(raw "revision walk setup failed");
        }
        traverse_commit_list(revs, &mut cp);
    }

    if mark_recent != 0 {
        revs.ignore_missing_links = true;
        if add_unseen_recent_objects_to_traversal(revs, mark_recent, None, false) != 0 {
            die!("unable to mark recent objects");
        }
        if !revs.prepare_walk() {
            die!(raw "revision walk setup failed");
        }
        traverse_commit_list(revs, &mut cp);
    }
    cp.display();
}
