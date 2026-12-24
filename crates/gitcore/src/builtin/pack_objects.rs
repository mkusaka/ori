//! `git pack-objects`. Ported from builtin/pack-objects.c.

mod enumerate;
mod search;
mod select;
mod write;

use crate::alloc::CommitRef;
use crate::config::{config_error_nonbool, git_config_bool, git_config_int, git_config_ulong, repo_config};
use crate::cstdlib::StrCase;
use crate::date::approxidate;
use crate::delta_islands::DeltaIslands;
use crate::environment::{GRAFTS_KEEP_TRUE_PARENTS, PACK_SIZE_LIMIT_CFG, fspathcmp, git_default_config};
use crate::environment::{Z_BEST_COMPRESSION, Z_DEFAULT_COMPRESSION};
use crate::ewah::Bitmap;
use crate::gettext::Translated;
use crate::hash::ObjectId;
use crate::hex::parse_oid_hex;
use crate::list_objects_filter_options::{
    ListObjectsFilterChoice, ListObjectsFilterOptions, opt_parse_list_objects_filter,
};
use crate::midx::BitmappedPack;
use crate::object::ObjectType;
use crate::oidmap::OidMap;
use crate::oidset::OidSet;
use crate::pack_bitmap::{BITMAP_OPT_HASH_CACHE, BITMAP_OPT_LOOKUP_TABLE, BitmapIndex};
use crate::pack_objects::{
    DEFAULT_DELTA_CACHE_SIZE, OE_DEPTH_BITS, OE_Z_DELTA_BITS, ObjectEntry, PackingData, pack_name_hash,
    pack_name_hash_v2,
};
use crate::pack_write::{PackIdxOption, WRITE_REV};
use crate::packfile::{DO_CHECK_PACKED_OBJECT_CRC, PackCursor, repo_packs, unpack_object_header_buffer};
use crate::pager::isatty;
use crate::parse::{git_env_bool, git_env_ulong, git_parse_maybe_bool_text, strtoumax};
use crate::parse_options::*;
use crate::parse_options_cb::opt_string_list;
use crate::path_walk::path_walk_filter_compatible;
use crate::progress::{Progress, start_progress};
use crate::replace_object::disable_replace_refs;
use crate::repository::{Repository, the_repository};
use crate::revision::RevInfo;
use crate::shallow::is_repository_shallow;
use crate::string_list::StringList;
use crate::thread_utils::online_cpus;
use crate::trace2;
use crate::usage::b;
use select::PreferredBase;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::Ordering::Relaxed;
use write::ReusedChunks;

const USAGE: &[&str] =
    &["git pack-objects [-q | --progress | --all-progress] [--all-progress-implied]\n                 \
     [--no-reuse-delta] [--delta-base-offset] [--non-empty]\n                 \
     [--local] [--incremental] [--window=<n>] [--depth=<n>]\n                 \
     [--revs [--unpacked | --all]] [--keep-pack=<pack-name>]\n                 \
     [--cruft] [--cruft-expiration=<time>]\n                 \
     [--stdout [--filter=<filter-spec>] | <base-name>]\n                 \
     [--shallow] [--keep-true-parents] [--[no-]sparse]\n                 \
     [--name-hash-version=<n>] [--path-walk] < <object-list>"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum PackReuse {
    No,
    Single,
    Multi,
}

/// `enum missing_action`
#[derive(Clone, Copy, PartialEq, Eq)]
enum MissingAction {
    /// fail if any missing objects are encountered
    Error,
    /// silently allow ALL missing objects
    AllowAny,
    /// silently allow all missing PROMISOR objects
    AllowPromisor,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StdinPacksMode {
    None,
    Standard,
    Follow,
}

/// Values of `write_bitmap_index`; it is 0 if no bitmap is written.
const WRITE_BITMAP_QUIET: i32 = 1;
const WRITE_BITMAP_TRUE: i32 = 2;

/// The options. Those which change later on are copied to [`Packer`].
struct Options {
    non_empty: bool,
    reuse_delta: bool,
    reuse_object: bool,
    keep_unreachable: bool,
    unpack_unreachable: bool,
    include_tag: bool,
    unpack_unreachable_expiration: u64,
    pack_loose_unreachable: bool,
    cruft: bool,
    shallow: bool,
    cruft_expiration: u64,
    local: bool,
    incremental: bool,
    ignore_packed_keep_on_disk: bool,
    allow_ofs_delta: bool,
    idx: PackIdxOption,
    progress: i32,
    window: i32,
    pack_size_limit: u64,
    depth: i32,
    threads: i32,
    pack_to_stdout: bool,
    /// Counts as set unless it is given or configured.
    sparse: bool,
    thin: bool,
    path_walk: Option<bool>,
    use_bitmap_index_default: bool,
    use_bitmap_index: Option<bool>,
    allow_pack_reuse: PackReuse,
    write_bitmap_index: i32,
    write_bitmap_options: u16,
    exclude_promisor_objects: bool,
    exclude_promisor_objects_best_effort: bool,
    use_delta_islands: bool,
    max_delta_cache_size: usize,
    cache_max_small_delta_size: u64,
    window_memory_limit: u64,
    uri_protocols: StringList,
    missing_action: MissingAction,
    name_hash_version: i32,
    /// The pack that has the object, and where it can be downloaded
    configured_exclusions: OidMap<(Vec<u8>, Vec<u8>)>,

    all_progress_implied: bool,
    use_internal_rev_list: bool,
    rev_list_unpacked: bool,
    rev_list_all: bool,
    rev_list_reflog: bool,
    rev_list_index: bool,
    stdin_packs: StdinPacksMode,
    keep_pack_list: StringList,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            non_empty: false,
            reuse_delta: true,
            reuse_object: true,
            keep_unreachable: false,
            unpack_unreachable: false,
            include_tag: false,
            unpack_unreachable_expiration: 0,
            pack_loose_unreachable: false,
            cruft: false,
            shallow: false,
            cruft_expiration: 0,
            local: false,
            incremental: false,
            ignore_packed_keep_on_disk: false,
            allow_ofs_delta: false,
            idx: PackIdxOption::default(),
            progress: 1,
            window: 10,
            pack_size_limit: 0,
            depth: 50,
            threads: 0,
            pack_to_stdout: false,
            sparse: true,
            thin: false,
            path_walk: None,
            use_bitmap_index_default: true,
            use_bitmap_index: None,
            allow_pack_reuse: PackReuse::Single,
            write_bitmap_index: 0,
            write_bitmap_options: BITMAP_OPT_HASH_CACHE,
            exclude_promisor_objects: false,
            exclude_promisor_objects_best_effort: false,
            use_delta_islands: false,
            max_delta_cache_size: DEFAULT_DELTA_CACHE_SIZE,
            cache_max_small_delta_size: 1000,
            window_memory_limit: 0,
            uri_protocols: StringList::new(),
            missing_action: MissingAction::Error,
            name_hash_version: -1,
            configured_exclusions: OidMap::default(),
            all_progress_implied: false,
            use_internal_rev_list: false,
            rev_list_unpacked: false,
            rev_list_all: false,
            rev_list_reflog: false,
            rev_list_index: false,
            stdin_packs: StdinPacksMode::None,
            keep_pack_list: StringList::new(),
        }
    }
}

/// The state of the command, which C keeps in static variables
struct Packer {
    r: &'static Repository,
    opt: Options,
    base_name: Option<Vec<u8>>,
    /// Objects we are going to pack are collected here.
    to_pack: PackingData,
    path_walk: bool,
    use_bitmap_index: bool,
    ignore_packed_keep_in_core: bool,
    ignore_packed_keep_in_core_open: bool,
    ignore_packed_keep_in_core_has_cruft: bool,
    have_non_local_packs: bool,
    /// Shared with the hashfile
    progress: Rc<RefCell<Option<Progress>>>,

    nr_result: u32,
    nr_seen: u32,
    /// In the current pack, in the order in which they were written
    written_list: Vec<usize>,
    bitmap_git: Option<Rc<BitmapIndex>>,
    /// The packs to copy objects from, and which ones
    reuse: Option<(Vec<BitmappedPack>, Bitmap)>,
    reuse_packfiles_used_nr: i64,
    reuse_packfile_objects: u32,
    reused_chunks: ReusedChunks,
    islands: Option<DeltaIslands>,
    delta_cache_size: usize,
    excluded_by_config: OidSet,
    pbase: PreferredBase,
    /// The version of the name hash that was used first
    seen_version: Cell<i32>,
    indexed_commits: Vec<CommitRef>,
    stdin_packs_found_nr: i64,
    stdin_packs_hints_nr: i64,

    // stats
    written: u32,
    written_delta: u32,
    reused: u32,
    reused_delta: u32,
}

fn in_same_island(islands: Option<&DeltaIslands>, trg: &ObjectId, src: &ObjectId) -> bool {
    islands.is_none_or(|islands| islands.in_same_island(trg, src))
}

/// Set in the position of an object that is in [`PackingData::ext_bases`]
const EXT_BASE: usize = 1 << (usize::BITS - 1);

/// Deltas and sizes; see also `crate::pack_objects`. "Nodes" are objects or
/// external bases.
impl PackingData {
    fn node(&self, e: usize) -> &ObjectEntry {
        if e & EXT_BASE != 0 { &self.ext_bases[e & !EXT_BASE] } else { &self.objects[e] }
    }

    fn node_mut(&mut self, e: usize) -> &mut ObjectEntry {
        if e & EXT_BASE != 0 { &mut self.ext_bases[e & !EXT_BASE] } else { &mut self.objects[e] }
    }

    /// `oe_delta()`: the base
    fn delta(&self, e: usize) -> Option<usize> {
        let node = self.node(e);
        let base = (node.delta_idx as usize).checked_sub(1)?;
        Some(if node.ext_base { base | EXT_BASE } else { base })
    }

    /// `oe_set_tree_depth()`
    fn set_tree_depth(&mut self, e: usize, depth: u32) {
        let nr = self.objects.len();
        self.tree_depth.get_or_insert_with(|| vec![0; nr])[e] = depth;
    }

    /// `oe_set_delta()`
    fn set_delta(&mut self, e: usize, base: Option<usize>) {
        let entry = &mut self.objects[e];
        entry.delta_idx = base.map_or(0, |base| base as u32 + 1);
        entry.ext_base = false;
    }

    /// Puts the delta in front of the others with the same base.
    fn make_first_child(&mut self, base: usize, e: usize) {
        let sibling = std::mem::replace(&mut self.node_mut(base).delta_child_idx, e as u32 + 1);
        self.objects[e].delta_sibling_idx = sibling;
    }

    /// Undoes [`PackingData::make_first_child`].
    fn remove_child(&mut self, e: usize) {
        let Some(base) = self.delta(e).filter(|base| base & EXT_BASE == 0) else { return };
        let (me, sibling) = (e as u32 + 1, self.objects[e].delta_sibling_idx);
        if self.objects[base].delta_child_idx == me {
            self.objects[base].delta_child_idx = sibling;
            return;
        }
        let mut child = self.objects[base].delta_child_idx;
        while child != 0 {
            let entry = &mut self.objects[child as usize - 1];
            if entry.delta_sibling_idx == me {
                entry.delta_sibling_idx = sibling;
                return;
            }
            child = entry.delta_sibling_idx;
        }
    }

    /// `oe_get_size_slow()`: return the size of the object without doing any delta
    /// reconstruction (so non-deltas are true object sizes, but deltas
    /// return the size of the delta data).
    fn get_size_slow(&self, e: usize) -> usize {
        let entry = &self.objects[e];
        let oid = &entry.idx.oid;
        self.lock();
        let size = if !matches!(entry.type_, Some(ObjectType::OfsDelta | ObjectType::RefDelta)) {
            match self.repo.objects().object_info(oid) {
                Some((_, size)) => size,
                None => die!("unable to get size of {}", oid),
            }
        } else {
            let Some(p) = self.in_pack(e) else { BUG!("when e->type is a delta, it must belong to a pack") };
            let mut cursor = PackCursor::default();
            let (_, size, used) = unpack_object_header_buffer(p.use_pack(&mut cursor, entry.in_pack_offset));
            if used == 0 {
                die!("unable to parse object header of {}", oid);
            }
            size
        };
        self.unlock();
        size
    }

    /// `oe_size()`
    fn size(&self, e: usize) -> usize {
        self.objects[e].size.map_or_else(|| self.get_size_slow(e), |size| size as usize)
    }

    /// `oe_set_size()`
    fn set_size(&mut self, e: usize, size: usize) {
        self.objects[e].size = ((size as u64) < self.oe_size_limit).then_some(size as u32);
        if self.objects[e].size.is_none() && self.get_size_slow(e) != size {
            BUG!("'size' is supposed to be the object size!");
        }
    }

    /// `oe_size_less_than()`
    fn size_less_than(&self, e: usize, rhs: usize) -> bool {
        match self.objects[e].size {
            Some(size) => (size as usize) < rhs,
            None => rhs as u64 >= self.oe_size_limit && self.get_size_slow(e) < rhs,
        }
    }

    /// `oe_size_greater_than()`
    fn size_greater_than(&self, e: usize, rhs: usize) -> bool {
        match self.objects[e].size {
            Some(size) => size as usize > rhs,
            None => (rhs as u64) < self.oe_size_limit || self.get_size_slow(e) > rhs,
        }
    }

    /// `oe_delta_size()`
    fn delta_size(&self, e: usize) -> usize {
        match (self.objects[e].delta_size, &self.delta_size) {
            (Some(size), _) => size as usize,
            (None, Some(sizes)) => sizes[e],
            (None, None) => BUG!("the size of the delta is not known"),
        }
    }

    /// `oe_set_delta_size()`
    fn set_delta_size(&mut self, e: usize, size: usize) {
        self.objects[e].delta_size = ((size as u64) < self.oe_delta_size_limit).then_some(size as u32);
        if self.objects[e].delta_size.is_none() {
            let nr = self.objects.len();
            self.delta_size.get_or_insert_with(|| vec![0; nr])[e] = size;
        }
    }
}

impl Packer {
    fn pack_name_hash(&self, name: &[u8]) -> u32 {
        let version = self.opt.name_hash_version;
        match self.seen_version.get() {
            -1 => self.seen_version.set(version),
            seen if seen != version => {
                BUG!("name hash version changed from {} to {} mid-process", seen, version)
            }
            _ => {}
        }
        match version {
            1 => pack_name_hash(name),
            2 => pack_name_hash_v2(name),
            _ => BUG!("invalid name-hash version: {}", version),
        }
    }

    fn start_enumeration(&self, title: Translated) {
        if self.opt.progress != 0 {
            self.progress.replace(Some(start_progress(self.r, title, 0)));
        }
    }

    fn display_progress(&self, n: u32) {
        if let Some(progress) = &mut *self.progress.borrow_mut() {
            progress.display(u64::from(n));
        }
    }

    fn count_seen(&mut self, n: u32) {
        self.nr_seen += n;
        self.display_progress(self.nr_seen);
    }

    fn stop_progress(&self) {
        if let Some(progress) = self.progress.take() {
            progress.stop();
        }
    }

    fn prepare_pack(&mut self) {
        if let Some(islands) = &mut self.islands {
            islands.resolve_tree_islands(self.r, self.opt.progress != 0, &self.to_pack);
        }

        self.get_object_details();

        // If we're locally repacking then we need to be doubly careful
        // from now on in order to make sure no stealth corruption gets
        // propagated to the new pack.  Clients receiving streamed packs
        // should validate everything they get anyway so no need to incur
        // the additional cost here in that case.
        if !self.opt.pack_to_stdout {
            DO_CHECK_PACKED_OBJECT_CRC.store(true, Relaxed);
        }

        if !self.to_pack.objects.is_empty() && self.opt.window != 0 && self.opt.depth != 0 {
            self.prepare_deltas();
        }
    }
}

impl Options {
    /// Returns `ignore_packed_keep_in_core`.
    fn add_extra_kept_packs(&self, r: &'static Repository) -> bool {
        let names = &self.keep_pack_list;
        let mut found = false;
        if names.is_empty() {
            return found;
        }
        for p in repo_packs(r) {
            if p.pack_local.get() && names.iter().any(|name| fspathcmp(p.basename(), &name.string).is_eq()) {
                p.pack_keep_in_core.set(true);
                found = true;
            }
        }
        found
    }

    /// Check whether the name_hash_version chosen by user input is appropriate,
    /// and also validate whether it is compatible with other features.
    fn validate_name_hash_version(&mut self) {
        if !(1..=2).contains(&self.name_hash_version) {
            die!("invalid --name-hash-version option: {}", self.name_hash_version);
        }
        if self.write_bitmap_index != 0 && self.name_hash_version != 1 {
            warning!("currently, --write-bitmap-index requires --name-hash-version=1");
            self.name_hash_version = 1;
        }
    }

    fn add_configured_exclusion(&mut self, r: &'static Repository, v: &[u8]) {
        let parsed = parse_oid_hex(v, r.hash_algo()).and_then(|(oid, rest)| {
            // The pack hash. This is not a true object ID, but is
            // of the same form.
            let rest = rest.strip_prefix(b" ")?;
            let (_, uri) = parse_oid_hex(rest, r.hash_algo())?;
            Some((oid, rest[..rest.len() - uri.len()].to_vec(), uri.strip_prefix(b" ")?.to_vec()))
        });
        let Some((oid, pack_hash_hex, uri)) = parsed else {
            die!(
                "value of uploadpack.blobpackfileuri must be of the form '<object-hash> <pack-hash> <uri>' (got '{}')",
                b(v)
            );
        };
        if self.configured_exclusions.put(oid, (pack_hash_hex, uri)).is_some() {
            die!("object already configured in another uploadpack.blobpackfileuri (got '{}')", b(v));
        }
    }

    /// `git_pack_config()`
    fn read_config(&mut self, r: &'static Repository) {
        let set = |options: &mut u16, option: u16, on: bool| {
            if on { *options |= option } else { *options &= !option }
        };
        repo_config(Some(r), &mut |k, v, kvi| {
            match k {
                b"pack.window" => self.window = git_config_int(k, v, kvi),
                b"pack.windowmemory" => self.window_memory_limit = git_config_ulong(k, v, kvi),
                b"pack.depth" => self.depth = git_config_int(k, v, kvi),
                b"pack.deltacachesize" => self.max_delta_cache_size = git_config_ulong(k, v, kvi) as usize,
                b"pack.deltacachelimit" => self.cache_max_small_delta_size = git_config_int(k, v, kvi) as u64,
                b"pack.writebitmaphashcache" => {
                    set(&mut self.write_bitmap_options, BITMAP_OPT_HASH_CACHE, git_config_bool(k, v));
                    return git_default_config(k, v, kvi);
                }
                b"pack.writebitmaplookuptable" => {
                    set(&mut self.write_bitmap_options, BITMAP_OPT_LOOKUP_TABLE, git_config_bool(k, v));
                    return git_default_config(k, v, kvi);
                }
                b"pack.usebitmaps" => self.use_bitmap_index_default = git_config_bool(k, v),
                b"pack.allowpackreuse" => {
                    self.allow_pack_reuse = match (git_parse_maybe_bool_text(v), v.unwrap_or_default()) {
                        (Some(true), _) => PackReuse::Single,
                        (Some(false), _) => PackReuse::No,
                        (None, v) if v.strcaseeq(b"single") => PackReuse::Single,
                        (None, v) if v.strcaseeq(b"multi") => PackReuse::Multi,
                        (None, v) => die!("invalid pack.allowPackReuse value: '{}'", b(v)),
                    }
                }
                b"pack.threads" => {
                    self.threads = git_config_int(k, v, kvi);
                    if self.threads < 0 {
                        die!("invalid number of threads specified ({})", self.threads);
                    }
                }
                b"pack.indexversion" => {
                    self.idx.version = git_config_int(k, v, kvi) as u32;
                    if self.idx.version > 2 {
                        die!("bad pack.indexVersion={}", self.idx.version);
                    }
                }
                b"pack.writereverseindex" => {
                    if git_config_bool(k, v) {
                        self.idx.flags |= WRITE_REV;
                    } else {
                        self.idx.flags &= !WRITE_REV;
                    }
                }
                b"uploadpack.blobpackfileuri" => {
                    let Some(v) = v else { return config_error_nonbool(k) };
                    self.add_configured_exclusion(r, v);
                    return git_default_config(k, Some(v), kvi);
                }
                _ => return git_default_config(k, v, kvi),
            }
            0
        });
    }

    fn parse_index_version(&mut self, val: &[u8]) {
        let (version, used) = strtoumax(val, 10);
        self.idx.version = version as u32;
        if self.idx.version > 2 {
            die!("unsupported index version {}", b(val));
        }
        let mut rest = &val[used..];
        if rest.len() > 1 && rest[0] == b',' {
            let (limit, used) = strtoumax(&rest[1..], 0);
            self.idx.off32_limit = limit as u32;
            rest = &rest[1 + used..];
        }
        if !rest.is_empty() || self.idx.off32_limit & 0x8000_0000 != 0 {
            die!("bad index version '{}'", b(val));
        }
    }

    fn parse_missing_action(&mut self, r: &'static Repository, arg: &[u8]) {
        self.missing_action = match arg {
            b"error" => MissingAction::Error,
            b"allow-any" => MissingAction::AllowAny,
            b"allow-promisor" => MissingAction::AllowPromisor,
            _ => die!("invalid value for '{}': '{}'", "--missing", b(arg)),
        };
        if self.missing_action != MissingAction::Error {
            r.fetch_if_missing.set(false);
        }
    }

    fn parse_stdin_packs_mode(&mut self, arg: Option<&[u8]>, unset: bool) {
        self.stdin_packs = match arg {
            _ if unset => StdinPacksMode::None,
            None | Some(b"") => StdinPacksMode::Standard,
            Some(b"follow") => StdinPacksMode::Follow,
            Some(arg) => die!("invalid value for '{}': '{}'", "stdin-packs", b(arg)),
        };
    }

    /// Returns the filter and the name of the pack.
    fn parse(
        self,
        r: &'static Repository,
        args: &mut Vec<Vec<u8>>,
        prefix: Option<&'static [u8]>,
    ) -> (Options, ListObjectsFilterOptions, Option<Vec<u8>>) {
        let opt = RefCell::new(self);
        let filter_options = RefCell::new(ListObjectsFilterOptions::default());
        let sparse = Cell::new(None::<bool>);
        let keep_true_parents = Cell::new(GRAFTS_KEEP_TRUE_PARENTS.get());
        macro_rules! field {
            ($name:ident) => {
                Field { owner: &opt, get: |opt: &mut Options| &mut opt.$name }
            };
        }
        let (uri_protocols, keep_pack_list) = (field!(uri_protocols), field!(keep_pack_list));
        let set_time = |time: fn(&mut Options) -> (&mut bool, &mut u64), arg: Option<&[u8]>, unset: bool| {
            let opt = &mut *opt.borrow_mut();
            let (on, expiration) = time(opt);
            *on = !unset;
            match arg {
                _ if unset => *expiration = 0,
                Some(arg) => *expiration = approxidate(arg),
                None => {}
            }
            0
        };
        let options = [
            opt_callback(b'q', "quiet", "", "do not show progress meter", |_, arg, unset| {
                bug_on_opt_arg(arg);
                let progress = &mut opt.borrow_mut().progress;
                *progress = if unset { (*progress).max(1) } else { 0 };
                0
            })
            .flags(PARSE_OPT_NOARG),
            opt_set_int(0, "progress", field!(progress), "show progress meter", 1),
            opt_set_int(0, "all-progress", field!(progress), "show progress meter during object writing phase", 2),
            opt_bool(
                0,
                "all-progress-implied",
                field!(all_progress_implied),
                "similar to --all-progress when progress meter is shown",
            ),
            opt_callback(
                0,
                "index-version",
                "<version>[,<offset>]",
                "write the pack index file in the specified idx format version",
                |_, arg, unset| {
                    bug_on_opt_neg(unset);
                    opt.borrow_mut().parse_index_version(arg.unwrap_or_default());
                    0
                },
            )
            .flags(PARSE_OPT_NONEG),
            opt_unsigned(0, "max-pack-size", field!(pack_size_limit), "maximum size of each output pack file"),
            opt_bool(0, "local", field!(local), "ignore borrowed objects from alternate object store"),
            opt_bool(0, "incremental", field!(incremental), "ignore packed objects"),
            opt_integer(0, "window", field!(window), "limit pack window by objects"),
            opt_unsigned(
                0,
                "window-memory",
                field!(window_memory_limit),
                "limit pack window by memory in addition to object limit",
            ),
            opt_integer(0, "depth", field!(depth), "maximum length of delta chain allowed in the resulting pack"),
            opt_bool(0, "reuse-delta", field!(reuse_delta), "reuse existing deltas"),
            opt_bool(0, "reuse-object", field!(reuse_object), "reuse existing objects"),
            opt_bool(0, "delta-base-offset", field!(allow_ofs_delta), "use OFS_DELTA objects"),
            opt_integer(0, "threads", field!(threads), "use threads when searching for best delta matches"),
            opt_bool(0, "non-empty", field!(non_empty), "do not create an empty pack output"),
            opt_bool(0, "revs", field!(use_internal_rev_list), "read revision arguments from standard input"),
            opt_bool(0, "unpacked", field!(rev_list_unpacked), "limit the objects to those that are not yet packed")
                .flags(PARSE_OPT_NONEG),
            opt_bool(0, "all", field!(rev_list_all), "include objects reachable from any reference")
                .flags(PARSE_OPT_NONEG),
            opt_bool(0, "reflog", field!(rev_list_reflog), "include objects referred by reflog entries")
                .flags(PARSE_OPT_NONEG),
            opt_bool(0, "indexed-objects", field!(rev_list_index), "include objects referred to by the index")
                .flags(PARSE_OPT_NONEG),
            opt_callback(0, "stdin-packs", "mode", "read packs from stdin", |_, arg, unset| {
                opt.borrow_mut().parse_stdin_packs_mode(arg, unset);
                0
            })
            .flags(PARSE_OPT_OPTARG),
            opt_bool(0, "stdout", field!(pack_to_stdout), "output pack to stdout"),
            opt_bool(0, "include-tag", field!(include_tag), "include tag objects that refer to objects to be packed"),
            opt_bool(0, "keep-unreachable", field!(keep_unreachable), "keep unreachable objects"),
            opt_bool(0, "pack-loose-unreachable", field!(pack_loose_unreachable), "pack loose unreachable objects"),
            opt_callback(
                0,
                "unpack-unreachable",
                "time",
                "unpack unreachable objects newer than <time>",
                |_, arg, unset| {
                    set_time(|opt| (&mut opt.unpack_unreachable, &mut opt.unpack_unreachable_expiration), arg, unset)
                },
            )
            .flags(PARSE_OPT_OPTARG),
            opt_bool(0, "cruft", field!(cruft), "create a cruft pack"),
            opt_callback(0, "cruft-expiration", "time", "expire cruft objects older than <time>", |_, arg, unset| {
                set_time(|opt| (&mut opt.cruft, &mut opt.cruft_expiration), arg, unset)
            })
            .flags(PARSE_OPT_OPTARG),
            opt_bool(0, "sparse", &sparse, "use the sparse reachability algorithm"),
            opt_bool(0, "thin", field!(thin), "create thin packs"),
            opt_bool(0, "path-walk", field!(path_walk), "use the path-walk API to walk objects when possible"),
            opt_bool(0, "shallow", field!(shallow), "create packs suitable for shallow fetches"),
            opt_bool(
                0,
                "honor-pack-keep",
                field!(ignore_packed_keep_on_disk),
                "ignore packs that have companion .keep file",
            ),
            opt_string_list(0, "keep-pack", &keep_pack_list, "name", "ignore this pack"),
            opt_integer(0, "compression", &r.cfg().pack_compression_level, "pack compression level"),
            opt_bool(0, "keep-true-parents", &keep_true_parents, "do not hide commits by grafts"),
            opt_bool(
                0,
                "use-bitmap-index",
                field!(use_bitmap_index),
                "use a bitmap index if available to speed up counting objects",
            ),
            opt_set_int(
                0,
                "write-bitmap-index",
                field!(write_bitmap_index),
                "write a bitmap index together with the pack index",
                WRITE_BITMAP_TRUE,
            ),
            opt_set_int(
                0,
                "write-bitmap-index-quiet",
                field!(write_bitmap_index),
                "write a bitmap index if possible",
                WRITE_BITMAP_QUIET,
            )
            .flags(PARSE_OPT_HIDDEN),
            opt_parse_list_objects_filter(&filter_options),
            opt_callback(0, "missing", "action", "handling for missing objects", |_, arg, _| {
                opt.borrow_mut().parse_missing_action(r, arg.unwrap_or_default());
                0
            })
            .flags(PARSE_OPT_NONEG),
            opt_bool(
                0,
                "exclude-promisor-objects",
                field!(exclude_promisor_objects),
                "do not pack objects in promisor packfiles",
            ),
            opt_bool(
                0,
                "exclude-promisor-objects-best-effort",
                field!(exclude_promisor_objects_best_effort),
                "implies --missing=allow-any",
            ),
            opt_bool(0, "delta-islands", field!(use_delta_islands), "respect islands during delta compression"),
            opt_string_list(
                0,
                "uri-protocol",
                &uri_protocols,
                "protocol",
                "exclude any configured uploadpack.blobpackfileuri with this protocol",
            ),
            opt_integer(
                0,
                "name-hash-version",
                field!(name_hash_version),
                "use the specified name-hash function to group similar objects",
            ),
        ];

        parse_options(args, prefix, &options, USAGE, 0);
        let base_name = args.first().cloned();
        if opt.borrow().pack_to_stdout != base_name.is_none() || args.len() > 1 {
            usage_with_options(USAGE, &options);
        }
        drop(options);
        GRAFTS_KEEP_TRUE_PARENTS.set(keep_true_parents.get());

        let mut opt = opt.into_inner();
        if let Some(sparse) = sparse.get() {
            opt.sparse = sparse;
        }
        (opt, filter_options.into_inner(), base_name)
    }

    /// Clamps values.
    fn check_limits(&mut self) {
        self.depth = self.depth.max(0);
        let max_depth = (1 << OE_DEPTH_BITS) - 1;
        if self.depth > max_depth {
            warning!("delta chain depth {} is too deep, forcing {}", self.depth, max_depth);
            self.depth = max_depth;
        }
        let max_size = (1 << OE_Z_DELTA_BITS) - 1;
        if self.cache_max_small_delta_size > max_size {
            warning!("pack.deltaCacheLimit is too high, forcing {}", max_size);
            self.cache_max_small_delta_size = max_size;
        }
        self.window = self.window.max(0);
    }

    /// Checks how options go together, and returns the arguments for the revision
    /// walk.
    fn check_combinations(&mut self, r: &'static Repository, path_walk: bool, has_filter: bool) -> Vec<Vec<u8>> {
        let mut rp: Vec<Vec<u8>> = vec![b"pack-objects".to_vec()];
        if !path_walk && self.thin {
            self.use_internal_rev_list = true;
            let edge: &[u8] = if self.shallow { b"--objects-edge-aggressive" } else { b"--objects-edge" };
            rp.push(edge.to_vec());
        } else {
            rp.push(b"--objects".to_vec());
        }

        let stdin_packs = self.stdin_packs != StdinPacksMode::None;
        for (on, arg) in [
            (self.rev_list_all, b"--all".as_slice()),
            (self.rev_list_reflog, b"--reflog"),
            (self.rev_list_index, b"--indexed-objects"),
            (self.rev_list_unpacked && !stdin_packs, b"--unpacked"),
        ] {
            if on {
                self.use_internal_rev_list = true;
                rp.push(arg.to_vec());
            }
        }

        die_for_incompatible_opts(&[
            (self.exclude_promisor_objects, "--exclude-promisor-objects"),
            (self.exclude_promisor_objects_best_effort, "--exclude-promisor-objects-best-effort"),
        ]);
        if self.exclude_promisor_objects {
            r.fetch_if_missing.set(false);

            // --stdin-packs handles promisor objects separately.
            if !stdin_packs {
                self.use_internal_rev_list = true;
                rp.push(b"--exclude-promisor-objects".to_vec());
            }
        } else if self.exclude_promisor_objects_best_effort {
            self.use_internal_rev_list = true;
            self.parse_missing_action(r, b"allow-any");
            // revs configured below
        }
        if self.unpack_unreachable || self.keep_unreachable || self.pack_loose_unreachable {
            self.use_internal_rev_list = true;
        }

        if !self.reuse_object {
            self.reuse_delta = false;
        }
        let level = &r.cfg().pack_compression_level;
        if level.get() == -1 {
            level.set(Z_DEFAULT_COMPRESSION);
        } else if !(0..=Z_BEST_COMPRESSION).contains(&level.get()) {
            die!("bad pack compression level {}", level.get());
        }

        // --threads=0 means autodetect
        if self.threads == 0 {
            self.threads = online_cpus();
        }

        if !self.pack_to_stdout && self.pack_size_limit == 0 {
            self.pack_size_limit = PACK_SIZE_LIMIT_CFG.get();
        }
        if self.pack_to_stdout && self.pack_size_limit != 0 {
            die!("--max-pack-size cannot be used to build a pack for transfer");
        }
        if self.pack_size_limit != 0 && self.pack_size_limit < 1024 * 1024 {
            warning!("minimum pack size limit is 1 MiB");
            self.pack_size_limit = 1024 * 1024;
        }

        if !self.pack_to_stdout && self.thin {
            die!("--thin cannot be used to build an indexable pack");
        }

        die_for_incompatible_opts(&[
            (self.keep_unreachable, "--keep-unreachable"),
            (self.unpack_unreachable, "--unpack-unreachable"),
        ]);
        if !self.rev_list_all || !self.rev_list_reflog || !self.rev_list_index {
            self.unpack_unreachable_expiration = 0;
        }

        die_for_incompatible_opts(&[(stdin_packs, "--stdin-packs"), (has_filter, "--filter")]);

        if stdin_packs && self.use_internal_rev_list {
            die!("cannot use internal rev list with --stdin-packs");
        }

        if self.cruft {
            if self.use_internal_rev_list {
                die!("cannot use internal rev list with --cruft");
            }
            die_for_incompatible_opts(&[(stdin_packs, "--stdin-packs"), (self.cruft, "--cruft")]);
        }
        rp
    }
}

pub fn cmd_pack_objects(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let r = the_repository();
    let mut opt = Options::default();

    disable_replace_refs();

    let has_git_dir = r.has_git_dir();
    let env_sparse = std::env::var_os("GIT_TEST_PACK_SPARSE").is_some();
    if env_sparse {
        opt.sparse = git_env_bool("GIT_TEST_PACK_SPARSE", true);
    }
    if has_git_dir {
        let settings = r.settings();
        if !env_sparse {
            opt.sparse = settings.pack_use_sparse;
        }
        if settings.pack_use_multi_pack_reuse {
            opt.allow_pack_reuse = PackReuse::Multi;
        }
    }

    opt.idx.flags |= WRITE_REV;
    opt.read_config(r);
    if git_env_bool("GIT_TEST_NO_WRITE_REV_INDEX", false) {
        opt.idx.flags &= !WRITE_REV;
    }

    opt.progress = i32::from(isatty(2));
    let (mut opt, filter_options, base_name) = opt.parse(r, &mut args, prefix);

    let mut path_walk = opt.path_walk.unwrap_or_else(|| {
        opt.use_bitmap_index != Some(true)
            && opt.use_internal_rev_list
            && (has_git_dir && r.settings().pack_use_path_walk || git_env_bool("GIT_TEST_PACK_PATH_WALK", false))
    });

    opt.check_limits();

    if path_walk && !path_walk_filter_compatible(&filter_options) {
        warning!("cannot use {} with {}", "--filter", "--path-walk");
        path_walk = false;
    }
    let has_filter = !matches!(filter_options.choice, ListObjectsFilterChoice::Disabled);
    let mut rp = opt.check_combinations(r, path_walk, has_filter);

    // "soft" reasons not to use bitmaps - for on-disk repack by default we want
    //
    // - to produce good pack (with bitmap index not-yet-packed objects are
    //   packed in suboptimal order).
    //
    // - to use more robust pack-generation codepath (avoiding possible
    //   bugs in bitmap code and possible bitmap index corruption).
    let default = opt.use_bitmap_index_default && opt.pack_to_stdout;

    // "hard" reasons not to use bitmaps; these just won't work at all
    let unusable =
        !opt.use_internal_rev_list || (!opt.pack_to_stdout && opt.write_bitmap_index != 0) || is_repository_shallow(r);
    let use_bitmap_index = !unusable && opt.use_bitmap_index.unwrap_or(default);

    if opt.pack_to_stdout || !opt.rev_list_all {
        opt.write_bitmap_index = 0;
    }

    if opt.name_hash_version < 0 {
        opt.name_hash_version = git_env_ulong("GIT_TEST_NAME_HASH_VERSION", 1) as i32;
    }
    opt.validate_name_hash_version();

    if opt.use_delta_islands {
        rp.push(b"--topo-order".to_vec());
    }

    if opt.progress != 0 && opt.all_progress_implied {
        opt.progress = 2;
    }

    let ignore_packed_keep_in_core = opt.add_extra_kept_packs(r);
    if opt.ignore_packed_keep_on_disk {
        // no keep-able packs found?
        opt.ignore_packed_keep_on_disk = repo_packs(r).iter().any(|p| p.pack_local.get() && p.pack_keep.get());
    }
    // unlike ignore_packed_keep_on_disk above, we do not
    // want to unset "local" based on looking at packs, as
    // it also covers non-local objects
    let have_non_local_packs = opt.local && repo_packs(r).iter().any(|p| !p.pack_local.get());

    trace2::region_enter("pack-objects", "enumerate-objects", Some(r));
    let mut p = Packer {
        r,
        opt,
        base_name,
        to_pack: PackingData::new(r),
        path_walk,
        use_bitmap_index,
        ignore_packed_keep_in_core,
        ignore_packed_keep_in_core_open: false,
        ignore_packed_keep_in_core_has_cruft: false,
        have_non_local_packs,
        progress: Rc::default(),
        nr_result: 0,
        nr_seen: 0,
        written_list: Vec::new(),
        bitmap_git: None,
        reuse: None,
        reuse_packfiles_used_nr: 0,
        reuse_packfile_objects: 0,
        reused_chunks: ReusedChunks::default(),
        islands: None,
        delta_cache_size: 0,
        excluded_by_config: OidSet::default(),
        pbase: PreferredBase::default(),
        seen_version: Cell::new(-1),
        indexed_commits: Vec::new(),
        stdin_packs_found_nr: 0,
        stdin_packs_hints_nr: 0,
        written: 0,
        written_delta: 0,
        reused: 0,
        reused_delta: 0,
    };
    if !p.opt.cruft {
        p.start_enumeration(tr!("Enumerating objects"));
    }
    if p.opt.stdin_packs != StdinPacksMode::None {
        p.read_stdin_packs();
    } else if p.opt.cruft {
        p.read_cruft_objects();
    } else if !p.opt.use_internal_rev_list {
        p.read_object_list_from_stdin();
    } else {
        let mut revs = RevInfo::new(r, None);
        revs.filter = filter_options;
        if p.opt.exclude_promisor_objects_best_effort {
            enumerate::include_unless_promised(&mut revs);
        }
        p.get_object_list(&mut revs, rp);
    }
    p.cleanup_preferred_base();
    if p.opt.include_tag && p.nr_result != 0 {
        p.add_ref_tags();
    }
    p.stop_progress();
    trace2::region_leave("pack-objects", "enumerate-objects", Some(r));

    if p.opt.non_empty && p.nr_result == 0 {
        return 0;
    }
    if p.nr_result != 0 {
        trace2::region_enter("pack-objects", "prepare-pack", Some(r));
        p.prepare_pack();
        trace2::region_leave("pack-objects", "prepare-pack", Some(r));
    }

    trace2::region_enter("pack-objects", "write-pack-file", Some(r));
    p.write_excluded_by_configs();
    p.write_pack_file();
    trace2::region_leave("pack-objects", "write-pack-file", Some(r));

    if p.opt.progress != 0 {
        eprintf_ln!(
            "{}",
            tr!(
                "Total {} (delta {}), reused {} (delta {}), pack-reused {} (from {})",
                p.written,
                p.written_delta,
                p.reused,
                p.reused_delta,
                p.reuse_packfile_objects,
                p.reuse_packfiles_used_nr
            )
        );
    }

    for (key, value) in [
        ("written", p.written.into()),
        ("written/delta", p.written_delta.into()),
        ("reused", p.reused.into()),
        ("reused/delta", p.reused_delta.into()),
        ("pack-reused", p.reuse_packfile_objects.into()),
        ("packs-reused", p.reuse_packfiles_used_nr),
    ] {
        trace2::data_intmax("pack-objects", Some(r), key, value);
    }
    0
}
