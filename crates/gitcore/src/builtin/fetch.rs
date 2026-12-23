//! `git fetch`. Ported from builtin/fetch.c.

use crate::advice::{Advice, advice_enabled};
use crate::branch::{branch_checked_out, install_branch_config};
use crate::bundle_uri::fetch_bundle_uri;
use crate::commit::{INFINITE_DEPTH, lookup_commit_reference_gently};
use crate::commit_graph::{
    COMMIT_GRAPH_WRITE_PROGRESS, COMMIT_GRAPH_WRITE_REACHABLE, COMMIT_GRAPH_WRITE_SPLIT, CommitGraphWriteOptions,
    commit_graph_write, lookup_commit_in_graph, prepare_commit_graph,
};
use crate::commit_reach::repo_in_merge_bases;
use crate::config::{
    KeyValueInfo, config_error_nonbool, git_config_bool, git_config_int, git_config_push_parameter, repo_config,
};
use crate::connected::{CheckConnectedOptions, check_connected};
use crate::cstdlib::atoi;
use crate::environment::{DEFAULT_ABBREV, git_default_config};
use crate::gettext::{Translated, gettext_width};
use crate::hash::{HashAlgo, ObjectId};
use crate::list_objects_filter_options::{
    ListObjectsFilterChoice, ListObjectsFilterOptions, opt_parse_list_objects_filter, partial_clone_register,
};
use crate::object_name::{repo_find_unique_abbrev, repo_get_oid};
use crate::odb::{ODB_HAS_OBJECT_FETCH_PROMISOR, ODB_HAS_OBJECT_RECHECK_PACKED};
use crate::oid_array::OidArray;
use crate::oidset::{OidSet, khash_order};
use crate::pager::term_columns;
use crate::parse_options::*;
use crate::parse_options_cb::{opt_force, opt_ipversion, opt_string_list, opt_verbosity};
use crate::pkt_line::packet_trace_identity;
use crate::promisor_remote::repo_has_promisor_remote;
use crate::refs::{
    REF_TRANSACTION_ALLOW_FAILURE, RefNamespace, RefTransaction, RefTransactionError, RefValue, RefsForEachRefOptions,
    RejectedUpdate, get_main_ref_store, has_glob_specials, prettify_refname, ref_namespace,
};
use crate::refspec::{Refspec, RefspecItem, TAG_REFSPEC, apply_negative_refspecs};
use crate::remote::{
    BUILTIN_FOLLOW_REMOTE_HEAD_DFLT, BranchRef, FetchHeadStatus, FollowRemoteHead, REMOTE_GUESS_HEAD_ALL, Ref, RefList,
    RefPtr, RefStatus, RemoteRef, add_remote_or_group, alloc_ref, branch_get, branch_has_merge_config,
    branch_merge_matches, find_ref_by_name, for_each_remote, get_fetch_map, get_remote_ref, get_stale_heads,
    guess_remote_head, ref_remove_duplicates, remote_get,
};
use crate::repository::{Repository, git_path_fetch_head, the_repository};
use crate::run_command::{
    ChildProcess, ParallelTasks, RunProcessParallelOpts, run_auto_maintenance, run_command, run_processes_parallel,
};
use crate::shallow::is_repository_shallow;
use crate::stdio::{Stream, atexit, exit, stderr, stdin};
use crate::string_list::StringList;
use crate::submodule::{FetchSubmodulesOpts, SubmoduleRecurseMode, check_for_new_submodule_commits, fetch_submodules};
use crate::submodule_config::{
    fetch_config_from_gitmodules, opt_fetch_recurse_submodules, parse_fetch_recurse_submodules_arg,
    parse_submodule_fetchjobs,
};
use crate::thread_utils::online_cpus;
use crate::trace::getnanotime;
use crate::transport::*;
use crate::usage::b;
use crate::utf8::utf8_strwidth;
use crate::wrapper::{fopen_for_writing, fopen_write, getenv};
use crate::{sigchain, strbuf, trace2};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Mutex, MutexGuard, PoisonError};

const FORCED_UPDATES_DELAY_WARNING_IN_MS: u64 = 10 * 1000;

const USAGE: &[&str] = &[
    "git fetch [<options>] [<repository> [<refspec>...]]",
    "git fetch [<options>] <group>",
    "git fetch --multiple [<options>] [(<repository>|<group>)...]",
    "git fetch --all [<options>]",
];

const TAGS_UNSET: i32 = 0;
const TAGS_DEFAULT: i32 = 1;
const TAGS_SET: i32 = 2;

#[derive(Clone, Copy, PartialEq, Eq)]
enum DisplayFormat {
    Full,
    Compact,
    Porcelain,
}

/// `struct fetch_config`
struct FetchConfig {
    display_format: Cell<DisplayFormat>,
    /// The value of fetch.followRemoteHEAD, if it was seen.
    follow_remote_head: RefCell<Option<Option<Vec<u8>>>>,
    all: Cell<bool>,
    prune: Cell<Option<bool>>,
    prune_tags: Cell<Option<bool>>,
    show_forced_updates: Cell<bool>,
    recurse_submodules: Cell<SubmoduleRecurseMode>,
    parallel: Cell<i32>,
    submodule_fetch_jobs: Cell<i32>,
}

impl FetchConfig {
    fn new() -> FetchConfig {
        FetchConfig {
            display_format: Cell::new(DisplayFormat::Full),
            follow_remote_head: RefCell::new(None),
            all: Cell::new(false),
            prune: Cell::new(None),
            prune_tags: Cell::new(None),
            show_forced_updates: Cell::new(true),
            recurse_submodules: Cell::new(SubmoduleRecurseMode::Default),
            parallel: Cell::new(1),
            submodule_fetch_jobs: Cell::new(-1),
        }
    }

    fn read(&self, k: &[u8], v: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
        match k {
            b"fetch.all" => self.all.set(git_config_bool(k, v)),
            b"fetch.prune" => self.prune.set(Some(git_config_bool(k, v))),
            b"fetch.prunetags" => self.prune_tags.set(Some(git_config_bool(k, v))),
            b"fetch.showforcedupdates" => self.show_forced_updates.set(git_config_bool(k, v)),
            b"submodule.recurse" => self.recurse_submodules.set(if git_config_bool(k, v) {
                SubmoduleRecurseMode::On
            } else {
                SubmoduleRecurseMode::Off
            }),
            b"submodule.fetchjobs" => self.submodule_fetch_jobs.set(parse_submodule_fetchjobs(k, v, kvi)),
            b"fetch.recursesubmodules" => self.recurse_submodules.set(parse_fetch_recurse_submodules_arg(k, v)),
            b"fetch.parallel" => {
                let parallel = git_config_int(k, v, kvi);
                if parallel < 0 {
                    die!("fetch.parallel cannot be negative");
                }
                self.parallel.set(if parallel == 0 { online_cpus() } else { parallel });
            }
            b"fetch.output" => {
                let Some(v) = v else { return config_error_nonbool(k) };
                self.display_format.set(match v.to_ascii_lowercase().as_slice() {
                    b"full" => DisplayFormat::Full,
                    b"compact" => DisplayFormat::Compact,
                    _ => die!("invalid value for '{}': '{}'", "fetch.output", b(v)),
                });
            }
            b"fetch.followremotehead" => *self.follow_remote_head.borrow_mut() = Some(v.map(<[u8]>::to_vec)),
            _ => return git_default_config(k, v, kvi),
        }
        0
    }

    fn follow_remote_head(&self) -> FollowRemoteHead {
        match self.follow_remote_head.borrow().as_ref().map(Option::as_deref) {
            None => BUILTIN_FOLLOW_REMOTE_HEAD_DFLT,
            Some(None) => die!("missing value for 'fetch.followRemoteHEAD'"),
            Some(Some(b"never")) => FollowRemoteHead::Never,
            Some(Some(b"create")) => FollowRemoteHead::Create,
            Some(Some(b"warn")) => FollowRemoteHead::Warn,
            Some(Some(b"always")) => FollowRemoteHead::Always,
            Some(Some(setting)) => {
                warning!("unrecognized fetch.followRemoteHEAD value '{}' ignored", b(setting));
                BUILTIN_FOLLOW_REMOTE_HEAD_DFLT
            }
        }
    }
}

/// The command line.
struct Fetch {
    prefetch: Cell<bool>,
    prune: Cell<Option<bool>>,
    prune_tags: Cell<Option<bool>>,
    append: Cell<bool>,
    dry_run: Cell<bool>,
    force: Cell<bool>,
    keep: Cell<bool>,
    update_head_ok: Cell<bool>,
    write_fetch_head: Cell<bool>,
    verbosity: Cell<i32>,
    deepen_relative: Cell<i32>,
    set_upstream: Cell<bool>,
    refetch: Cell<bool>,
    progress: Cell<Option<bool>>,
    tags: Cell<i32>,
    update_shallow: Cell<bool>,
    deepen: Cell<bool>,
    atomic: Cell<bool>,
    family: Cell<TransportFamily>,
    depth: RefCell<OptString>,
    deepen_since: RefCell<OptString>,
    upload_pack: RefCell<OptString>,
    deepen_not: RefCell<StringList>,
    /// The command line for the reflog.
    default_rla: Vec<u8>,
    refmap: RefCell<Refspec>,
    server_options: RefCell<StringList>,
    negotiation_restrict: RefCell<StringList>,
    negotiation_include: RefCell<StringList>,
    filter_options: RefCell<ListObjectsFilterOptions>,
    config: FetchConfig,
    forced_updates_ms: Cell<u64>,
}

fn has_object(oid: &ObjectId, flags: u32) -> bool {
    the_repository().objects().has_object(oid, flags)
}

fn has_merge_from(branch: Option<BranchRef>, remote: RemoteRef) -> bool {
    branch_has_merge_config(branch)
        && branch.is_some_and(|branch| branch.remote_name.borrow().as_deref() == Some(remote.name))
}

fn add_merge_config(ref_map: &mut RefList, remote_refs: &[RefPtr], branch: BranchRef) {
    for (i, merge) in branch.merge.borrow().iter().enumerate() {
        if let Some(rm) = ref_map.iter().find(|rm| branch_merge_matches(Some(branch), i, &rm.name)) {
            rm.fetch_head_status.set(FetchHeadStatus::Merge);
            continue;
        }
        // Not fetched to a remote-tracking branch?  We need to fetch it anyway
        // to allow this branch's "branch.$name.merge" to be honored by 'git
        // pull', but we do not have to fail if branch.$name.merge is
        // misconfigured to point at a nonexisting branch.  If we were indeed
        // called by 'git pull', it will notice the misconfiguration because
        // there is no entry in the resulting FETCH_HEAD marked for merging.
        let refspec = RefspecItem { src: merge.src.clone(), ..Default::default() };
        let old_len = ref_map.len();
        get_fetch_map(remote_refs, &refspec, ref_map, true);
        for rm in &ref_map[old_len..] {
            rm.fetch_head_status.set(FetchHeadStatus::Merge);
        }
    }
}

/// Appends the tags of the remote that we do not have, but whose objects we
/// have or are about to fetch.
fn find_non_local_tags(refs: &[RefPtr], transaction: Option<&RefTransaction>, ref_map: &mut RefList) {
    let fetch_oids: OidSet = ref_map.iter().map(|rm| rm.old_oid.get()).collect();
    let is_known = |oid: &ObjectId| has_object(oid, 0) || fetch_oids.contains(oid);

    let mut existing_refs = HashSet::new();
    get_main_ref_store(the_repository()).for_each_ref(&mut |ref_| {
        existing_refs.insert(ref_.name.to_vec());
        0
    });
    // If we already have a transaction, then we need to filter out all tags
    // which have already been queued up.
    if let Some(transaction) = transaction {
        transaction.for_each_queued_update(|refname, _, new_oid| {
            if refname.starts_with(b"refs/tags/") && new_oid.is_some() {
                existing_refs.insert(refname.to_vec());
            }
        });
    }

    let mut wanted: BTreeMap<&[u8], (ObjectId, bool)> = BTreeMap::new();
    // The last tag, unless its peeled value was seen.
    let mut item: Option<(&[u8], ObjectId)> = None;
    for ref_ in refs.iter().filter(|ref_| ref_.name.starts_with(b"refs/tags/")) {
        let previous = item.take();
        // The peeled ref always follows the matching base ref, so if we see a
        // peeled ref that we don't want to fetch then we can mark the entry as
        // one to ignore.
        let peeled = ref_.name.ends_with(b"^{}");
        if let Some((name, oid)) = previous
            && !(peeled && is_known(&ref_.old_oid.get()))
            && !is_known(&oid)
        {
            wanted.insert(name, (oid, false));
        }
        // Skip duplicates and refs that we already have.
        if peeled || wanted.contains_key(ref_.name.as_slice()) || existing_refs.contains(&ref_.name) {
            continue;
        }
        item = Some((&ref_.name, ref_.old_oid.get()));
        wanted.insert(&ref_.name, (ref_.old_oid.get(), true));
    }
    // We may have a final lightweight tag that needs to be checked to see if it
    // needs fetching.
    if let Some((name, oid)) = item
        && !is_known(&oid)
    {
        wanted.insert(name, (oid, false));
    }

    for (name, (oid, _)) in wanted.into_iter().filter(|(_, (_, wanted))| *wanted) {
        let rm = alloc_ref(name);
        *rm.peer_ref.borrow_mut() = Some(alloc_ref(name));
        rm.old_oid.set(oid);
        ref_map.push(rm);
    }
}

/// Redirects the refspecs to refs/prefetch/ and drops those for tags.
fn filter_prefetch_refspec(rs: &mut Refspec) {
    let tags = ref_namespace(RefNamespace::Tags).ref_;
    let prefetch = ref_namespace(RefNamespace::Prefetch).ref_;
    rs.items.retain_mut(|item| {
        if item.negative {
            return true;
        }
        let Some(dst) = item.dst.as_mut().filter(|_| !item.src.as_ref().is_some_and(|src| src.starts_with(tags)))
        else {
            return false;
        };
        // If the old name starts with "refs/", then place what follows after
        // the new prefix. Otherwise, start at the beginning of the string.
        *dst = [prefetch, dst.strip_prefix(b"refs/").unwrap_or(dst)].concat();
        item.force = true;
        true
    });
}

/// `struct display_state`
struct DisplayState {
    refcol_width: usize,
    format: DisplayFormat,
    url: Vec<u8>,
    /// Without trailing slashes and ".git".
    url_len: usize,
    shown_url: bool,
    quiet: bool,
}

/// Replaces `needle` if it consists of whole components of `haystack`.
fn find_and_replace(haystack: &mut Vec<u8>, needle: &[u8], placeholder: &[u8]) -> bool {
    let at = if haystack.ends_with(needle) {
        haystack.len() - needle.len()
    } else {
        match haystack.windows(needle.len()).position(|window| window == needle) {
            Some(at) => at,
            None => return false,
        }
    };
    let end = at + needle.len();
    if at > 0 && haystack[at - 1] != b'/' || haystack.get(end).is_some_and(|&c| c != b'/') {
        return false;
    }
    haystack.splice(at..end, placeholder.iter().copied());
    true
}

/// An update of a ref to be shown.
struct RefUpdate<'a> {
    code: char,
    summary: &'a [u8],
    detail: Option<&'a [u8]>,
    remote: &'a [u8],
    local: &'a [u8],
    old_oid: ObjectId,
    new_oid: ObjectId,
}

impl DisplayState {
    fn new(ref_map: &[RefPtr], raw_url: &[u8], format: DisplayFormat, verbosity: i32) -> DisplayState {
        let url = if raw_url.is_empty() { b"foreign".to_vec() } else { transport_anonymize_url(raw_url) };
        let mut url_len = url.iter().rposition(|&c| c != b'/').map_or(0, |i| i + 1);
        if url_len > 5 && url[..url_len].ends_with(b".git") {
            url_len -= 4;
        }
        let quiet = verbosity < 0;
        let mut state = DisplayState { refcol_width: 0, format, url, url_len, shown_url: false, quiet };
        // The porcelain format does not need it.
        if !quiet && format != DisplayFormat::Porcelain {
            state.refcol_width = refcol_width(ref_map, format == DisplayFormat::Compact, verbosity);
        }
        state
    }

    fn short_url(&self) -> &[u8] {
        &self.url[..self.url_len]
    }

    fn add_remote_to_local(&self, buf: &mut Vec<u8>, remote: &[u8], local: &[u8]) {
        let width = self.refcol_width;
        let (mut r, mut l) = (remote.to_vec(), local.to_vec());
        if self.format == DisplayFormat::Compact {
            if remote == local {
                l = b"*".to_vec();
            } else if !find_and_replace(&mut r, local, b"*") {
                find_and_replace(&mut l, remote, b"*");
            }
        }
        addf!(*buf, "{:<width$} -> {}", b(&r), b(&l));
    }

    /// `display_ref_update()`
    fn show(&mut self, update: &RefUpdate<'_>, summary_width: usize) {
        if self.quiet {
            return;
        }
        let RefUpdate { code, summary, detail, remote, local, old_oid, new_oid } = update;
        if self.format == DisplayFormat::Porcelain {
            printf!("{} {} {} {}\n", code, old_oid, new_oid, b(local));
            return;
        }
        let mut buf = Vec::new();
        if !self.shown_url {
            addf!(buf, _("From {}\n"), b(self.short_url()));
            self.shown_url = true;
        }
        let width = (summary_width + summary.len()).saturating_sub(gettext_width(summary) as usize);
        addf!(buf, " {} {:<width$} ", code, b(summary));
        self.add_remote_to_local(&mut buf, prettify_refname(remote), prettify_refname(local));
        if let Some(detail) = detail {
            addf!(buf, "  ({})", b(detail));
        }
        eprintf!("{}\n", b(&buf));
    }
}

fn refcol_width(ref_map: &[RefPtr], compact_format: bool, verbosity: i32) -> usize {
    let mut max = term_columns();
    if compact_format {
        max = max * 2 / 3;
    }
    let mut width = 10;
    for ref_ in ref_map {
        let peer = ref_.peer_ref.borrow();
        let Some(peer) = peer.as_ref() else { continue };
        // Up to date lines are only shown on high verbosity level.
        if ref_.status.get() == RefStatus::RejectShallow
            || ref_.name == b"HEAD"
            || verbosity <= 0 && peer.old_oid.get() == ref_.old_oid.get()
        {
            continue;
        }
        let rlen = utf8_strwidth(prettify_refname(&ref_.name));
        let llen = if compact_format { 0 } else { utf8_strwidth(prettify_refname(&peer.name)) };

        // Rough estimation to see if the output line is too long and should not
        // be counted (we can't do precise calculation anyway because we don't
        // know if the error explanation part will be printed).
        let len = 21 /* flag and summary */ + rlen + 4 /* -> */ + llen;
        if len < max {
            width = width.max(rlen);
        }
    }
    width as usize
}

/// `struct ref_update_display_info`
struct UpdateInfo {
    failed: bool,
    success_code: char,
    fail_code: char,
    summary: Vec<u8>,
    success_detail: Option<Translated>,
    fail_detail: Option<Translated>,
    local: Vec<u8>,
    remote: Vec<u8>,
    old_oid: ObjectId,
    new_oid: ObjectId,
}

impl UpdateInfo {
    fn show(&self, state: &mut DisplayState, summary_width: usize) {
        let update = RefUpdate {
            code: if self.failed { self.fail_code } else { self.success_code },
            summary: &self.summary,
            detail: if self.failed { &self.fail_detail } else { &self.success_detail }.as_ref().map(AsRef::as_ref),
            remote: &self.remote,
            local: &self.local,
            old_oid: self.old_oid,
            new_oid: self.new_oid,
        };
        state.show(&update, summary_width);
    }
}

/// `struct fetch_head`; does nothing without a file.
struct FetchHead {
    buf: Vec<u8>,
    atomic: bool,
}

/// The open FETCH_HEAD. What was written must also reach it if we die.
static FETCH_HEAD: Mutex<Option<Stream>> = Mutex::new(None);

fn fetch_head_stream() -> MutexGuard<'static, Option<Stream>> {
    FETCH_HEAD.lock().unwrap_or_else(PoisonError::into_inner)
}

fn close_fetch_head() {
    if let Some(fp) = fetch_head_stream().take() {
        fp.close();
    }
}

impl FetchHead {
    fn append(&mut self, oid: &ObjectId, status: FetchHeadStatus, note: &[u8], url: &[u8]) {
        let mut stream = fetch_head_stream();
        let Some(fp) = stream.as_mut() else { return };
        let merge_status_marker = match status {
            FetchHeadStatus::NotForMerge => "not-for-merge",
            FetchHeadStatus::Merge => "",
            FetchHeadStatus::Ignore => return,
        };
        addf!(self.buf, "{}\t{}\t{}", oid, merge_status_marker, b(note));
        for &c in url {
            if c == b'\n' {
                self.buf.extend_from_slice(b"\\n");
            } else {
                self.buf.push(c);
            }
        }
        self.buf.push(b'\n');

        // When using an atomic fetch, we do not want to update FETCH_HEAD if any
        // of the reference updates fails. We thus have to write all updates to a
        // buffer first and only commit it as soon as all references have been
        // successfully updated.
        if !self.atomic {
            fp.write(&self.buf);
            self.buf.clear();
        }
    }

    fn commit(&mut self) {
        if let Some(fp) = fetch_head_stream().as_mut().filter(|_| self.atomic) {
            fp.write(&self.buf);
        }
    }
}

fn truncate_fetch_head() -> i32 {
    let filename = git_path_fetch_head(the_repository());
    match fopen_for_writing(filename) {
        Some(fp) => {
            fp.close();
            0
        }
        None => error_errno!("cannot open '{}'", b(&filename)),
    }
}

/// Yields the objects that were asked for.
fn iterate_ref_map(ref_map: &[RefPtr]) -> impl FnMut() -> Option<ObjectId> {
    let mut refs = ref_map.iter().filter(|ref_| ref_.status.get() != RefStatus::RejectShallow);
    move || refs.next().map(|ref_| ref_.old_oid.get())
}

fn check_not_current_branch(ref_map: &[RefPtr]) {
    for ref_ in ref_map {
        if let Some(peer) = &*ref_.peer_ref.borrow()
            && peer.name.starts_with(b"refs/heads/")
            && let Some(path) = branch_checked_out(&peer.name)
        {
            die!("refusing to fetch into branch '{}' checked out at '{}'", b(&peer.name), b(&path));
        }
    }
}

fn set_option(transport: &mut Transport, name: &str, value: &[u8]) {
    let ret = transport.set_option(name, Some(value));
    report_option(transport, name, value, ret);
}

fn report_option(transport: &Transport, name: &str, value: &[u8], ret: i32) {
    if ret < 0 {
        die!("option \"{}\" value \"{}\" is not valid for {}", name, b(value), b(&transport.url));
    }
    if ret > 0 {
        warning!("option \"{}\" is ignored for {}", name, b(&transport.url));
    }
}

fn negotiation_tips(revs: &StringList, argname: &str) -> OidArray {
    let repo = the_repository();
    let mut oids = OidArray::default();
    for rev in revs.strings() {
        if !has_glob_specials(rev) {
            // Ignore missing reference.
            let Some(oid) = repo_get_oid(repo, rev) else { continue };
            // Fail on missing object pointed by ref.
            if !has_object(&oid, 0) {
                die!("the object {} does not exist", b(rev));
            }
            oids.append(oid);
            continue;
        }
        let old_nr = oids.len();
        let opts = RefsForEachRefOptions { pattern: Some(rev), ..Default::default() };
        get_main_ref_store(repo).for_each_ref_ext(&opts, &mut |ref_| {
            oids.append(ref_.oid);
            0
        });
        if old_nr == oids.len() {
            warning!("ignoring {}={} because it does not match any refs", argname, b(rev));
        }
    }
    oids
}

fn set_head_advice_msg(remote: &[u8], head_name: &[u8]) {
    let (remote, head_name) = (b(remote), b(head_name));
    advise_if_enabled!(
        Advice::FetchSetHeadWarn,
        "Run 'git remote set-head {0} {1}' to follow the change, or modify\n\
         either of the 'remote.{0}.followRemoteHEAD' or 'fetch.followRemoteHEAD'\n\
         configuration variables to handle the situation differently.\n\n\
         Using this specific setting\n\n\
         \x20   git config set remote.{0}.followRemoteHEAD warn-if-not-{1}\n\n\
         will suppress the warning until the remote changes HEAD to something else.",
        remote,
        head_name
    );
}

fn warn_set_head(remote: &[u8], head_name: &[u8], previous: &[u8], was_detached: bool) {
    let prefix = xstrfmt!("refs/remotes/{}/", b(remote));
    match previous.strip_prefix(prefix.as_slice()) {
        Some(prev_head) if prev_head != head_name => {
            printf!("'HEAD' at '{}' is '{}', but we have '{}' locally.\n", b(remote), b(head_name), b(prev_head));
        }
        _ if was_detached && !previous.is_empty() => {
            printf!(
                "'HEAD' at '{}' is '{}', but we have a detached HEAD pointing to '{}' locally.\n",
                b(remote),
                b(head_name),
                b(previous)
            );
        }
        _ => return,
    }
    set_head_advice_msg(remote, head_name);
}

/// Updates the HEAD of the remote. Way too many cases where this can go wrong
/// so let's just ignore errors and fail silently for now.
fn set_head(remote_refs: &[RefPtr], remote: RemoteRef, follow_remote_head: FollowRemoteHead, verbosity: i32) {
    let refspec = RefspecItem {
        pattern: true,
        src: Some(b"refs/heads/*".to_vec()),
        dst: Some(b"refs/heads/*".to_vec()),
        ..Default::default()
    };
    let mut fetch_map = RefList::new();
    get_fetch_map(remote_refs, &refspec, &mut fetch_map, false);
    let matches = guess_remote_head(find_ref_by_name(remote_refs, b"HEAD").as_ref(), &fetch_map, REMOTE_GUESS_HEAD_ALL);
    let [head] = matches.as_slice() else { return };
    let head_name = head.name.strip_prefix(b"refs/heads/").unwrap_or(&head.name);

    let repo = the_repository();
    let baremirror = repo.is_bare() && remote.mirror.get();
    let create_only = follow_remote_head != FollowRemoteHead::Always && !baremirror;
    let (local_head, target) = if baremirror {
        (b"HEAD".to_vec(), xstrfmt!("refs/heads/{}", b(head_name)))
    } else {
        let prefix = xstrfmt!("refs/remotes/{}/", b(remote.name));
        ([&prefix, b"HEAD".as_slice()].concat(), [&prefix, head_name].concat())
    };
    // Make sure it's valid.
    let refs = get_main_ref_store(repo);
    if !baremirror && !refs.ref_exists(&target) {
        return;
    }
    let mut previous = Vec::new();
    let was_detached =
        refs.update_symref_extended(&local_head, &target, Some(b"fetch"), Some(&mut previous), create_only);
    if was_detached == -1 {
        return;
    }
    if verbosity >= 0
        && follow_remote_head == FollowRemoteHead::Warn
        && remote.no_warn_branch.borrow().as_deref() != Some(head_name)
    {
        warn_set_head(remote.name, head_name, &previous, was_detached != 0);
    }
}

/// Reports why updates of a batch were rejected, some kinds only once.
#[derive(Default)]
struct RejectionReporter {
    conflict_msg_shown: bool,
    case_sensitive_msg_shown: bool,
}

impl RejectionReporter {
    fn report(&mut self, update: &RejectedUpdate<'_>, remote_name: &[u8]) {
        if update.err == RefTransactionError::CaseConflict
            && the_repository().ignore_case()
            && !self.case_sensitive_msg_shown
        {
            error!(
                "You're on a case-insensitive filesystem, and the remote you are\n\
                 trying to fetch from has references that only differ in casing. It\n\
                 is impossible to store such references with the 'files' backend. You\n\
                 can either accept this as-is, in which case you won't be able to\n\
                 store all remote references on disk. Or you can alternatively\n\
                 migrate your repository to use the 'reftable' backend with the\n\
                 following command:\n\n    git refs migrate --ref-storage-format=reftable\n\n\
                 Please keep in mind that not all implementations of Git support this\n\
                 new format yet. So if you use tools other than Git to access this\n\
                 repository it may not be an option to migrate to reftables.\n"
            );
            self.case_sensitive_msg_shown = true;
        } else if update.err == RefTransactionError::NameConflict && !self.conflict_msg_shown {
            error!(
                "some local refs could not be updated; try running\n \
                 'git remote prune {}' to remove any old, conflicting branches",
                b(remote_name)
            );
            self.conflict_msg_shown = true;
        } else {
            error!("{}", b(update.details));
        }
    }
}

fn collect_updated_tips(tips: &mut OidSet, ref_map: &[RefPtr]) {
    for rm in ref_map {
        let oid = rm.old_oid.get();
        // Shallow-rejected refs are not stored and their history is incomplete,
        // so skip them.
        if rm.status.get() == RefStatus::RejectShallow
            || oid.is_null()
            || rm.peer_ref.borrow().as_ref().is_some_and(|peer| peer.old_oid.get() == oid)
        {
            continue;
        }
        if let Some(commit) = lookup_commit_reference_gently(the_repository(), &oid, true) {
            tips.insert(commit.object.oid);
        }
    }
}

/// Configures the fetched branch that is meant to be merged with the current
/// one, i.e. the one fetched to FETCH_HEAD, as its upstream.
///
/// When there are several such branches, consider the request ambiguous and err
/// on the safe side by doing nothing and just emit a warning. Returns false if
/// the fetch should end here.
fn configure_upstream(ref_map: &[RefPtr], remote: RemoteRef) -> bool {
    let branch = branch_get(Some(b"HEAD"));
    let mut sources = ref_map.iter().filter(|rm| rm.peer_ref.borrow().is_none());
    let Some(source_ref) = sources.next() else {
        warning!("no source branch found;\nyou need to specify exactly one branch with the --set-upstream option");
        return true;
    };
    if sources.next().is_some() {
        warning!("multiple branches detected, incompatible with --set-upstream");
        return false;
    }
    let name = source_ref.name.as_slice();
    let Some(branch) = branch else {
        warning!(
            "could not set upstream of HEAD to '{}' from '{}' when it does not point to any branch.",
            b(name.strip_prefix(b"refs/heads/").unwrap_or(name)),
            b(remote.name)
        );
        return false;
    };
    if name == b"HEAD" || name.starts_with(b"refs/heads/") {
        install_branch_config(0, branch.name, Some(remote.name), name);
    } else if name.starts_with(b"refs/remotes/") {
        warning!("not setting upstream for a remote remote-tracking branch");
    } else if name.starts_with(b"refs/tags/") {
        warning!("not setting upstream for a remote tag");
    } else {
        warning!("unknown branch type");
    }
    true
}

/// The state of one [`Fetch::do_fetch`].
struct Run<'a> {
    fetch: &'a Fetch,
    display: Option<DisplayState>,
    transaction: Option<RefTransaction>,
    fetch_head: FetchHead,
    updates: Vec<UpdateInfo>,
    rejected_refs: HashSet<Vec<u8>>,
    err: Vec<u8>,
}

impl Run<'_> {
    fn display(&mut self) -> &mut DisplayState {
        self.display.as_mut().unwrap_or_else(|| BUG!("display state is not initialized"))
    }

    /// `s_update_ref()`; returns whether it failed.
    fn update_ref(&mut self, action: &str, ref_: &Ref, check_old: bool) -> bool {
        if self.fetch.dry_run.get() {
            return false;
        }
        let rla = getenv("GIT_REFLOG_ACTION").unwrap_or_else(|| self.fetch.default_rla.clone());
        let msg = xstrfmt!("{}: {}", b(&rla), action);
        let (old_oid, new_oid) = (ref_.old_oid.get(), ref_.new_oid.get());
        let old = check_old.then_some(RefValue::Oid(&old_oid));
        let Some(transaction) = &mut self.transaction else { BUG!("no transaction") };
        let mut err = Vec::new();
        let ret = transaction.update(&ref_.name, Some(RefValue::Oid(&new_oid)), old, 0, Some(&msg), &mut err);
        if ret.is_err() {
            error!("{}", b(&err));
        }
        ret.is_err()
    }

    /// Queues the update of a ref for what was fetched. Returns whether it is
    /// rejected or failed.
    fn update_local_ref(&mut self, ref_: &Ref, remote_ref: &Ref) -> bool {
        let repo = the_repository();
        let fetch = self.fetch;
        let (old_oid, new_oid) = (ref_.old_oid.get(), ref_.new_oid.get());
        if !has_object(&new_oid, ODB_HAS_OBJECT_RECHECK_PACKED | ODB_HAS_OBJECT_FETCH_PROMISOR) {
            die!("object {} not found", new_oid);
        }

        let add = |this: &mut Self, code, summary: Translated, success_detail, fail_detail, failed| {
            this.updates.push(UpdateInfo {
                failed,
                success_code: code,
                fail_code: if code == '=' { '=' } else { '!' },
                summary: summary.0,
                success_detail,
                fail_detail,
                local: ref_.name.clone(),
                remote: remote_ref.name.clone(),
                old_oid,
                new_oid,
            });
            failed
        };
        let reject = |this: &mut Self, detail| add(this, '!', tr!("[rejected]"), None, Some(detail), true);
        let failure = || Some(tr!("unable to update local ref"));

        if old_oid == new_oid {
            if fetch.verbosity.get() > 0 {
                add(self, '=', tr!("[up to date]"), None, None, false);
            }
            return false;
        }

        if !fetch.update_head_ok.get() && !old_oid.is_null() && branch_checked_out(&ref_.name).is_some() {
            // If this is the head, and it's not okay to update the head, and the
            // old value of the head isn't empty...
            return reject(self, tr!("can't fetch into checked-out branch"));
        }

        let force = fetch.force.get() || ref_.force.get();
        if !old_oid.is_null() && ref_.name.starts_with(b"refs/tags/") {
            if !force {
                return reject(self, tr!("would clobber existing tag"));
            }
            let failed = self.update_ref("updating tag", ref_, false);
            return add(self, 't', tr!("[tag update]"), None, failure(), failed);
        }

        let current = lookup_commit_reference_gently(repo, &old_oid, true);
        let updated = lookup_commit_reference_gently(repo, &new_oid, true);
        let (Some(current), Some(updated)) = (current, updated) else {
            // Nicely describe the new ref we're fetching. Base this on the
            // remote's ref name, as it's more likely to follow a standard layout.
            let (msg, what) = if remote_ref.name.starts_with(b"refs/tags/") {
                ("storing tag", tr!("[new tag]"))
            } else if remote_ref.name.starts_with(b"refs/heads/") {
                ("storing head", tr!("[new branch]"))
            } else {
                ("storing ref", tr!("[new ref]"))
            };
            let failed = self.update_ref(msg, ref_, false);
            return add(self, '*', what, None, failure(), failed);
        };

        let fast_forward = if fetch.config.show_forced_updates.get() {
            let before = getnanotime();
            let Some(fast_forward) = repo_in_merge_bases(repo, current, updated) else { exit(128) };
            fetch.forced_updates_ms.set(fetch.forced_updates_ms.get() + (getnanotime() - before) / 1_000_000);
            fast_forward
        } else {
            true
        };
        if !fast_forward && !force {
            return reject(self, tr!("non-fast-forward"));
        }

        let abbrev = |oid| repo_find_unique_abbrev(repo, oid, DEFAULT_ABBREV.get());
        let range = |dots| Translated(xstrfmt!("{}{}{}", abbrev(&current.object.oid), dots, abbrev(&new_oid)));
        if fast_forward {
            let summary = range("..");
            let failed = self.update_ref("fast-forward", ref_, true);
            add(self, ' ', summary, None, failure(), failed)
        } else {
            let summary = range("...");
            let failed = self.update_ref("forced-update", ref_, true);
            add(self, '+', summary, Some(tr!("forced update")), failure(), failed)
        }
    }

    /// Writes FETCH_HEAD and queues the updates. Returns whether any failed.
    fn store_updated_refs(&mut self, connectivity_checked: bool, ref_map: &[RefPtr]) -> bool {
        let repo = the_repository();
        let fetch = self.fetch;
        if !connectivity_checked {
            let opt = CheckConnectedOptions { exclude_hidden_refs_section: Some("fetch"), ..Default::default() };
            if check_connected(repo, &mut iterate_ref_map(ref_map), &opt) != 0 {
                error!("{} did not send all necessary objects", b(&self.display().url));
                return true;
            }
        }

        // We do a pass for each status, so merged entries are written before
        // not-for-merge. That lets readers use FETCH_HEAD as a refname to refer
        // to the ref to be merged.
        let mut failed = false;
        for want_status in [FetchHeadStatus::Merge, FetchHeadStatus::NotForMerge, FetchHeadStatus::Ignore] {
            for rm in ref_map {
                let peer = rm.peer_ref.borrow().clone();
                let oid = rm.old_oid.get();
                if rm.status.get() == RefStatus::RejectShallow {
                    if want_status == FetchHeadStatus::Merge {
                        warning!(
                            "rejected {} because shallow roots are not allowed to be updated",
                            b(peer.as_ref().map_or(&rm.name, |peer| &peer.name))
                        );
                    }
                    continue;
                }

                // When writing FETCH_HEAD we need to determine whether we already
                // have the commit or not. If not, then the reference is not for
                // merge and needs to be written to the reflog after other commits
                // which we already have. We're not interested in this property
                // though in case FETCH_HEAD is not to be updated, so we can skip
                // the classification in that case.
                if fetch_head_stream().is_some() {
                    // References in "refs/tags/" are often going to point to
                    // annotated tags, which are not part of the commit-graph. We
                    // thus only try to look up refs in the graph which are not in
                    // that namespace.
                    let in_graph = !rm.name.starts_with(b"refs/tags/") && lookup_commit_in_graph(repo, &oid).is_some();
                    if !in_graph && lookup_commit_reference_gently(repo, &oid, true).is_none() {
                        rm.fetch_head_status.set(FetchHeadStatus::NotForMerge);
                    }
                }
                if rm.fetch_head_status.get() != want_status {
                    continue;
                }

                let ref_ = peer.map(|peer| {
                    let ref_ = alloc_ref(peer.name.as_slice());
                    ref_.old_oid.set(peer.old_oid.get());
                    ref_.new_oid.set(oid);
                    ref_.force.set(peer.force.get());
                    ref_
                });

                if fetch.config.recurse_submodules.get() != SubmoduleRecurseMode::Off
                    && ref_.as_ref().is_none_or(|ref_| ref_.old_oid.get() != oid)
                {
                    check_for_new_submodule_commits(&oid);
                }

                let (kind, what): (_, &[u8]) = if rm.name == b"HEAD" {
                    ("", b"")
                } else if let Some(what) = rm.name.strip_prefix(b"refs/heads/") {
                    ("branch", what)
                } else if let Some(what) = rm.name.strip_prefix(b"refs/tags/") {
                    ("tag", what)
                } else if let Some(what) = rm.name.strip_prefix(b"refs/remotes/") {
                    ("remote-tracking branch", what)
                } else {
                    ("", &rm.name)
                };
                let mut note = Vec::new();
                if !what.is_empty() {
                    if !kind.is_empty() {
                        addf!(note, "{} ", kind);
                    }
                    addf!(note, "'{}' of ", b(what));
                }
                let Some(display) = &self.display else { BUG!("display state is not initialized") };
                self.fetch_head.append(&oid, rm.fetch_head_status.get(), &note, display.short_url());

                if let Some(ref_) = ref_ {
                    failed |= self.update_local_ref(&ref_, rm);
                } else if fetch.write_fetch_head.get() || fetch.dry_run.get() {
                    // Display fetches written to FETCH_HEAD (or would be written
                    // to FETCH_HEAD, if --dry-run is set).
                    self.updates.push(UpdateInfo {
                        failed: false,
                        success_code: '*',
                        fail_code: '*',
                        summary: if kind.is_empty() { "branch" } else { kind }.into(),
                        success_detail: None,
                        fail_detail: None,
                        local: b"FETCH_HEAD".to_vec(),
                        remote: rm.name.clone(),
                        old_oid: rm.new_oid.get(),
                        new_oid: oid,
                    });
                }
            }
        }

        if advice_enabled(Advice::FetchShowForcedUpdates) {
            let ms = fetch.forced_updates_ms.get();
            if !fetch.config.show_forced_updates.get() {
                warning!(
                    "fetch normally indicates which branches had a forced update,\n\
                     but that check has been disabled; to re-enable, use '--show-forced-updates'\n\
                     flag or run 'git config fetch.showForcedUpdates true'"
                );
            } else if ms > FORCED_UPDATES_DELAY_WARNING_IN_MS {
                warning!(
                    "it took {:.2} seconds to check forced updates; you can use\n\
                     '--no-show-forced-updates' or run 'git config fetch.showForcedUpdates false'\n\
                     to avoid this check\n",
                    ms as f64 / 1000.0
                );
            }
        }
        failed
    }

    fn fetch_and_consume_refs(&mut self, transport: &mut Transport, ref_map: &[RefPtr]) -> bool {
        let repo = the_repository();
        // We don't need to perform a fetch in case we can already satisfy all
        // refs.
        let mut connectivity_checked = true;
        let mut failed = false;
        if !self.fetch.exist_and_connected(ref_map) {
            trace2::region_enter("fetch", "fetch_refs", Some(repo));
            failed = transport.fetch_refs(ref_map) != 0;
            trace2::region_leave("fetch", "fetch_refs", Some(repo));
            connectivity_checked = transport.smart_options().is_some_and(|options| options.connectivity_checked);
        }
        if !failed {
            trace2::region_enter("fetch", "consume_refs", Some(repo));
            failed = self.store_updated_refs(connectivity_checked, ref_map);
            trace2::region_leave("fetch", "consume_refs", Some(repo));
        }
        transport.unlock_pack();
        failed
    }

    /// Returns whether it failed.
    fn prune_refs(&mut self, rs: &Refspec, ref_map: &[RefPtr]) -> bool {
        let dry_run = self.fetch.dry_run.get();
        let refs = get_main_ref_store(the_repository());
        let stale_refs = get_stale_heads(rs, ref_map);
        let mut refnames = StringList::new();
        for ref_ in &stale_refs {
            refnames.append(ref_.name.as_slice());
        }

        let mut failed = false;
        if !dry_run {
            if let Some(transaction) = &mut self.transaction {
                let mut err = Vec::new();
                for ref_ in &stale_refs {
                    if transaction.delete(&ref_.name, None, 0, Some(b"fetch: prune"), &mut err).is_err() {
                        return true;
                    }
                }
            } else {
                failed = refs.delete_refs(Some(b"fetch: prune"), &refnames, 0) != 0;
            }
        }

        if self.fetch.verbosity.get() >= 0 {
            let summary_width = transport_summary_width(&stale_refs);
            let (deleted, none) = (tr!("[deleted]"), tr!("(none)"));
            for ref_ in &stale_refs {
                let update = RefUpdate {
                    code: '-',
                    summary: &deleted.0,
                    detail: None,
                    remote: &none.0,
                    local: &ref_.name,
                    old_oid: ref_.new_oid.get(),
                    new_oid: ref_.old_oid.get(),
                };
                self.display().show(&update, summary_width);
            }
            refnames.sort();
            refs.warn_dangling_symrefs(&mut stderr(), "   ", dry_run, &refnames);
        }
        failed
    }

    /// Fetches tags that point to what was just fetched. Returns whether it
    /// failed.
    fn backfill_tags(&mut self, transport: &mut Transport, tags: &[RefPtr], ref_map: &[RefPtr]) -> bool {
        // Once we have set TRANS_OPT_DEEPEN_SINCE, we can't unset it when remote
        // helper is used (setting it to an empty string is not unsetting). We
        // could extend the remote helper protocol for that, but for now, just
        // force a new connection without deepen-since. Similar story for
        // deepen-not.
        let fetch = self.fetch;
        let mut secondary =
            if transport.cannot_reuse || fetch.deepen_since.borrow().is_some() || !fetch.deepen_not.borrow().is_empty()
            {
                Some(fetch.prepare_transport(transport.remote, false))
            } else {
                None
            };
        let transport = secondary.as_mut().unwrap_or(transport);
        transport.set_option(TRANS_OPT_FOLLOWTAGS, None);
        transport.set_option(TRANS_OPT_DEPTH, Some(b"0"));
        transport.set_option(TRANS_OPT_DEEPEN_RELATIVE, None);

        // References fetched before the tag backfill aren't yet committed to
        // disk, so negotiation cannot discover them. Advertise them to the
        // server, so that it does not re-send objects we already have.
        let mut fetched_tips = ref_map.iter().map(|rm| rm.old_oid.get()).filter(|oid| !oid.is_null()).peekable();
        if fetched_tips.peek().is_some()
            && let Some(options) = transport.smart_options()
        {
            let include_tips = options.negotiation_include_tips.get_or_insert_default();
            fetched_tips.for_each(|oid| include_tips.append(oid));
        }

        let failed = self.fetch_and_consume_refs(transport, tags);
        if let Some(secondary) = secondary {
            secondary.disconnect();
        }
        failed
    }

    /// Commits the reference transaction. If it isn't an atomic transaction,
    /// handles rejected updates as part of using batched updates. Returns
    /// the exit code.
    fn commit(&mut self, remote_name: &[u8]) -> i32 {
        let Some(mut transaction) = self.transaction.take() else { return 0 };
        if let Err(err) = transaction.commit(&mut self.err) {
            return err as i32;
        }
        let mut retcode = 0;
        if !self.fetch.atomic.get() {
            let mut reporter = RejectionReporter::default();
            transaction.for_each_rejected_update(|update| {
                reporter.report(update, remote_name);
                self.rejected_refs.insert(update.refname.to_vec());
                retcode = 1;
            });
        }
        retcode
    }

    /// Everything up to the cleanup, for which it returns the exit code.
    fn run(&mut self, transport: &mut Transport, rs: &mut Refspec, updated_tips: &mut OidSet) -> (i32, usize) {
        let repo = the_repository();
        let fetch = self.fetch;
        let remote = transport.remote;
        let verbosity = fetch.verbosity.get();
        let mut autotags = remote.fetch_tags.get() == 1;
        let mut summary_width = 0;
        if fetch.tags.get() == TAGS_DEFAULT {
            match remote.fetch_tags.get() {
                2 => fetch.tags.set(TAGS_SET),
                -1 => fetch.tags.set(TAGS_UNSET),
                _ => {}
            }
        }
        let tags = fetch.tags.get();

        // If not appending, truncate FETCH_HEAD.
        if !fetch.append.get() && fetch.write_fetch_head.get() && truncate_fetch_head() != 0 {
            return (-1, summary_width);
        }

        let mut follow_remote_head = FollowRemoteHead::Never;
        let mut ls_refs_options = TransportLsRefsOptions::default();
        let ref_prefixes = &mut ls_refs_options.ref_prefixes;
        if !rs.items.is_empty() {
            rs.ref_prefixes(ref_prefixes);
        } else {
            let branch = branch_get(None);
            if !remote.fetch.borrow().items.is_empty() {
                remote.fetch.borrow().ref_prefixes(ref_prefixes);
                follow_remote_head = match remote.follow_remote_head.get() {
                    FollowRemoteHead::Unconfigured => fetch.config.follow_remote_head(),
                    configured => configured,
                };
            }
            if let Some(branch) = branch.filter(|_| has_merge_from(branch, remote)) {
                ref_prefixes.extend(branch.merge.borrow().iter().filter_map(|merge| merge.src.clone()));
            }
            // If there are no refs specified to fetch, then we just fetch HEAD;
            // mention that to narrow the advertisement.
            if ref_prefixes.is_empty() {
                ref_prefixes.push(b"HEAD".to_vec());
            }
        }
        if tags == TAGS_SET || tags == TAGS_DEFAULT {
            ref_prefixes.push(b"refs/tags/".to_vec());
        }
        if follow_remote_head != FollowRemoteHead::Never {
            ref_prefixes.push(b"HEAD".to_vec());
        }

        // Only initiate ref listing if we have at least one ref we want to know
        // about.
        let mut remote_refs = RefList::new();
        if !ref_prefixes.is_empty() {
            trace2::region_enter("fetch", "remote_refs", Some(repo));
            remote_refs = transport.get_remote_refs(Some(&mut ls_refs_options));
            trace2::region_leave("fetch", "remote_refs", Some(repo));
        }

        let ref_map = fetch.get_ref_map(remote, &remote_refs, rs, &mut autotags);
        if !fetch.update_head_ok.get() {
            check_not_current_branch(&ref_map);
        }

        if fetch.write_fetch_head.get() {
            let filename = git_path_fetch_head(repo);
            let fp = fopen_write(filename, libc::O_APPEND);
            if fp.is_none() {
                error_errno!("cannot open '{}'", b(&filename));
                return (-1, summary_width);
            }
            *fetch_head_stream() = fp;
            atexit(close_fetch_head);
        }
        self.display = Some(DisplayState::new(&ref_map, &transport.url, fetch.config.display_format.get(), verbosity));

        let refs = get_main_ref_store(repo);
        if fetch.atomic.get() {
            self.transaction = Some(refs.transaction_begin(0));
        }
        if tags == TAGS_DEFAULT && autotags {
            transport.set_option(TRANS_OPT_FOLLOWTAGS, Some(b"1"));
        }
        let mut failed = false;
        if fetch.prune.get() == Some(true) {
            // We only prune based on refspecs specified explicitly (via command
            // line or configuration); we don't care whether --tags was specified.
            failed = if rs.items.is_empty() {
                self.prune_refs(&remote.fetch.borrow(), &ref_map)
            } else {
                self.prune_refs(rs, &ref_map)
            };
        }

        // If not atomic, we can still use batched updates, which would be much
        // more performant. We don't initiate the transaction before pruning, since
        // pruning must be an independent step, to avoid F/D conflicts.
        self.transaction.get_or_insert_with(|| refs.transaction_begin(REF_TRANSACTION_ALLOW_FAILURE));

        if self.fetch_and_consume_refs(transport, &ref_map) {
            return (1, summary_width);
        }

        // If neither --no-tags nor --tags was specified, do automated tag
        // following.
        if tags == TAGS_DEFAULT && autotags {
            let mut tags_ref_map = RefList::new();
            find_non_local_tags(&remote_refs, self.transaction.as_ref(), &mut tags_ref_map);
            // If backfilling of tags fails then we want to tell the user so, but
            // we have to continue regardless to populate upstream information of
            // the references we have already fetched above. The exception though
            // is when `--atomic` is passed: in that case we'll abort the
            // transaction and don't commit anything.
            if !tags_ref_map.is_empty() {
                failed |= self.backfill_tags(transport, &tags_ref_map, &ref_map);
            }
        }
        if failed {
            return (1, summary_width);
        }

        if verbosity >= 0 {
            summary_width = transport_summary_width(&ref_map);
        }
        let retcode = self.commit(remote.name);
        // With '--atomic', bail out if the transaction fails. Without '--atomic',
        // continue to fetch head and perform other post-fetch operations.
        if retcode != 0 && fetch.atomic.get() {
            return (retcode, summary_width);
        }
        self.fetch_head.commit();
        collect_updated_tips(updated_tips, &ref_map);

        if fetch.set_upstream.get() && !configure_upstream(&ref_map, remote) {
            return (retcode, summary_width);
        }
        if follow_remote_head != FollowRemoteHead::Never {
            set_head(&remote_refs, remote, follow_remote_head, verbosity);
        }
        (retcode, summary_width)
    }
}

impl Fetch {
    fn new(args: &[Vec<u8>]) -> Fetch {
        let mut default_rla = b"fetch".to_vec();
        for arg in args.iter().skip(1) {
            // This handles non-URLs gracefully.
            addf!(default_rla, " {}", b(&transport_anonymize_url(arg)));
        }
        let mut filter_options = ListObjectsFilterOptions::default();
        filter_options.allow_auto_filter = true;
        Fetch {
            prefetch: Cell::default(),
            prune: Cell::default(),
            prune_tags: Cell::default(),
            append: Cell::default(),
            dry_run: Cell::default(),
            force: Cell::default(),
            keep: Cell::default(),
            update_head_ok: Cell::default(),
            write_fetch_head: Cell::new(true),
            verbosity: Cell::default(),
            deepen_relative: Cell::default(),
            set_upstream: Cell::default(),
            refetch: Cell::default(),
            progress: Cell::default(),
            tags: Cell::new(TAGS_DEFAULT),
            update_shallow: Cell::default(),
            deepen: Cell::default(),
            atomic: Cell::default(),
            family: Cell::default(),
            depth: RefCell::default(),
            deepen_since: RefCell::default(),
            upload_pack: RefCell::default(),
            deepen_not: RefCell::default(),
            default_rla,
            // Without a repository there is only the help.
            refmap: RefCell::new(Refspec::new_fetch(the_repository().hash_algo_opt().unwrap_or(HashAlgo::Sha1))),
            server_options: RefCell::default(),
            negotiation_restrict: RefCell::default(),
            negotiation_include: RefCell::default(),
            filter_options: RefCell::new(filter_options),
            config: FetchConfig::new(),
            forced_updates_ms: Cell::default(),
        }
    }

    fn has_filter(&self) -> bool {
        self.filter_options.borrow().choice != ListObjectsFilterChoice::Disabled
    }

    /// Pairs the refs of the remote with those to update.
    fn get_ref_map(&self, remote: RemoteRef, remote_refs: &[RefPtr], rs: &mut Refspec, autotags: &mut bool) -> RefList {
        let tags = self.tags.get();
        let prefetch = self.prefetch.get();
        let mut ref_map = RefList::new();
        // Opportunistically-updated references.
        let mut orefs = RefList::new();
        let has_dst = |item: &RefspecItem| item.dst.as_ref().is_some_and(|dst| !dst.is_empty());

        if prefetch {
            filter_prefetch_refspec(rs);
            filter_prefetch_refspec(&mut remote.fetch.borrow_mut());
        }

        let remote_fetch = remote.fetch.borrow();
        let refmap = self.refmap.borrow();
        if !rs.items.is_empty() {
            for item in &rs.items {
                get_fetch_map(remote_refs, item, &mut ref_map, false);
                *autotags |= has_dst(item);
            }
            // Merge everything on the command line (but not --tags).
            for rm in &ref_map {
                rm.fetch_head_status.set(FetchHeadStatus::Merge);
            }

            // For any refs that we happen to be fetching via command-line
            // arguments, the destination ref might have been missing or have been
            // different than the remote-tracking ref that would be derived from
            // the configured refspec.  In these cases, we want to take the
            // opportunity to update their configured remote-tracking reference.
            // However, we do not want to mention these entries in FETCH_HEAD at
            // all, as they would simply be duplicates of existing entries, so we
            // set them to be ignored below.
            //
            // We compute these entries now, based only on the refspecs specified
            // on the command line.  But we add them to the list following the
            // refspecs resulting from the tags option so that one of the latter,
            // which is not for merge, is not removed by ref_remove_duplicates() in
            // favor of one of these opportunistic entries.
            let fetch_refspec = if refmap.items.is_empty() { &*remote_fetch } else { &*refmap };
            for item in &fetch_refspec.items {
                get_fetch_map(&ref_map, item, &mut orefs, true);
            }
        } else if !refmap.items.is_empty() {
            die!("--refmap option is only meaningful with command-line refspec(s)");
        } else {
            // Use the defaults.
            let branch = branch_get(None);
            let has_merge = branch_has_merge_config(branch);
            let merges_from_remote = has_merge_from(branch, remote);
            if !remote_fetch.items.is_empty() || merges_from_remote {
                for (i, item) in remote_fetch.items.iter().enumerate() {
                    get_fetch_map(remote_refs, item, &mut ref_map, false);
                    *autotags |= has_dst(item);
                    if i == 0
                        && !has_merge
                        && !item.pattern
                        && let Some(first) = ref_map.first()
                    {
                        first.fetch_head_status.set(FetchHeadStatus::Merge);
                    }
                }
                // If the remote we're fetching from is the same as given in
                // branch.<name>.remote, we add the ref given in
                // branch.<name>.merge, too.
                if let Some(branch) = branch.filter(|_| merges_from_remote) {
                    add_merge_config(&mut ref_map, remote_refs, branch);
                }
            } else if !prefetch {
                let Some(head) = get_remote_ref(remote_refs, b"HEAD") else { die!("couldn't find remote ref HEAD") };
                head.fetch_head_status.set(FetchHeadStatus::Merge);
                ref_map.push(head);
            }
        }

        if tags == TAGS_SET {
            // Also fetch all tags.
            if let Some(item) = RefspecItem::parse_push(TAG_REFSPEC.as_bytes(), the_repository().hash_algo()) {
                get_fetch_map(remote_refs, &item, &mut ref_map, false);
            }
        } else if tags == TAGS_DEFAULT && *autotags {
            find_non_local_tags(remote_refs, None, &mut ref_map);
        }

        // Now append any refs to be updated opportunistically.
        for rm in &orefs {
            rm.fetch_head_status.set(FetchHeadStatus::Ignore);
        }
        ref_map.append(&mut orefs);

        // Apply negative refspecs first, before we remove duplicates. This is
        // necessary as negative refspecs might remove an otherwise conflicting
        // duplicate.
        apply_negative_refspecs(&mut ref_map, if rs.items.is_empty() { &remote_fetch } else { rs });
        let ref_map = ref_remove_duplicates(ref_map);

        if ref_map.iter().any(|rm| rm.peer_ref.borrow().is_some()) {
            let mut existing_refs = HashMap::new();
            get_main_ref_store(the_repository()).for_each_ref(&mut |ref_| {
                existing_refs.insert(ref_.name.to_vec(), ref_.oid);
                0
            });
            for rm in &ref_map {
                if let Some(peer) = &*rm.peer_ref.borrow()
                    && let Some(oid) = existing_refs.get(&peer.name)
                {
                    peer.old_oid.set(*oid);
                }
            }
        }
        ref_map
    }

    /// We would want to bypass the object transfer altogether if everything we
    /// are going to fetch already exists and is connected locally.
    fn exist_and_connected(&self, ref_map: &[RefPtr]) -> bool {
        // If we are deepening a shallow clone we already have these objects
        // reachable.  Running rev-list here will return with a good (0) exit
        // status and we'll bypass the fetch that we really need to perform.
        // Claiming failure now will ensure we perform the network exchange to
        // deepen our history.
        //
        // Similarly, if we need to refetch, we always want to perform a full fetch
        // ignoring existing objects.
        if self.deepen.get() || self.refetch.get() {
            return false;
        }
        // check_connected() allows objects to merely be promised, but we need all
        // direct targets to exist.
        if !ref_map.iter().all(|ref_| has_object(&ref_.old_oid.get(), ODB_HAS_OBJECT_RECHECK_PACKED)) {
            return false;
        }
        let opt =
            CheckConnectedOptions { quiet: true, exclude_hidden_refs_section: Some("fetch"), ..Default::default() };
        check_connected(the_repository(), &mut iterate_ref_map(ref_map), &opt) == 0
    }

    fn prepare_transport(&self, remote: RemoteRef, deepen: bool) -> Transport {
        let mut transport = Transport::new(remote, None);
        let t = &mut transport;
        t.set_verbosity(self.verbosity.get(), self.progress.get());
        t.family = self.family.get();
        let deepen = deepen && self.deepen.get();
        if let Some(upload_pack) = self.upload_pack.borrow().as_deref() {
            set_option(t, TRANS_OPT_UPLOADPACK, upload_pack);
        }
        if self.keep.get() {
            set_option(t, TRANS_OPT_KEEP, b"yes");
        }
        if let Some(depth) = self.depth.borrow().as_deref() {
            set_option(t, TRANS_OPT_DEPTH, depth);
        }
        if let Some(deepen_since) = self.deepen_since.borrow().as_deref().filter(|_| deepen) {
            set_option(t, TRANS_OPT_DEEPEN_SINCE, deepen_since);
        }
        let deepen_not = self.deepen_not.borrow();
        if deepen && !deepen_not.is_empty() {
            let ret = t.set_deepen_not(&deepen_not);
            report_option(t, "deepen-not", b"", ret);
        }
        if self.deepen_relative.get() != 0 {
            set_option(t, TRANS_OPT_DEEPEN_RELATIVE, b"yes");
        }
        if self.update_shallow.get() {
            set_option(t, TRANS_OPT_UPDATE_SHALLOW, b"yes");
        }
        if self.refetch.get() {
            set_option(t, TRANS_OPT_REFETCH, b"yes");
        }
        if self.has_filter() {
            set_option(t, TRANS_OPT_LIST_OBJECTS_FILTER, self.filter_options.borrow_mut().expand_spec());
            set_option(t, TRANS_OPT_FROM_PROMISOR, b"1");
        }

        // What to call the setting in case it is ignored.
        let mut name = b"--negotiation-restrict".to_vec();
        if self.negotiation_restrict.borrow().is_empty() && !remote.negotiation_restrict.borrow().is_empty() {
            *self.negotiation_restrict.borrow_mut() = remote.negotiation_restrict.borrow().clone();
            name = xstrfmt!("remote.{}.negotiationRestrict", b(remote.name));
        }
        let restrict = self.negotiation_restrict.borrow();
        if !restrict.is_empty() {
            match t.smart_options() {
                Some(options) => {
                    options.negotiation_restrict_tips = Some(negotiation_tips(&restrict, "--negotiation-restrict"));
                }
                None => {
                    warning!("ignoring {} because the protocol does not support it", b(&name));
                }
            }
        }
        let mut include = self.negotiation_include.borrow().clone();
        let mut name = b"--negotiation-include".to_vec();
        if include.is_empty() {
            include = remote.negotiation_include.borrow().clone();
            name = xstrfmt!("remote.{}.negotiationInclude", b(remote.name));
        }
        if !include.is_empty() {
            match t.smart_options() {
                Some(options) => {
                    options.negotiation_include_tips = Some(negotiation_tips(&include, "--negotiation-include"));
                }
                None => {
                    warning!("ignoring {} because the protocol does not support it", b(&name));
                }
            }
        }
        transport
    }

    fn do_fetch(&self, transport: &mut Transport, rs: &mut Refspec, updated_tips: &mut OidSet) -> i32 {
        let mut run = Run {
            fetch: self,
            display: None,
            transaction: None,
            fetch_head: FetchHead { atomic: self.atomic.get(), buf: Vec::new() },
            updates: Vec::new(),
            rejected_refs: HashSet::new(),
            err: Vec::new(),
        };
        let (retcode, summary_width) = run.run(transport, rs, updated_tips);

        // When using batched updates, we want to commit the non-rejected updates
        // and also handle the rejections.
        if retcode != 0 && !self.atomic.get() {
            run.commit(transport.remote.name);
        }

        let Run { mut display, transaction, updates, rejected_refs, mut err, .. } = run;
        if let Some(display) = &mut display {
            for mut update in updates {
                update.failed |= rejected_refs.contains(&update.local);
                update.show(display, summary_width);
            }
        }
        if retcode != 0 {
            if !err.is_empty() {
                error!("{}", b(&err));
                err.clear();
            }
            if let Some(transaction) = transaction
                && transaction.abort(&mut err).is_err()
                && !err.is_empty()
            {
                error!("{}", b(&err));
            }
        }
        close_fetch_head();
        retcode
    }

    /// `add_options_to_argv()`: what children have to know.
    fn add_options(&self, argv: &mut Vec<Vec<u8>>) {
        let mut add = |cond: bool, arg: &str| {
            if cond {
                argv.push(arg.into());
            }
        };
        let recurse = self.config.recurse_submodules.get();
        let (tags, verbosity) = (self.tags.get(), self.verbosity.get());
        add(self.dry_run.get(), "--dry-run");
        if let Some(prune) = self.prune.get() {
            add(true, if prune { "--prune" } else { "--no-prune" });
        }
        if let Some(prune_tags) = self.prune_tags.get() {
            add(true, if prune_tags { "--prune-tags" } else { "--no-prune-tags" });
        }
        add(self.update_head_ok.get(), "--update-head-ok");
        add(self.force.get(), "--force");
        add(self.keep.get(), "--keep");
        add(recurse == SubmoduleRecurseMode::On, "--recurse-submodules");
        add(recurse == SubmoduleRecurseMode::Off, "--no-recurse-submodules");
        add(recurse == SubmoduleRecurseMode::OnDemand, "--recurse-submodules=on-demand");
        add(tags == TAGS_SET, "--tags");
        add(tags == TAGS_UNSET, "--no-tags");
        add(verbosity >= 2, "-v");
        add(verbosity >= 1, "-v");
        add(verbosity < 0, "-q");
        add(self.family.get() == TransportFamily::Ipv4, "--ipv4");
        add(self.family.get() == TransportFamily::Ipv6, "--ipv6");
        add(!self.write_fetch_head.get(), "--no-write-fetch-head");
        add(self.config.display_format.get() == DisplayFormat::Porcelain, "--porcelain");
    }

    fn announces_remotes(&self) -> bool {
        self.verbosity.get() >= 0 && self.config.display_format.get() != DisplayFormat::Porcelain
    }

    fn fetch_multiple(&self, list: &StringList, max_children: i32) -> i32 {
        if !self.append.get() && self.write_fetch_head.get() {
            let errcode = truncate_fetch_head();
            if errcode != 0 {
                return errcode;
            }
        }

        // Cancel out the fetch.bundleURI config when running subprocesses, to
        // avoid fetching from the same bundle list multiple times.
        let mut argv: Vec<Vec<u8>> =
            ["-c", "fetch.bundleURI=", "fetch", "--append", "--no-auto-gc", "--no-write-commit-graph"]
                .map(Into::into)
                .to_vec();
        argv.extend(self.server_options.borrow().strings().map(|option| xstrfmt!("--server-option={}", b(option))));
        self.add_options(&mut argv);

        let mut result = 0;
        if max_children != 1 && list.len() != 1 {
            argv.push(b"--end-of-options".to_vec());
            let opts = RunProcessParallelOpts {
                tr2_category: Some("fetch"),
                tr2_label: Some("parallel/fetch"),
                processes: max_children as usize,
                ungroup: false,
            };
            let mut state =
                ParallelFetch { argv: &argv, remotes: list.iter(), result: 0, announce: self.announces_remotes() };
            run_processes_parallel(&opts, &mut state);
            result = state.result;
        } else {
            for name in list.strings() {
                let mut cmd = ChildProcess { git_cmd: true, ..Default::default() };
                cmd.args.extend_from_slice(&argv);
                cmd.args.push(name.to_vec());
                if self.announces_remotes() {
                    printf!(_("Fetching {}\n"), b(name));
                }
                if run_command(&mut cmd) != 0 {
                    error!("could not fetch {}", b(name));
                    result = 1;
                }
            }
        }
        (result != 0) as i32
    }

    /// Fetching from the promisor remote should use the given filter-spec or
    /// inherit the default filter-spec from the config.
    fn setup_partial(&self, remote: RemoteRef) {
        let mut filter_options = self.filter_options.borrow_mut();
        // Explicit --no-filter argument overrides everything, regardless of any
        // prior partial clones and fetches.
        if filter_options.no_filter {
            return;
        }
        if filter_options.choice != ListObjectsFilterChoice::Disabled {
            // If this is a partial-fetch request, we enable partial on this repo if
            // not already enabled and remember the given filter-spec as the default
            // for subsequent fetches to this remote if there is currently no
            // default filter-spec.
            partial_clone_register(remote.name, &mut filter_options);
        } else if repo_has_promisor_remote(the_repository()) {
            filter_options.partial_clone_get_default_filter_spec(remote.name);
        }
    }

    fn fetch_one(
        &self,
        remote: RemoteRef,
        args: &[Vec<u8>],
        prune_tags_ok: bool,
        use_stdin_refspecs: bool,
        updated_tips: &mut OidSet,
    ) -> i32 {
        let mut rs = Refspec::new_fetch(the_repository().hash_algo());
        let remote_via_config = remote.is_configured(false);
        let mut transport = self.prepare_transport(remote, true);

        // The command line, the remote and the general configuration, or the
        // default not to prune.
        let decide = |cmdline: &Cell<Option<bool>>, remote: Option<bool>, config: Option<bool>| {
            let value = cmdline.get().or(remote).or(config).unwrap_or(false);
            cmdline.set(Some(value));
            value
        };
        decide(&self.prune, remote.prune.get(), self.config.prune.get());
        let prune_tags = decide(&self.prune_tags, remote.prune_tags.get(), self.config.prune_tags.get());
        if prune_tags_ok && prune_tags {
            if remote_via_config {
                remote.fetch.borrow_mut().append(TAG_REFSPEC.as_bytes());
            }
            if !args.is_empty() || !remote_via_config {
                rs.append(TAG_REFSPEC.as_bytes());
            }
        }

        let mut args = args.iter();
        while let Some(arg) = args.next() {
            if arg == b"tag" {
                let Some(tag) = args.next() else { die!("you need to specify a tag name") };
                rs.append(&xstrfmt!("refs/tags/{0}:refs/tags/{0}", b(tag)));
            } else {
                rs.append(arg);
            }
        }
        if use_stdin_refspecs {
            let mut line = Vec::new();
            while strbuf::getline_lf(&mut line, &mut stdin()) {
                rs.append(&line);
            }
        }

        if !self.server_options.borrow().is_empty() {
            transport.server_options = Some(self.server_options.borrow().clone());
        }

        sigchain::push_ignore(libc::SIGPIPE);
        let exit_code = self.do_fetch(&mut transport, &mut rs, updated_tips);
        sigchain::pop(libc::SIGPIPE);
        transport.disconnect();
        exit_code
    }

    /// Prints the commits that both sides have, without fetching anything.
    fn negotiate_only(&self, remote: Option<RemoteRef>) -> i32 {
        let Some(remote) = remote else { die!("must supply remote when using --negotiate-only") };
        let mut transport = self.prepare_transport(remote, true);
        let Some(options) = transport.smart_options() else {
            warning!("protocol does not support --negotiate-only, exiting");
            return 1;
        };
        if options.negotiation_restrict_tips.is_none() {
            die!("{} needs one or more {}", "--negotiate-only", "--negotiation-restrict=*");
        }
        options.acked_commits = Some(Vec::new());
        if !self.server_options.borrow().is_empty() {
            transport.server_options = Some(self.server_options.borrow().clone());
        }
        let result = transport.fetch_refs(&[]);
        let acked_commits = transport.smart_options().and_then(|options| options.acked_commits.take());
        for oid in khash_order(&acked_commits.unwrap_or_default()) {
            printf!("{}\n", oid);
        }
        result
    }

    fn write_commit_graph(&self, updated_tips: &OidSet, tips_only: bool) {
        let repo = the_repository();
        let mut opts = CommitGraphWriteOptions { flags: COMMIT_GRAPH_WRITE_SPLIT, ..Default::default() };
        if self.progress.get() != Some(false) {
            opts.flags |= COMMIT_GRAPH_WRITE_PROGRESS;
        }
        if tips_only {
            opts.commits = Some(updated_tips);
        } else {
            opts.flags |= COMMIT_GRAPH_WRITE_REACHABLE;
        }
        trace2::region_enter("fetch", "write-commit-graph", Some(repo));
        commit_graph_write(repo, repo.objects().source().base().path(), &opts);
        trace2::region_leave("fetch", "write-commit-graph", Some(repo));
    }
}

/// `struct parallel_fetch_state`
struct ParallelFetch<'a> {
    argv: &'a [Vec<u8>],
    remotes: std::slice::Iter<'a, crate::string_list::StringListItem>,
    result: i32,
    announce: bool,
}

impl<'a> ParallelTasks for ParallelFetch<'a> {
    type Task = &'a [u8];

    fn get_next_task(&mut self, cp: &mut ChildProcess, _out: Option<&mut Vec<u8>>) -> Option<&'a [u8]> {
        let remote = self.remotes.next()?.string.as_slice();
        cp.args.extend_from_slice(self.argv);
        cp.args.push(remote.to_vec());
        cp.git_cmd = true;
        if self.announce {
            printf!(_("Fetching {}\n"), b(remote));
        }
        Some(remote)
    }

    fn start_failure(&mut self, _out: Option<&mut Vec<u8>>, remote: &mut &'a [u8]) -> i32 {
        self.result = error!("could not fetch {}", b(remote));
        0
    }

    fn task_finished(&mut self, result: i32, out: Option<&mut Vec<u8>>, remote: &mut &'a [u8]) -> i32 {
        if result != 0 {
            if let Some(out) = out {
                addf!(*out, _("could not fetch '{}' (exit code: {})\n"), b(remote), result);
            }
            self.result = -1;
        }
        0
    }
}

fn die_incompatible(a: &str, b: &str) -> ! {
    die!("options '{}' and '{}' cannot be used together", a, b)
}

pub fn cmd_fetch(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let repo = the_repository();
    let fetch = Fetch::new(&args);
    let config = &fetch.config;
    let submodule_prefix: RefCell<OptString> = RefCell::new(Some(Vec::new()));
    let all = Cell::new(None::<bool>);
    let multiple = Cell::new(false);
    let enable_auto_gc = Cell::new(true);
    let unshallow = Cell::new(false);
    let max_jobs = Cell::new(-1);
    let recurse_submodules_cli = Cell::new(SubmoduleRecurseMode::Default);
    let recurse_submodules_default = Cell::new(SubmoduleRecurseMode::OnDemand);
    let write_commit_graph = Cell::new(None::<bool>);
    let stdin_refspecs = Cell::new(false);
    let negotiate_only = Cell::new(false);
    let porcelain = Cell::new(false);

    let mut options = opt_verbosity(&fetch.verbosity).to_vec();
    options.extend([
        opt_bool(0, "all", &all, "fetch from all remotes"),
        opt_bool(0, "set-upstream", &fetch.set_upstream, "set upstream for git pull/fetch"),
        opt_bool(b'a', "append", &fetch.append, "append to .git/FETCH_HEAD instead of overwriting"),
        opt_bool(0, "atomic", &fetch.atomic, "use atomic transaction to update references"),
        opt_string(0, "upload-pack", &fetch.upload_pack, "path", "path to upload pack on remote end"),
        opt_force(&fetch.force, "force overwrite of local reference", 0),
        opt_bool(b'm', "multiple", &multiple, "fetch from multiple remotes"),
        opt_set_int(b't', "tags", &fetch.tags, "fetch all tags and associated objects", TAGS_SET),
        opt_set_int(b'n', "", &fetch.tags, "do not fetch all tags (--no-tags)", TAGS_UNSET),
        opt_integer(b'j', "jobs", &max_jobs, "number of submodules fetched in parallel"),
        opt_bool(0, "prefetch", &fetch.prefetch, "modify the refspec to place all refs within refs/prefetch/"),
        opt_bool(b'p', "prune", &fetch.prune, "prune remote-tracking branches no longer on remote"),
        opt_bool(
            b'P',
            "prune-tags",
            &fetch.prune_tags,
            "prune local tags no longer on remote and clobber changed tags",
        ),
        opt_fetch_recurse_submodules(
            "recurse-submodules",
            &recurse_submodules_cli,
            "control recursive fetching of submodules",
        )
        .flags(PARSE_OPT_OPTARG),
        opt_bool(0, "dry-run", &fetch.dry_run, "dry run"),
        opt_bool(0, "porcelain", &porcelain, "machine-readable output"),
        opt_bool(0, "write-fetch-head", &fetch.write_fetch_head, "write fetched references to the FETCH_HEAD file"),
        opt_bool(b'k', "keep", &fetch.keep, "keep downloaded pack"),
        opt_bool(b'u', "update-head-ok", &fetch.update_head_ok, "allow updating of HEAD ref"),
        opt_bool(0, "progress", &fetch.progress, "force progress reporting"),
        opt_string(0, "depth", &fetch.depth, "depth", "deepen history of shallow clone"),
        opt_string(
            0,
            "shallow-since",
            &fetch.deepen_since,
            "time",
            "deepen history of shallow repository based on time",
        ),
        opt_string_list(
            0,
            "shallow-exclude",
            &fetch.deepen_not,
            "ref",
            "deepen history of shallow clone, excluding ref",
        ),
        opt_integer(0, "deepen", &fetch.deepen_relative, "deepen history of shallow clone"),
        opt_bool(0, "unshallow", &unshallow, "convert to a complete repository").flags(PARSE_OPT_NONEG),
        opt_bool(0, "refetch", &fetch.refetch, "re-fetch without negotiating common commits").flags(PARSE_OPT_NONEG),
        opt_string(0, "submodule-prefix", &submodule_prefix, "dir", "prepend this to submodule path output")
            .flags(PARSE_OPT_HIDDEN),
        opt_fetch_recurse_submodules(
            "recurse-submodules-default",
            &recurse_submodules_default,
            "default for recursive fetching of submodules (lower priority than config files)",
        )
        .flags(PARSE_OPT_HIDDEN),
        opt_bool(0, "update-shallow", &fetch.update_shallow, "accept refs that update .git/shallow"),
        // "git fetch --refmap='' origin foo" can be used to tell the command not
        // to store anywhere.
        opt_callback(0, "refmap", "refmap", "specify fetch refmap", |_, arg, _| {
            fetch.refmap.borrow_mut().append(arg.unwrap_or_default());
            0
        })
        .flags(PARSE_OPT_NONEG),
        opt_string_list(b'o', "server-option", &fetch.server_options, "server-specific", "option to transmit"),
    ]);
    options.extend(opt_ipversion(&fetch.family, TransportFamily::Ipv4, TransportFamily::Ipv6));
    options.extend([
        opt_string_list(
            0,
            "negotiation-restrict",
            &fetch.negotiation_restrict,
            "revision",
            "report that we have only objects reachable from this object",
        ),
        opt_alias(0, "negotiation-tip", "negotiation-restrict"),
        opt_string_list(
            0,
            "negotiation-include",
            &fetch.negotiation_include,
            "revision",
            "ensure this ref is always sent as a negotiation have",
        ),
        opt_bool(
            0,
            "negotiate-only",
            &negotiate_only,
            "do not fetch a packfile; instead, print ancestors of negotiation tips",
        ),
        opt_parse_list_objects_filter(&fetch.filter_options),
        opt_bool(0, "auto-maintenance", &enable_auto_gc, "run 'maintenance --auto' after fetching"),
        opt_bool(0, "auto-gc", &enable_auto_gc, "run 'maintenance --auto' after fetching"),
        opt_bool(
            0,
            "show-forced-updates",
            &config.show_forced_updates,
            "check for forced-updates on all updated branches",
        ),
        opt_bool(0, "write-commit-graph", &write_commit_graph, "write the commit-graph after fetching"),
        opt_bool(0, "stdin", &stdin_refspecs, "accept refspecs from stdin"),
    ]);

    packet_trace_identity(b"fetch");
    repo_config(Some(repo), &mut |k, v, kvi| config.read(k, v, kvi));
    if repo.has_git_dir() {
        repo.settings_mut().command_requires_full_index = false;
    }
    parse_options(&mut args, prefix, &options, USAGE, 0);

    let recurse_cli = recurse_submodules_cli.get();
    let recurses = !matches!(recurse_cli, SubmoduleRecurseMode::Off | SubmoduleRecurseMode::Default);
    if recurse_cli != SubmoduleRecurseMode::Default {
        config.recurse_submodules.set(recurse_cli);
    }
    if negotiate_only.get() {
        // --negotiate-only should never recurse into submodules.
        if recurses {
            die_incompatible("--negotiate-only", "--recurse-submodules");
        }
        config.recurse_submodules.set(SubmoduleRecurseMode::Off);
    }
    if config.recurse_submodules.get() != SubmoduleRecurseMode::Off {
        let jobs = Some(&config.submodule_fetch_jobs).filter(|jobs| jobs.get() == -1);
        let recurse = Some(&config.recurse_submodules).filter(|mode| mode.get() == SubmoduleRecurseMode::Default);
        fetch_config_from_gitmodules(repo, jobs, recurse);
    }
    if porcelain.get() {
        // Reference updates in submodules would be ambiguous in porcelain mode, so
        // we reject this combination.
        if recurses {
            die_incompatible("--porcelain", "--recurse-submodules");
        }
        config.recurse_submodules.set(SubmoduleRecurseMode::Off);
        config.display_format.set(DisplayFormat::Porcelain);
    }

    let deepen_relative = fetch.deepen_relative.get();
    let has_depth = || fetch.depth.borrow().is_some();
    if deepen_relative != 0 {
        if deepen_relative < 0 {
            die!("negative depth in --deepen is not supported");
        }
        if has_depth() {
            die_incompatible("--deepen", "--depth");
        }
        *fetch.depth.borrow_mut() = Some(deepen_relative.to_string().into());
    }
    if unshallow.get() {
        if has_depth() {
            die_incompatible("--depth", "--unshallow");
        }
        if !is_repository_shallow(repo) {
            die!("--unshallow on a complete repository does not make sense");
        }
        *fetch.depth.borrow_mut() = Some(INFINITE_DEPTH.to_string().into());
    }
    // No need to be strict, Transport::set_option() will validate it again.
    if let Some(depth) = fetch.depth.borrow().as_deref()
        && atoi(depth) < 1
    {
        die!("depth {} is not a positive number", b(depth));
    }
    fetch.deepen.set(has_depth() || fetch.deepen_since.borrow().is_some() || !fetch.deepen_not.borrow().is_empty());

    // FETCH_HEAD never gets updated in --dry-run mode.
    if fetch.dry_run.get() {
        fetch.write_fetch_head.set(false);
    }
    if max_jobs.get() == 0 {
        max_jobs.set(online_cpus());
    }

    if let Some(bundle_uri) = repo.config_get_string_tmp("fetch.bundleuri")
        && fetch_bundle_uri(repo, &bundle_uri).0 != 0
    {
        warning!("failed to fetch bundles from '{}'", b(&bundle_uri));
    }

    // Without --[no-]all, only use the config option if no remote was explicitly
    // specified.
    let all = all.get().unwrap_or(args.is_empty() && config.all.get());
    let mut list = StringList::<()>::new();
    let mut remote = None;
    let mut refspecs: &[Vec<u8>] = &[];
    let mut prune_tags_ok = true;
    if all {
        match args.len() {
            0 => {}
            1 => die!("fetch --all does not take a repository argument"),
            _ => die!("fetch --all does not make sense with refspecs"),
        }
        for_each_remote(&mut |remote| {
            if !remote.skip_default_update.get() {
                list.append(remote.name);
            }
            0
        });
        // Do not do fetch_multiple() of one.
        if let [item] = list.items.as_slice() {
            remote = remote_get(Some(&item.string));
        }
    } else if args.is_empty() {
        // No arguments -- use default remote.
        remote = remote_get(None);
    } else if multiple.get() {
        // All arguments are assumed to be remotes or groups.
        for arg in &args {
            if !add_remote_or_group(arg, &mut list) {
                die!("no such remote or remote group: {}", b(arg));
            }
        }
    } else {
        // Single remote or group.
        add_remote_or_group(&args[0], &mut list);
        if list.len() > 1 {
            if args.len() > 1 {
                die!("fetching a group and specifying refspecs does not make sense");
            }
        } else {
            remote = remote_get(Some(&args[0]));
            prune_tags_ok = args.len() == 1;
            refspecs = &args[1..];
        }
    }
    list.remove_duplicates();

    if negotiate_only.get() {
        trace2::region_enter("fetch", "negotiate-only", Some(repo));
        let result = fetch.negotiate_only(remote);
        trace2::region_leave("fetch", "negotiate-only", Some(repo));
        // Skip irrelevant tasks because we know objects were not fetched.
        return result;
    }

    let mut updated_tips = OidSet::default();
    // Whether there is a commit-graph already, to which only the tips have to be
    // added.
    let mut has_graph = false;
    let mut result;
    if let Some(remote) = remote {
        if fetch.has_filter() || repo_has_promisor_remote(repo) {
            trace2::region_enter("fetch", "setup-partial", Some(repo));
            fetch.setup_partial(remote);
            trace2::region_leave("fetch", "setup-partial", Some(repo));
        }
        trace2::region_enter("fetch", "fetch-one", Some(repo));
        result = fetch.fetch_one(remote, refspecs, prune_tags_ok, stdin_refspecs.get(), &mut updated_tips);
        has_graph = prepare_commit_graph(repo).is_some();
        trace2::region_leave("fetch", "fetch-one", Some(repo));
    } else {
        if fetch.has_filter() {
            die!("--filter can only be used with the remote configured in extensions.partialclone");
        }
        if fetch.atomic.get() {
            die!("--atomic can only be used when fetching from one remote");
        }
        if stdin_refspecs.get() {
            die!("--stdin can only be used when fetching from one remote");
        }
        let max_children = if max_jobs.get() < 0 { config.parallel.get() } else { max_jobs.get() };
        trace2::region_enter("fetch", "fetch-multiple", Some(repo));
        result = fetch.fetch_multiple(&list, max_children);
        trace2::region_leave("fetch", "fetch-multiple", Some(repo));
    }

    // This is only needed after fetch_one(), which does not fetch submodules by
    // itself.
    //
    // When we fetch from multiple remotes, fetch_multiple() has already updated
    // submodules to grab commits necessary for the fetched history from each
    // remote, so there is no need to fetch submodules from here.
    if result == 0 && remote.is_some() && config.recurse_submodules.get() != SubmoduleRecurseMode::Off {
        let max_children = [max_jobs.get(), config.submodule_fetch_jobs.get(), config.parallel.get()]
            .into_iter()
            .find(|&n| n >= 0)
            .unwrap_or(1);
        let mut child_options = Vec::new();
        fetch.add_options(&mut child_options);
        let submodule_prefix = submodule_prefix.borrow().clone().unwrap_or_default();
        let label = b(&submodule_prefix);
        trace2::region_enter_printf("fetch", "recurse-submodule", Some(repo), format_args!("{label}"));
        result = fetch_submodules(
            repo,
            &FetchSubmodulesOpts {
                options: &child_options,
                prefix: &submodule_prefix,
                command_line_option: config.recurse_submodules.get(),
                default_option: recurse_submodules_default.get(),
                quiet: fetch.verbosity.get() < 0,
                max_parallel_jobs: max_children as usize,
            },
        );
        trace2::region_leave_printf("fetch", "recurse-submodule", Some(repo), format_args!("{label}"));
    }

    let wants_graph = write_commit_graph.get().unwrap_or_else(|| repo.settings().fetch_write_commit_graph);
    if wants_graph && !(has_graph && updated_tips.is_empty()) {
        fetch.write_commit_graph(&updated_tips, has_graph);
    }

    if enable_auto_gc.get() {
        if fetch.refetch.get() {
            // Hint auto-maintenance strongly to encourage repacking, but respect
            // config settings disabling it.
            if repo.config_get_int("gc.autopacklimit") != Some(0) {
                git_config_push_parameter(b"gc.autoPackLimit=1");
            }
            if repo.config_get_int("maintenance.incremental-repack.auto") != Some(0) {
                git_config_push_parameter(b"maintenance.incremental-repack.auto=-1");
            }
        }
        run_auto_maintenance(repo, fetch.verbosity.get() < 0);
    }
    result
}
