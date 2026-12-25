//! Finding the objects: from standard input, from the packs named there, or with a
//! revision walk.

use super::{MissingAction, Packer, StdinPacksMode};
use crate::alloc::{CommitRef, ObjectRef};
use crate::commit::{SAVE_COMMIT_BUFFER, lookup_commit};
use crate::delta_islands::DeltaIslands;
use crate::hash::ObjectId;
use crate::hex::{get_oid_hex, parse_oid_hex};
use crate::list_objects::{ShowObjects, mark_edges_uninteresting, traverse_commit_list};
use crate::object::ObjectType;
use crate::object_file::for_each_loose_file_in_source;
use crate::object_file_convert::repo_oid_to_algop;
use crate::odb::source::OdbSource;
use crate::odb::source_packed::KEPT_PACK_IN_CORE;
use crate::odb::{
    ForEachObjectOptions, OBJECT_INFO_FOR_PREFETCH, ODB_FOR_EACH_OBJECT_LOCAL_ONLY, ODB_FOR_EACH_OBJECT_PACK_ORDER,
    ODB_FOR_EACH_OBJECT_SKIP_IN_CORE_KEPT_PACKS, ODB_FOR_EACH_OBJECT_SKIP_ON_DISK_KEPT_PACKS, ObjectInfo, WANT_CONTENT,
    WANT_MTIME, WANT_SIZE, WANT_SOURCE, WANT_TYPE,
};
use crate::oidset::OidSet;
use crate::pack_bitmap::{NEEDS_BITMAP, for_each_preferred_bitmap_tip, prepare_bitmap_walk};
use crate::pack_objects::PackingRegion;
use crate::packfile::{PackedGit, has_object_kept_pack, is_promisor_object, repo_packs};
use crate::path_walk::{PathWalkInfo, walk_objects_by_path};
use crate::qsort::qsort_by_key;
use crate::reachable::add_unseen_recent_objects_to_traversal;
use crate::repository::Repository;
use crate::revision::{REVARG_CANNOT_BE_FILENAME, RevInfo, SEEN, SetupRevisionOpt, UNINTERESTING, setup_revisions};
use crate::shallow::{is_repository_shallow, register_shallow};
use crate::stdio::{Stream, stdin};
use crate::strbuf;
use crate::strmap::StrMap;
use crate::tag::lookup_tag;
use crate::trace2;
use crate::usage::{b, errno};
use crate::wrapper::stat;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::atomic::Ordering::Relaxed;

/// `fgets()`: the line may be cut, or lack the newline. Like all strings in C, it
/// ends before a NUL.
fn fgets(line: &mut Vec<u8>, size: usize, stream: &mut Stream) -> bool {
    line.clear();
    while line.len() + 1 < size
        && let Some(c) = stream.getc()
    {
        line.push(c);
        if c == b'\n' {
            break;
        }
    }
    let ok = !line.is_empty();
    if let Some(nul) = line.iter().position(|&c| c == 0) {
        line.truncate(nul);
    }
    ok
}

fn walk(revs: &mut RevInfo, show: &mut dyn ShowObjects) {
    if !revs.prepare_walk() {
        die!("revision walk setup failed");
    }
    traverse_commit_list(revs, show);
}

/// `show_commit()` and `fn_show_object`
struct ShowPacked<'a>(&'a mut Packer);

impl ShowObjects for ShowPacked<'_> {
    fn show_commit(&mut self, _: &mut RevInfo, commit: CommitRef) {
        self.0.add_object_entry(&commit.object.oid, ObjectType::Commit, None, false);
        self.0.note_commit(commit, false);
    }

    fn show_object(&mut self, _: &mut RevInfo, obj: ObjectRef, name: &[u8]) {
        let p = &mut *self.0;
        // Quietly ignore missing objects if that is asked for.  This avoids
        // problems with staging them now and getting an odd error later.
        let missing = || !p.r.objects().has_object(&obj.oid, 0);
        if match p.opt.missing_action {
            MissingAction::Error => false,
            MissingAction::AllowAny => missing(),
            MissingAction::AllowPromisor => missing() && is_promisor_object(p.r, &obj.oid),
        } {
            return;
        }

        p.add_preferred_base_object(name);
        p.add_object_entry(&obj.oid, obj.type_(), Some(name), false);
        if p.opt.use_delta_islands {
            p.record_tree_depth(&obj.oid, name);
        }
    }
}

/// `show_commit_pack_hint()` and `show_object_pack_hint()`
struct PackHint<'a>(&'a mut Packer);

impl ShowObjects for PackHint<'_> {
    fn show_commit(&mut self, revs: &mut RevInfo, commit: CommitRef) {
        // commits don't have a namehash
        if self.0.opt.stdin_packs == StdinPacksMode::Follow {
            self.show_object(revs, commit.obj(), b"");
        }
    }

    fn show_object(&mut self, _: &mut RevInfo, obj: ObjectRef, name: &[u8]) {
        let p = &mut *self.0;
        if p.opt.stdin_packs == StdinPacksMode::Follow {
            if obj.type_() != ObjectType::Blob || p.r.objects().has_object(&obj.oid, 0) {
                p.add_object_entry(&obj.oid, obj.type_(), Some(name), false);
            }
        } else if let Some(e) = p.to_pack.find(&obj.oid) {
            // Our 'to_pack' list was constructed by iterating all
            // objects packed in included packs, and so doesn't have
            // a non-zero hash field that you would typically pick
            // up during a reachability traversal.
            //
            // Make a best-effort attempt to fill in the ->hash and
            // ->no_try_delta fields here in order to perhaps
            // improve the delta selection process.
            let (hash, no_try_delta) = p.path_hints(Some(name));
            p.to_pack.objects[e].hash = hash;
            p.to_pack.objects[e].no_try_delta = no_try_delta;
            p.stdin_packs_hints_nr += 1;
        }
    }
}

/// `show_cruft_commit()` and `show_cruft_object()`
struct ShowCruft<'a>(&'a mut Packer);

impl ShowObjects for ShowCruft<'_> {
    fn show_commit(&mut self, _: &mut RevInfo, commit: CommitRef) {
        let mtime = self.0.opt.cruft_expiration as u32;
        self.0.add_cruft_object_entry(&commit.object.oid, ObjectType::Commit, None, None, mtime);
    }

    fn show_object(&mut self, _: &mut RevInfo, obj: ObjectRef, name: &[u8]) {
        // if we did not record it earlier, it's at least as old as our
        // expiration value. Rather than find it exactly, just use that
        // value.  This may bump it forward from its real mtime, but it
        // will still be "too old" next time we run with the same
        // expiration.
        //
        // if obj does appear in the packing list, this call is a noop (or may
        // set the namehash).
        let mtime = self.0.opt.cruft_expiration as u32;
        self.0.add_cruft_object_entry(&obj.oid, obj.type_(), None, Some(name), mtime);
    }
}

/// `record_recent_commit()` and `record_recent_object()`
struct RecordRecent<'a>(&'a mut OidSet);

impl ShowObjects for RecordRecent<'_> {
    fn show_commit(&mut self, _: &mut RevInfo, commit: CommitRef) {
        self.0.insert(commit.object.oid);
    }

    fn show_object(&mut self, _: &mut RevInfo, obj: ObjectRef, _: &[u8]) {
        self.0.insert(obj.oid);
    }
}

/// Stops the walk at packs that are kept in core.
fn include_unless_kept(revs: &mut RevInfo) {
    let repo = revs.repo;
    revs.include_check =
        Some(Rc::new(move |commit| !has_object_kept_pack(repo, &commit.object.oid, KEPT_PACK_IN_CORE)));
    revs.include_check_obj = Some(Rc::new(move |obj| !has_object_kept_pack(repo, &obj.oid, KEPT_PACK_IN_CORE)));
}

fn is_not_in_promisor_pack_obj(r: &'static Repository, obj: ObjectRef) -> bool {
    let mut info = ObjectInfo::new(WANT_SOURCE);
    if r.objects().read_object_info(&obj.oid, Some(&mut info), 0).is_err() {
        BUG!("should_include_obj should only be called on existing objects");
    }
    let packed = info.source.and_then(|source| source.packed);
    packed.is_none_or(|(pack, ..)| !pack.pack_promisor.get())
}

/// Leaves out what is in promisor packs.
pub(super) fn include_unless_promised(revs: &mut RevInfo) {
    let repo = revs.repo;
    revs.include_check = Some(Rc::new(move |commit| is_not_in_promisor_pack_obj(repo, commit.obj())));
    revs.include_check_obj = Some(Rc::new(move |obj| is_not_in_promisor_pack_obj(repo, obj)));
}

/// `enum stdin_pack_info_kind`: how a pack specified over stdin
/// should be treated when pack-objects is invoked with --stdin-packs.
///
/// Objects in any packs with this flag bit set
/// should be included in the output pack, unless they appear in an
/// excluded pack.
///
/// Objects in packs with this bit or `STDIN_PACK_EXCLUDE_OPEN`
/// are used as traversal tips when invoked with --stdin-packs=follow.
const STDIN_PACK_INCLUDE: u32 = 1 << 0;
/// Objects in any packs with this flag bit set should be excluded from the output
/// pack.
const STDIN_PACK_EXCLUDE_CLOSED: u32 = 1 << 1;
/// Objects in any packs with this flag bit set should be excluded from the output
/// pack, but are not guaranteed to be closed under reachability.
const STDIN_PACK_EXCLUDE_OPEN: u32 = 1 << 2;

#[derive(Default)]
struct StdinPackInfo {
    p: Option<&'static PackedGit>,
    kind: u32,
}

/// `struct stdin_packs_context`
struct StdinPacksContext<'a> {
    revs: &'a mut RevInfo,
    extra_roots: OidSet,
}

impl StdinPacksContext<'_> {
    fn add_root(&mut self, mode: StdinPacksMode, oid: &ObjectId, ty: ObjectType) {
        if ty == ObjectType::Commit {
            // commits in included packs are used as starting points
            // for the subsequent revision walk
            //
            // Note that we do want to walk through commits that are
            // present in excluded-open ('!') packs to pick up any
            // objects reachable from them not present in the
            // excluded-closed ('^') packs.
            //
            // However, we'll only add those objects to the packing
            // list after checking `want_object_in_pack()`.
            self.revs.add_pending_oid(b"", oid, 0);
        } else if mode == StdinPacksMode::Follow && matches!(ty, ObjectType::Tree | ObjectType::Tag) {
            self.extra_roots.insert(*oid);
        }
    }
}

impl Packer {
    /// What is done for commits that are packed.
    fn note_commit(&mut self, commit: CommitRef, exclude: bool) {
        if self.opt.write_bitmap_index != 0 {
            self.indexed_commits.push(commit);
        }
        if let Some(islands) = self.islands.as_mut().filter(|_| !exclude) {
            islands.propagate_island_marks(self.r, commit);
        }
    }

    fn record_tree_depth(&mut self, oid: &ObjectId, name: &[u8]) {
        // the empty string is a root tree, which is depth 0
        let slashes = name.iter().filter(|&&c| c == b'/').count() as u32;
        let depth = if name.is_empty() { 0 } else { 1 + slashes };
        if let Some(e) = self.to_pack.find(oid)
            && depth > self.to_pack.tree_depth(e)
        {
            self.to_pack.set_tree_depth(e, depth);
        }
    }

    fn add_object_entry_from_pack(
        &mut self,
        ctx: &mut StdinPacksContext<'_>,
        oid: &ObjectId,
        p: &'static PackedGit,
        pos: u32,
    ) {
        self.count_seen(1);
        if self.have_duplicate_entry(oid, false) {
            return;
        }
        self.stdin_packs_found_nr += 1;

        let ofs = p.nth_packed_object_offset(pos);
        let mut oi = ObjectInfo::new(WANT_TYPE);
        if !p.packed_object_info(None, ofs, None, &mut oi) {
            die!("could not get type of object {} in pack {}", oid, b(&p.pack_name));
        }
        ctx.add_root(self.opt.stdin_packs, oid, oi.type_);

        let mut found = Some((p, ofs));
        if self.want_object_in_pack(oid, false, &mut found, 0) {
            self.create_object_entry(oid, Some(oi.type_), 0, false, false, found);
        }
    }

    fn stdin_packs_add_pack_entries(&mut self, packs: &StrMap<StdinPackInfo>, ctx: &mut StdinPacksContext<'_>) {
        let mut infos: Vec<(&'static PackedGit, u32)> = Vec::new();
        for (key, info) in packs.iter() {
            match info.p {
                Some(p) => infos.push((p, info.kind)),
                None => die!("could not find pack '{}'", b(key)),
            }
        }

        // order packs by descending mtime so that objects are laid out
        // roughly as newest-to-oldest
        qsort_by_key(&mut infos, |(p, _)| std::cmp::Reverse(p.mtime.get()));

        for (p, kind) in infos {
            if kind & STDIN_PACK_EXCLUDE_OPEN != 0 {
                // When open-excluded packs ("!") are present, stop
                // the parent walk at closed-excluded ("^") packs.
                // Objects behind a "^" boundary are guaranteed to
                // have closure and should not be rescued.
                include_unless_kept(ctx.revs);
            }
            if kind & (STDIN_PACK_INCLUDE | STDIN_PACK_EXCLUDE_OPEN) != 0 {
                p.for_each_object(ODB_FOR_EACH_OBJECT_PACK_ORDER, &mut |oid, p, pos| {
                    self.add_object_entry_from_pack(ctx, oid, p, pos);
                    0
                });
            }
        }
    }

    fn stdin_packs_read_input(&mut self, ctx: &mut StdinPacksContext<'_>) {
        let mut packs: StrMap<StdinPackInfo> = StrMap::new();
        let mut buf = Vec::new();
        while strbuf::getline(&mut buf, &mut stdin()) {
            let buf = strbuf::until_nul(&buf);
            let kind = match buf.first() {
                None => continue,
                Some(b'^') => STDIN_PACK_EXCLUDE_CLOSED,
                Some(b'!') if self.opt.stdin_packs == StdinPacksMode::Follow => STDIN_PACK_EXCLUDE_OPEN,
                _ => STDIN_PACK_INCLUDE,
            };
            let key = &buf[usize::from(kind != STDIN_PACK_INCLUDE)..];
            packs.get_or_insert_with(key, StdinPackInfo::default).kind |= kind;
        }

        for p in repo_packs(self.r) {
            let Some(info) = packs.get_mut(p.basename()) else { continue };
            if info.kind & STDIN_PACK_INCLUDE != 0 {
                if self.opt.exclude_promisor_objects && p.pack_promisor.get() {
                    die!("packfile {} is a promisor but --exclude-promisor-objects was given", b(&p.pack_name));
                }

                // Arguments we got on stdin may not even be
                // packs. First check that to avoid failing
                // later on; excluded packs are handled below.
                if !p.is_valid() {
                    die!("packfile {} cannot be accessed", b(&p.pack_name));
                }
            }

            if info.kind & STDIN_PACK_EXCLUDE_CLOSED != 0 {
                // Marking excluded packs as kept in-core so
                // that later calls to add_object_entry()
                // discards any objects that are also found in
                // excluded packs.
                p.pack_keep_in_core.set(true);
            }

            if info.kind & STDIN_PACK_EXCLUDE_OPEN != 0 {
                // Marking excluded open packs as kept in-core
                // (open) for the same reason as we marked
                // exclude closed packs as kept in-core.
                //
                // Use a separate flag here to ensure we don't
                // halt our traversal at these packs, since they
                // are not guaranteed to have closure.
                p.pack_keep_in_core_open.set(true);
            }

            info.p = Some(p);
        }

        self.stdin_packs_add_pack_entries(&packs, ctx);
    }

    pub(super) fn read_stdin_packs(&mut self) {
        let r = self.r;
        // The revision walk may hit objects that are promised, only. As the
        // walk is best-effort though we don't want to perform backfill fetches
        // for them.
        let prev_fetch_if_missing = r.fetch_if_missing.replace(false);

        let mut revs = RevInfo::new(r, None);
        // Use a revision walk to fill in the namehash of objects in the include
        // packs. To save time, we'll avoid traversing through objects that are
        // in excluded packs.
        //
        // That may cause us to avoid populating all of the namehash fields of
        // all included objects, but our goal is best-effort, since this is only
        // an optimization during delta selection.
        revs.no_kept_objects = true;
        revs.keep_pack_cache_flags |= KEPT_PACK_IN_CORE;
        revs.blob_objects = true;
        revs.tree_objects = true;
        revs.tag_objects = true;
        revs.ignore_missing_links = true;
        revs.exclude_promisor_objects = self.opt.exclude_promisor_objects;

        // avoids adding objects in excluded packs
        self.ignore_packed_keep_in_core = true;
        if self.opt.stdin_packs == StdinPacksMode::Follow {
            // In '--stdin-packs=follow' mode, additionally ignore
            // objects in excluded-open packs to prevent them from
            // appearing in the resulting pack.
            self.ignore_packed_keep_in_core_open = true;
        }
        let mut ctx = StdinPacksContext { revs: &mut revs, extra_roots: OidSet::default() };
        self.stdin_packs_read_input(&mut ctx);
        if self.opt.rev_list_unpacked {
            self.add_unreachable_loose_objects(Some(&mut ctx));
        }
        let extra_roots = ctx.extra_roots;

        walk(&mut revs, &mut PackHint(self));

        // Trees and tags need closure even when no commit reaches them.
        // Defer adding these roots to revs.pending until the first walk
        // finishes. Otherwise a subtree may be visited and marked SEEN
        // before its commit's root tree, using "a" instead of "sub/a"
        // for a blob's namehash and delta attributes.
        //
        // Tags may introduce more commits in the second walk, so this
        // does not *always* guarantee that trees are always visited
        // with their full paths.
        for oid in extra_roots.iter() {
            if r.lookup_object(oid).is_none_or(|obj| !obj.has(SEEN)) {
                revs.add_pending_oid(b"", oid, 0);
            }
        }
        if !revs.pending.is_empty() {
            walk(&mut revs, &mut PackHint(self));
        }

        trace2::data_intmax("pack-objects", Some(r), "stdin_packs_found", self.stdin_packs_found_nr);
        trace2::data_intmax("pack-objects", Some(r), "stdin_packs_hints", self.stdin_packs_hints_nr);

        r.fetch_if_missing.set(prev_fetch_if_missing);
    }

    fn add_cruft_object_entry(
        &mut self,
        oid: &ObjectId,
        ty: ObjectType,
        mut found: Option<(&'static PackedGit, i64)>,
        name: Option<&[u8]>,
        mtime: u32,
    ) {
        self.count_seen(1);

        let e = match self.to_pack.find(oid) {
            Some(e) => {
                if name.is_some() {
                    let (hash, no_try_delta) = self.path_hints(name);
                    self.to_pack.objects[e].hash = hash;
                    self.to_pack.objects[e].no_try_delta = no_try_delta;
                }
                e
            }
            None => {
                if !self.want_object_in_pack(oid, false, &mut found, mtime) {
                    return;
                }
                if found.is_none() && ty == ObjectType::Blob {
                    // If a traversed tree has a missing blob then we want
                    // to avoid adding that missing object to our pack.
                    //
                    // This only applies to missing blobs, not trees,
                    // because the traversal needs to parse sub-trees but
                    // not blobs.
                    //
                    // Note we only perform this check when we couldn't
                    // already find the object in a pack, so we're really
                    // limited to "ensure non-tip blobs which don't exist in
                    // packs do exist via loose objects". Confused?
                    let dirs = self.r.objects().source().files().dirs();
                    if !dirs.iter().any(|dir| dir.loose.read_object_info(oid, None, 0, None).is_ok()) {
                        return;
                    }
                }
                let (hash, no_try_delta) = self.path_hints(name);
                self.create_object_entry(oid, Some(ty), hash, false, no_try_delta, found)
            }
        };

        if mtime > self.to_pack.cruft_mtime(e) {
            self.to_pack.set_cruft_mtime(e, mtime);
        }
    }

    fn mark_pack_kept_in_core(&mut self, packs: &BTreeMap<Vec<u8>, Option<&'static PackedGit>>, keep: bool) {
        for (name, p) in packs {
            let Some(p) = p else { die!("could not find pack '{}'", b(name)) };
            if p.is_cruft.get() && keep {
                self.ignore_packed_keep_in_core_has_cruft = true;
            }
            p.pack_keep_in_core.set(keep);
        }
    }

    fn enumerate_cruft_objects(&mut self) {
        self.start_enumeration(tr!("Enumerating cruft objects"));
        self.add_objects_in_unpacked_packs();
        self.add_unreachable_loose_objects(None);
        self.stop_progress();
    }

    fn enumerate_and_traverse_cruft_objects(&mut self, fresh_packs: &BTreeMap<Vec<u8>, Option<&'static PackedGit>>) {
        let mut revs = RevInfo::new(self.r, None);
        revs.tag_objects = true;
        revs.tree_objects = true;
        revs.blob_objects = true;
        include_unless_kept(&mut revs);
        revs.ignore_missing_links = true;

        self.start_enumeration(tr!("Enumerating cruft objects"));
        let expiration = self.opt.cruft_expiration;
        let mut set_cruft_mtime = |obj: ObjectRef, found: Option<(&'static PackedGit, i64)>, mtime: i64| {
            self.add_cruft_object_entry(&obj.oid, obj.type_(), found, None, mtime as u32);
        };
        let ret = add_unseen_recent_objects_to_traversal(&mut revs, expiration, Some(&mut set_cruft_mtime), true);
        self.stop_progress();
        if ret != 0 {
            die!("unable to add cruft objects");
        }

        // Re-mark only the fresh packs as kept so that objects in
        // unknown packs do not halt the reachability traversal early.
        for p in repo_packs(self.r) {
            p.pack_keep_in_core.set(false);
        }
        self.mark_pack_kept_in_core(fresh_packs, true);

        if !revs.prepare_walk() {
            die!("revision walk setup failed");
        }
        self.start_enumeration(tr!("Traversing cruft objects"));
        self.nr_seen = 0;
        traverse_commit_list(&mut revs, &mut ShowCruft(self));
        self.stop_progress();
    }

    pub(super) fn read_cruft_objects(&mut self) {
        let (mut discard_packs, mut fresh_packs) = (BTreeMap::new(), BTreeMap::new());
        self.ignore_packed_keep_in_core = true;

        let mut twice = Vec::new();
        let mut buf = Vec::new();
        while strbuf::getline(&mut buf, &mut stdin()) {
            let name = strbuf::until_nul(&buf);
            if let Some(name) = name.strip_prefix(b"-") {
                if discard_packs.insert(name.to_vec(), None).is_some() {
                    twice.push(name.to_vec());
                }
            } else if !buf.is_empty() && fresh_packs.insert(name.to_vec(), None).is_some() {
                twice.push(name.to_vec());
            }
        }

        for p in repo_packs(self.r) {
            let name = p.basename();
            match fresh_packs.get_mut(name).or_else(|| discard_packs.get_mut(name)) {
                // Only one of two equal names finds the pack.
                Some(item) => *item = (!twice.iter().any(|t| t == name)).then_some(p),
                // This pack wasn't mentioned in either the "fresh" or
                // "discard" list, so the caller didn't know about it.
                //
                // Mark it as kept so that its objects are ignored by
                // add_unseen_recent_objects_to_traversal(). We'll
                // unmark it before starting the traversal so it doesn't
                // halt the traversal early.
                None => p.pack_keep_in_core.set(true),
            }
        }

        self.mark_pack_kept_in_core(&fresh_packs, true);
        self.mark_pack_kept_in_core(&discard_packs, false);

        if self.opt.cruft_expiration != 0 {
            self.enumerate_and_traverse_cruft_objects(&fresh_packs);
        } else {
            self.enumerate_cruft_objects();
        }
    }

    pub(super) fn read_object_list_from_stdin(&mut self) {
        let algo = self.r.hash_algo();
        // GIT_MAX_HEXSZ + 1 + PATH_MAX + 2
        let size = 64 + 1 + libc::PATH_MAX as usize + 2;
        let mut line = Vec::new();
        loop {
            let (more, failed) = {
                let mut stdin = stdin();
                (fgets(&mut line, size, &mut stdin), stdin.error())
            };
            if !more {
                if failed {
                    die_errno!("fgets");
                }
                break;
            }
            if let Some(edge) = line.strip_prefix(b"-") {
                let Some(oid) = get_oid_hex(edge, algo) else {
                    die!("expected edge object ID, got garbage:\n {}", b(&line));
                };
                self.add_preferred_base(&oid);
                continue;
            }
            let Some((oid, rest)) = parse_oid_hex(&line, algo) else {
                die!("expected object ID, got garbage:\n {}", b(&line));
            };
            let name = rest.get(1..).unwrap_or_default();
            self.add_preferred_base_object(name);
            self.add_object_entry(&oid, ObjectType::None, Some(name), false);
        }
    }

    fn add_objects_in_unpacked_packs(&mut self) {
        let opts = ForEachObjectOptions {
            flags: ODB_FOR_EACH_OBJECT_PACK_ORDER
                | ODB_FOR_EACH_OBJECT_LOCAL_ONLY
                | ODB_FOR_EACH_OBJECT_SKIP_IN_CORE_KEPT_PACKS
                | ODB_FOR_EACH_OBJECT_SKIP_ON_DISK_KEPT_PACKS,
            ..Default::default()
        };
        let request = ObjectInfo::new(WANT_MTIME | WANT_SOURCE);
        for dir in self.r.objects().source().files().dirs() {
            if !dir.local {
                continue;
            }
            let mut add = |oid: &ObjectId, oi: Option<&mut ObjectInfo>| {
                if self.opt.cruft {
                    let oi = oi.expect("it was requested");
                    let packed = oi.source.and_then(|source| source.packed).map(|(pack, offset, _)| (pack, offset));
                    self.add_cruft_object_entry(oid, ObjectType::None, packed, None, oi.mtime as u32);
                } else {
                    self.add_object_entry(oid, ObjectType::None, Some(b""), false);
                }
                0
            };
            if dir.packed.for_each_object(Some(&request), &mut add, &opts) != 0 {
                die!("cannot open pack index");
            }
        }
    }

    fn add_loose_object(&mut self, oid: &ObjectId, path: &[u8], ctx: Option<&mut StdinPacksContext<'_>>) -> i32 {
        let Some(ty) = self.r.objects().object_type(oid) else {
            warning!("loose object at {} could not be examined", b(path));
            return 0;
        };

        if self.opt.cruft {
            let Some(st) = stat(path) else {
                if errno() == libc::ENOENT {
                    return 0;
                }
                return error_errno!("unable to stat {}", oid);
            };
            self.add_cruft_object_entry(oid, ty, None, None, st.st_mtime as u32);
        } else {
            self.add_object_entry(oid, ty, Some(b""), false);
        }

        if let Some(ctx) = ctx {
            ctx.add_root(self.opt.stdin_packs, oid, ty);
        }
        0
    }

    /// We actually don't even have to worry about reachability here.
    /// add_object_entry will weed out duplicates, so we just add every
    /// loose object we find.
    fn add_unreachable_loose_objects(&mut self, mut ctx: Option<&mut StdinPacksContext<'_>>) {
        let r = self.r;
        let mut add = |oid: &ObjectId, path: &[u8]| self.add_loose_object(oid, path, ctx.as_deref_mut());
        for_each_loose_file_in_source(r.objects().source(), Some(&mut add), None, None);
    }

    fn force_object_loose(&self, oid: &ObjectId, mtime: i64) -> i32 {
        let r = self.r;
        let dirs = r.objects().source().files().dirs();
        if dirs.iter().any(|dir| dir.loose.read_object_info(oid, None, 0, None).is_ok()) {
            return 0;
        }

        let mut oi = ObjectInfo::new(WANT_TYPE | WANT_SIZE | WANT_CONTENT);
        let content = match r.objects().read_object_info(oid, Some(&mut oi), 0) {
            Ok(()) => oi.content.take().unwrap_or_default(),
            Err(_) => return error!("cannot read object for {}", oid),
        };
        let mut compat_oid = None;
        if let Some(compat) = r.compat_hash_algo() {
            compat_oid = repo_oid_to_algop(r, oid, compat);
            if compat_oid.is_none() {
                return error!("cannot map object {} to {}", oid, compat.name());
            }
        }
        dirs[0].loose.write_object(&content, oi.type_, oid, compat_oid.as_ref(), Some(mtime), 0)
    }

    fn loosen_unused_packed_objects(&self, recent_objects: &OidSet) {
        let expiration = self.opt.unpack_unreachable_expiration;
        let mut loosened_objects_nr = 0;
        let packs = repo_packs(self.r);
        let kept = |p: &PackedGit| p.pack_keep.get() || p.pack_keep_in_core.get();
        for p in packs.iter().filter(|p| p.pack_local.get() && !kept(p)) {
            if !p.open_pack_index() {
                die!("cannot open pack index");
            }
            let mtime = p.mtime.get();
            for i in 0..p.num_objects.get() {
                let Some(oid) = p.nth_packed_object_id(i) else { continue };
                let has_pack_kept_or_nonlocal = || {
                    let mut packs = packs.iter().filter(|p| !p.pack_local.get() || kept(p));
                    packs.any(|p| p.find_pack_entry_one(&oid).is_some())
                };
                // Objects should not be discarded
                // because they are either written too recently, or are
                // reachable from another object that was.
                let can_be_discarded = expiration != 0 && mtime as u64 <= expiration && !recent_objects.contains(&oid);
                if self.to_pack.find(&oid).is_none() && !has_pack_kept_or_nonlocal() && !can_be_discarded {
                    if self.force_object_loose(&oid, mtime) != 0 {
                        die!("unable to force loose object");
                    }
                    loosened_objects_nr += 1;
                }
            }
        }
        trace2::data_intmax("pack-objects", Some(self.r), "loosen_unused_packed_objects/loosened", loosened_objects_nr);
    }

    /// This tracks any options which pack-reuse code expects to be on, or which a
    /// reader of the pack might not understand, and which would therefore prevent
    /// blind reuse of what we have on disk.
    fn pack_options_allow_reuse(&self) -> bool {
        self.opt.allow_pack_reuse != super::PackReuse::No
            && self.opt.pack_to_stdout
            && !self.opt.ignore_packed_keep_on_disk
            && !self.ignore_packed_keep_in_core
            && (!self.opt.local || !self.have_non_local_packs)
            && !self.opt.incremental
    }

    fn get_object_list_from_bitmap(&mut self, revs: &mut RevInfo) -> bool {
        let Some(bitmap_git) = prepare_bitmap_walk(revs, false) else { return false };
        self.bitmap_git = Some(Rc::clone(&bitmap_git));

        // For now, force the name-hash version to be 1 since that
        // is the version implied by the bitmap format. Later, the
        // format can include this version explicitly in its format,
        // allowing readers to know the version that was used during
        // the bitmap write.
        self.opt.name_hash_version = 1;

        if self.pack_options_allow_reuse() {
            let multi = self.opt.allow_pack_reuse == super::PackReuse::Multi;
            self.reuse = bitmap_git.reuse_partial_packfile_from_bitmap(multi);
        }
        if let Some((_, bitmap)) = &self.reuse {
            self.reuse_packfile_objects = bitmap.popcount() as u32;
            if self.reuse_packfile_objects == 0 {
                BUG!("expected non-empty reuse bitmap");
            }
            self.nr_result += self.reuse_packfile_objects;
            self.count_seen(self.reuse_packfile_objects);
        }

        bitmap_git.traverse_bitmap_commit_list(revs, &mut |oid, ty, name_hash, pack, offset| {
            self.add_object_entry_from_bitmap(oid, ty, name_hash, pack.map(|pack| (pack, offset)));
            0
        });
        true
    }

    fn add_objects_by_path(&mut self, path: &[u8], oids: &[ObjectId], ty: ObjectType, processed: &mut u32) {
        let r = self.r;
        let oe_start = self.to_pack.objects.len();

        // First, add all objects to the packing data, including the ones
        // marked UNINTERESTING (translated to 'exclude') as they can be
        // used as delta bases.
        for oid in oids {
            // Skip objects that do not exist locally.
            if (self.opt.exclude_promisor_objects || self.opt.missing_action != MissingAction::Error)
                && r.objects().read_object_info(oid, None, OBJECT_INFO_FOR_PREFETCH).is_err()
            {
                continue;
            }

            let exclude = r.lookup_object(oid).is_none_or(|obj| obj.has(UNINTERESTING));
            if exclude && !self.opt.thin {
                continue;
            }

            self.add_object_entry(oid, ty, Some(path), exclude);

            if ty == ObjectType::Commit {
                if self.opt.write_bitmap_index == 0 && !self.opt.use_delta_islands {
                    continue;
                }
                let Some(commit) = lookup_commit(r, oid) else { die!("could not find commit {}", oid) };
                // Skip island propagation for boundary commits, as the regular
                // traversal does.
                self.note_commit(commit, exclude);
            } else if ty == ObjectType::Tree && self.opt.use_delta_islands {
                self.record_tree_depth(oid, path);
            }
        }

        // We can skip delta calculations if it is a no-op.
        let nr = self.to_pack.objects.len() - oe_start;
        if nr == 0 || self.opt.window == 0 {
            return;
        }
        self.to_pack.regions.push(PackingRegion { start: oe_start, nr });

        *processed += oids.len() as u32;
        self.display_progress(*processed);
    }

    fn get_object_list_path_walk(&mut self, revs: &mut RevInfo) -> i32 {
        let r = revs.repo;
        // Path-walk needs boundary commits to discover thin-pack bases, but
        // bitmap traversal does not understand the boundary state. Set it
        // here so any prior bitmap attempt sees the usual non-boundary walk.
        revs.boundary = 1;

        // Allow the --[no-]sparse option to be interesting here, if only
        // for testing purposes. Paths with no interesting objects will not
        // contribute to the resulting pack, but only create noisy preferred
        // base objects.
        let (sparse, shallow) = (self.opt.sparse, self.opt.shallow);
        let mut processed = 0;
        let mut info = PathWalkInfo::new(revs, |path, oids, ty| {
            self.add_objects_by_path(path, oids, ty, &mut processed);
            0
        });
        info.prune_all_uninteresting = sparse;
        info.edge_aggressive = shallow;

        trace2::region_enter("pack-objects", "path-walk", Some(r));
        let result = walk_objects_by_path(&mut info);
        trace2::region_leave("pack-objects", "path-walk", Some(r));
        result
    }

    fn read_revisions(&mut self, revs: &mut RevInfo) {
        let r = self.r;
        let mut flags = 0;
        let mut line = Vec::new();
        while fgets(&mut line, 1000, &mut stdin()) {
            if line.last() == Some(&b'\n') {
                line.pop();
            }
            if line.is_empty() {
                break;
            }
            if line[0] == b'-' {
                if line == b"--not" {
                    flags ^= UNINTERESTING;
                    self.opt.write_bitmap_index = 0;
                    continue;
                }
                if let Some(name) = line.strip_prefix(b"--shallow ") {
                    let Some(oid) = get_oid_hex(name, r.hash_algo()) else { die!("not an object name '{}'", b(name)) };
                    register_shallow(r, &oid);
                    self.use_bitmap_index = false;
                    continue;
                }
                die!("not a rev '{}'", b(&line));
            }
            if !revs.handle_revision_arg(&line, flags, REVARG_CANNOT_BE_FILENAME) {
                die!("bad revision '{}'", b(&line));
            }
        }
    }

    pub(super) fn get_object_list(&mut self, revs: &mut RevInfo, args: Vec<Vec<u8>>) {
        let r = self.r;
        SAVE_COMMIT_BUFFER.store(false, Relaxed);
        let s_r_opt = SetupRevisionOpt { allow_exclude_promisor_objects: true, ..Default::default() };
        setup_revisions(args, revs, Some(&s_r_opt));

        // make sure shallows are read
        is_repository_shallow(r);

        let ambiguity = &r.cfg().warn_on_object_refname_ambiguity;
        let save_warning = ambiguity.replace(false);
        self.read_revisions(revs);
        ambiguity.set(save_warning);

        if self.use_bitmap_index && self.get_object_list_from_bitmap(revs) {
            return;
        }

        if self.opt.use_delta_islands {
            self.islands = Some(DeltaIslands::load(r, self.opt.progress != 0));
        }

        if self.opt.write_bitmap_index != 0 {
            for_each_preferred_bitmap_tip(r, &mut |reference| {
                let oid = reference.get_peeled_oid(r).unwrap_or(reference.oid);
                let object = r.parse_object_or_die(&oid, Some(reference.name));
                if object.type_() == ObjectType::Commit {
                    object.set_flags(NEEDS_BITMAP);
                }
                0
            });
        }

        if self.path_walk && self.get_object_list_path_walk(revs) != 0 {
            warning!("failed to pack objects via path-walk");
            self.path_walk = false;
        }

        if !self.path_walk {
            if !revs.prepare_walk() {
                die!("revision walk setup failed");
            }
            let sparse = self.opt.sparse;
            mark_edges_uninteresting(revs, &mut |commit| self.add_preferred_base(&commit.object.oid), sparse);
            traverse_commit_list(revs, &mut ShowPacked(self));
        }

        let mut recent_objects = OidSet::default();
        if self.opt.unpack_unreachable_expiration != 0 {
            revs.ignore_missing_links = true;
            let expiration = self.opt.unpack_unreachable_expiration;
            if add_unseen_recent_objects_to_traversal(revs, expiration, None, false) != 0 {
                die!("unable to add recent objects");
            }
            walk(revs, &mut RecordRecent(&mut recent_objects));
        }

        if self.opt.keep_unreachable {
            self.add_objects_in_unpacked_packs();
        }
        if self.opt.pack_loose_unreachable {
            self.add_unreachable_loose_objects(None);
        }
        if self.opt.unpack_unreachable {
            self.loosen_unused_packed_objects(&recent_objects);
        }
    }

    fn add_tag_chain(&mut self, oid: &ObjectId) {
        // We catch duplicates already in add_object_entry(), but we'd
        // prefer to do this extra check to avoid having to parse the
        // tag at all if we already know that it's being packed (e.g., if
        // it was included via bitmaps, we would not have parsed it
        // previously).
        if self.obj_is_packed(oid) {
            return;
        }
        let mut tag = lookup_tag(self.r, oid);
        loop {
            let tagged = tag.filter(|tag| tag.parse(self.r) == 0).and_then(|tag| Some((tag, tag.tagged()?)));
            let Some((this, tagged)) = tagged else { die!("unable to pack objects reachable from tag {}", oid) };
            self.add_object_entry(&this.object.oid, ObjectType::Tag, None, false);
            if tagged.type_() != ObjectType::Tag {
                return;
            }
            tag = tagged.as_tag();
        }
    }

    fn obj_is_packed(&self, oid: &ObjectId) -> bool {
        self.to_pack.find(oid).is_some() || self.is_reused(oid)
    }

    pub(super) fn add_ref_tags(&mut self) {
        crate::refs::get_main_ref_store(self.r).for_each_tag_ref(&mut |reference| {
            if reference.get_peeled_oid(self.r).is_some_and(|peeled| self.obj_is_packed(&peeled)) {
                self.add_tag_chain(&reference.oid);
            }
            0
        });
    }
}
