//! Packed objects. Ported from odb/source-packed.c, together with the functions
//! of packfile.c that work on `struct odb_source_packed`.

use super::source::{OdbSource, SourceBase};
use super::source_inmemory::extend_abbrev_len;
use super::streaming::OdbStream;
use super::transaction::OdbTransaction;
use super::{
    ForEachObjectCb, ForEachObjectOptions, FsckOptions, OBJECT_INFO_QUICK, ODB_FOR_EACH_OBJECT_LOCAL_ONLY,
    ODB_FOR_EACH_OBJECT_PROMISOR_ONLY, ODB_FOR_EACH_OBJECT_SKIP_IN_CORE_KEPT_PACKS,
    ODB_FOR_EACH_OBJECT_SKIP_ON_DISK_KEPT_PACKS, ODB_FSCK_FULL, ODB_FSCK_PROGRESS, ODB_PREPARE_FLUSH_CACHES,
    ObjectInfo, Odb, ReadError,
};
use crate::hash::ObjectId;
use crate::list_objects_filter_options::ListObjectsFilterChoice;
use crate::midx::{MidxFill, MultiPackIndex, load_multi_pack_index};
use crate::object::ObjectType;
use crate::object_file::set_file_times;
use crate::oidtree::{OidPrefix, match_hex_prefix};
use crate::pack_bitmap::{can_filter_bitmap, prepare_bitmap_git_for_source};
use crate::packfile::{
    PACKDIR_FILE_GARBAGE, PACKDIR_FILE_IDX, PACKDIR_FILE_PACK, PackEntry, PackedGit, count_open_pack_fd,
    for_each_file_in_pack_dir,
};
use crate::packfile_list::PackfileList;
use crate::progress::start_delayed_progress;
use crate::progress::start_progress;
use crate::run_command::{ChildProcess, run_command};
use crate::usage::b;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

pub const KEPT_PACK_ON_DISK: u32 = 1 << 0;
pub const KEPT_PACK_IN_CORE: u32 = 1 << 1;
pub const KEPT_PACK_IN_CORE_OPEN: u32 = 1 << 2;

/// `struct odb_source_packed`
pub struct OdbSourcePacked {
    base: SourceBase,
    /// The packs in the order in which they have been most recently used.
    packs: RefCell<PackfileList>,
    /// The packs which are marked as "kept" in one of the ways given by the
    /// flags. Use [`OdbSourcePacked::kept_pack_cache`].
    kept_cache: RefCell<Option<(u32, Rc<[&'static PackedGit]>)>>,
    midx: RefCell<Option<Rc<MultiPackIndex>>>,
    /// The packs that have been loaded already.
    packs_by_path: RefCell<HashMap<Vec<u8>, &'static PackedGit>>,
    /// Whether this store is part of the local object directory of the owning
    /// repository. Packs loaded via this store inherit this.
    pub local: bool,
    /// Whether the packs have already been looked for.
    initialized: Cell<bool>,
    /// Do not move packs to the front when an object is found in them. A loop
    /// over all packs that looks up objects needs this.
    skip_mru_updates: Cell<bool>,
}

type ReportGarbage = Rc<dyn Fn(u32, &[u8])>;

thread_local! {
    static REPORT_GARBAGE: RefCell<Option<ReportGarbage>> = const { RefCell::new(None) };
}

/// `report_garbage`: a hook to report invalid files in the pack directory, with
/// the `PACKDIR_FILE_*` flags and the path.
pub fn set_report_garbage(hook: Option<ReportGarbage>) {
    REPORT_GARBAGE.set(hook);
}

fn report_helper(report: &ReportGarbage, list: &[Vec<u8>], seen_bits: u32) {
    if seen_bits != PACKDIR_FILE_PACK | PACKDIR_FILE_IDX {
        for path in list {
            report(seen_bits, path);
        }
    }
}

fn report_pack_garbage(report: &ReportGarbage, mut list: Vec<Vec<u8>>) {
    list.sort();
    let mut baselen = None;
    let (mut first, mut seen_bits) = (0, 0);
    for (i, path) in list.iter().enumerate() {
        if let Some(len) = baselen
            && path.get(..len) != Some(&list[first][..len])
        {
            report_helper(report, &list[first..i], seen_bits);
            baselen = None;
            seen_bits = 0;
        }
        let len = match baselen {
            Some(len) => len,
            None => {
                let Some(dot) = path.iter().rposition(|&c| c == b'.') else {
                    report(PACKDIR_FILE_GARBAGE, path);
                    continue;
                };
                first = i;
                *baselen.insert(dot + 1)
            }
        };
        match &path[len..] {
            b"pack" => seen_bits |= PACKDIR_FILE_PACK,
            b"idx" => seen_bits |= PACKDIR_FILE_IDX,
            _ => {}
        }
    }
    report_helper(report, &list[first..], seen_bits);
}

fn should_exclude_pack(p: &PackedGit, flags: u32) -> bool {
    (flags & ODB_FOR_EACH_OBJECT_LOCAL_ONLY != 0 && !p.pack_local.get())
        || (flags & ODB_FOR_EACH_OBJECT_PROMISOR_ONLY != 0 && !p.pack_promisor.get())
        || (flags & ODB_FOR_EACH_OBJECT_SKIP_IN_CORE_KEPT_PACKS != 0 && p.pack_keep_in_core.get())
        || (flags & ODB_FOR_EACH_OBJECT_SKIP_ON_DISK_KEPT_PACKS != 0 && p.pack_keep.get())
}

/// The digits needed to distinguish `oid` from its neighbors in a sorted table:
/// `found` is the result of the search and `nth` returns a name.
fn find_abbrev_len_nearby(
    oid: &ObjectId,
    mut len: u32,
    num: u32,
    found: Result<u32, u32>,
    nth: impl Fn(u32) -> Option<ObjectId>,
) -> u32 {
    // This is the position where we would insert the object ID if it does not
    // exist (or the position of the object ID if it does exist). Hence, we
    // consider a maximum of two objects nearby for the abbreviation length.
    let (first, next) = match found {
        Ok(first) => (first, (first < num - 1).then_some(first + 1)),
        Err(first) => (first, Some(first)),
    };
    for neighbor in [next.and_then(&nth), first.checked_sub(1).and_then(&nth)].into_iter().flatten() {
        len = extend_abbrev_len(oid, &neighbor, len);
    }
    len
}

impl OdbSourcePacked {
    /// `odb_source_packed_new()`: `path` is the object directory.
    pub fn new(odb: &'static Odb, path: &[u8], local: bool) -> &'static OdbSourcePacked {
        let source: &'static OdbSourcePacked = Box::leak(Box::new(OdbSourcePacked {
            base: SourceBase::new(odb, path),
            packs: RefCell::default(),
            kept_cache: RefCell::default(),
            midx: RefCell::default(),
            packs_by_path: RefCell::default(),
            local,
            initialized: Cell::new(false),
            skip_mru_updates: Cell::new(false),
        }));
        source.base.track_path();
        source
    }

    /// `packs->packs`: the packs that are known so far.
    pub(crate) fn loaded_packs(&self) -> Vec<&'static PackedGit> {
        self.packs.borrow().as_slice().to_vec()
    }

    /// `packfile_list_prepend()`: lets the pack be the first to be searched.
    pub(crate) fn prepend_pack(&self, pack: &'static PackedGit) {
        self.packs.borrow_mut().prepend(pack);
    }

    /// `packfile_store_get_packs()`: all packs, including those that are
    /// referenced by multi-pack indices.
    pub fn get_packs(&'static self) -> Vec<&'static PackedGit> {
        self.prepare(0);
        if let Some(m) = self.midx() {
            for i in 0..m.total_packs() {
                m.prepare_midx_pack(i);
            }
        }
        self.loaded_packs()
    }

    /// `packfile_store_add_pack()`: makes the objects of the pack accessible.
    pub fn add_pack(&self, pack: &'static PackedGit) {
        if pack.pack_fd.get() != -1 {
            count_open_pack_fd();
        }
        self.packs.borrow_mut().append(pack, true);
        self.packs_by_path.borrow_mut().insert(pack.pack_name.clone(), pack);
    }

    /// `packfile_store_load_pack()`: opens a pack, unless it is known, given the
    /// path to its index.
    pub fn load_pack(&self, idx_path: &[u8], local: bool) -> Option<&'static PackedGit> {
        // `packs_by_path` holds the path to the packfile itself.
        let key = [idx_path.strip_suffix(b".idx").unwrap_or(idx_path), b".pack"].concat();
        let known = self.packs_by_path.borrow().get(&key).copied();
        known.or_else(|| {
            let p = PackedGit::add(self.base.odb.repo, idx_path, local)?;
            self.add_pack(p);
            Some(p)
        })
    }

    /// `packfile_store_get_kept_pack_cache()`: the packs that are kept in one of
    /// the ways given by the `KEPT_PACK_*` flags.
    pub fn kept_pack_cache(&'static self, flags: u32) -> Rc<[&'static PackedGit]> {
        if let Some((f, packs)) = &*self.kept_cache.borrow()
            && *f == flags
        {
            return Rc::clone(packs);
        }
        // We want "all" packs here, because we need to cover ones that
        // are used by a midx, as well. We need to look in every one of
        // them (instead of the midx itself) to cover duplicates. It's
        // possible that an object is found in two packs that the midx
        // covers, one kept and one not kept, but the midx returns only
        // the non-kept version.
        let kept = |p: &&PackedGit| {
            (p.pack_keep.get() && flags & KEPT_PACK_ON_DISK != 0)
                || (p.pack_keep_in_core.get() && flags & KEPT_PACK_IN_CORE != 0)
                || (p.pack_keep_in_core_open.get() && flags & KEPT_PACK_IN_CORE_OPEN != 0)
        };
        let packs: Rc<[_]> = self.get_packs().into_iter().filter(kept).collect();
        *self.kept_cache.borrow_mut() = Some((flags, Rc::clone(&packs)));
        packs
    }

    /// The multi-pack index, if it has been loaded.
    pub(crate) fn midx(&self) -> Option<Rc<MultiPackIndex>> {
        self.midx.borrow().clone()
    }

    /// `get_multi_pack_index()`
    pub fn get_multi_pack_index(&'static self) -> Option<Rc<MultiPackIndex>> {
        self.prepare(0);
        self.midx()
    }

    /// `close_midx(source->midx)`
    pub(crate) fn close_midx(&self) {
        if let Some(m) = self.midx.take() {
            m.close();
        }
    }

    /// `prepare_multi_pack_index_one()`
    pub(crate) fn prepare_multi_pack_index_one(&'static self) -> bool {
        if !self.base.odb.repo.settings().core_multi_pack_index {
            return false;
        }
        if self.midx.borrow().is_none() {
            let m = load_multi_pack_index(self);
            *self.midx.borrow_mut() = m;
        }
        self.midx.borrow().is_some()
    }

    fn prepare_packed_git_one(&self) {
        let report = REPORT_GARBAGE.with_borrow(Clone::clone);
        let midx = self.midx();
        let mut garbage = Vec::new();
        for_each_file_in_pack_dir(self.base.path(), &mut |full_name, file_name| {
            if full_name.ends_with(b".idx") && !midx.as_ref().is_some_and(|m| m.contains_pack(file_name)) {
                self.load_pack(full_name, self.local);
            }
            let Some(report) = &report else { return };
            if file_name == b"multi-pack-index" || file_name == b"multi-pack-index.d" {
                return;
            }
            let has = |exts: &[&str]| exts.iter().any(|ext| file_name.ends_with(ext.as_bytes()));
            if file_name.starts_with(b"multi-pack-index") && has(&[".bitmap", ".rev"]) {
                return;
            }
            if has(&[".idx", ".rev", ".pack", ".bitmap", ".keep", ".promisor", ".mtimes"]) {
                garbage.push(full_name.to_vec());
            } else {
                report(PACKDIR_FILE_GARBAGE, full_name);
            }
        });
        if let Some(report) = &report {
            report_pack_garbage(report, garbage);
        }
    }

    /// `find_pack_entry()`
    fn find_pack_entry(
        &'static self,
        oid: &ObjectId,
        flags: u32,
        bad_pack: &mut Option<&'static PackedGit>,
    ) -> Option<PackEntry> {
        self.prepare(0);
        let midx = self.midx();
        let mut owner_unavailable = false;
        if let Some(m) = &midx {
            match m.fill_entry(oid, Some(&mut *bad_pack)) {
                MidxFill::Hit(e) => return Some(e),
                MidxFill::OwnerUnavailable => owner_unavailable = true,
                MidxFill::Miss => {}
            }
        }

        let mut i = 0;
        loop {
            // Do not keep the list borrowed while a pack is opened.
            let Some(p) = self.packs.borrow().as_slice().get(i).copied() else { break };
            if !p.multi_pack_index.get()
                && let Some(e) = p.fill_entry(oid, Some(&mut *bad_pack))
            {
                if !self.skip_mru_updates.get() {
                    self.packs.borrow_mut().prepend(p);
                }
                return Some(e);
            }
            i += 1;
        }

        // Recovery for a concurrent-repack race: a stale MIDX may still name a
        // vanished owning pack even though the object survives in another pack
        // the same MIDX covers.  The regular fallback above skips MIDX-covered
        // packs, and repreparing the on-disk pack set does not reload the
        // borrowed, cached MIDX, so scan its packs directly for the survivor.
        //
        // Skip the scan for quick lookups, which are expected to accept false
        // negatives in favor of speed.
        if owner_unavailable && flags & OBJECT_INFO_QUICK == 0 {
            let m = midx?;
            return (0..m.total_packs())
                .filter(|&i| m.prepare_midx_pack(i))
                .filter_map(|i| m.nth_midxed_pack(i))
                .find_map(|p| p.fill_entry(oid, Some(&mut *bad_pack)));
        }
        None
    }

    /// The common end of the loops over all objects: passes on an object that is
    /// at `offset` of `p`. `index_pos` is given if it is known.
    fn yield_object(
        &'static self,
        oid: &ObjectId,
        p: &'static PackedGit,
        offset: impl FnOnce() -> i64,
        index_pos: Option<u32>,
        request: Option<&ObjectInfo>,
        cb: &mut ForEachObjectCb<'_>,
    ) -> i32 {
        let Some(request) = request else { return cb(oid, None) };
        let mut oi = request.fresh();
        if !p.packed_object_info(Some(self), offset(), index_pos, &mut oi) {
            return -1;
        }
        cb(oid, Some(&mut oi))
    }

    fn for_each_prefixed_object_in_midx(
        &'static self,
        m: &MultiPackIndex,
        prefix: &OidPrefix,
        opts: &ForEachObjectOptions<'_>,
        request: Option<&ObjectInfo>,
        cb: &mut ForEachObjectCb<'_>,
    ) -> i32 {
        let mut pack_errors = false;
        let algo = self.base.odb.repo.hash_algo();
        let len = prefix.hexlen.min(algo.hexsz());
        let prefix = ObjectId::from_raw(&prefix.hash, algo);
        for m in m.layers() {
            if m.num_objects == 0 {
                continue;
            }
            // This is the location of the lowest object with an object name that
            // could match the prefix. See if we have 0, 1 or more objects that
            // actually match(es).
            let first = m.bsearch_one(&prefix).unwrap_or_else(|pos| pos);
            for i in first..m.total_objects() {
                let Some(oid) = m.nth_midxed_object_oid(i) else { break };
                if !match_hex_prefix(len, prefix.raw(), oid.raw()) {
                    break;
                }
                let ret = if opts.flags != 0 || request.is_some() {
                    let pack_id = m.nth_midxed_pack_int_id(i);
                    m.prepare_midx_pack(pack_id);
                    let Some(pack) = m.nth_midxed_pack(pack_id) else {
                        pack_errors = true;
                        continue;
                    };
                    if should_exclude_pack(pack, opts.flags) {
                        continue;
                    }
                    self.yield_object(&oid, pack, || m.nth_midxed_offset(i), None, request, cb)
                } else {
                    cb(&oid, None)
                };
                if ret != 0 {
                    return ret;
                }
            }
        }
        if pack_errors { -1 } else { 0 }
    }

    fn for_each_prefixed_object(
        &'static self,
        prefix: &OidPrefix,
        opts: &ForEachObjectOptions<'_>,
        request: Option<&ObjectInfo>,
        cb: &mut ForEachObjectCb<'_>,
    ) -> i32 {
        self.skip_mru_updates.set(true);
        if let Some(m) = self.get_multi_pack_index() {
            let ret = self.for_each_prefixed_object_in_midx(&m, prefix, opts, request, cb);
            if ret != 0 {
                return ret;
            }
        }
        let mut pack_errors = false;
        let algo = self.base.odb.repo.hash_algo();
        let len = prefix.hexlen.min(algo.hexsz());
        let prefix = ObjectId::from_raw(&prefix.hash, algo);
        for p in self.get_packs() {
            if p.multi_pack_index.get() || should_exclude_pack(p, opts.flags) {
                continue;
            }
            if !p.open_pack_index() {
                pack_errors = true;
                continue;
            }
            let first = p.bsearch(&prefix).unwrap_or_else(|pos| pos);
            for i in first..p.num_objects.get() {
                let Some(oid) = p.nth_packed_object_id(i) else { break };
                if !match_hex_prefix(len, prefix.raw(), oid.raw()) {
                    break;
                }
                let ret = self.yield_object(&oid, p, || p.nth_packed_object_offset(i), None, request, cb);
                if ret != 0 {
                    return ret;
                }
            }
        }
        if pack_errors { -1 } else { 0 }
    }

    fn for_each_unprefixed_object(
        &'static self,
        opts: &ForEachObjectOptions<'_>,
        request: Option<&ObjectInfo>,
        cb: &mut ForEachObjectCb<'_>,
    ) -> i32 {
        let filter = opts.filter.filter(|f| f.choice != ListObjectsFilterChoice::Disabled && can_filter_bitmap(f));
        let bitmap = filter.and_then(|filter| Some((filter, prepare_bitmap_git_for_source(self)?)));
        if let Some((filter, bitmap)) = &bitmap {
            let ret = bitmap.for_each_bitmapped_object(filter, &mut |oid, _, _, pack, offset| {
                let Some(pack) = pack.filter(|p| !should_exclude_pack(p, opts.flags)) else { return 0 };
                self.yield_object(oid, pack, || offset, None, request, cb)
            });
            if ret != 0 {
                return ret;
            }
        }

        self.skip_mru_updates.set(true);
        let mut pack_errors = false;
        for p in self.get_packs() {
            if should_exclude_pack(p, opts.flags) {
                continue;
            }
            // Objects covered by the bitmap have already been yielded
            // above; skip them here to avoid duplicates.
            if bitmap.as_ref().is_some_and(|(_, bitmap)| bitmap.contains_pack(p)) {
                continue;
            }
            if !p.open_pack_index() {
                pack_errors = true;
                continue;
            }
            let ret = p.for_each_object(opts.flags, &mut |oid, p, index_pos| {
                let mut read = false;
                let ret = self.yield_object(
                    oid,
                    p,
                    || p.nth_packed_object_offset(index_pos),
                    Some(index_pos),
                    request,
                    &mut |oid, oi| {
                        read = true;
                        cb(oid, oi)
                    },
                );
                if !read {
                    p.mark_bad_object(oid);
                }
                ret
            });
            if ret != 0 {
                return ret;
            }
        }
        if pack_errors { -1 } else { 0 }
    }

    fn verify_packs(&'static self, opts: &mut FsckOptions<'_>) -> i32 {
        let mut progress = None;
        if opts.flags & ODB_FSCK_PROGRESS != 0 {
            let opened = self.get_packs().into_iter().filter(|p| p.open_pack_index());
            let total = opened.map(|p| u64::from(p.num_objects.get())).sum();
            progress = Some(start_progress(self.base.odb.repo, tr!("Checking objects"), total));
        }
        let (mut ret, mut count) = (0, 0u32);
        for p in self.get_packs() {
            // verify gives error messages itself
            if p.verify_pack(opts.object_cb, &mut progress, count) != 0 {
                ret = -1;
            }
            count = count.wrapping_add(p.num_objects.get());
        }
        if let Some(progress) = progress {
            progress.stop();
        }
        ret
    }

    fn verify_reverse_indices(&'static self, opts: &FsckOptions<'_>) -> i32 {
        let packs = self.get_packs();
        let mut progress = (opts.flags & ODB_FSCK_PROGRESS != 0)
            .then(|| start_delayed_progress(self.base.odb.repo, "Verifying reverse pack-indexes", packs.len() as u64));
        let mut res = 0;
        for (i, p) in packs.into_iter().enumerate() {
            match p.load_pack_revindex_from_disk() {
                Err(_) => res = error!("unable to load rev-index for pack '{}'", b(&p.pack_name)),
                Ok(true) if p.load_pack_revindex() && !p.verify_pack_revindex() => {
                    res = error!("invalid rev-index for pack '{}'", b(&p.pack_name));
                }
                Ok(_) => {}
            }
            if let Some(progress) = &mut progress {
                progress.display(i as u64 + 1);
            }
        }
        if let Some(progress) = progress {
            progress.stop();
        }
        res
    }

    fn verify_midx(&self, opts: &FsckOptions<'_>) -> i32 {
        if !self.base.odb.repo.settings().core_multi_pack_index {
            return 0;
        }
        let mut cmd = ChildProcess::new();
        cmd.git_cmd = true;
        cmd.args(["multi-pack-index", "verify", "--object-dir"]).arg(self.base.path());
        cmd.arg(if opts.flags & ODB_FSCK_PROGRESS != 0 { "--progress" } else { "--no-progress" });
        if run_command(&mut cmd) != 0 { -1 } else { 0 }
    }
}

impl OdbSource for OdbSourcePacked {
    fn base(&self) -> &SourceBase {
        &self.base
    }

    fn type_name(&self) -> &'static str {
        "packed"
    }

    fn as_packed(&'static self) -> Option<&'static OdbSourcePacked> {
        Some(self)
    }

    fn close(&'static self) {
        for p in self.loaded_packs() {
            if p.do_not_close.get() {
                BUG!("want to close pack marked 'do-not-close'");
            }
            p.close();
        }
        self.close_midx();
    }

    fn prepare(&'static self, flags: u32) {
        if flags & ODB_PREPARE_FLUSH_CACHES != 0 {
            self.initialized.set(false);
        }
        if self.initialized.get() {
            return;
        }
        self.prepare_multi_pack_index_one();
        self.prepare_packed_git_one();
        // Local packs tend to contain objects specific to our
        // variant of the project than remote ones.  In addition,
        // remote ones could be on a network mounted filesystem.
        // Favor local ones for these reasons.
        //
        // Younger packs tend to contain more recent objects,
        // and more recent objects tend to get accessed more
        // often.
        self.packs
            .borrow_mut()
            .sort_by(|x, y| y.pack_local.get().cmp(&x.pack_local.get()).then(y.mtime.get().cmp(&x.mtime.get())));
        self.initialized.set(true);
    }

    fn read_object_info(
        &'static self,
        oid: &ObjectId,
        oi: Option<&mut ObjectInfo>,
        flags: u32,
        errmsg: Option<&mut Vec<u8>>,
    ) -> Result<(), ReadError> {
        let mut bad_pack = None;
        match (self.find_pack_entry(oid, flags, &mut bad_pack), oi) {
            // The lookup may have failed because the object is known to be
            // corrupt in one of the packfiles. Report the object as
            // corrupt instead of missing in that case.
            (None, _) if bad_pack.is_none() => return Err(ReadError::NotFound),
            (None, _) => {}
            (Some(_), None) => return Ok(()),
            (Some(e), Some(oi)) => {
                if e.p.packed_object_info(Some(self), e.offset, None, oi) {
                    return Ok(());
                }
                e.p.mark_bad_object(oid);
                bad_pack = Some(e.p);
            }
        }
        if let (Some(p), Some(errmsg)) = (bad_pack, errmsg) {
            addf!(*errmsg, _("packed object {} (stored in {}) is corrupt"), oid, b(&p.pack_name));
        }
        Err(ReadError::Error)
    }

    fn read_object_stream(&'static self, oid: &ObjectId) -> Option<OdbStream> {
        let e = self.find_pack_entry(oid, 0, &mut None)?;
        e.p.read_object_stream(oid, e.offset)
    }

    fn for_each_object(
        &'static self,
        request: Option<&ObjectInfo>,
        cb: &mut ForEachObjectCb<'_>,
        opts: &ForEachObjectOptions<'_>,
    ) -> i32 {
        let ret = match opts.prefix {
            Some(prefix) => self.for_each_prefixed_object(&prefix, opts, request, cb),
            None => self.for_each_unprefixed_object(opts, request, cb),
        };
        self.skip_mru_updates.set(false);
        ret
    }

    fn count_objects(&'static self, _flags: u32) -> Option<u64> {
        let mut count = self.get_multi_pack_index().map_or(0, |m| u64::from(m.total_objects()));
        for p in self.get_packs() {
            if p.multi_pack_index.get() {
                continue;
            }
            if !p.open_pack_index() {
                return None;
            }
            count += u64::from(p.num_objects.get());
        }
        Some(count)
    }

    fn find_abbrev_len(&'static self, oid: &ObjectId, min_len: u32) -> Option<u32> {
        let mut len = min_len;
        if let Some(midx) = self.get_multi_pack_index() {
            for m in midx.layers().filter(|m| m.num_objects != 0) {
                let nth = |n| m.nth_midxed_object_oid(n);
                len = find_abbrev_len_nearby(oid, len, m.total_objects(), m.bsearch_one(oid), nth);
            }
        }
        for p in self.get_packs() {
            if p.multi_pack_index.get() || !p.open_pack_index() || p.num_objects.get() == 0 {
                continue;
            }
            len = find_abbrev_len_nearby(oid, len, p.num_objects.get(), p.bsearch(oid), |n| p.nth_packed_object_id(n));
        }
        Some(len)
    }

    fn freshen_object(&'static self, oid: &ObjectId, mtime: Option<i64>) -> bool {
        let Some(e) = self.find_pack_entry(oid, 0, &mut None) else { return false };
        if e.p.is_cruft.get() {
            return false;
        }
        if e.p.freshened.get() {
            return true;
        }
        if !set_file_times(&e.p.pack_name, mtime) {
            return false;
        }
        e.p.freshened.set(true);
        true
    }

    fn write_object(
        &'static self,
        _buf: &[u8],
        _ty: ObjectType,
        _oid: &ObjectId,
        _compat_oid: Option<&ObjectId>,
        _mtime: Option<i64>,
        _flags: u32,
    ) -> i32 {
        error!("packed backend cannot write objects")
    }

    fn write_object_stream(&'static self, _stream: &mut OdbStream) -> Option<ObjectId> {
        error!("packed backend cannot write object streams");
        None
    }

    fn begin_transaction(&'static self, _flags: u32) -> Option<Rc<dyn OdbTransaction>> {
        error!("packed backend cannot begin transactions");
        None
    }

    fn fsck(&'static self, opts: &mut FsckOptions<'_>) -> i32 {
        let mut ret = 0;
        if opts.flags & ODB_FSCK_FULL != 0 && self.verify_packs(opts) < 0 {
            ret = -1;
        }
        if self.verify_reverse_indices(opts) < 0 {
            ret = -1;
        }
        if !crate::pack_bitmap::verify_bitmap_files(self) {
            ret = -1;
        }
        if self.verify_midx(opts) < 0 {
            ret = -1;
        }
        ret
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn garbage_is_grouped_by_base_name() {
        let seen: Rc<RefCell<Vec<(u32, Vec<u8>)>>> = Rc::default();
        let log = Rc::clone(&seen);
        let report: ReportGarbage = Rc::new(move |bits, path| log.borrow_mut().push((bits, path.to_vec())));
        let names = ["p/a.idx", "p/a.pack", "p/b.idx", "p/b.keep", "p/c.pack", "p/d.rev"];
        report_pack_garbage(&report, names.iter().map(|n| n.as_bytes().to_vec()).collect());
        let want = [(2, "p/b.idx"), (2, "p/b.keep"), (1, "p/c.pack"), (0, "p/d.rev")];
        assert_eq!(*seen.borrow(), want.map(|(bits, path)| (bits, path.as_bytes().to_vec())));
    }
}
