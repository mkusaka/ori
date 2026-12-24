//! The client side of fetching packs. Ported from fetch-pack.c.

mod v0;
mod v2;

use crate::alloc::{CommitRef, ObjectRef};
use crate::commit::{
    GENERATION_NUMBER_INFINITY, SAVE_COMMIT_BUFFER, compare_commits_by_commit_date, lookup_commit,
    pop_most_recent_commit,
};
use crate::commit_graph::{commit_graph_generation, lookup_commit_in_graph};
use crate::commit_reach::can_all_from_reach_with_flag;
use crate::config::{KeyValueInfo, config_error_nonbool, git_config_pathname, repo_config};
use crate::connect::write_command_and_capabilities;
use crate::connected::{CheckConnectedOptions, check_connected};
use crate::environment::git_default_config;
use crate::fetch_negotiator::{FetchNegotiator, fetch_negotiator_init, fetch_negotiator_init_noop};
use crate::fsck::is_valid_msg_type;
use crate::hash::ObjectId;
use crate::hex::parse_oid_hex;
use crate::list_objects_filter_options::{ListObjectsFilterChoice, ListObjectsFilterOptions};
use crate::lockfile::LockFile;
use crate::object::{ObjectArray, ObjectType, add_object_array};
use crate::object_file::read_pack_header;
use crate::odb::{
    OBJECT_INFO_QUICK, OBJECT_INFO_SKIP_FETCH_OBJECT, ODB_HAS_OBJECT_FETCH_PROMISOR, ODB_HAS_OBJECT_RECHECK_PACKED,
    ObjectInfo, WANT_TYPE,
};
use crate::oid_array::OidArray;
use crate::oidset::OidSet;
use crate::pack_write::{index_pack_lockfile, write_promisor_file};
use crate::pkt_line::{
    PACKET_READ_CHOMP_NEWLINE, PACKET_READ_DIE_ON_ERR_PACKET, PacketReader, packet_buf_flush, packet_buf_write,
    packet_flush, recv_sideband,
};
use crate::prio_queue::PrioQueue;
use crate::protocol::ProtocolVersion;
use crate::refs::{REFS_FOR_EACH_INCLUDE_BROKEN, RefsForEachRefOptions, check_refname_format, get_main_ref_store};
use crate::remote::{MatchStatus, Ref, RefList, RefPtr, RefStatus, copy_ref, copy_ref_list};
use crate::repository::{git_path_shallow, the_repository};
use crate::run_command::{Async, ChildProcess, finish_async, finish_command, start_async, start_command};
use crate::shallow::{
    ShallowInfo, assign_shallow_commits_to_refs, commit_shallow_file, remove_nonexistent_theirs_shallow,
    rollback_shallow_file, setup_alternate_shallow, setup_temporary_shallow,
};
use crate::sideband::sideband_load_config;
use crate::sigchain;
use crate::string_list::StringList;
use crate::tempfile::{Tempfile, register_tempfile};
use crate::trace2;
use crate::usage::b;
use crate::wrapper::{close, gethostname, read_in_full, unlink_or_warn, write_in_full};
use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::atomic::Ordering::Relaxed;

// Remember to update object flag allocation in object.rs
const COMPLETE: u32 = 1 << 0;
const ALTERNATE: u32 = 1 << 1;
const COMMON: u32 = 1 << 6;
const REACH_SCRATCH: u32 = 1 << 7;

/// After sending this many "have"s if we do not get any new ACK , we give up
/// traversing our history.
const MAX_IN_VAIN: i32 = 256;

const INITIAL_FLUSH: i32 = 16;
const PIPESAFE_FLUSH: i32 = 32;
const LARGE_FLUSH: i32 = 16384;

macro_rules! print_verbose {
    ($args:expr, $($arg:tt)*) => {
        if $args.verbose {
            eprintf!("{}\n", tr!($($arg)*));
        }
    };
}
use print_verbose;

/// `struct fetch_pack_args`
#[derive(Default)]
pub struct FetchPackArgs {
    pub uploadpack: Vec<u8>,
    pub unpacklimit: i32,
    pub depth: i32,
    pub deepen_since: Option<Vec<u8>>,
    pub deepen_not: Option<StringList>,
    pub filter_options: ListObjectsFilterOptions,
    pub server_options: Option<StringList>,
    /// If set, during packfile negotiation, fetch-pack will send "have" lines for all
    /// _include_ tips and then a subset of the _restrict_ tips.
    pub negotiation_restrict_tips: Option<OidArray>,
    pub negotiation_include_tips: Option<OidArray>,
    pub deepen_relative: bool,
    pub quiet: bool,
    pub keep_pack: bool,
    pub lock_pack: bool,
    /// Remove the lockfiles of packs when this process ends.
    pub unlock_at_exit: bool,
    pub use_thin_pack: bool,
    pub fetch_all: bool,
    pub stdin_refs: bool,
    pub diag_url: bool,
    pub verbose: bool,
    pub no_progress: bool,
    pub include_tag: bool,
    pub stateless_rpc: bool,
    pub check_self_contained_and_connected: bool,
    pub self_contained_and_connected: bool,
    pub cloning: bool,
    pub update_shallow: bool,
    pub reject_shallow_remote: bool,
    pub deepen: bool,
    pub refetch: bool,
    /// Indicate that the remote of this request is a promisor remote. The pack
    /// received does not need all referred-to objects to be present in the local
    /// object store, and fetch-pack will store the pack received together with a
    /// ".promisor" file indicating that the aforementioned pack is a promisor pack.
    pub from_promisor: bool,
    /// Because [`fetch_pack`] overwrites the shallow file upon a successful deepening
    /// non-clone fetch, if this struct specifies such a fetch, it needs to perform a
    /// connectivity check before deciding if a fetch is successful (and overwriting
    /// the shallow file). It sets this field if such a connectivity check was
    /// performed.
    ///
    /// This is different from `check_self_contained_and_connected` in that the former
    /// allows existing objects in the repository to satisfy connectivity needs,
    /// whereas the latter doesn't.
    pub connectivity_checked: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum MultiAck {
    #[default]
    No,
    Yes,
    Detailed,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum UseSideband {
    #[default]
    No,
    Small,
    Large,
}

/// The configuration, and what is known about the server, which is kept between
/// calls.
struct FetchPack {
    unpack_limit: i32,
    prefer_ofs_delta: bool,
    fsck_objects: bool,
    fsck_msg_types: Vec<u8>,
    uri_protocols: StringList,
    no_done: bool,
    deepen_since_ok: bool,
    deepen_not_ok: bool,
    agent_supported: bool,
    server_supports_filtering: bool,
    multi_ack: MultiAck,
    use_sideband: UseSideband,
    /// Allow specifying sha1 if it is a ref tip, or if it is reachable from a ref
    /// (possibly hidden ref).
    allow_unadvertised_object_request: bool,
    shallow_lock: LockFile,
    alternate_shallow_file: Option<Vec<u8>>,
    /// The tips of the alternates; `None` until they are needed.
    alternates: Option<Vec<ObjectRef>>,
    complete: PrioQueue<'static, CommitRef>,
}

thread_local! {
    /// Taken while it is in use.
    static STATE: RefCell<Option<Box<FetchPack>>> = const { RefCell::new(None) };
}

/// Runs `f` with the state.
fn with_state<T>(f: impl FnOnce(&mut FetchPack) -> T) -> T {
    let mut state = STATE.take().unwrap_or_else(FetchPack::setup);
    let ret = f(&mut state);
    STATE.set(Some(state));
    ret
}

fn die_in_commit_graph_only(oid: &ObjectId) -> ! {
    die!(
        "You are attempting to fetch {}, which is in the commit graph file but not in the object database.\n\
         This is probably due to repo corruption.\n\
         If you are attempting to repair this repo corruption by refetching the missing object, use 'git fetch --refetch' with the missing object.",
        oid
    );
}

fn deref_without_lazy_fetch(oid: &ObjectId, mark_tags_complete_and_check_obj_db: bool) -> Option<CommitRef> {
    let repo = the_repository();
    if let Some(commit) = lookup_commit_in_graph(repo, oid) {
        if mark_tags_complete_and_check_obj_db && !repo.objects().has_object(oid, ODB_HAS_OBJECT_RECHECK_PACKED) {
            die_in_commit_graph_only(oid);
        }
        return Some(commit);
    }

    let mut oid = *oid;
    loop {
        let mut info = ObjectInfo::new(WANT_TYPE);
        let flags = OBJECT_INFO_SKIP_FETCH_OBJECT | OBJECT_INFO_QUICK;
        repo.objects().read_object_info(&oid, Some(&mut info), flags).ok()?;
        match info.type_ {
            ObjectType::Tag => {
                let tag = repo.parse_object(&oid)?.as_tag()?;
                let tagged = tag.tagged()?;
                if mark_tags_complete_and_check_obj_db {
                    tag.obj().set_flags(COMPLETE);
                }
                oid = tagged.oid;
            }
            ObjectType::Commit => return lookup_commit(repo, &oid).filter(|commit| commit.parse(repo) == 0),
            _ => return None,
        }
    }
}

fn rev_list_insert_ref(negotiator: &mut dyn FetchNegotiator, oid: &ObjectId) {
    if let Some(c) = deref_without_lazy_fetch(oid, false) {
        negotiator.add_tip(c);
    }
}

fn for_each_ref(f: &mut dyn FnMut(&ObjectId)) {
    let opts = RefsForEachRefOptions { flags: REFS_FOR_EACH_INCLUDE_BROKEN, ..Default::default() };
    get_main_ref_store(the_repository()).for_each_ref_ext(&opts, &mut |reference| {
        f(&reference.oid);
        0
    });
}

fn mark_tips(negotiator: &mut dyn FetchNegotiator, negotiation_restrict_tips: Option<&OidArray>) {
    match negotiation_restrict_tips {
        None => for_each_ref(&mut |oid| rev_list_insert_ref(negotiator, oid)),
        Some(tips) => tips.oid.iter().for_each(|oid| rev_list_insert_ref(negotiator, oid)),
    }
}

fn next_flush(stateless_rpc: bool, count: i32) -> i32 {
    match (stateless_rpc, count) {
        (true, ..LARGE_FLUSH) | (false, ..PIPESAFE_FLUSH) => count << 1,
        (true, _) => count * 11 / 10,
        (false, _) => count + PIPESAFE_FLUSH,
    }
}

fn send_filter(args: &mut FetchPackArgs, req_buf: &mut Vec<u8>, server_supports_filter: bool) {
    let repo = Some(the_repository());
    if args.filter_options.choice == ListObjectsFilterChoice::Disabled {
        trace2::data_string("fetch", repo, "filter/none", "");
        return;
    }
    let verbose = args.verbose;
    let spec = args.filter_options.expand_spec();
    if server_supports_filter {
        if verbose {
            eprintf!("{}\n", tr!("Server supports filter"));
        }
        packet_buf_write(req_buf, format_args!("filter {}", b(spec)));
        trace2::data_string("fetch", repo, "filter/effective", spec);
    } else {
        warning!("filtering not recognized by server, ignoring");
        trace2::data_string("fetch", repo, "filter/unsupported", spec);
    }
}

/// `add_oids_to_set()`
fn existing_oids(array: Option<&OidArray>) -> OidSet {
    let mut set = OidSet::default();
    for oid in array.iter().flat_map(|array| &array.oid) {
        if !the_repository().objects().has_object(oid, 0) {
            die!("the object {} does not exist", oid);
        }
        set.insert(*oid);
    }
    set
}

fn is_unmatched_ref(ref_: &Ref) -> bool {
    let parsed = parse_oid_hex(&ref_.name, the_repository().hash_algo());
    ref_.match_status.get() == MatchStatus::NotMatched
        && parsed.is_some_and(|(oid, rest)| rest.is_empty() && oid == ref_.old_oid.get())
}

fn is_complete(oid: &ObjectId) -> bool {
    the_repository().lookup_object(oid).is_some_and(|o| o.has(COMPLETE))
}

/// Returns whether every object pointed to by the given remote refs is available
/// locally and reachable from a local ref.
fn everything_local(args: &FetchPackArgs, refs: &RefList) -> bool {
    let mut ret = true;
    for ref_ in refs {
        let remote = ref_.old_oid.get();
        if is_complete(&remote) {
            print_verbose!(args, "already have {} ({})", remote, b(&ref_.name));
        } else {
            ret = false;
            print_verbose!(args, "want {} ({})", remote, b(&ref_.name));
        }
    }
    ret
}

fn append_lockfile(pack_lockfiles: &mut StringList<Tempfile>, name: Vec<u8>, args: &FetchPackArgs) {
    let registered = args.unlock_at_exit.then(|| register_tempfile(&name));
    pack_lockfiles.append(name).util = registered;
}

fn create_promisor_file(keep_name: &[u8], sought: &[RefPtr]) {
    let Some(stem) = keep_name.strip_suffix(b".keep") else {
        BUG!("name of pack lockfile should end with .keep (was '{}')", b(keep_name));
    };
    let oids: Vec<ObjectId> = sought.iter().map(|ref_| ref_.old_oid.get()).collect();
    let names = sought.iter().map(|ref_| &ref_.name[..]);
    write_promisor_file(&xstrfmt!("{}.promisor", b(stem)), oids.iter().zip(names));
}

fn parse_gitmodules_oids(fd: i32, gitmodules_oids: &mut OidSet) {
    let algo = the_repository().hash_algo();
    let mut hex_hash = vec![0; algo.hexsz() + 1]; // hash + NL
    loop {
        let read_len = read_in_full(fd, &mut hex_hash);
        if read_len == 0 {
            return;
        }
        if read_len != hex_hash.len() as isize {
            die!("invalid length read {}", read_len);
        }
        match parse_oid_hex(&hex_hash, algo) {
            Some((oid, b"\n")) => gitmodules_oids.insert(oid),
            _ => die!("invalid hash"),
        };
    }
}

fn sort_by_name(refs: &mut [RefPtr]) {
    refs.sort_by(|a, b| a.name.cmp(&b.name));
}

fn new_reader(fd: i32) -> PacketReader<'static> {
    PacketReader::new(fd, None, PACKET_READ_CHOMP_NEWLINE | PACKET_READ_DIE_ON_ERR_PACKET)
}

fn new_negotiator(args: &FetchPackArgs) -> Box<dyn FetchNegotiator> {
    if args.refetch { fetch_negotiator_init_noop() } else { fetch_negotiator_init(the_repository()) }
}

impl FetchPack {
    /// `fetch_pack_setup()`
    fn setup() -> Box<FetchPack> {
        let repo = the_repository();
        let limit = |key| repo.config_get_int(key).filter(|limit| *limit >= 0);
        // Every one is read, as an invalid value is an error.
        let limits = [limit("fetch.unpacklimit"), limit("transfer.unpacklimit")];
        let prefer_ofs_delta = repo.config_get_bool("repack.usedeltabaseoffset").unwrap_or(true);
        let fsck_objects = ["fetch.fsckobjects", "transfer.fsckobjects"].map(|key| repo.config_get_bool(key));
        let mut uri_protocols = StringList::default();
        if let Some(protocols) = repo.config_get_string("fetch.uriprotocols") {
            uri_protocols.split(&protocols, b",", None);
        }
        let mut fsck_msg_types = Vec::new();
        repo_config(
            Some(repo),
            &mut |var: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo| match fetch_pack_fsck_config(
                var,
                value,
                &mut fsck_msg_types,
            ) {
                ret if ret > 0 => git_default_config(var, value, kvi),
                ret => ret,
            },
        );
        Box::new(FetchPack {
            unpack_limit: limits.into_iter().flatten().next().unwrap_or(100),
            prefer_ofs_delta,
            fsck_objects: fsck_objects.into_iter().flatten().next().unwrap_or(false),
            fsck_msg_types,
            uri_protocols,
            no_done: false,
            deepen_since_ok: false,
            deepen_not_ok: false,
            agent_supported: false,
            server_supports_filtering: false,
            multi_ack: MultiAck::No,
            use_sideband: UseSideband::No,
            allow_unadvertised_object_request: false,
            shallow_lock: LockFile::new(),
            alternate_shallow_file: None,
            alternates: None,
            complete: PrioQueue::new(|a: &CommitRef, b: &CommitRef| compare_commits_by_commit_date(*a, *b)),
        })
    }

    /// `for_each_cached_alternate()`
    fn cached_alternates(&mut self) -> &[ObjectRef] {
        self.alternates.get_or_insert_with(|| {
            let repo = the_repository();
            let mut items = Vec::new();
            repo.objects().for_each_alternate_ref(&mut |oid| {
                if let Some(obj) = repo.parse_object(oid)
                    && !obj.has(ALTERNATE)
                {
                    obj.set_flags(ALTERNATE);
                    items.push(obj);
                }
            });
            items
        })
    }

    fn insert_alternates(&mut self, negotiator: &mut dyn FetchNegotiator) {
        for obj in self.cached_alternates() {
            rev_list_insert_ref(negotiator, &obj.oid);
        }
    }

    fn mark_complete(&mut self, oid: &ObjectId) {
        if let Some(commit) = deref_without_lazy_fetch(oid, true)
            && !commit.obj().has(COMPLETE)
        {
            commit.obj().set_flags(COMPLETE);
            self.complete.put(commit);
        }
    }

    fn mark_recent_complete_commits(&mut self, args: &FetchPackArgs, cutoff: u64) {
        while let Some(item) = self.complete.peek().copied() {
            if item.date() < cutoff {
                break;
            }
            print_verbose!(args, "Marking {} as complete", item.obj().oid);
            pop_most_recent_commit(the_repository(), &mut self.complete, COMPLETE);
        }
    }

    /// Mark recent commits available locally and reachable from a local ref as
    /// COMPLETE.
    ///
    /// The cutoff time for recency is determined by this heuristic: it is the
    /// earliest commit time of the objects in refs that are commits and that we know
    /// the commit time of.
    fn mark_complete_and_common_ref(
        &mut self,
        negotiator: &mut dyn FetchNegotiator,
        args: &FetchPackArgs,
        refs: &RefList,
    ) {
        if args.refetch {
            return;
        }
        let repo = the_repository();
        let old_save_commit_buffer = SAVE_COMMIT_BUFFER.swap(false, Relaxed);

        trace2::region_enter("fetch-pack", "parse_remote_refs_and_find_cutoff", None);
        // We already have a commit -- which may mean that we were in sync with the
        // other side at some time after that (it is OK if we guess wrong here).
        let known_commit = |oid: &ObjectId| {
            lookup_commit_in_graph(repo, oid).or_else(|| {
                let known = repo.objects().has_object(oid, 0);
                known.then(|| repo.parse_object(oid))??.as_commit()
            })
        };
        let cutoff = refs.iter().filter_map(|ref_| known_commit(&ref_.old_oid.get())).map(|commit| commit.date()).max();
        trace2::region_leave("fetch-pack", "parse_remote_refs_and_find_cutoff", None);

        // This block marks all local refs as COMPLETE, and then recursively marks all
        // parents of those refs as COMPLETE.
        trace2::region_enter("fetch-pack", "mark_complete_local_refs", None);
        if !args.deepen {
            for_each_ref(&mut |oid| self.mark_complete(oid));
            for obj in self.cached_alternates().to_vec() {
                self.mark_complete(&obj.oid);
            }
            if let Some(cutoff) = cutoff.filter(|cutoff| *cutoff != 0) {
                self.mark_recent_complete_commits(args, cutoff);
            }
        }
        trace2::region_leave("fetch-pack", "mark_complete_local_refs", None);

        // Mark all complete remote refs as common refs.
        // Don't mark them common yet; the server has to be told so first.
        trace2::region_enter("fetch-pack", "mark_common_remote_refs", None);
        for ref_ in refs {
            if let Some(c) = deref_without_lazy_fetch(&ref_.old_oid.get(), false)
                && c.obj().has(COMPLETE)
            {
                negotiator.known_common(c);
            }
        }
        trace2::region_leave("fetch-pack", "mark_common_remote_refs", None);

        SAVE_COMMIT_BUFFER.store(old_save_commit_buffer, Relaxed);
    }

    /// Drops the refs that were not asked for.
    fn filter_refs(&self, args: &FetchPackArgs, refs: &mut RefList, sought: &[RefPtr]) {
        let strict = !self.allow_unadvertised_object_request;
        let mut newlist = RefList::new();
        let mut unmatched = RefList::new();
        let mut wanted = sought.iter().peekable();
        for ref_ in std::mem::take(refs) {
            if ref_.name.starts_with(b"refs/") && !check_refname_format(&ref_.name, 0) {
                // trash or a peeled value; do not even add it to unmatched list
                continue;
            }
            let mut keep = false;
            while let Some(want) = wanted.next_if(|want| want.name <= ref_.name) {
                if want.name == ref_.name {
                    keep = true; // definitely have it
                    want.match_status.set(MatchStatus::Matched);
                }
            }
            keep |= args.fetch_all && (!args.deepen || !ref_.name.starts_with(b"refs/tags/"));
            if keep { &mut newlist } else { &mut unmatched }.push(ref_);
        }

        let tip_oids: OidSet = if strict && sought.iter().any(|ref_| is_unmatched_ref(ref_)) {
            unmatched.iter().chain(&newlist).map(|ref_| ref_.old_oid.get()).collect()
        } else {
            OidSet::default()
        };
        // Append unmatched requests to the list
        for ref_ in sought.iter().filter(|ref_| is_unmatched_ref(ref_)) {
            if !strict || tip_oids.contains(&ref_.old_oid.get()) {
                ref_.match_status.set(MatchStatus::Matched);
                newlist.push(copy_ref(ref_));
            } else {
                ref_.match_status.set(MatchStatus::UnadvertisedNotAllowed);
            }
        }
        *refs = newlist;
    }

    /// If packfile URIs were provided, `index_pack_args` is given. The strings to
    /// pass as the --index-pack-arg arguments to http-fetch will be stored there.
    fn get_pack(
        &self,
        args: &mut FetchPackArgs,
        xd: &mut [i32; 2],
        mut pack_lockfiles: Option<&mut StringList<Tempfile>>,
        index_pack_args: Option<&mut Vec<Vec<u8>>>,
        sought: &[RefPtr],
        gitmodules_oids: &mut OidSet,
    ) {
        let use_sideband = self.use_sideband != UseSideband::No;
        let mut demux = Async::default();
        demux.out = xd[0];
        if use_sideband {
            // xd[] is talking with upload-pack; subprocess reads from xd[0], spits out
            // band#2 to stderr, and feeds us band#1 through demux.out.
            demux.out = -1;
            demux.isolate_sigpipe = true;
            sideband_load_config();
            let input = xd[0];
            let sideband_demux = move |_, out| {
                let ret = recv_sideband("fetch-pack", input, out) as i32;
                close(out);
                ret
            };
            if start_async(&mut demux, sideband_demux) != 0 {
                die!("fetch-pack: unable to fork off sideband demultiplexer");
            }
        }

        let mut do_keep = args.keep_pack;
        let mut header = None;
        if !args.keep_pack && self.unpack_limit != 0 && index_pack_args.is_none() {
            let Ok(found) = read_pack_header(demux.out) else { die!("protocol error: bad pack header") };
            do_keep = i64::from(found.entries) >= i64::from(self.unpack_limit);
            header = Some(found);
        }

        let mut cmd = ChildProcess { git_cmd: true, in_: demux.out, ..Default::default() };
        if let Some(file) = &self.alternate_shallow_file {
            cmd.arg("--shallow-file");
            cmd.arg(file);
        }
        let cmd_name;
        if do_keep || args.from_promisor || index_pack_args.is_some() || self.fsck_objects {
            if pack_lockfiles.is_some() || self.fsck_objects {
                cmd.out = -1;
            }
            cmd_name = "index-pack";
            cmd.args([cmd_name, "--stdin"]);
            if !args.quiet && !args.no_progress {
                cmd.arg("-v");
            }
            if args.use_thin_pack {
                cmd.arg("--fix-thin");
            }
            if (do_keep || index_pack_args.is_some()) && (args.lock_pack || self.unpack_limit != 0) {
                let hostname = gethostname().unwrap_or_else(|| b"localhost".to_vec());
                cmd.arg(xstrfmt!("--keep=fetch-pack {} on {}", std::process::id(), b(&hostname)));
            }
            if index_pack_args.is_none() && args.check_self_contained_and_connected {
                cmd.arg("--check-self-contained-and-connected");
            } else {
                // We cannot perform any connectivity checks because not all packs have been
                // downloaded; let the caller have this responsibility.
                args.check_self_contained_and_connected = false;
            }
            if args.from_promisor {
                // create_promisor_file() may be called afterwards but we still need
                // index-pack to know that this is a promisor pack. For example, if
                // transfer.fsckobjects is true, index-pack needs to know that .gitmodules
                // is a promisor object (so that it won't complain if it is missing).
                cmd.arg("--promisor");
            }
        } else {
            cmd_name = "unpack-objects";
            cmd.arg(cmd_name);
            if args.quiet || args.no_progress {
                cmd.arg("-q");
            }
            args.check_self_contained_and_connected = false;
        }

        if let Some(header) = header {
            cmd.arg(format!("--pack_header={},{}", header.version, header.entries));
        }
        if self.fsck_objects {
            if args.from_promisor || index_pack_args.is_some() {
                // We cannot use --strict in index-pack because it checks both broken
                // objects and links, but we only want to check for broken objects.
                cmd.arg("--fsck-objects");
            } else {
                cmd.arg(xstrfmt!("--strict{}", b(&self.fsck_msg_types)));
            }
        }
        if let Some(index_pack_args) = index_pack_args {
            index_pack_args.extend(cmd.args.iter().cloned());
        }

        sigchain::push_ignore(libc::SIGPIPE);
        let wants_report = do_keep && (pack_lockfiles.is_some() || self.fsck_objects);
        if start_command(&mut cmd) != 0 {
            die!("fetch-pack: unable to fork off {}", cmd_name);
        }
        if wants_report {
            let Some(pack_lockfile) = index_pack_lockfile(the_repository().objects().source(), cmd.out) else {
                die!("fetch-pack: invalid index-pack output");
            };
            if let (Some(pack_lockfiles), Some(pack_lockfile)) = (&mut pack_lockfiles, pack_lockfile) {
                append_lockfile(pack_lockfiles, pack_lockfile, args);
            }
            parse_gitmodules_oids(cmd.out, gitmodules_oids);
            close(cmd.out);
        }
        if !use_sideband {
            // Closed by start_command()
            xd[0] = -1;
        }

        let ret = finish_command(&mut cmd);
        if ret == 0 || (args.check_self_contained_and_connected && ret == 1) {
            args.self_contained_and_connected = args.check_self_contained_and_connected && ret == 0;
        } else {
            die!("{} failed", cmd_name);
        }
        if use_sideband && finish_async(&mut demux) != 0 {
            die!("error in sideband demultiplexer");
        }
        sigchain::pop(libc::SIGPIPE);

        // Now that index-pack has succeeded, write the promisor file using the
        // obtained .keep filename if necessary
        if do_keep
            && args.from_promisor
            && let Some(first) = pack_lockfiles.as_ref().and_then(|list| list.strings().next())
        {
            create_promisor_file(first, sought);
        }
    }

    /// Takes over the new shallow boundaries.
    fn update_shallow(&mut self, args: &FetchPackArgs, sought: &[RefPtr], si: &mut ShallowInfo) {
        let repo = the_repository();
        if args.deepen
            && let Some(file) = self.alternate_shallow_file.take()
        {
            if file.is_empty() {
                // --unshallow
                unlink_or_warn(git_path_shallow(repo));
                rollback_shallow_file(repo, &mut self.shallow_lock);
            } else {
                commit_shallow_file(repo, &mut self.shallow_lock);
            }
            return;
        }

        let Some(shallow) = si.shallow.as_ref().filter(|shallow| !shallow.is_empty()).map(|sa| sa.oid.clone()) else {
            return;
        };
        if args.cloning {
            // remote is shallow, but this is a clone, there are no objects in repo to
            // worry about. Accept any shallow points that exist in the pack (iow in repo
            // after get_pack() and reprepare())
            let flags = ODB_HAS_OBJECT_RECHECK_PACKED | ODB_HAS_OBJECT_FETCH_PROMISOR;
            let mut extra = OidArray::default();
            for oid in shallow.iter().filter(|oid| repo.objects().has_object(oid, flags)) {
                extra.append(*oid);
            }
            if !extra.is_empty() {
                self.commit_extra_shallow(&extra);
            }
            return;
        }

        if si.ours.is_empty() && si.theirs.is_empty() {
            return;
        }
        remove_nonexistent_theirs_shallow(si);
        if si.ours.is_empty() && si.theirs.is_empty() {
            return;
        }
        for ref_ in sought {
            si.refs.append(ref_.old_oid.get());
        }

        if args.update_shallow {
            // remote is also shallow, .git/shallow may be updated so all refs can be
            // accepted. Make sure we only add shallow roots that are actually reachable
            // from new refs.
            assign_shallow_commits_to_refs(si, None, None);
            let mut extra = OidArray::default();
            for i in si.ours.iter().chain(&si.theirs) {
                extra.append(shallow[*i]);
            }
            if !extra.is_empty() {
                self.commit_extra_shallow(&extra);
            }
            return;
        }

        // remote is also shallow, check what ref is safe to update without updating
        // .git/shallow
        let mut status = vec![0; sought.len()];
        assign_shallow_commits_to_refs(si, None, Some(&mut status));
        if !si.ours.is_empty() || !si.theirs.is_empty() {
            for (ref_, _) in sought.iter().zip(&status).filter(|(_, status)| **status != 0) {
                ref_.status.set(RefStatus::RejectShallow);
            }
        }
    }

    fn commit_extra_shallow(&mut self, extra: &OidArray) {
        setup_alternate_shallow(&mut self.shallow_lock, Some(extra));
        commit_shallow_file(the_repository(), &mut self.shallow_lock);
        self.alternate_shallow_file = None;
    }

    /// Takes note of the shallow boundaries of the remote.
    fn use_shallow_info(&mut self, args: &FetchPackArgs, si: &ShallowInfo) {
        self.alternate_shallow_file = None;
        if !si.ours.is_empty() || !si.theirs.is_empty() {
            if args.reject_shallow_remote {
                die!("source repository is shallow, reject to clone.");
            }
            self.alternate_shallow_file = Some(setup_temporary_shallow(si.shallow.as_ref()));
        }
    }

    fn fetch(
        &mut self,
        args: &mut FetchPackArgs,
        fd: &mut [i32; 2],
        refs: &[RefPtr],
        sought: &mut Vec<RefPtr>,
        shallow: &OidArray,
        pack_lockfiles: Option<&mut StringList<Tempfile>>,
        version: ProtocolVersion,
    ) -> RefList {
        let repo = the_repository();
        let mut names = HashSet::new();
        sought.retain(|ref_| names.insert(ref_.name.clone()));

        if version != ProtocolVersion::V2 && refs.is_empty() {
            packet_flush(fd[1]);
            die!("no matching remote head");
        }
        let mut si;
        let mut found = if version == ProtocolVersion::V2 {
            if !shallow.is_empty() {
                BUG!("Protocol V2 does not provide shallows at this point in the fetch");
            }
            si = ShallowInfo::default();
            self.do_fetch_pack_v2(args, fd, refs, sought, &mut si, pack_lockfiles)
        } else {
            si = ShallowInfo::new(Some(shallow.clone()));
            self.do_fetch_pack(args, fd, refs, sought, &si, pack_lockfiles)
        };
        repo.objects().reprepare();

        if !args.cloning && args.deepen {
            let opt = CheckConnectedOptions {
                shallow_file: self.alternate_shallow_file.as_deref(),
                is_deepening_fetch: true,
                ..Default::default()
            };
            let mut oids = found.iter().map(|ref_| ref_.old_oid.get());
            if check_connected(repo, &mut || oids.next(), &opt) != 0 {
                error!("remote did not send all necessary objects");
                rollback_shallow_file(repo, &mut self.shallow_lock);
                found.clear();
                return found;
            }
            args.connectivity_checked = true;
        }

        self.update_shallow(args, sought, &mut si);
        found
    }
}

/// `sought` represents remote references that should be updated from. On return,
/// duplicates are gone, and the names that were found on the remote will have been
/// marked as such. Returns an empty list upon failure.
pub fn fetch_pack(
    args: &mut FetchPackArgs,
    fd: &mut [i32; 2],
    refs: &[RefPtr],
    sought: &mut Vec<RefPtr>,
    shallow: &mut OidArray,
    pack_lockfiles: Option<&mut StringList<Tempfile>>,
    version: ProtocolVersion,
) -> RefList {
    with_state(|state| state.fetch(args, fd, refs, sought, shallow, pack_lockfiles, version))
}

/// Executes the --negotiate-only mode of "git fetch", adding all known common
/// commits to `acked_commits`.
///
/// In the capability advertisement that has happened prior to invoking this
/// function, the "wait-for-done" capability must be present.
pub fn negotiate_using_fetch(
    negotiation_restrict_tips: Option<&OidArray>,
    server_options: Option<&StringList>,
    stateless_rpc: bool,
    fd: [i32; 2],
    acked_commits: &mut OidSet,
    negotiation_include_tips: Option<&OidArray>,
) {
    let repo = the_repository();
    let mut haves_to_send = INITIAL_FLUSH;
    let mut in_vain = 0;
    let mut seen_ack = false;
    let mut last_iteration = false;
    let mut negotiation_round = 0;
    let mut min_generation = GENERATION_NUMBER_INFINITY;
    let mut common_oid = repo.hash_algo().null_oid();

    let mut negotiator = fetch_negotiator_init(repo);
    mark_tips(&mut *negotiator, negotiation_restrict_tips);
    let include_oids = existing_oids(negotiation_include_tips);
    let mut reader = new_reader(fd[0]);

    let mut nt_object_array = ObjectArray::new();
    for oid in negotiation_restrict_tips.iter().flat_map(|tips| &tips.oid) {
        if let Some(obj) = repo.lookup_object(oid) {
            add_object_array(obj, Some(b""), &mut nt_object_array);
        }
    }

    let data = |key, value: i32| trace2::data_intmax("negotiate_using_fetch", Some(repo), key, value.into());
    trace2::region_enter("fetch-pack", "negotiate_using_fetch", Some(repo));
    while !last_iteration {
        negotiation_round += 1;
        let round = format_args!("{}", negotiation_round);
        trace2::region_enter_printf("negotiate_using_fetch", "round", Some(repo), round);
        let mut req_buf = Vec::new();
        write_command_and_capabilities(&mut req_buf, "fetch", server_options);
        packet_buf_write(&mut req_buf, format_args!("wait-for-done"));

        let haves_added = v2::add_haves(&mut *negotiator, &mut req_buf, &mut haves_to_send, &include_oids);
        in_vain += haves_added;
        last_iteration = haves_added == 0 || (seen_ack && in_vain >= MAX_IN_VAIN);
        data("haves_added", haves_added);
        data("in_vain", in_vain);

        // Send request
        packet_buf_flush(&mut req_buf);
        if !write_in_full(fd[1], &req_buf) {
            die_errno!("unable to write request to remote");
        }

        // Process ACKs/NAKs
        let mut received_ready = false;
        v2::process_section_header(&mut reader, "acknowledgments");
        while v2::process_ack(&mut *negotiator, &mut reader, &mut common_oid, &mut received_ready) {
            if let Some(commit) = lookup_commit(repo, &common_oid) {
                commit.parse_or_die();
                commit.obj().set_flags(COMMON);
                min_generation = min_generation.min(commit_graph_generation(commit));
            }
            in_vain = 0;
            seen_ack = true;
            acked_commits.insert(common_oid);
        }
        if received_ready {
            die!("unexpected 'ready' from remote");
        }
        v2::do_check_stateless_delimiter(stateless_rpc, &mut reader);
        last_iteration |=
            can_all_from_reach_with_flag(repo, &nt_object_array, COMMON, REACH_SCRATCH, 0, min_generation);
        let round = format_args!("{}", negotiation_round);
        trace2::region_leave_printf("negotiation", "round", Some(repo), round);
    }
    trace2::region_leave("fetch-pack", "negotiate_using_fetch", Some(repo));
    data("total_rounds", negotiation_round);

    for oid in acked_commits.iter() {
        if let Some(obj) = repo.lookup_object(oid) {
            obj.clear_flags(COMMON);
        }
    }
}

/// Prints an appropriate error message for each sought ref that wasn't matched.
/// Returns whether there are any.
pub fn report_unmatched_refs(sought: &[RefPtr]) -> bool {
    let mut ret = false;
    for ref_ in sought {
        match ref_.match_status.get() {
            MatchStatus::Matched => continue,
            MatchStatus::NotMatched => {
                error!("no such remote ref {}", b(&ref_.name));
            }
            MatchStatus::UnadvertisedNotAllowed => {
                error!("Server does not allow request for unadvertised object {}", b(&ref_.name));
            }
        }
        ret = true;
    }
    ret
}

/// Whether checks for broken objects in received pack are required.
pub fn fetch_pack_fsck_objects() -> bool {
    with_state(|state| state.fsck_objects)
}

/// Check if the provided config variable pertains to fetch fsck and if so append
/// the configuration to the provided `msg_types`.
///
/// When a fetch fsck config option is successfully processed the function returns
/// 0. If the provided config option is unrelated to fetch fsck, 1 is returned.
/// Errors return -1.
pub fn fetch_pack_fsck_config(var: &[u8], value: Option<&[u8]>, msg_types: &mut Vec<u8>) -> i32 {
    let separator = if msg_types.is_empty() { '=' } else { ',' };
    if var == b"fetch.fsck.skiplist" {
        let mut path = None;
        if git_config_pathname(&mut path, var, value) != 0 {
            return -1;
        }
        if let Some(path) = path {
            addf!(*msg_types, "{}skiplist={}", separator, b(&path));
        }
        return 0;
    }
    if let Some(msg_id) = var.strip_prefix(b"fetch.fsck.") {
        let Some(value) = value else { return config_error_nonbool(var) };
        if is_valid_msg_type(msg_id, value) {
            addf!(*msg_types, "{}{}={}", separator, b(msg_id), b(value));
        } else {
            warning!("Skipping unknown msg id '{}'", b(msg_id));
        }
        return 0;
    }
    1
}
