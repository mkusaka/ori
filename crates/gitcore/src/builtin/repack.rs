//! `git repack`. Ported from builtin/repack.c.

use crate::config::{git_config_bool, git_config_int, git_config_string, repo_config};
use crate::environment::{fspathcmp, git_default_config};
use crate::list_objects_filter_options::{ListObjectsFilterChoice, opt_parse_list_objects_filter};
use crate::midx::MIDX_WRITE_INCREMENTAL;
use crate::midx_write::write_midx_file;
use crate::oidset::OidSet;
use crate::pager::isatty;
use crate::parse::git_env_bool;
use crate::parse_options::*;
use crate::parse_options_cb::{opt_quiet, opt_string_list};
use crate::promisor_remote::repo_has_promisor_remote;
use crate::prune_packed::{PRUNE_PACKED_VERBOSE, prune_packed_objects};
use crate::repack::{
    ExistingPacks, GeneratedPack, PackObjectsArgs, WritePackOpts, finish_pack_objects_cmd, prepare_pack_objects,
};
use crate::repack_cruft::write_cruft_pack;
use crate::repack_filtered::{enumerate_promisor_blobs, write_filtered_pack};
use crate::repack_geometry::PackGeometry;
use crate::repack_midx::{RepackWriteMidxMode, RepackWriteMidxOpts, midx_snapshot_refs, repack_write_midx};
use crate::repack_promisor::{pack_geometry_repack_promisors, repack_promisor_objects};
use crate::repository::{Repository, the_repository};
use crate::run_command::{ChildProcess, start_command};
use crate::server_info::update_server_info;
use crate::shallow::{PRUNE_QUICK, is_repository_shallow, prune_shallow};
use crate::stdio::Stream;
use crate::string_list::StringList;
use crate::tempfile::xmks_tempfile;
use crate::usage::b;
use crate::wt_status::wt_status_get_state;
use std::cell::{Cell, RefCell};

mod order;

struct Replacement<'a, F> {
    repo: &'static Repository,
    names: &'a mut StringList<GeneratedPack>,
    existing: &'a mut ExistingPacks,
    geometry: &'a PackGeometry,
    packdir: &'a [u8],
    packtmp: &'a [u8],
    incremental_midx: bool,
    show_progress: bool,
    refresh: F,
}

impl<F: FnMut(&StringList<GeneratedPack>, &mut ExistingPacks) -> i32> order::Batch for Replacement<'_, F> {
    fn count(&self) -> usize {
        self.names.items.len()
    }

    fn install(&mut self, i: usize) {
        let item = &mut self.names.items[i];
        let Some(pack) = &mut item.util else { BUG!("the pack '{}' has no files", b(&item.string)) };
        pack.install(&item.string, self.packdir, self.packtmp);
    }

    fn refresh(&mut self) -> i32 {
        (self.refresh)(self.names, self.existing)
    }

    fn retire(&mut self) {
        self.existing.remove_redundant(self.packdir, self.incremental_midx);
        if self.geometry.split_factor != 0 {
            self.geometry.remove_redundant(self.names, self.existing, self.packdir, self.incremental_midx);
        }
    }

    fn prune(&mut self) {
        prune_packed_objects(self.repo, if self.show_progress { PRUNE_PACKED_VERBOSE } else { 0 });
    }
}

// Bits of `pack_everything`
const ALL_INTO_ONE: i32 = 1;
const LOOSEN_UNREACHABLE: i32 = 2;
const PACK_CRUFT: i32 = 4;

const USAGE: &[&str] = &["git repack [-a] [-A] [-d] [-f] [-F] [-l] [-n] [-q] [-b] [-m]\n\
     [--window=<n>] [--depth=<n>] [--threads=<n>] [--keep-pack=<pack-name>]\n\
     [--write-midx[=<mode>]] [--name-hash-version=<n>] [--path-walk]\n\
     [--filter=<filter-spec>] [--drop-filtered [--dry-run]]"];

const INCREMENTAL_BITMAP_CONFLICT_ERROR: &str = "Incremental repacks are incompatible with bitmap indexes.  Use\n\
     --no-write-bitmap-index or disable the pack.writeBitmaps configuration.";

const DEFAULT_MIDX_SPLIT_FACTOR: i32 = 2;
const DEFAULT_MIDX_NEW_LAYER_THRESHOLD: i32 = 8;

struct Config {
    po_args: PackObjectsArgs,
    cruft_po_args: PackObjectsArgs,
    midx_split_factor: i32,
    midx_new_layer_threshold: i32,
    /// `None` if a bitmap is written where that is possible
    write_bitmaps: Option<bool>,
    use_delta_islands: bool,
    run_update_server_info: bool,
    midx_must_contain_cruft: bool,
}

impl Config {
    /// `repack_config()`
    fn read(repo: &'static Repository) -> Config {
        let mut c = Config {
            po_args: PackObjectsArgs::default(),
            cruft_po_args: PackObjectsArgs::default(),
            midx_split_factor: DEFAULT_MIDX_SPLIT_FACTOR,
            midx_new_layer_threshold: DEFAULT_MIDX_NEW_LAYER_THRESHOLD,
            write_bitmaps: None,
            use_delta_islands: false,
            run_update_server_info: true,
            midx_must_contain_cruft: true,
        };
        repo_config(Some(repo), &mut |k, v, kvi| {
            match k {
                b"repack.usedeltabaseoffset" => c.po_args.delta_base_offset = git_config_bool(k, v),
                b"repack.packkeptobjects" => c.po_args.pack_kept_objects = Some(git_config_bool(k, v)),
                b"repack.writebitmaps" | b"pack.writebitmaps" => c.write_bitmaps = Some(git_config_bool(k, v)),
                b"repack.usedeltaislands" => c.use_delta_islands = git_config_bool(k, v),
                b"repack.updateserverinfo" => c.run_update_server_info = git_config_bool(k, v),
                b"repack.cruftwindow" => return git_config_string(&mut c.cruft_po_args.window, k, v),
                b"repack.cruftwindowmemory" => return git_config_string(&mut c.cruft_po_args.window_memory, k, v),
                b"repack.cruftdepth" => return git_config_string(&mut c.cruft_po_args.depth, k, v),
                b"repack.cruftthreads" => return git_config_string(&mut c.cruft_po_args.threads, k, v),
                b"repack.midxmustcontaincruft" => c.midx_must_contain_cruft = git_config_bool(k, v),
                b"repack.midxsplitfactor" => c.midx_split_factor = git_config_int(k, v, kvi),
                b"repack.midxnewlayerthreshold" => c.midx_new_layer_threshold = git_config_int(k, v, kvi),
                _ => return git_default_config(k, v, kvi),
            }
            0
        });
        c
    }
}

/// Whether a merge, rebase, am, cherry-pick, revert or bisect is in progress.
fn operation_in_progress(repo: &'static Repository) -> bool {
    let state = wt_status_get_state(repo, false);
    state.merge_in_progress
        || state.revert_in_progress
        || state.rebase_in_progress
        || state.bisect_in_progress
        || state.cherry_pick_in_progress
        || state.am_in_progress
        || state.rebase_interactive_in_progress
}

/// The objects to be dropped from the repository, because the filter leaves them
/// out.
fn find_objects_to_drop(repo: &'static Repository, args: &PackObjectsArgs, given_bitmaps: bool) -> Result<OidSet, i32> {
    // Only blob:limit=<n> is supported for now. Reject other
    // filter choices early, before walking the object database.
    if !matches!(args.filter_options.choice, ListObjectsFilterChoice::BlobLimit(_)) {
        die!("--drop-filtered only supports --filter=blob:limit=<n> for now");
    }

    // An explicit -b on the command line is a conflict we have to
    // report; a bitmap setting from config is silently overridden
    // for the duration of the command.
    if given_bitmaps {
        die!("options '{}' and '{}' cannot be used together", "--drop-filtered", "--write-bitmap-index");
    }

    // Without a promisor remote there is nowhere to re-fetch the
    // dropped objects from, so dropping them would be permanent
    // data loss.
    if !repo_has_promisor_remote(repo) {
        die!("--drop-filtered requires a promisor remote");
    }

    // Refuse to run while another operation is in progress. A
    // dropped object would just be lazily re-fetched when the
    // operation resumes, but triggering a network fetch in the
    // middle of a half-finished
    // merge/rebase/cherry-pick/revert/bisect is a poor
    // experience, so this is a UX convenience rather than a
    // safety measure. Bare repositories have no such state, so
    // the check is skipped there.
    if !repo.is_bare() && operation_in_progress(repo) {
        die!(
            "--drop-filtered cannot be used while another operation (merge, rebase, am, \
             cherry-pick, revert, or bisect) is in progress"
        );
    }

    let mut drop_oids = OidSet::default();
    let ret = enumerate_promisor_blobs(repo, &args.filter_options, &mut drop_oids);
    if ret != 0 {
        return Err(ret);
    }

    // Refuse to drop blobs that the current index references.
    // Such a blob would only be lazily re-fetched by the next
    // command that touches the worktree, so dropping it reclaims
    // nothing. This guard just avoids that churn. Bare
    // repositories have no index, so the check is skipped there.
    if !repo.is_bare() && !drop_oids.is_empty() {
        repo.read_index();
        for ce in repo.index().cache.borrow().iter() {
            if drop_oids.contains(&ce.oid()) {
                die!("cannot drop '{}' ({}): it is referenced by the current index", b(ce.name()), ce.oid());
            }
        }
    }
    Ok(drop_oids)
}

/// Tells pack-objects which packs are to be rolled up.
fn write_geometry(
    in_: &mut Stream,
    geometry: &PackGeometry,
    existing: &ExistingPacks,
    keep_pack_list: &StringList,
    pack_kept_objects: bool,
    midx_must_contain_cruft: bool,
) {
    // Assume non-MIDX'd packs are not necessarily closed under
    // reachability.
    let marker = |name: &[u8]| if midx_must_contain_cruft || existing.midx_packs.has_string(name) { '^' } else { '!' };

    // The resulting pack should contain all objects in packs that
    // are going to be rolled up, but exclude objects in packs which
    // are being left alone.
    let (rolled_up, left) = geometry.pack.split_at(geometry.split);
    for p in rolled_up {
        in_.printf(format_args!("{}\n", b(p.basename())));
    }
    for p in left {
        in_.printf(format_args!("{}{}\n", marker(p.basename()), b(p.basename())));
    }
    if !midx_must_contain_cruft {
        for name in existing.kept_packs.strings() {
            let name = [name, b".pack"].concat();
            if pack_kept_objects && !keep_pack_list.has_string(&name) {
                continue;
            }
            // Exclusions override any inclusion above.
            in_.printf(format_args!("{}{}\n", marker(&name), b(&name)));
        }
    }
}

pub fn cmd_repack(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let repo = the_repository();
    let config = RefCell::new(Config::read(repo));
    macro_rules! field {
        ($($name:ident).+) => {
            Field { owner: &config, get: |config: &mut Config| &mut config.$($name).+ }
        };
    }
    let pack_everything = Cell::new(0);
    let write_bitmaps_given = Cell::new(false);
    let [delete_redundant, keep_unreachable, drop_filtered, dry_run] = std::array::from_fn(|_| Cell::new(false));
    let [unpack_unreachable, cruft_expiration, expire_to, filter_to] = std::array::from_fn(|_| RefCell::new(None));
    let [opt_window, opt_window_memory, opt_depth, opt_threads] = std::array::from_fn(|_| RefCell::new(None));
    let filter_options = RefCell::default();
    let keep_pack_list = RefCell::new(StringList::with_cmp(fspathcmp));
    let combine_cruft_below_size = Cell::new(0u64);
    let split_factor = Cell::new(0);
    let write_midx = Cell::new(RepackWriteMidxMode::None);

    let options = [
        opt_bit(b'a', "", &pack_everything, "pack everything in a single pack", ALL_INTO_ONE),
        opt_bit(
            b'A',
            "",
            &pack_everything,
            "same as -a, and turn unreachable objects loose",
            LOOSEN_UNREACHABLE | ALL_INTO_ONE,
        ),
        opt_bit(0, "cruft", &pack_everything, "same as -a, pack unreachable cruft objects separately", PACK_CRUFT),
        opt_string(
            0,
            "cruft-expiration",
            &cruft_expiration,
            "approxidate",
            "with --cruft, expire objects older than this",
        ),
        opt_unsigned(
            0,
            "combine-cruft-below-size",
            &combine_cruft_below_size,
            "with --cruft, only repack cruft packs smaller than this",
        ),
        opt_unsigned(
            0,
            "max-cruft-size",
            field!(cruft_po_args.max_pack_size),
            "with --cruft, limit the size of new cruft packs",
        ),
        opt_bool(b'd', "", &delete_redundant, "remove redundant packs, and run git-prune-packed"),
        opt_bool(b'f', "", field!(po_args.no_reuse_delta), "pass --no-reuse-delta to git-pack-objects"),
        opt_bool(b'F', "", field!(po_args.no_reuse_object), "pass --no-reuse-object to git-pack-objects"),
        opt_integer(
            0,
            "name-hash-version",
            field!(po_args.name_hash_version),
            "specify the name hash version to use for grouping similar objects by path",
        ),
        opt_bool(0, "path-walk", field!(po_args.path_walk), "pass --path-walk to git-pack-objects"),
        opt_negbit(b'n', "", field!(run_update_server_info), "do not run git-update-server-info", true),
        opt_quiet(field!(po_args.quiet), "be quiet"),
        opt_bool(b'l', "local", field!(po_args.local), "pass --local to git-pack-objects"),
        opt_callback(b'b', "write-bitmap-index", "", "write bitmap index", |_, arg, unset| {
            bug_on_opt_arg(arg);
            config.borrow_mut().write_bitmaps = Some(!unset);
            write_bitmaps_given.set(true);
            0
        })
        .flags(PARSE_OPT_NOARG),
        opt_bool(b'i', "delta-islands", field!(use_delta_islands), "pass --delta-islands to git-pack-objects"),
        opt_string(
            0,
            "unpack-unreachable",
            &unpack_unreachable,
            "approxidate",
            "with -A, do not loosen objects older than this",
        ),
        opt_bool(b'k', "keep-unreachable", &keep_unreachable, "with -a, repack unreachable objects"),
        opt_string(0, "window", &opt_window, "n", "size of the window used for delta compression"),
        opt_string(
            0,
            "window-memory",
            &opt_window_memory,
            "bytes",
            "same as the above, but limit memory size instead of entries count",
        ),
        opt_string(0, "depth", &opt_depth, "n", "limits the maximum delta depth"),
        opt_string(0, "threads", &opt_threads, "n", "limits the maximum number of threads"),
        opt_unsigned(0, "max-pack-size", field!(po_args.max_pack_size), "maximum size of each packfile"),
        opt_parse_list_objects_filter(&filter_options),
        opt_bool(
            0,
            "pack-kept-objects",
            field!(po_args.pack_kept_objects),
            "repack objects in packs marked with .keep",
        ),
        opt_string_list(0, "keep-pack", &keep_pack_list, "name", "do not repack this pack"),
        opt_integer(b'g', "geometric", &split_factor, "find a geometric progression with factor <N>"),
        opt_callback(0, "write-midx", "mode", "write a multi-pack index of the resulting packs", |opt, arg, unset| {
            write_midx.set(match arg {
                _ if unset => RepackWriteMidxMode::None,
                None | Some(b"") => RepackWriteMidxMode::Default,
                Some(b"incremental") => RepackWriteMidxMode::Incremental,
                Some(arg) => return error!("unknown value for {}: {}", b(opt.long()), b(arg)),
            });
            0
        })
        .flags(PARSE_OPT_OPTARG),
        opt_callback(b'm', "", "", "write a multi-pack index of the resulting packs", |_, _, unset| {
            write_midx.set(if unset { RepackWriteMidxMode::None } else { RepackWriteMidxMode::Default });
            0
        })
        .flags(PARSE_OPT_NOARG | PARSE_OPT_HIDDEN),
        opt_string(0, "expire-to", &expire_to, "dir", "pack prefix to store a pack containing pruned objects"),
        opt_string(0, "filter-to", &filter_to, "dir", "pack prefix to store a pack containing filtered out objects"),
        opt_bool(0, "drop-filtered", &drop_filtered, "delete filtered out objects (requires --filter)"),
        opt_bool(0, "dry-run", &dry_run, "only show which objects would be dropped"),
    ];
    parse_options(&mut args, prefix, &options, USAGE, 0);
    drop(options);

    let Config {
        mut po_args,
        mut cruft_po_args,
        midx_split_factor,
        midx_new_layer_threshold,
        mut write_bitmaps,
        use_delta_islands,
        run_update_server_info,
        mut midx_must_contain_cruft,
    } = config.into_inner();
    let mut pack_everything = pack_everything.get();
    let mut delete_redundant = delete_redundant.get();
    let (keep_unreachable, drop_filtered) = (keep_unreachable.get(), drop_filtered.get());
    let [unpack_unreachable, cruft_expiration, expire_to, filter_to] =
        [unpack_unreachable, cruft_expiration, expire_to, filter_to].map(RefCell::into_inner);
    let mut keep_pack_list = keep_pack_list.into_inner();
    let mut geometry = PackGeometry { split_factor: split_factor.get(), ..Default::default() };
    let write_midx = write_midx.get();
    po_args.filter_options = filter_options.into_inner();
    let filtered = po_args.filter_options.choice != ListObjectsFilterChoice::Disabled;

    po_args.window = opt_window.into_inner();
    po_args.window_memory = opt_window_memory.into_inner();
    po_args.depth = opt_depth.into_inner();
    po_args.threads = opt_threads.into_inner();

    die_for_incompatible_opts(&[(drop_filtered, "--drop-filtered"), (filter_to.is_some(), "--filter-to")]);

    if dry_run.get() && !drop_filtered {
        die!("--dry-run only takes effect with --drop-filtered");
    }

    let mut drop_oids = None;
    if drop_filtered {
        if !filtered {
            die!("--drop-filtered requires --filter");
        }
        if pack_everything & ALL_INTO_ONE == 0 {
            die!("--drop-filtered requires -a");
        }
        let given_bitmaps = write_bitmaps_given.get() && write_bitmaps == Some(true);
        let oids = match find_objects_to_drop(repo, &po_args, given_bitmaps) {
            Ok(oids) => oids,
            Err(ret) => return ret,
        };
        write_bitmaps = Some(false);

        // Dropping objects means rebuilding the promisor packs
        // without them and then removing the old packs, so the
        // redundant packs must be deleted. Imply -d.
        delete_redundant = true;

        if dry_run.get() {
            // Only list the candidates to be dropped; skip
            // the actual repack.
            oids.iter().for_each(|oid| printf!("{}\n", oid));
            return 0;
        }
        drop_oids = Some(oids);
    }

    if delete_redundant && repo.repository_format_precious_objects.get() {
        die!("cannot delete packs in a precious-objects repo");
    }

    die_for_incompatible_opts(&[
        (unpack_unreachable.is_some() || pack_everything & LOOSEN_UNREACHABLE != 0, "-A"),
        (keep_unreachable, "-k/--keep-unreachable"),
        (pack_everything & PACK_CRUFT != 0, "--cruft"),
    ]);

    let cruft = pack_everything & PACK_CRUFT != 0;
    if cruft {
        pack_everything |= ALL_INTO_ONE;
    }
    let all_into_one = pack_everything & ALL_INTO_ONE != 0;
    let midx = write_midx != RepackWriteMidxMode::None;
    let incremental_midx = write_midx == RepackWriteMidxMode::Incremental;

    if write_bitmaps.is_none() && !midx && (!all_into_one || !repo.is_bare()) {
        write_bitmaps = Some(false);
    }
    let pack_kept_objects = *po_args.pack_kept_objects.get_or_insert(write_bitmaps == Some(true) && !midx);

    if write_bitmaps != Some(false) && !all_into_one && !midx {
        die!(_(INCREMENTAL_BITMAP_CONFLICT_ERROR));
    }

    if write_bitmaps != Some(false) && po_args.local && repo.objects().has_alternates() {
        // When asked to do a local repack, but we have
        // packfiles that are inherited from an alternate, then
        // we cannot guarantee that the multi-pack-index would
        // have full coverage of all objects. We thus disable
        // writing bitmaps in that case.
        warning!("disabling bitmap writing, as some objects are not being packed");
        write_bitmaps = Some(false);
    }

    if midx_split_factor < 2 {
        die!("invalid value for {}: {}", "--midx-split-factor", midx_split_factor);
    }
    if midx_new_layer_threshold < 1 {
        die!("invalid value for {}: {}", "--midx-new-layer-threshold", midx_new_layer_threshold);
    }

    let objdir = repo.objects().source().base().path().to_vec();
    let refs_snapshot = (midx && write_bitmaps != Some(false)).then(|| {
        let mut snapshot = xmks_tempfile(&[&objdir[..], b"/bitmap-ref-tips_XXXXXX"].concat());
        midx_snapshot_refs(repo, &mut snapshot);
        snapshot
    });

    let packdir = mkpath!("{}/pack", b(&objdir));
    let packtmp_name = format!(".tmp-{}-pack", std::process::id());
    let packtmp = mkpath!("{}/{}", b(&packdir), packtmp_name);

    keep_pack_list.sort();
    let mut existing = ExistingPacks::collect(repo, &keep_pack_list);

    if geometry.split_factor != 0 {
        if pack_everything != 0 {
            die!("options '{}' and '{}' cannot be used together", "--geometric", "-A/-a");
        }
        if incremental_midx {
            geometry.midx_layer_threshold = Some(midx_new_layer_threshold as u32);
        }
        geometry.init(&existing, &po_args);
        geometry.split();
    }

    let mut names: StringList<GeneratedPack> = StringList::new();
    let mut cmd = ChildProcess::new();
    prepare_pack_objects(&mut cmd, &po_args, &packtmp);

    let show_progress = !po_args.quiet && isatty(2);

    cmd.arg("--keep-true-parents");
    // Geometric follow walks exclude these packs through stdin instead.
    if geometry.split_factor == 0 || midx_must_contain_cruft {
        for name in keep_pack_list.strings() {
            cmd.arg([b"--keep-pack=", name].concat());
        }
    }
    cmd.arg("--non-empty");
    if geometry.split_factor == 0 {
        // We need to grab all reachable objects, including those that
        // are reachable from reflogs and the index.
        //
        // When repacking into a geometric progression of packs,
        // however, we ask 'git pack-objects --stdin-packs', and it is
        // not about packing objects based on reachability but about
        // repacking all the objects in specified packs and loose ones
        // (indeed, --stdin-packs is incompatible with these options).
        cmd.args(["--all", "--reflog", "--indexed-objects"]);
    }
    if repo_has_promisor_remote(repo) {
        cmd.arg("--exclude-promisor-objects");
    }
    if !midx {
        match write_bitmaps {
            Some(true) => _ = cmd.arg("--write-bitmap-index"),
            None => _ = cmd.arg("--write-bitmap-index-quiet"),
            Some(false) => {}
        }
    }
    if use_delta_islands {
        cmd.arg("--delta-islands");
    }

    if all_into_one {
        repack_promisor_objects(repo, &po_args, &mut names, &packtmp, drop_oids.as_ref());

        if existing.has_non_kept() && delete_redundant && !cruft {
            for name in names.strings() {
                cmd.arg([b"--keep-pack=", packtmp_name.as_bytes(), b"-", name, b".pack"].concat());
            }
            if let Some(unpack_unreachable) = &unpack_unreachable {
                cmd.arg([b"--unpack-unreachable=", &unpack_unreachable[..]].concat());
            } else if pack_everything & LOOSEN_UNREACHABLE != 0 {
                cmd.arg("--unpack-unreachable");
            } else if keep_unreachable {
                cmd.arg("--keep-unreachable");
            }
        }

        if keep_unreachable && delete_redundant && !cruft {
            cmd.arg("--pack-loose-unreachable");
        }
    } else if geometry.split_factor != 0 {
        pack_geometry_repack_promisors(repo, &po_args, &geometry, &mut names, &packtmp);

        cmd.arg(if midx_must_contain_cruft { "--stdin-packs" } else { "--stdin-packs=follow" });
        cmd.arg("--unpacked");
    } else {
        // Incremental repacks do not copy already-packed objects,
        // so cruft packs may be required to form a reachability
        // closure for the MIDX.
        midx_must_contain_cruft = true;
        cmd.args(["--unpacked", "--incremental"]);
    }

    if filtered {
        cmd.arg([b"--filter=", po_args.filter_options.expand_spec()].concat());
    } else if filter_to.is_some() {
        die!("option '{}' can only be used along with '{}'", "--filter-to", "--filter");
    }

    if geometry.split_factor != 0 {
        cmd.in_ = -1;
    } else {
        cmd.no_stdin = true;
    }

    let ret = start_command(&mut cmd);
    if ret != 0 {
        return ret;
    }

    if geometry.split_factor != 0 {
        let mut in_ = Stream::from_fd(cmd.in_);
        write_geometry(&mut in_, &geometry, &existing, &keep_pack_list, pack_kept_objects, midx_must_contain_cruft);
        in_.close();
    }

    let opts = WritePackOpts { po_args: &po_args, destination: &packdir, packdir: &packdir, packtmp: &packtmp };
    let ret = finish_pack_objects_cmd(repo.hash_algo(), &opts, &mut cmd, &mut names);
    if ret != 0 {
        return ret;
    }

    let packed = repo.objects().source().files().primary().packed;
    if names.is_empty() {
        if !po_args.quiet {
            printf!("{}\n", tr!("Nothing new to pack."));
        }
        // If we didn't write any new packs, the non-cruft packs
        // may refer to once-unreachable objects in the cruft
        // pack(s).
        //
        // If there isn't already a MIDX, the one we write
        // must include the cruft pack(s), in case the
        // non-cruft pack(s) refer to once-cruft objects.
        //
        // If there is already a MIDX, we can punt here, since
        // midx_has_unknown_packs() will make the decision for
        // us.
        if packed.get_multi_pack_index().is_none() {
            midx_must_contain_cruft = true;
        }
    }

    if cruft {
        let inherit = |own: &mut Option<Vec<u8>>, other: &Option<Vec<u8>>| {
            if own.is_none() {
                own.clone_from(other);
            }
        };
        inherit(&mut cruft_po_args.window, &po_args.window);
        inherit(&mut cruft_po_args.window_memory, &po_args.window_memory);
        inherit(&mut cruft_po_args.depth, &po_args.depth);
        inherit(&mut cruft_po_args.threads, &po_args.threads);
        if cruft_po_args.max_pack_size == 0 {
            cruft_po_args.max_pack_size = po_args.max_pack_size;
        }
        cruft_po_args.local = po_args.local;
        cruft_po_args.quiet = po_args.quiet;
        cruft_po_args.delta_base_offset = po_args.delta_base_offset;
        cruft_po_args.pack_kept_objects = Some(false);

        let opts = WritePackOpts { po_args: &cruft_po_args, destination: &packtmp, ..opts };
        let below = combine_cruft_below_size.get();
        let ret = write_cruft_pack(&opts, cruft_expiration.as_deref(), below, &mut names, &mut existing);
        if ret != 0 {
            return ret;
        }

        if let Some(destination) = expire_to.as_deref().filter(|_| delete_redundant) {
            // If `--expire-to` is given with `-d`, it's possible
            // that we're about to prune some objects. With cruft
            // packs, pruning is implicit: any objects from existing
            // packs that weren't picked up by new packs are removed
            // when their packs are deleted.
            //
            // Generate an additional cruft pack, with one twist:
            // `names` now includes the name of the cruft pack
            // written in the previous step. So the contents of
            // _this_ cruft pack exclude everything contained in the
            // existing cruft pack (that is, all of the unreachable
            // objects which are no older than
            // `--cruft-expiration`).
            //
            // To make this work, there must be no expiration
            // so that this cruft pack doesn't actually prune any
            // objects. If there were one, this call would always
            // generate an empty pack (since every object not in the
            // cruft pack generated above will have an mtime older
            // than the expiration).
            //
            // Pretend we don't have a `--combine-cruft-below-size`
            // argument, since we're not selectively combining
            // anything based on size to generate the limbo cruft
            // pack, but rather removing all cruft packs from the
            // main repository regardless of size.
            let opts = WritePackOpts { destination, ..opts };
            let ret = write_cruft_pack(&opts, None, 0, &mut names, &mut existing);
            if ret != 0 {
                return ret;
            }
        }
    }

    if filtered && !drop_filtered {
        let opts = WritePackOpts { destination: filter_to.as_deref().unwrap_or(&packtmp), ..opts };
        let ret = write_filtered_pack(&opts, &existing, &mut names);
        if ret != 0 {
            return ret;
        }
    }

    names.sort();

    repo.objects().close();

    let ret = order::publish(
        &mut Replacement {
            repo,
            names: &mut names,
            existing: &mut existing,
            geometry: &geometry,
            packdir: &packdir,
            packtmp: &packtmp,
            incremental_midx,
            show_progress,
            refresh: |names: &StringList<GeneratedPack>, existing: &mut ExistingPacks| {
                if delete_redundant && all_into_one {
                    if incremental_midx {
                        existing.retain_midx_packs();
                    }
                    existing.mark_for_deletion(names);
                }
                if midx {
                    let ret = repack_write_midx(&RepackWriteMidxOpts {
                        existing,
                        geometry: &geometry,
                        names,
                        refs_snapshot: refs_snapshot.as_ref().map(|snapshot| snapshot.path()),
                        packdir: &packdir,
                        show_progress,
                        write_bitmaps: write_bitmaps == Some(true),
                        midx_must_contain_cruft,
                        midx_split_factor: midx_split_factor as u32,
                        mode: write_midx,
                    });
                    if ret != 0 {
                        return ret;
                    }
                }
                repo.objects().reprepare();
                0
            },
        },
        delete_redundant,
    );
    if ret != 0 {
        return ret;
    }

    if delete_redundant
        && !keep_unreachable
        && (pack_everything & LOOSEN_UNREACHABLE == 0 || unpack_unreachable.is_some())
        && is_repository_shallow(repo)
    {
        prune_shallow(PRUNE_QUICK);
    }

    if run_update_server_info {
        update_server_info(repo, false);
    }

    if git_env_bool("GIT_TEST_MULTI_PACK_INDEX", false) {
        let incremental = git_env_bool("GIT_TEST_MULTI_PACK_INDEX_WRITE_INCREMENTAL", false);
        write_midx_file(packed, None, None, if incremental { MIDX_WRITE_INCREMENTAL } else { 0 });
    }
    0
}
