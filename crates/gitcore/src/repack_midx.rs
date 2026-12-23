//! Writing multi-pack indices when repacking. Ported from repack-midx.c.

use crate::lockfile::{LOCK_DIE_ON_ERROR, LockFile};
use crate::midx::{MultiPackIndex, clear_incremental_midx_files, get_midx_chain_filename};
use crate::object::ObjectType;
use crate::oidset::OidSet;
use crate::pack_bitmap::for_each_preferred_bitmap_tip;
use crate::packfile::PackedGit;
use crate::path::safe_create_leading_directories;
use crate::refs::get_main_ref_store;
use crate::repack::{ExistingPacks, GeneratedPack, existing_pack_is_marked_for_deletion, pack_stem};
use crate::repack_geometry::PackGeometry;
use crate::repository::Repository;
use crate::run_command::{ChildProcess, finish_command, pipe_command, start_command};
use crate::stdio::Stream;
use crate::strbuf::getdelim;
use crate::string_list::{STRING_LIST_SPLIT_NONEMPTY, StringList};
use crate::tempfile::Tempfile;
use crate::trace2;
use crate::usage::{b, errno, set_errno};
use crate::wrapper::unlink;
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RepackWriteMidxMode {
    None,
    Default,
    Incremental,
}

/// `struct repack_write_midx_opts`. Without a geometric repack, the split factor
/// of the geometry is 0.
pub struct RepackWriteMidxOpts<'a> {
    pub existing: &'a ExistingPacks,
    pub geometry: &'a PackGeometry,
    pub names: &'a StringList<GeneratedPack>,
    pub refs_snapshot: Option<&'a [u8]>,
    pub packdir: &'a [u8],
    pub show_progress: bool,
    pub write_bitmaps: bool,
    pub midx_must_contain_cruft: bool,
    pub midx_split_factor: u32,
    pub mode: RepackWriteMidxMode,
}

type Midx = Rc<MultiPackIndex>;

pub fn midx_snapshot_refs(repo: &'static Repository, f: &mut Tempfile) {
    let mut seen = OidSet::default();
    let out = f.fdopen();
    let mut snapshot = |preferred: &str, ref_: &crate::refs::Reference<'_>| {
        let oid = ref_.get_peeled_oid(repo).unwrap_or(ref_.oid);
        if seen.insert(oid) && repo.objects().object_type(&oid) == Some(ObjectType::Commit) {
            out.printf(format_args!("{preferred}{oid}\n"));
        }
        0
    };
    for_each_preferred_bitmap_tip(repo, &mut |ref_| snapshot("+", ref_));
    get_main_ref_store(repo).for_each_ref(&mut |ref_| snapshot("", ref_));

    if !f.close() {
        let save_errno = errno();
        f.delete();
        set_errno(save_errno);
        die_errno!("could not close refs snapshot tempfile");
    }
}

fn idx_name(p: &PackedGit) -> Vec<u8> {
    [pack_stem(p), b".idx"].concat()
}

fn contains_pack(m: Option<&Midx>, name: &[u8]) -> bool {
    m.is_some_and(|m| m.contains_pack(name))
}

fn midx_has_unknown_packs(
    include: &StringList,
    geometry: &PackGeometry,
    existing: &ExistingPacks,
    base: Option<&Midx>,
) -> bool {
    // Determine whether or not each MIDX'd pack from the existing
    // MIDX (if any) is represented in the new MIDX. For each pack
    // in the MIDX, it must either be:
    //
    //  - In the "include" list of packs to be included in the new
    //    MIDX. Note this function is called before the include
    //    list is populated with any cruft pack(s).
    //
    //  - In a MIDX layer retained as part of the new chain's base.
    //
    //  - Below the geometric split line (if using pack geometry),
    //    indicating that the pack won't be included in the new
    //    MIDX, but its contents were rolled up as part of the
    //    geometric repack.
    existing.midx_packs.strings().any(|pack_name| {
        !(include.has_string(pack_name)
            || contains_pack(base, pack_name)
            || geometry.pack[..geometry.split].iter().any(|p| pack_name == idx_name(p)))
    })
}

fn midx_included_packs(opts: &RepackWriteMidxOpts<'_>, base: Option<&Midx>) -> StringList {
    let (existing, geometry) = (opts.existing, opts.geometry);
    let mut include: StringList = StringList::new();
    let idx = |name: &[u8]| [name, b".idx"].concat();

    for name in existing.kept_packs.strings() {
        include.insert(idx(name));
    }
    for name in opts.names.strings() {
        include.insert([b"pack-", name, b".idx"].concat());
    }
    if geometry.split_factor != 0 {
        // The multi-pack index never refers to packfiles part
        // of an alternate object database, so we skip these.
        // While git-multi-pack-index(1) would silently ignore
        // them anyway, this allows us to skip executing the
        // command completely when we have only non-local
        // packfiles.
        for p in geometry.pack[geometry.split..].iter().filter(|p| p.pack_local.get()) {
            include.insert(idx_name(p));
        }
    } else {
        for item in existing.non_kept_packs.iter().filter(|item| !existing_pack_is_marked_for_deletion(item)) {
            include.insert(idx(&item.string));
        }
    }

    // Modern versions of Git (with the appropriate
    // configuration setting) will write new copies of
    // once-cruft objects when doing a --geometric repack.
    //
    // If the MIDX has no cruft pack, new packs written
    // during a --geometric repack will not rely on the
    // cruft pack to form a reachability closure, so we can
    // avoid including them in the MIDX in that case.
    if opts.midx_must_contain_cruft
        || geometry.split_factor == 0 && !existing.kept_packs.is_empty()
        || midx_has_unknown_packs(&include, geometry, existing, base)
    {
        // If there are one or more unknown pack(s) present (see
        // midx_has_unknown_packs() for what makes a pack
        // "unknown") in the MIDX before the repack, keep them
        // as they may be required to form a reachability
        // closure if the MIDX is bitmapped.
        //
        // For example, a cruft pack can be required to form a
        // reachability closure if the MIDX is bitmapped and one
        // or more of the bitmap's selected commits reaches a
        // once-cruft object that was later made reachable.
        //
        // Kept packs may also depend on cruft objects, since
        // they are included above without necessarily being
        // traversed by a non-geometric repack.
        //
        // Packs are only marked for deletion by an all-into-one repack.
        for item in existing.cruft_packs.iter().filter(|item| !existing_pack_is_marked_for_deletion(item)) {
            include.insert(idx(&item.string));
        }
    }
    include
}

/// Remove any pack bitmaps corresponding to packs which are now
/// included in the MIDX.
fn remove_redundant_bitmaps(include: &StringList, packdir: &[u8]) {
    for name in include.strings() {
        let path = [packdir, b"/", name.strip_suffix(b".idx").unwrap_or(name), b".bitmap"].concat();
        if unlink(&path) != 0 && errno() != libc::ENOENT {
            warning_errno!("could not remove stale bitmap: {}", b(&path));
        }
    }
}

fn repack_prepare_midx_command(opts: &RepackWriteMidxOpts<'_>, subcommand: &str) -> ChildProcess {
    let mut cmd = ChildProcess::new();
    cmd.git_cmd = true;
    cmd.args(["multi-pack-index", subcommand]);
    cmd.arg(if opts.show_progress { "--progress" } else { "--no-progress" });
    if opts.write_bitmaps {
        cmd.arg("--bitmap");
    }
    cmd
}

fn repack_fill_midx_stdin_packs(cmd: &mut ChildProcess, include: &StringList, out: Option<&mut StringList>) -> i32 {
    cmd.arg("--stdin-packs");
    let mut in_buf = Vec::new();
    for name in include.strings() {
        in_buf.extend([name, b"\n"].concat());
    }
    let Some(out) = out else { return pipe_command(cmd, Some(&in_buf), None, None) };
    let mut out_buf = Vec::new();
    let ret = pipe_command(cmd, Some(&in_buf), Some((&mut out_buf, 0)), None);
    out.split_f(&out_buf, b"\n", None, STRING_LIST_SPLIT_NONEMPTY);
    ret
}

fn write_midx_included_packs(opts: &RepackWriteMidxOpts<'_>) -> i32 {
    let include = midx_included_packs(opts, None);
    let mut ret = 0;
    if !include.is_empty() {
        let mut cmd = repack_prepare_midx_command(opts, "write");
        if let Some(preferred) = opts.geometry.preferred_pack() {
            cmd.arg([b"--preferred-pack=", preferred.basename()].concat());
        } else {
            // The largest pack was repacked, meaning that either
            // one or two packs exist depending on whether the
            // repository has a cruft pack or not.
            //
            // Select the non-cruft one as preferred to encourage
            // pack-reuse among packs containing reachable objects
            // over unreachable ones.
            //
            // (Note we could write multiple packs here if
            // `--max-pack-size` was given, but any one of them
            // will suffice, so pick the first one.)
            //
            // If no packs were kept, and no packs were written, the
            // only thing remaining are .keep packs (unless
            // --pack-kept-objects was given), and none is preferred.
            let is_cruft = |pack: &GeneratedPack| pack.has_ext(".mtimes");
            if let Some(item) = opts.names.iter().find(|item| !item.util.as_ref().is_some_and(is_cruft)) {
                cmd.arg([b"--preferred-pack=pack-", &item.string[..], b".pack"].concat());
            }
        }
        if let Some(refs_snapshot) = opts.refs_snapshot {
            cmd.arg([b"--refs-snapshot=", refs_snapshot].concat());
        }
        ret = repack_fill_midx_stdin_packs(&mut cmd, &include, None);
    }
    if ret == 0 && opts.write_bitmaps {
        remove_redundant_bitmaps(&include, opts.packdir);
    }
    ret
}

enum StepKind {
    Copy(Midx),
    Write { packs: StringList, preferred_pack: Option<Vec<u8>> },
    Compact { from: Midx, to: Midx },
}

/// `struct midx_compaction_step`
struct MidxCompactionStep {
    kind: StepKind,
    csum: Option<Vec<u8>>,
}

fn checksum_hex(m: &MultiPackIndex) -> Vec<u8> {
    m.checksum().to_string().into_bytes()
}

/// `u32` arithmetic that reports an overflow.
fn add_objects(objects_nr: &mut u32, nr: u32) -> Result<(), i32> {
    *objects_nr = objects_nr.checked_add(nr).ok_or_else(|| error!("too many objects in MIDX compaction step"))?;
    Ok(())
}

impl MidxCompactionStep {
    fn new(kind: StepKind) -> MidxCompactionStep {
        MidxCompactionStep { kind, csum: None }
    }

    /// `midx_compaction_step_base()`
    fn base(&self) -> Vec<u8> {
        match &self.kind {
            StepKind::Copy(m) | StepKind::Compact { to: m, .. } => checksum_hex(m),
            StepKind::Write { .. } => BUG!("cannot use WRITE step as a base"),
        }
    }

    /// `midx_compaction_step_exec()`
    fn exec(&mut self, opts: &RepackWriteMidxOpts<'_>, base: Option<&[u8]>) -> i32 {
        match &self.kind {
            StepKind::Copy(m) => {
                self.csum = Some(checksum_hex(m));
                0
            }
            StepKind::Write { packs, preferred_pack } => {
                if packs.is_empty() {
                    return error!("no packs to write MIDX during compaction");
                }
                let mut cmd = repack_prepare_midx_command(opts, "write");
                cmd.args(["--incremental", "--no-write-chain-file"]);
                cmd.arg([b"--base=", base.unwrap_or(b"none")].concat());
                if let Some(name) = preferred_pack {
                    cmd.arg([b"--preferred-pack=", name.strip_suffix(b".idx").unwrap_or(name), b".pack"].concat());
                }

                let mut hash: StringList = StringList::new();
                let ret = repack_fill_midx_stdin_packs(&mut cmd, packs, Some(&mut hash));
                if hash.len() != 1 {
                    return error!("expected exactly one line during MIDX write, got: {}", hash.len());
                }
                self.csum = hash.items.pop().map(|item| item.string);
                ret
            }
            StepKind::Compact { from, to } => {
                let mut cmd = repack_prepare_midx_command(opts, "compact");
                cmd.args(["--incremental", "--no-write-chain-file"]).args([checksum_hex(from), checksum_hex(to)]);
                cmd.out = -1;
                let ret = start_command(&mut cmd);
                if ret != 0 {
                    return ret;
                }

                let mut out = Stream::from_fd(cmd.out);
                let mut line = Vec::new();
                while getdelim(&mut line, &mut out, b'\n') {
                    if self.csum.is_some() {
                        let ret = error!("unexpected MIDX output: '{}'", b(&line));
                        out.close();
                        finish_command(&mut cmd);
                        return ret;
                    }
                    self.csum = Some(line.clone());
                }
                let ret = finish_command(&mut cmd);
                out.close();
                ret
            }
        }
    }
}

/// `midx_compaction_step_include_packs()`
fn include_packs(
    packs: &mut StringList,
    objects_nr: &mut u32,
    opts: &RepackWriteMidxOpts<'_>,
    base: Option<&Midx>,
) -> Result<(), i32> {
    let store = opts.existing.repo.objects().source().files().primary().packed;
    let include = midx_included_packs(opts, base);
    packs.sort();
    for name in include.strings() {
        if packs.has_string(name) || contains_pack(base, name) {
            continue;
        }
        let path = [opts.packdir, b"/", name].concat();
        let Some(p) = store.load_pack(&path, true).filter(|p| p.open_pack_index()) else {
            return Err(error!("cannot open index for {}", b(&path)));
        };
        add_objects(objects_nr, p.num_objects.get())?;
        packs.insert(name);
    }
    Ok(())
}

/// Build an append-only MIDX plan: a single WRITE step for packs not
/// already in the chain, plus COPY steps for every existing layer. No
/// compaction or merging is performed.
fn repack_make_midx_append_plan(opts: &RepackWriteMidxOpts<'_>) -> Vec<MidxCompactionStep> {
    let odb = opts.existing.repo.objects();
    odb.reprepare();
    let m = odb.source().files().primary().packed.get_multi_pack_index();

    let mut packs = midx_included_packs(opts, m.as_ref());
    packs.items.retain(|item| !contains_pack(m.as_ref(), &item.string));
    let write = (!packs.is_empty()).then(|| StepKind::Write { packs, preferred_pack: None });
    let layers = std::iter::successors(m, |m| m.base_midx.clone());
    write.into_iter().chain(layers.map(StepKind::Copy)).map(MidxCompactionStep::new).collect()
}

/// Leaves the region when it is dropped, as errors return early.
struct Region(&'static str, &'static Repository);

impl Region {
    fn enter(label: &'static str, repo: &'static Repository) -> Region {
        trace2::region_enter("repack", label, Some(repo));
        Region(label, repo)
    }
}

impl Drop for Region {
    fn drop(&mut self) {
        trace2::region_leave("repack", self.0, Some(self.1));
    }
}

fn repack_make_midx_compaction_plan(opts: &RepackWriteMidxOpts<'_>) -> Result<Vec<MidxCompactionStep>, i32> {
    let (repo, geometry) = (opts.existing.repo, opts.geometry);
    let data = |key: &str, value: &[u8]| trace2::data_string("repack", Some(repo), key, value);
    let data_nr = |key: &str, value: u32| trace2::data_intmax("repack", Some(repo), key, i64::from(value));
    let truth = |v: bool| if v { &b"true"[..] } else { b"false" };
    let mut steps = Vec::new();
    let _region = Region::enter("make_midx_compaction_plan", repo);

    repo.objects().reprepare();
    let mut m = repo.objects().source().files().primary().packed.get_multi_pack_index();
    if let Some(m) = &m {
        for i in 0..m.num_packs + m.num_packs_in_base {
            if !m.prepare_midx_pack(i) {
                return Err(error!("could not load pack {} from MIDX", i));
            }
        }
    }

    let region_write = Region::enter("steps:write", repo);

    // The first MIDX in the resulting chain is always going to be
    // new.
    //
    // At a minimum, it will include all of the newly written packs.
    // If there is an existing MIDX whose tip layer contains packs
    // that were repacked, it will also include any of its packs
    // which were *not* rolled up as part of the geometric repack
    // (if any), and the previous tip will be replaced.
    //
    // It may grow to include the packs from zero or more MIDXs from
    // the old chain, beginning either at the old tip (if the MIDX
    // was *not* rewritten) or the old tip's base MIDX layer
    // (otherwise).
    let mut packs: StringList = StringList::new();
    let mut preferred_pack = None;
    let mut objects_nr = 0;

    for name in opts.names.strings() {
        let name = [b"pack-", name, b".idx"].concat();
        data("include:fresh", &name);
        packs.append(name);
    }
    for p in &geometry.pack[..geometry.split] {
        add_objects(&mut objects_nr, p.num_objects.get())?;
    }
    data_nr("include:fresh:objects_nr", objects_nr);

    // Now handle any existing packs which were *not* rewritten.
    //
    // The list of packs in opts.geometry only contains MIDX'd
    // packs from the newest layer when that layer has more than
    // 'repack.midxNewLayerThreshold' number of packs.
    //
    // If the MIDX tip was rewritten (that is, one or more of those
    // packs appear below the split line), then add all packs above
    // the split line to the new layer, as the old one is no longer
    // usable.
    //
    // If the MIDX tip was not rewritten (that is, all MIDX'd packs
    // from the youngest layer appear below the split line, or were
    // not included in the geometric repack at all because there
    // were too few of them), ignore them since we'll retain the
    // existing layer as-is.
    for (i, p) in geometry.pack.iter().enumerate().skip(geometry.split) {
        let name = idx_name(p);
        let in_midx = p.multi_pack_index.get();
        if in_midx && !geometry.midx_tip_rewritten {
            data("exclude:unmodified", &name);
            continue;
        }
        data("include:unmodified", &name);
        data("include:unmodified:midx", truth(in_midx));

        if in_midx || i == geometry.pack.len() - 1 {
            preferred_pack = Some(name.clone());
        }
        packs.append(name);
        add_objects(&mut objects_nr, p.num_objects.get())?;
    }
    data_nr("include:unmodified:objects_nr", objects_nr);

    // If the MIDX tip was rewritten, then we no longer consider it
    // a candidate for compaction, since it will not exist in the
    // MIDX chain being built.
    if geometry.midx_tip_rewritten {
        m = m.and_then(|m| m.base_midx.clone());
    }
    include_packs(&mut packs, &mut objects_nr, opts, m.as_ref())?;
    data("midx:rewrote-tip", truth(geometry.midx_tip_rewritten));

    let region_compact = Region::enter("compact", repo);

    // Compact additional MIDX layers into this proposed one until
    // the merging condition is violated.
    while let Some(layer) = &m {
        data("candidate", &checksum_hex(layer));

        if objects_nr < layer.num_objects / opts.midx_split_factor {
            // Stop compacting MIDX layer as soon as the
            // merged size is less than half the size of the
            // next layer in the chain.
            data("compact", b"violated");
            data_nr("objects_nr", objects_nr);
            data_nr("next_objects_nr", layer.num_objects);
            data_nr("split_factor", opts.midx_split_factor);
            break;
        }

        let Some(preferred_pack_idx) = layer.midx_preferred_pack() else {
            return Err(error!("could not find preferred pack for MIDX {}", b(&checksum_hex(layer))));
        };
        for i in layer.num_packs_in_base..layer.num_packs_in_base + layer.num_packs {
            let Some(p) = layer.nth_midxed_pack(i) else { BUG!("pack {} of the MIDX has been loaded", i) };
            let name = idx_name(p);
            data("midx:pack", &name);
            if i == preferred_pack_idx {
                preferred_pack = Some(name.clone());
            }
            packs.append(name);
        }
        add_objects(&mut objects_nr, layer.num_objects)?;
        m = layer.base_midx.clone();
    }

    data_nr("step:objects_nr", objects_nr);
    data_nr("step:packs_nr", packs.len() as u32);
    if !packs.is_empty() {
        // As long as there is at least one new pack to write
        // (and thus the MIDX is non-empty), add it to the plan.
        steps.push(MidxCompactionStep::new(StepKind::Write { packs, preferred_pack }));
    }
    drop(region_compact);
    drop(region_write);

    let _region_rest = Region::enter("steps:rest", repo);

    // Then start over, repeat, and either compact or keep as-is
    // each MIDX layer until we have exhausted the chain.
    //
    // Finally, evaluate the remainder of the chain (if any) and
    // either compact a sequence of adjacent layers, or keep
    // individual layers as-is according to the same merging
    // condition as above.
    while let Some(first) = m {
        let _region_step = Region::enter("step", repo);
        let mut next = first.clone();
        let mut objects_nr = 0;
        data("from", &checksum_hex(&first));

        loop {
            // If we are at the end of the MIDX
            // chain, there is nothing to compact.
            let mut proposed_objects_nr = objects_nr;
            add_objects(&mut proposed_objects_nr, next.num_objects)?;
            data("proposed", &checksum_hex(&next));
            data_nr("proposed:objects_nr", next.num_objects);
            let Some(base) = next.base_midx.clone() else { break };

            if proposed_objects_nr < base.num_objects / opts.midx_split_factor {
                // If there is a MIDX following this
                // one, but our accumulated size is less
                // than half of its size, compacting
                // them would violate the merging
                // condition, so stop here.
                data("compact:violated:at", &checksum_hex(&base));
                data_nr("compact:violated:at:objects_nr", base.num_objects);
                break;
            }

            // Otherwise, it is OK to compact the next layer
            // into this one. Do so, and then continue
            // through the remainder of the chain.
            objects_nr = proposed_objects_nr;
            data_nr("step:objects_nr", objects_nr);
            next = base;
        }

        m = next.base_midx.clone();
        let kind = if Rc::ptr_eq(&first, &next) {
            data("type", b"copy");
            StepKind::Copy(first)
        } else {
            data("to", &checksum_hex(&first));
            data("type", b"compact");
            StepKind::Compact { from: next, to: first }
        };
        steps.push(MidxCompactionStep::new(kind));
    }
    Ok(steps)
}

fn write_midx_incremental(opts: &RepackWriteMidxOpts<'_>) -> i32 {
    let repo = opts.existing.repo;
    let lock_name = get_midx_chain_filename(repo.objects().source().files().primary().packed);
    if safe_create_leading_directories(Some(repo), &lock_name).is_err() {
        die_errno!("unable to create leading directories of {}", b(&lock_name));
    }
    let mut lf = LockFile::default();
    lf.hold(repo, &lock_name, LOCK_DIE_ON_ERROR);
    lf.fdopen();

    let mut steps = if opts.geometry.split_factor != 0 {
        match repack_make_midx_compaction_plan(opts) {
            Ok(steps) => steps,
            Err(_) => return error!("unable to generate compaction plan"),
        }
    } else {
        repack_make_midx_append_plan(opts)
    };

    for i in 0..steps.len() {
        let base = steps.get(i + 1).map(MidxCompactionStep::base);
        if steps[i].exec(opts, base.as_deref()) < 0 {
            return error!("unable to execute compaction step {}", i);
        }
    }

    let Some(out) = lf.fp() else { BUG!("the lock file has been opened") };
    let mut keep_hashes = Vec::new();
    for (i, step) in steps.into_iter().enumerate().rev() {
        let Some(csum) = step.csum else { BUG!("missing result for compaction step {}", i) };
        out.write(&[&csum, &b"\n"[..]].concat());
        keep_hashes.push(csum);
    }

    // Unlike in C, no layer is removed if the new chain is not in place.
    if !lf.commit() {
        return error_errno!("unable to write multi-pack-index chain file");
    }
    clear_incremental_midx_files(repo, Some(&keep_hashes));
    0
}

pub fn repack_write_midx(opts: &RepackWriteMidxOpts<'_>) -> i32 {
    match opts.mode {
        RepackWriteMidxMode::None => BUG!("write_midx mode is NONE?"),
        RepackWriteMidxMode::Default => write_midx_included_packs(opts),
        RepackWriteMidxMode::Incremental => write_midx_incremental(opts),
    }
}
