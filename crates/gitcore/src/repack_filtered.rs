//! Writing packs of the objects that a filter leaves out. Ported from
//! repack-filtered.c.

use crate::list_objects_filter_options::ListObjectsFilterOptions;
use crate::object::ObjectType;
use crate::odb::{
    ForEachObjectOptions, OBJECT_INFO_SKIP_FETCH_OBJECT, ODB_FOR_EACH_OBJECT_PROMISOR_ONLY, ObjectInfo, WANT_TYPE,
};
use crate::oidset::OidSet;
use crate::repack::{ExistingPacks, GeneratedPack, WritePackOpts, finish_pack_objects_cmd, prepare_pack_objects};
use crate::repository::Repository;
use crate::run_command::{ChildProcess, start_command};
use crate::stdio::Stream;
use crate::string_list::StringList;
use crate::usage::b;

pub fn write_filtered_pack(
    opts: &WritePackOpts<'_>,
    existing: &ExistingPacks,
    names: &mut StringList<GeneratedPack>,
) -> i32 {
    let mut cmd = ChildProcess::new();
    let pack_prefix = opts.pack_prefix();

    prepare_pack_objects(&mut cmd, opts.po_args, opts.destination);
    cmd.arg("--stdin-packs");
    for name in existing.kept_packs.strings() {
        cmd.arg([b"--keep-pack=", name].concat());
    }
    cmd.in_ = -1;

    let ret = start_command(&mut cmd);
    if ret != 0 {
        return ret;
    }

    // Here 'names' contains only the pack(s) that were just
    // written, which is exactly the packs we want to keep. Also
    // 'kept_packs' already contains the packs in 'keep_pack_list'.
    let mut in_ = Stream::from_fd(cmd.in_);
    for name in names.strings() {
        in_.printf(format_args!("^{}-{}.pack\n", b(pack_prefix), b(name)));
    }
    for name in existing.non_kept_packs.strings().chain(existing.cruft_packs.strings()) {
        in_.printf(format_args!("{}.pack\n", b(name)));
    }
    let caret = if opts.po_args.pack_kept_objects == Some(false) { "^" } else { "" };
    for name in existing.kept_packs.strings() {
        in_.printf(format_args!("{caret}{}.pack\n", b(name)));
    }
    in_.close();

    finish_pack_objects_cmd(existing.repo.hash_algo(), opts, &mut cmd, names)
}

/// `list_objects_filter__filter_oidset()`, to be ported with
/// list-objects-filter.c.
fn filter_oidset(
    _repo: &'static Repository,
    _filter: &ListObjectsFilterOptions,
    _oids: &OidSet,
    _omitted: &mut OidSet,
) -> i32 {
    die!("not ported: filtering a set of objects (list-objects-filter.c)")
}

pub fn enumerate_promisor_blobs(
    repo: &'static Repository,
    filter: &ListObjectsFilterOptions,
    to_drop: &mut OidSet,
) -> i32 {
    // The caller (cmd_repack) is responsible for validating that a
    // blob:limit filter and a promisor remote are present before
    // calling this function.
    //
    // Walk only promisor objects. Every object visited here is a
    // promisor object, so it is recoverable from the promisor remote
    // as long as the remote still has it, the same assumption the rest
    // of partial clone relies on.
    //
    // We do not use write_filtered_pack() here because git repack
    // routes promisor objects through repack_promisor_objects()
    // before the filter machinery runs, so the filtered pack never
    // contains promisor blobs. Direct enumeration via
    // ODB_FOR_EACH_OBJECT_PROMISOR_ONLY is the correct approach.
    let mut all_promisor_blobs = OidSet::default();
    let opts = ForEachObjectOptions { flags: ODB_FOR_EACH_OBJECT_PROMISOR_ONLY, ..Default::default() };
    let ret = repo.objects().for_each_object(None, &opts, &mut |oid, _| {
        // Use OBJECT_INFO_SKIP_FETCH_OBJECT to avoid triggering a
        // lazy fetch while collecting promisor blobs.
        let mut info = ObjectInfo::new(WANT_TYPE);
        let found = repo.objects().read_object_info(oid, Some(&mut info), OBJECT_INFO_SKIP_FETCH_OBJECT);
        if found.is_ok() && info.type_ == ObjectType::Blob {
            all_promisor_blobs.insert(*oid);
        }
        0
    });
    if ret != 0 {
        return ret;
    }

    // Apply the filter to find which blobs exceed the threshold.
    filter_oidset(repo, filter, &all_promisor_blobs, to_drop)
}
