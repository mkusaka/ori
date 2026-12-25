//! `git remote`. Ported from builtin/remote.c.

use crate::commit_reach::ref_newer;
use crate::config::{
    CONFIG_NOTHING_SET, ConfigScope, ValuePattern, config_error_nonbool, repo_config,
    repo_config_rename_section_in_file, repo_config_set, repo_config_set_gently, repo_config_set_multivar,
    repo_config_set_multivar_gently,
};
use crate::date::{DateMode, show_date};
use crate::ident::{WantIdent, fmt_ident, git_committer_info, split_ident_line};
use crate::odb::{ODB_HAS_OBJECT_FETCH_PROMISOR, ODB_HAS_OBJECT_RECHECK_PACKED};
use crate::pager::isatty;
use crate::parse_options::*;
use crate::parse_options_cb::{opt_dry_run, opt_string_list, opt_verbose};
use crate::path::repo_git_path;
use crate::progress::{Progress, start_delayed_progress};
use crate::qsort::qsort_by;
use crate::rebase::{RebaseType, rebase_parse_value};
use crate::refs::{
    REF_ISSYMREF, REF_NO_DEREF, REF_SKIP_CREATE_REFLOG, REF_SKIP_OID_VERIFICATION, REFS_FOR_EACH_INCLUDE_BROKEN,
    RESOLVE_REF_NO_RECURSE, RefResult, RefTransaction, RefTransactionError, RefValue, Reference, RefsForEachRefOptions,
    get_main_ref_store,
};
use crate::refspec::RefspecItem;
use crate::regex::Regex;
use crate::remote::{
    FollowRemoteHead, MATCH_REFS_NONE, REMOTE_GUESS_HEAD_ALL, RefList, RefPtr, Remote, RemoteOrigin, RemoteRef,
    copy_ref_list, find_ref_by_name, for_each_remote, get_fetch_map, get_local_heads, get_stale_heads,
    guess_remote_head, match_push_refs, remote_get, valid_remote_name,
};
use crate::repository::{Repository, the_repository};
use crate::run_command::{ChildProcess, run_command};
use crate::stdio::{exit, stdout};
use crate::string_list::StringList;
use crate::transport::Transport;
use crate::usage::b;
use crate::wrapper::unlink_or_warn;
use std::cell::{Cell, OnceCell, RefCell};

const USAGE: &[&str] = &[
    "git remote [-v | --verbose]",
    "git remote add [-t <branch>] [-m <master>] [-f] [--tags | --no-tags] [--mirror=<fetch|push>] <name> <url>",
    "git remote rename [--[no-]progress] <old> <new>",
    "git remote remove <name>",
    "git remote set-head <name> (-a | --auto | -d | --delete | <branch>)",
    "git remote [-v | --verbose] show [-n] <name>",
    "git remote prune [-n | --dry-run] <name>",
    "git remote [-v | --verbose] update [-p | --prune] [(<group> | <remote>)...]",
    "git remote set-branches [--add] <name> <branch>...",
    "git remote get-url [--push] [--all] <name>",
    "git remote set-url [--push] <name> <newurl> [<oldurl>]",
    "git remote set-url --add <name> <newurl>",
    "git remote set-url --delete <name> <url>",
];
const ADD_USAGE: &[&str] = &["git remote add [<options>] <name> <url>"];
const RENAME_USAGE: &[&str] = &["git remote rename [--[no-]progress] <old> <new>"];
const RM_USAGE: &[&str] = &["git remote remove <name>"];
const SETHEAD_USAGE: &[&str] = &["git remote set-head <name> (-a | --auto | -d | --delete | <branch>)"];
const SETBRANCHES_USAGE: &[&str] =
    &["git remote set-branches <name> <branch>...", "git remote set-branches --add <name> <branch>..."];
const SHOW_USAGE: &[&str] = &["git remote show [<options>] <name>"];
const PRUNE_USAGE: &[&str] = &["git remote prune [<options>] <name>"];
const UPDATE_USAGE: &[&str] = &["git remote update [<options>] [<group> | <remote>]..."];
const GETURL_USAGE: &[&str] = &["git remote get-url [--push] [--all] <name>"];
const SETURL_USAGE: &[&str] = &[
    "git remote set-url [--push] <name> <newurl> [<oldurl>]",
    "git remote set-url --add <name> <newurl>",
    "git remote set-url --delete <name> <url>",
];

type Prefix = Option<&'static [u8]>;
/// Gets the arguments, the prefix and whether to be verbose.
type SubcommandFn = fn(Vec<Vec<u8>>, Prefix, bool) -> i32;

/// Adds a value to what is there (the pattern matches only empty ones).
fn config_add_value(key: &[u8], value: &[u8]) {
    repo_config_set_multivar(the_repository(), key, Some(value), ValuePattern::Regex(b"^$"), false);
}

fn config_unset_or_die(key: &[u8]) {
    let result = repo_config_set_gently(the_repository(), key, None);
    if result != 0 && result != CONFIG_NOTHING_SET {
        die!("could not unset '{}'", b(key));
    }
}

/// The remote, which has to be configured in the repository.
fn configured_remote(name: &[u8]) -> Option<RemoteRef> {
    remote_get(Some(name)).filter(|remote| remote.is_configured(true))
}

fn first_url(remote: &Remote) -> Vec<u8> {
    remote.url.borrow().first().cloned().unwrap_or_else(|| b"(null)".to_vec())
}

fn fetch_remote(name: &[u8], verbose: bool) -> i32 {
    let mut cmd = ChildProcess { git_cmd: true, ..Default::default() };
    cmd.args.push(b"fetch".to_vec());
    if verbose {
        cmd.args.push(b"-v".to_vec());
    }
    cmd.args.push(name.to_vec());
    printf!("{}\n", tr!("Updating {}", b(name)));
    if run_command(&mut cmd) != 0 {
        return error!("Could not fetch {}", b(name));
    }
    0
}

const TAGS_DEFAULT: i32 = 1;
const TAGS_SET: i32 = 2;

const MIRROR_NONE: u32 = 0;
const MIRROR_FETCH: u32 = 1;
const MIRROR_PUSH: u32 = 2;
const MIRROR_BOTH: u32 = MIRROR_FETCH | MIRROR_PUSH;

fn add_branch(key: &[u8], branchname: &[u8], remotename: &[u8], mirror: bool) {
    let refspec = if mirror {
        xstrfmt!("+refs/{0}:refs/{0}", b(branchname))
    } else {
        xstrfmt!("+refs/heads/{}:refs/remotes/{}/{}", b(branchname), b(remotename), b(branchname))
    };
    config_add_value(key, &refspec);
}

fn parse_mirror_opt(arg: Option<&[u8]>, unset: bool) -> Result<u32, i32> {
    Ok(match arg {
        _ if unset => MIRROR_NONE,
        None => {
            warning!("--mirror is dangerous and deprecated; please\n\t use --mirror=fetch or --mirror=push instead");
            MIRROR_BOTH
        }
        Some(b"fetch") => MIRROR_FETCH,
        Some(b"push") => MIRROR_PUSH,
        Some(arg) => return Err(error!("unknown --mirror argument: {}", b(arg))),
    })
}

fn check_remote_collision(remote: &Remote, name: &[u8]) {
    let nested = |inner: &[u8], outer: &[u8]| inner.strip_prefix(outer).is_some_and(|rest| rest.starts_with(b"/"));
    if nested(name, remote.name) {
        die!("remote name '{}' is a subset of existing remote '{}'", b(name), b(&remote.name));
    }
    if nested(remote.name, name) {
        die!("remote name '{}' is a superset of existing remote '{}'", b(name), b(&remote.name));
    }
}

fn add(mut args: Vec<Vec<u8>>, prefix: Prefix, verbose: bool) -> i32 {
    let fetch = Cell::new(false);
    let fetch_tags = Cell::new(TAGS_DEFAULT);
    let mirror = Cell::new(MIRROR_NONE);
    let track = RefCell::new(StringList::<()>::new());
    let master = RefCell::new(OptString::None);
    let options = [
        opt_bool(b'f', "fetch", &fetch, "fetch the remote branches"),
        opt_set_int(
            0,
            "tags",
            &fetch_tags,
            "import all tags and associated objects when fetching\nor do not fetch any tag at all (--no-tags)",
            TAGS_SET,
        ),
        opt_string_list(b't', "track", &track, "branch", "branch(es) to track"),
        opt_string(b'm', "master", &master, "branch", "master branch"),
        opt_callback(
            0,
            "mirror",
            "(push|fetch)",
            "set up remote as a mirror to push to or fetch from",
            |_, arg, unset| match parse_mirror_opt(arg, unset) {
                Ok(value) => {
                    mirror.set(value);
                    0
                }
                Err(ret) => ret,
            },
        )
        .flags(PARSE_OPT_OPTARG | PARSE_OPT_COMP_ARG),
    ];
    parse_options(&mut args, prefix, &options, ADD_USAGE, 0);
    let [name, url] = args.as_slice() else { usage_with_options(ADD_USAGE, &options) };

    let mirror = mirror.get();
    let master = master.borrow();
    let mut track = track.borrow_mut();
    if mirror != 0 && master.is_some() {
        die!("specifying a master branch makes no sense with --mirror");
    }
    if mirror != 0 && mirror & MIRROR_FETCH == 0 && !track.is_empty() {
        die!("specifying branches to track makes sense only with fetch mirrors");
    }

    if configured_remote(name).is_some() {
        error!("remote {} already exists.", b(name));
        exit(3);
    }
    if !valid_remote_name(name) {
        die!("'{}' is not a valid remote name", b(name));
    }
    for_each_remote(&mut |remote| {
        check_remote_collision(remote, name);
        0
    });

    let repo = the_repository();
    repo_config_set(repo, &xstrfmt!("remote.{}.url", b(name)), Some(url));

    if mirror == 0 || mirror & MIRROR_FETCH != 0 {
        let key = xstrfmt!("remote.{}.fetch", b(name));
        if track.is_empty() {
            track.append("*");
        }
        for branch in track.strings() {
            add_branch(&key, branch, name, mirror != 0);
        }
    }
    if mirror & MIRROR_PUSH != 0 {
        repo_config_set(repo, &xstrfmt!("remote.{}.mirror", b(name)), Some(b"true"));
    }
    if fetch_tags.get() != TAGS_DEFAULT {
        let value: &[u8] = if fetch_tags.get() == TAGS_SET { b"--tags" } else { b"--no-tags" };
        repo_config_set(repo, &xstrfmt!("remote.{}.tagOpt", b(name)), Some(value));
    }

    if fetch.get() && fetch_remote(name, verbose) != 0 {
        return 1;
    }

    if let Some(master) = master.as_deref() {
        let head = xstrfmt!("refs/remotes/{}/HEAD", b(name));
        let target = xstrfmt!("refs/remotes/{}/{}", b(name), b(master));
        if get_main_ref_store(repo).update_symref(&head, &target, Some(b"remote add")) != 0 {
            return error!("Could not setup master '{}'", b(master));
        }
    }
    0
}

#[derive(Clone, Default)]
struct BranchInfo {
    remote_name: Option<Vec<u8>>,
    merge: Vec<Vec<u8>>,
    rebase: RebaseType,
    push_remote_name: Option<Vec<u8>>,
}

type BranchList = StringList<BranchInfo>;

fn abbrev_ref<'a>(name: &'a [u8], prefix: &[u8]) -> &'a [u8] {
    name.strip_prefix(prefix).unwrap_or(name)
}

fn abbrev_branch(name: &[u8]) -> &[u8] {
    abbrev_ref(name, b"refs/heads/")
}

fn config_read_branches(key: &[u8], value: Option<&[u8]>, branch_list: &mut BranchList) -> i32 {
    enum Type {
        Remote,
        Merge,
        Rebase,
        PushRemote,
    }
    let Some(rest) = key.strip_prefix(b"branch.") else { return 0 };
    let types = [
        (".remote", Type::Remote),
        (".merge", Type::Merge),
        (".rebase", Type::Rebase),
        (".pushremote", Type::PushRemote),
    ];
    let Some((name, type_)) = types.into_iter().find_map(|(s, t)| Some((rest.strip_suffix(s.as_bytes())?, t))) else {
        return 0;
    };
    let info = branch_list.insert(name).util.get_or_insert_default();
    if let Type::Rebase = type_ {
        // Consider invalid values as false and check the truth value with >= True.
        info.rebase = rebase_parse_value(value);
        if info.rebase == RebaseType::Invalid {
            warning!("unhandled branch.{}.rebase={}; assuming 'true'", b(name), b(value.unwrap_or_default()));
        }
        return 0;
    }
    let Some(value) = value else { return config_error_nonbool(key) };
    match type_ {
        Type::Merge => info.merge.extend(value.split(|&c| c == b' ').map(|merge| abbrev_branch(merge).to_vec())),
        Type::Remote | Type::PushRemote => {
            let slot = if let Type::Remote = type_ { &mut info.remote_name } else { &mut info.push_remote_name };
            if slot.is_some() {
                warning!("more than one {}", b(key));
            }
            *slot = Some(value.to_vec());
        }
        Type::Rebase => {}
    }
    0
}

fn read_branches() -> BranchList {
    let mut branch_list = BranchList::new();
    repo_config(Some(the_repository()), &mut |key, value, _| config_read_branches(key, value, &mut branch_list));
    branch_list
}

struct RefStates {
    remote: RemoteRef,
    new_refs: StringList,
    skipped: StringList,
    /// With the full names.
    stale: StringList<Vec<u8>>,
    tracked: StringList,
    heads: StringList,
    push: Vec<(Vec<u8>, PushInfo)>,
    queried: bool,
}

struct PushInfo {
    dest: Vec<u8>,
    forced: bool,
    status: PushStatus,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PushStatus {
    Create,
    Delete,
    UpToDate,
    FastForward,
    OutOfDate,
    NotQueried,
}

fn get_ref_states(remote_refs: &[RefPtr], states: &mut RefStates) {
    let mut fetch_map = RefList::new();
    let remote = states.remote;
    let fetch = remote.fetch.borrow();
    for item in &fetch.items {
        get_fetch_map(remote_refs, item, &mut fetch_map, true);
    }

    let refs = get_main_ref_store(the_repository());
    for ref_ in &fetch_map {
        let list = if fetch.matches_negative_item(&ref_.name) {
            &mut states.skipped
        } else if !ref_.peer_ref.borrow().as_ref().is_some_and(|peer| refs.ref_exists(&peer.name)) {
            &mut states.new_refs
        } else {
            &mut states.tracked
        };
        list.append(abbrev_branch(&ref_.name));
    }
    for ref_ in get_stale_heads(&fetch, &fetch_map) {
        states.stale.append(abbrev_branch(&ref_.name)).util = Some(ref_.name.clone());
    }

    states.new_refs.sort();
    states.skipped.sort();
    states.tracked.sort();
    states.stale.sort();
}

fn get_push_ref_states(remote_refs: &[RefPtr], states: &mut RefStates) {
    let remote = states.remote;
    if remote.mirror.get() {
        return;
    }
    let local_refs = get_local_heads();
    let mut push_map = copy_ref_list(remote_refs);
    match_push_refs(&local_refs, &mut push_map, &mut remote.push.borrow_mut(), MATCH_REFS_NONE);

    for ref_ in &push_map {
        let Some(peer) = ref_.peer_ref.borrow().clone() else { continue };
        ref_.new_oid.set(peer.new_oid.get());
        let (old, new) = (ref_.old_oid.get(), ref_.new_oid.get());
        let has_object_flags = ODB_HAS_OBJECT_RECHECK_PACKED | ODB_HAS_OBJECT_FETCH_PROMISOR;
        let status = if new.is_null() {
            PushStatus::Delete
        } else if old == new {
            PushStatus::UpToDate
        } else if old.is_null() {
            PushStatus::Create
        } else if the_repository().objects().has_object(&old, has_object_flags) && ref_newer(&new, &old) {
            PushStatus::FastForward
        } else {
            PushStatus::OutOfDate
        };
        let info = PushInfo { dest: abbrev_branch(&ref_.name).to_vec(), forced: ref_.force.get(), status };
        states.push.push((abbrev_branch(&peer.name).to_vec(), info));
    }
}

fn get_push_ref_states_noquery(states: &mut RefStates) {
    let remote = states.remote;
    if remote.mirror.get() {
        return;
    }
    let mut add = |src: &[u8], dst: Option<&[u8]>, forced| {
        let info = PushInfo { dest: dst.unwrap_or(src).to_vec(), forced, status: PushStatus::NotQueried };
        states.push.push((src.to_vec(), info));
    };
    let push = remote.push.borrow();
    if push.items.is_empty() {
        add(&tr!("(matching)").0, None, false);
    }
    for spec in &push.items {
        let src = match spec.src.as_deref() {
            _ if spec.matching => tr!("(matching)").0,
            Some(src) if !src.is_empty() => src.to_vec(),
            _ => tr!("(delete)").0,
        };
        add(&src, spec.dst.as_deref(), spec.force);
    }
}

fn get_head_names(remote_refs: &[RefPtr], states: &mut RefStates) {
    let refspec = RefspecItem {
        pattern: true,
        src: Some(b"refs/heads/*".to_vec()),
        dst: Some(b"refs/heads/*".to_vec()),
        ..Default::default()
    };
    let mut fetch_map = RefList::new();
    get_fetch_map(remote_refs, &refspec, &mut fetch_map, false);
    let head = find_ref_by_name(remote_refs, b"HEAD");
    for ref_ in guess_remote_head(head.as_ref(), &fetch_map, REMOTE_GUESS_HEAD_ALL) {
        states.heads.append(abbrev_branch(&ref_.name));
    }
}

/// Selects tracking refs to delete along with their remote.
fn add_branch_for_removal(
    ref_: &Reference<'_>,
    remote: &Remote,
    keep: &[RemoteRef],
    branches: &mut StringList,
    skipped: &mut Vec<Vec<u8>>,
) {
    let tracked_by = |remote: &Remote| {
        remote.find_tracking(&mut RefspecItem { dst: Some(ref_.name.to_vec()), ..Default::default() })
    };
    // Don't delete a branch if another remote also uses it.
    if !tracked_by(remote) || keep.iter().any(|other| tracked_by(other)) {
        return;
    }
    // Don't delete non-remote-tracking refs.
    if !ref_.name.starts_with(b"refs/remotes/") {
        // Advise user how to delete local branches, and silently skip over
        // other non-remote refs.
        if let Some(branch) = ref_.name.strip_prefix(b"refs/heads/") {
            skipped.push(branch.to_vec());
        }
        return;
    }
    branches.append(ref_.name);
}

struct RenameInfo<'a> {
    old_name: &'a [u8],
    new_name: &'a [u8],
    transaction: RefTransaction,
    progress: Option<Progress>,
    progress_nr: u64,
    index: u64,
    err: Vec<u8>,
}

impl RenameInfo<'_> {
    fn renamed_ref(&self, refname: &[u8]) -> Vec<u8> {
        let at = "refs/remotes/".len();
        let mut out = refname.to_vec();
        out.splice(at..at + self.old_name.len(), self.new_name.iter().copied());
        out
    }

    fn rename_reflog(&mut self, old_refname: &[u8], old_oid: Option<&crate::hash::ObjectId>) -> i32 {
        let repo = the_repository();
        let refs = get_main_ref_store(repo);
        if !refs.reflog_exists(old_refname) {
            return 0;
        }
        let new_refname = self.renamed_ref(old_refname);
        let error = refs.for_each_reflog_ent(old_refname, &mut |entry| {
            let Some(ident) = split_ident_line(entry.committer) else { return -1 };
            let date = show_date(entry.timestamp, entry.tz, &DateMode::default());
            let identity = fmt_ident(Some(ident.name), Some(ident.mail), WantIdent::Blank, Some(&date), 0);
            let index = self.index;
            self.index += 1;
            let RenameInfo { transaction, err, .. } = self;
            status(transaction.update_reflog(
                &new_refname,
                &entry.new_oid,
                &entry.old_oid,
                &identity,
                entry.msg,
                index,
                err,
            ))
        });
        if error < 0 {
            return error;
        }

        // Manually write the reflog entry for the now-renamed ref. We cannot
        // rely on `rename_ref()` to do this for us as that would screw over
        // the order in which reflog entries are being written.
        //
        // Furthermore, we only append the entry in case the reference
        // resolves. Missing references shouldn't have reflogs anyway.
        let message = xstrfmt!("remote: renamed {} to {}", b(old_refname), b(&new_refname));
        let oid = old_oid.copied().unwrap_or_else(|| repo.hash_algo().null_oid());
        let index = self.index;
        self.index += 1;
        let committer = git_committer_info(0);
        status(self.transaction.update_reflog(&new_refname, &oid, &oid, &committer, &message, index, &mut self.err))
    }

    fn rename_ref(&mut self, ref_: &Reference<'_>) -> i32 {
        let repo = the_repository();
        let new_refname = self.renamed_ref(ref_.name);
        let symref = ref_.flags & REF_ISSYMREF != 0;
        // Stupidly enough the target of `ref_` is not the immediate one of a
        // symref, but it's the recursively resolved value. So symrefs pointing
        // to symrefs would be misresolved, and unborn symrefs don't have any
        // at all.
        let referent = symref.then(|| {
            get_main_ref_store(repo)
                .resolve_ref_unsafe(ref_.name, RESOLVE_REF_NO_RECURSE)
                .map(|resolved| resolved.name)
                .unwrap_or_default()
        });
        let new_referent = referent.as_deref().map(|referent| self.renamed_ref(referent));
        let oid = (!symref).then_some(&ref_.oid);

        let RenameInfo { transaction, err, .. } = self;
        let null = repo.hash_algo().null_oid();
        let old = referent.as_deref().map(RefValue::Target).or(oid.map(RefValue::Oid));
        let new = new_referent.as_deref().map(RefValue::Target).or(oid.map(RefValue::Oid));
        let flags = REF_SKIP_CREATE_REFLOG | REF_NO_DEREF | REF_SKIP_OID_VERIFICATION;
        let queued = transaction
            .delete(ref_.name, old, REF_NO_DEREF, None, err)
            .and_then(|()| transaction.update(&new_refname, new, Some(RefValue::Oid(&null)), flags, None, err));
        if queued.is_err() {
            return status(queued);
        }
        let error = self.rename_reflog(ref_.name, oid);
        if error < 0 {
            return error;
        }
        self.progress_nr += 1;
        if let Some(progress) = &mut self.progress {
            progress.display(self.progress_nr);
        }
        error
    }
}

fn status(result: RefResult) -> i32 {
    result.map_or_else(RefTransactionError::code, |()| 0)
}

/// Moves the configuration from $GIT_DIR/remotes or $GIT_DIR/branches.
fn migrate_file(remote: &Remote) -> i32 {
    let key = |name: &str| xstrfmt!("remote.{}.{}", b(&remote.name), name);
    for url in remote.url.borrow().iter() {
        config_add_value(&key("url"), url);
    }
    for item in &remote.push.borrow().items {
        config_add_value(&key("push"), &item.raw);
    }
    for item in &remote.fetch.borrow().items {
        config_add_value(&key("fetch"), &item.raw);
    }
    let dir = match remote.origin.get() {
        RemoteOrigin::Remotes => "remotes",
        RemoteOrigin::Branches => "branches",
        RemoteOrigin::Unconfigured | RemoteOrigin::Config => return 0,
    };
    unlink_or_warn(&repo_git_path(the_repository(), xstrfmt!("{}/{}", dir, b(&remote.name))));
    0
}

fn handle_push_default(old_name: &[u8], new_name: Option<&[u8]>) {
    let mut found = None;
    repo_config(Some(the_repository()), &mut |key, value, kvi| {
        if key == b"remote.pushdefault" && value == Some(old_name) {
            found = Some((kvi.scope, kvi.origin_type.name(), kvi.linenr));
        }
        0
    });
    let Some((scope, origin, linenr)) = found else { return };
    match scope {
        ConfigScope::Local | ConfigScope::Worktree => {
            let result = repo_config_set_gently(the_repository(), b"remote.pushDefault", new_name);
            if result != 0 && result != CONFIG_NOTHING_SET {
                if new_name.is_some() {
                    die!("could not set '{}'", "remote.pushDefault");
                }
                die!("could not unset '{}'", "remote.pushDefault");
            }
        }
        ConfigScope::System | ConfigScope::Global => {
            warning!(
                "The {} configuration remote.pushDefault in:\n\t{}:{}\nnow names the non-existent remote '{}'",
                scope.name(),
                origin,
                linenr,
                b(old_name)
            );
        }
        ConfigScope::Unknown | ConfigScope::Command | ConfigScope::Submodule => {}
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

/// Queues and prepares the renames of the tracking refs.
fn prepare_ref_renames<'a>(old_name: &'a [u8], new_name: &'a [u8], show_progress: bool) -> RenameInfo<'a> {
    let repo = the_repository();
    let refs = get_main_ref_store(repo);
    let mut rename = RenameInfo {
        old_name,
        new_name,
        transaction: refs.transaction_begin(0),
        progress: show_progress.then(|| start_delayed_progress(repo, tr!("Renaming remote references"), 0)),
        progress_nr: 0,
        index: 0,
        err: Vec::new(),
    };
    let prefix = xstrfmt!("refs/remotes/{}/", b(old_name));
    let opts =
        RefsForEachRefOptions { prefix: Some(&prefix), flags: REFS_FOR_EACH_INCLUDE_BROKEN, ..Default::default() };
    if refs.for_each_ref_ext(&opts, &mut |ref_| rename.rename_ref(ref_)) < 0 {
        die!("queueing remote ref renames failed: {}", b(&rename.err));
    }
    if let Err(result) = rename.transaction.prepare(&mut rename.err) {
        error!("renaming remote references failed: {}", b(&rename.err));
        if result.same_code(RefTransactionError::NameConflict) {
            // Upstream does not translate this one, although it is marked by N_().
            advise!(
                raw "The remote you are trying to rename has conflicting references in the\n\
                 new target refspec. This is most likely caused by you trying to nest\n\
                 a remote into itself, e.g. by renaming 'parent' into 'parent/child'\n\
                 or by unnesting a remote, e.g. the other way round.\n\
                 \n\
                 If that is the case, you can address this by first renaming the\n\
                 remote to a different name.\n"
            );
        }
        exit(128);
    }
    rename
}

fn mv(mut args: Vec<Vec<u8>>, prefix: Prefix, _verbose: bool) -> i32 {
    let show_progress = Cell::new(isatty(2));
    let options = [opt_bool(0, "progress", &show_progress, "force progress reporting")];
    parse_options(&mut args, prefix, &options, RENAME_USAGE, 0);
    let [old_name, new_name] = args.as_slice() else { usage_with_options(RENAME_USAGE, &options) };

    let Some(oldremote) = configured_remote(old_name) else {
        error!("No such remote: '{}'", b(old_name));
        exit(2);
    };
    if old_name == new_name && oldremote.origin.get() != RemoteOrigin::Config {
        return migrate_file(oldremote);
    }
    if configured_remote(new_name).is_some() {
        error!("remote {} already exists.", b(new_name));
        exit(3);
    }
    if !valid_remote_name(new_name) {
        die!("'{}' is not a valid remote name", b(new_name));
    }

    let repo = the_repository();
    let old_section = xstrfmt!("remote.{}", b(old_name));
    let new_section = xstrfmt!("remote.{}", b(new_name));
    if repo_config_rename_section_in_file(repo, None, &old_section, Some(&new_section)) < 1 {
        return error!("Could not rename config section '{}' to '{}'", b(&old_section), b(&new_section));
    }

    let old_remote_context = xstrfmt!(":refs/remotes/{}/", b(old_name));
    let fetch = oldremote.fetch.borrow();
    let refspecs_need_update = fetch.items.iter().any(|item| find(&item.raw, &old_remote_context).is_some());
    let rename = refspecs_need_update.then(|| prepare_ref_renames(old_name, new_name, show_progress.get()));

    if !fetch.items.is_empty() {
        let key = xstrfmt!("remote.{}.fetch", b(new_name));
        repo_config_set_multivar(repo, &key, None, ValuePattern::Any, true);
        for item in &fetch.items {
            let mut refspec = item.raw.clone();
            if let Some(at) = find(&refspec, &old_remote_context) {
                let at = at + ":refs/remotes/".len();
                refspec.splice(at..at + old_name.len(), new_name.iter().copied());
            } else {
                warning!(
                    "Not updating non-default fetch refspec\n\t{}\n\tPlease update the configuration manually if necessary.",
                    b(&refspec)
                );
            }
            config_add_value(&key, &refspec);
        }
    }

    for item in &read_branches() {
        let Some(info) = &item.util else { continue };
        if info.remote_name.as_ref() == Some(old_name) {
            repo_config_set(repo, &xstrfmt!("branch.{}.remote", b(&item.string)), Some(new_name));
        }
        if info.push_remote_name.as_ref() == Some(old_name) {
            repo_config_set(repo, &xstrfmt!("branch.{}.pushRemote", b(&item.string)), Some(new_name));
        }
    }

    if let Some(mut rename) = rename {
        if rename.transaction.commit(&mut rename.err).is_err() {
            die!("renaming remote refs failed: {}", b(&rename.err));
        }
        if let Some(progress) = rename.progress.take() {
            progress.stop();
        }
        handle_push_default(old_name, Some(new_name));
    }
    0
}

fn rm(mut args: Vec<Vec<u8>>, prefix: Prefix, _verbose: bool) -> i32 {
    let options = [];
    parse_options(&mut args, prefix, &options, RM_USAGE, 0);
    let [name] = args.as_slice() else { usage_with_options(RM_USAGE, &options) };
    let Some(remote) = configured_remote(name) else {
        error!("No such remote: '{}'", b(name));
        exit(2);
    };

    let mut keep = Vec::new();
    for_each_remote(&mut |other| {
        if other.name != remote.name {
            keep.push(other);
        }
        0
    });

    for item in &read_branches() {
        let Some(info) = &item.util else { continue };
        if info.remote_name.as_deref() == Some(remote.name) {
            config_unset_or_die(&xstrfmt!("branch.{}.remote", b(&item.string)));
            config_unset_or_die(&xstrfmt!("branch.{}.merge", b(&item.string)));
        }
        if info.push_remote_name.as_deref() == Some(remote.name) {
            config_unset_or_die(&xstrfmt!("branch.{}.pushremote", b(&item.string)));
        }
    }

    // We cannot just pass a function to for_each_ref() which deletes the
    // branches one by one, since for_each_ref() relies on cached refs, which
    // are invalidated when deleting a branch.
    let refs = get_main_ref_store(the_repository());
    let mut branches = StringList::new();
    let mut skipped = Vec::new();
    refs.for_each_ref(&mut |ref_| {
        add_branch_for_removal(ref_, remote, &keep, &mut branches, &mut skipped);
        0
    });
    let result = refs.delete_refs(Some(b"remote: remove"), &branches, REF_NO_DEREF);

    if !skipped.is_empty() {
        eprintf!(
            "{}\n",
            trn!(
                skipped.len() as u64,
                "Note: A branch outside the refs/remotes/ hierarchy was not removed;\nto delete it, use:",
                "Note: Some branches outside the refs/remotes/ hierarchy were not removed;\nto delete them, use:"
            )
        );
        for branch in &skipped {
            eprintf!("  git branch -d {}\n", b(branch));
        }
    }

    if result != 0 {
        return result;
    }
    let section = xstrfmt!("remote.{}", b(&remote.name));
    if repo_config_rename_section_in_file(the_repository(), None, &section, None) < 1 {
        return error!("Could not remove config section '{}'", b(&section));
    }
    handle_push_default(remote.name, None);
    0
}

const GET_REF_STATES: u32 = 1 << 0;
const GET_HEAD_NAMES: u32 = 1 << 1;
const GET_PUSH_REF_STATES: u32 = 1 << 2;

fn get_remote_ref_states(name: &[u8], query: u32) -> RefStates {
    let Some(remote) = remote_get(Some(name)) else { die!("No such remote: '{}'", b(name)) };
    let mut states = RefStates {
        remote,
        new_refs: StringList::new(),
        skipped: StringList::new(),
        stale: StringList::new(),
        tracked: StringList::new(),
        heads: StringList::new(),
        push: Vec::new(),
        queried: query != 0,
    };

    if query != 0 {
        let url = remote.url.borrow().first().cloned();
        let mut transport = Transport::new(remote, url.as_deref());
        let remote_refs = transport.get_remote_refs(None);
        if query & GET_REF_STATES != 0 {
            get_ref_states(&remote_refs, &mut states);
        }
        if query & GET_HEAD_NAMES != 0 {
            get_head_names(&remote_refs, &mut states);
        }
        if query & GET_PUSH_REF_STATES != 0 {
            get_push_ref_states(&remote_refs, &mut states);
        }
        transport.disconnect();
    } else {
        get_main_ref_store(the_repository()).for_each_ref(&mut |ref_| {
            let mut refspec = RefspecItem { dst: Some(ref_.name.to_vec()), ..Default::default() };
            if ref_.flags & REF_ISSYMREF == 0 && remote.find_tracking(&mut refspec) {
                states.tracked.append(abbrev_branch(&refspec.src.unwrap_or_default()));
            }
            0
        });
        states.tracked.sort();
        get_push_ref_states_noquery(&mut states);
    }
    states
}

fn show_remote_branches(states: &RefStates) {
    let mut names = StringList::<()>::new();
    for name in states
        .new_refs
        .strings()
        .chain(states.skipped.strings())
        .chain(states.tracked.strings())
        .chain(states.stale.strings())
    {
        names.insert(name);
    }
    if names.is_empty() {
        return;
    }
    let width = names.strings().map(<[u8]>::len).max().unwrap_or(0);
    let not_queried = if states.queried { tr!("") } else { tr!(" (status not queried)") };
    printf!("{}\n", trn!(names.len() as u64, "  Remote branch:{}", "  Remote branches:{}", not_queried));
    for name in names.strings() {
        if !states.queried {
            printf!("    {}\n", b(name));
            continue;
        }
        printf!("    {:<width$}", b(name));
        if states.new_refs.has_string(name) {
            printf!("{}\n", tr!(" new (next fetch will store in remotes/{})", b(&states.remote.name)));
        } else {
            let status = if states.tracked.has_string(name) {
                tr!(" tracked")
            } else if states.skipped.has_string(name) {
                tr!(" skipped")
            } else if states.stale.has_string(name) {
                tr!(" stale (use 'git remote prune' to remove)")
            } else {
                tr!(" ???")
            };
            printf!("{}\n", status);
        }
    }
}

/// Shows what `git pull` does with the local branches.
fn show_local_branches(remote: &Remote, branch_list: &BranchList) {
    let local: Vec<_> = branch_list
        .iter()
        .filter_map(|item| Some((item.string.as_slice(), item.util.as_ref()?)))
        .filter(|(_, info)| !info.merge.is_empty() && info.remote_name.as_deref() == Some(remote.name))
        .collect();
    if local.is_empty() {
        return;
    }
    let name_width = local.iter().map(|(name, _)| name.len()).max().unwrap_or(0);
    let any_rebase = local.iter().any(|(_, info)| info.rebase >= RebaseType::True);
    printf!(
        "{}\n",
        trn!(
            local.len() as u64,
            "  Local branch configured for 'git pull':",
            "  Local branches configured for 'git pull':"
        )
    );
    for (name, info) in local {
        let mut width = name_width + 4;
        let rebase = info.rebase >= RebaseType::True;
        if rebase && info.merge.len() > 1 {
            error!("invalid branch.{}.merge; cannot rebase onto > 1 branch", b(name));
            continue;
        }
        printf!("    {:<name_width$} ", b(name));
        if rebase {
            let onto = b(&info.merge[0]);
            let how = match info.rebase {
                RebaseType::Interactive => tr!("rebases interactively onto remote {}", onto),
                RebaseType::Merges => tr!("rebases interactively (with merges) onto remote {}", onto),
                _ => tr!("rebases onto remote {}", onto),
            };
            printf!("{}\n", how);
            continue;
        }
        if any_rebase {
            printf!("{}\n", tr!(" merges with remote {}", b(&info.merge[0])));
            width += 1;
        } else {
            printf!("{}\n", tr!("merges with remote {}", b(&info.merge[0])));
        }
        for merge in &info.merge[1..] {
            printf!(_("{:<width$}    and with remote {}\n"), "", b(merge));
        }
    }
}

/// Shows what `git push` does with the local refs.
fn show_push_refs(states: &mut RefStates) {
    let push = &mut states.push;
    qsort_by(push, |(a, a_push), (b, b_push)| (a, &a_push.dest).cmp(&(b, &b_push.dest)));
    if push.is_empty() {
        return;
    }
    let width = push.iter().map(|(src, _)| src.len()).max().unwrap_or(0);
    let width2 = push.iter().map(|(_, info)| info.dest.len()).max().unwrap_or(0);
    let not_queried = if states.queried { tr!("") } else { tr!(" (status not queried)") };
    printf!(
        "{}\n",
        trn!(
            push.len() as u64,
            "  Local ref configured for 'git push'{}:",
            "  Local refs configured for 'git push'{}:",
            not_queried
        )
    );
    for (src, info) in push {
        let status = match info.status {
            PushStatus::Create => Some(tr!("create")),
            PushStatus::Delete => Some(tr!("delete")),
            PushStatus::UpToDate => Some(tr!("up to date")),
            PushStatus::FastForward => Some(tr!("fast-forwardable")),
            PushStatus::OutOfDate => Some(tr!("local out of date")),
            PushStatus::NotQueried => None,
        };
        let none = tr!("(none)");
        let (src, dest) = (b(if info.status == PushStatus::Delete { &none.0 } else { src }), b(&info.dest));
        let line = match (status, info.forced) {
            (Some(status), true) => tr!("    {:<width$} forces to {:<width2$} ({})", src, dest, status),
            (Some(status), false) => tr!("    {:<width$} pushes to {:<width2$} ({})", src, dest, status),
            (None, true) => tr!("    {:<width$} forces to {}", src, dest),
            (None, false) => tr!("    {:<width$} pushes to {}", src, dest),
        };
        printf!("{}\n", line);
    }
}

fn show_all(verbose: bool) -> i32 {
    let mut list = StringList::<Vec<u8>>::new();
    let result = for_each_remote(&mut |remote| {
        let mut info = None;
        if let Some(url) = remote.url.borrow().first() {
            let mut buf = xstrfmt!("{} (fetch)", b(url));
            let key = xstrfmt!("remote.{}.partialclonefilter", b(&remote.name));
            if let Some(filter) = the_repository().config_get_string_tmp(&key) {
                addf!(buf, " [{}]", b(&filter));
            }
            info = Some(buf);
        }
        list.append(remote.name).util = info;
        for url in remote.push_urls().iter() {
            list.append(remote.name).util = Some(xstrfmt!("{} (push)", b(url)));
        }
        0
    });
    if result == 0 {
        list.sort();
        let mut previous = None;
        for item in &list {
            if verbose {
                printf!("{}\t{}\n", b(&item.string), b(item.util.as_deref().unwrap_or_default()));
            } else if previous != Some(&item.string) {
                printf!("{}\n", b(&item.string));
            }
            previous = Some(&item.string);
        }
    }
    result
}

fn show(mut args: Vec<Vec<u8>>, prefix: Prefix, verbose: bool) -> i32 {
    let no_query = Cell::new(false);
    let options = [opt_bool(b'n', "", &no_query, "do not query remotes")];
    parse_options(&mut args, prefix, &options, SHOW_USAGE, 0);
    if args.is_empty() {
        return show_all(verbose);
    }

    let no_query = no_query.get();
    let query = if no_query { 0 } else { GET_REF_STATES | GET_HEAD_NAMES | GET_PUSH_REF_STATES };
    let branch_list = OnceCell::new();
    for name in &args {
        let mut states = get_remote_ref_states(name, query);
        let remote = states.remote;
        let branch_list = branch_list.get_or_init(read_branches);

        printf!("{}\n", tr!("* remote {}", b(name)));
        printf!("{}\n", tr!("  Fetch URL: {}", b(&first_url(remote))));
        for url in remote.push_urls().iter() {
            printf!("{}\n", tr!("  Push  URL: {}", b(url)));
        }
        if remote.push_urls().is_empty() {
            printf!("{}\n", tr!("  Push  URL: {}", tr!("(no URL)")));
        }
        let heads = &states.heads;
        if no_query {
            printf!("{}\n", tr!("  HEAD branch: {}", tr!("(not queried)")));
        } else if heads.is_empty() {
            printf!("{}\n", tr!("  HEAD branch: {}", tr!("(unknown)")));
        } else if heads.len() == 1 {
            printf!("{}\n", tr!("  HEAD branch: {}", b(&heads.items[0].string)));
        } else {
            printf!(_("  HEAD branch (remote HEAD is ambiguous, may be one of the following):\n"));
            for head in heads.strings() {
                printf!("    {}\n", b(head));
            }
        }

        show_remote_branches(&states);
        show_local_branches(remote, branch_list);
        if remote.mirror.get() {
            printf!("{}\n", tr!("  Local refs will be mirrored by 'git push'"));
        }
        show_push_refs(&mut states);
    }
    0
}

fn report_set_head_auto(remote: &[u8], head_name: &[u8], local_head: &[u8], was_detached: bool) {
    let prefix = xstrfmt!("refs/remotes/{}/", b(remote));
    let prev_head = local_head.strip_prefix(prefix.as_slice());
    let unchanged = prev_head == Some(head_name);
    let (remote, head_name) = (b(remote), b(head_name));
    match prev_head {
        Some(_) if unchanged => {
            printf!(_("'{}/HEAD' is unchanged and points to '{}'\n"), remote, head_name)
        }
        Some(prev_head) => {
            printf!(_("'{}/HEAD' has changed from '{}' and now points to '{}'\n"), remote, b(prev_head), head_name)
        }
        None if local_head.is_empty() => printf!(_("'{}/HEAD' is now created and points to '{}'\n"), remote, head_name),
        None if was_detached => {
            printf!(_("'{}/HEAD' was detached at '{}' and now points to '{}'\n"), remote, b(local_head), head_name)
        }
        None => printf!(
            _("'{}/HEAD' used to point to '{}' (which is not a remote branch), but now points to '{}'\n"),
            remote,
            b(local_head),
            head_name
        ),
    }
}

fn set_head(mut args: Vec<Vec<u8>>, prefix: Prefix, _verbose: bool) -> i32 {
    let opt_a = Cell::new(false);
    let opt_d = Cell::new(false);
    let options = [
        opt_bool(b'a', "auto", &opt_a, "set refs/remotes/<name>/HEAD according to remote"),
        opt_bool(b'd', "delete", &opt_d, "delete refs/remotes/<name>/HEAD"),
    ];
    parse_options(&mut args, prefix, &options, SETHEAD_USAGE, 0);

    // All modes require at least a remote name.
    let Some(name) = args.first() else { usage_with_options(SETHEAD_USAGE, &options) };
    let refs = get_main_ref_store(the_repository());
    let head = xstrfmt!("refs/remotes/{}/HEAD", b(name));
    let remote = remote_get(Some(name));

    let head_name = match (opt_a.get(), opt_d.get(), args.len()) {
        (false, false, 2) => args[1].clone(),
        (true, false, 1) => {
            let states = get_remote_ref_states(name, GET_HEAD_NAMES);
            match states.heads.items.as_slice() {
                [] => return error!("Cannot determine remote HEAD"),
                [head] => head.string.clone(),
                heads => {
                    let ret = error!("Multiple remote HEAD branches. Please choose one explicitly with:");
                    for head in heads {
                        eprintf!("  git remote set-head {} {}\n", b(name), b(&head.string));
                    }
                    return ret;
                }
            }
        }
        (false, true, 1) => {
            if refs.delete_ref(None, &head, None, REF_NO_DEREF) != 0 {
                return error!("Could not delete {}", b(&head));
            }
            return 0;
        }
        _ => usage_with_options(SETHEAD_USAGE, &options),
    };

    let remote_head = xstrfmt!("refs/remotes/{}/{}", b(name), b(&head_name));
    if !refs.ref_exists(&remote_head) {
        return error!("Not a valid ref: {}", b(&remote_head));
    }
    let mut local_head = Vec::new();
    let was_detached =
        refs.update_symref_extended(&head, &remote_head, Some(b"remote set-head"), Some(&mut local_head), false);
    if was_detached == -1 {
        return error!("Could not set up {}", b(&head));
    }
    if opt_a.get() {
        report_set_head_auto(name, &head_name, &local_head, was_detached != 0);
    }
    if let Some(remote) = remote.filter(|remote| remote.follow_remote_head.get() == FollowRemoteHead::Always) {
        repo_config_set(the_repository(), &xstrfmt!("remote.{}.followremotehead", b(&remote.name)), Some(b"warn"));
    }
    0
}

fn prune_remote(name: &[u8], dry_run: bool) -> i32 {
    let states = get_remote_ref_states(name, GET_REF_STATES);
    if states.stale.is_empty() {
        return 0;
    }
    printf!("{}\n", tr!("Pruning {}", b(name)));
    printf!("{}\n", tr!("URL: {}", b(&first_url(states.remote))));

    let stale = || states.stale.iter().filter_map(|item| item.util.as_deref());
    let mut refs_to_prune = StringList::new();
    for refname in stale() {
        refs_to_prune.append(refname);
    }
    refs_to_prune.sort();

    let refs = get_main_ref_store(the_repository());
    let result = if dry_run { 0 } else { refs.delete_refs(Some(b"remote: prune"), &refs_to_prune, 0) };
    for refname in stale() {
        let name = b(abbrev_ref(refname, b"refs/remotes/"));
        printf!("{}\n", if dry_run { tr!(" * [would prune] {}", name) } else { tr!(" * [pruned] {}", name) });
    }
    refs.warn_dangling_symrefs(&mut stdout(), " ", dry_run, &refs_to_prune);
    result
}

fn prune(mut args: Vec<Vec<u8>>, prefix: Prefix, _verbose: bool) -> i32 {
    let dry_run = Cell::new(false);
    let options = [opt_dry_run(&dry_run, "dry run")];
    parse_options(&mut args, prefix, &options, PRUNE_USAGE, 0);
    if args.is_empty() {
        usage_with_options(PRUNE_USAGE, &options);
    }
    args.iter().fold(0, |result, name| result | prune_remote(name, dry_run.get()))
}

fn update(mut args: Vec<Vec<u8>>, prefix: Prefix, verbose: bool) -> i32 {
    let prune = Cell::new(None::<bool>);
    let options = [opt_bool(b'p', "prune", &prune, "prune remotes after fetching")];
    parse_options(&mut args, prefix, &options, UPDATE_USAGE, 0);

    let mut cmd = ChildProcess { git_cmd: true, ..Default::default() };
    let mut push = |arg: &[u8]| cmd.args.push(arg.to_vec());
    push(b"fetch");
    if let Some(prune) = prune.get() {
        push(if prune { b"--prune" } else { b"--no-prune" });
    }
    if verbose {
        push(b"-v");
    }
    push(b"--multiple");
    if args.is_empty() {
        push(b"default");
    }
    for arg in &args {
        push(arg);
    }

    if cmd.args.last().is_some_and(|arg| arg == b"default") {
        let mut default_defined = false;
        repo_config(Some(the_repository()), &mut |key, _, _| {
            default_defined |= key == b"remotes.default";
            0
        });
        if !default_defined {
            cmd.args.pop();
            cmd.args.push(b"--all".to_vec());
        }
    }
    run_command(&mut cmd)
}

fn set_branches(mut args: Vec<Vec<u8>>, prefix: Prefix, _verbose: bool) -> i32 {
    let add_mode = Cell::new(false);
    let options = [opt_bool(0, "add", &add_mode, "add branch")];
    parse_options(&mut args, prefix, &options, SETBRANCHES_USAGE, 0);
    let Some((name, branches)) = args.split_first() else {
        error!("no remote specified");
        usage_with_options(SETBRANCHES_USAGE, &options);
    };

    let Some(remote) = configured_remote(name) else {
        error!("No such remote '{}'", b(name));
        exit(2);
    };
    let key = xstrfmt!("remote.{}.fetch", b(name));
    if !add_mode.get() && repo_config_set_multivar_gently(the_repository(), &key, None, ValuePattern::Any, true) != 0 {
        return 1;
    }
    for branch in branches {
        add_branch(&key, branch, remote.name, remote.mirror.get());
    }
    0
}

fn get_url(mut args: Vec<Vec<u8>>, prefix: Prefix, _verbose: bool) -> i32 {
    let push_mode = Cell::new(false);
    let all_mode = Cell::new(false);
    let options = [
        opt_bool(0, "push", &push_mode, "query push URLs rather than fetch URLs"),
        opt_bool(0, "all", &all_mode, "return all URLs"),
    ];
    parse_options(&mut args, prefix, &options, GETURL_USAGE, 0);
    let [name] = args.as_slice() else { usage_with_options(GETURL_USAGE, &options) };
    let Some(remote) = configured_remote(name) else {
        error!("No such remote '{}'", b(name));
        exit(2);
    };

    let urls = if push_mode.get() { remote.push_urls() } else { remote.url.borrow() };
    for url in urls.iter().take(if all_mode.get() { usize::MAX } else { 1 }) {
        printf!("{}\n", b(url));
    }
    0
}

fn set_url(mut args: Vec<Vec<u8>>, prefix: Prefix, _verbose: bool) -> i32 {
    let push_mode = Cell::new(false);
    let add_mode = Cell::new(false);
    let delete_mode = Cell::new(false);
    let options = [
        opt_bool(0, "push", &push_mode, "manipulate push URLs"),
        opt_bool(0, "add", &add_mode, "add URL"),
        opt_bool(0, "delete", &delete_mode, "delete URLs"),
    ];
    parse_options(&mut args, prefix, &options, SETURL_USAGE, 0);
    let (push_mode, add_mode, delete_mode) = (push_mode.get(), add_mode.get(), delete_mode.get());
    if add_mode && delete_mode {
        die!("--add --delete doesn't make sense");
    }
    let (name, newurl, oldurl) = match args.as_slice() {
        [name, url] if delete_mode => (name, url, Some(url)),
        [name, newurl] => (name, newurl, None),
        [name, newurl, oldurl] if !add_mode && !delete_mode => (name, newurl, Some(oldurl)),
        _ => usage_with_options(SETURL_USAGE, &options),
    };

    let Some(remote) = configured_remote(name) else {
        error!("No such remote '{}'", b(name));
        exit(2);
    };
    let repo = the_repository();
    let key = xstrfmt!("remote.{}.{}", b(name), if push_mode { "pushurl" } else { "url" });

    // Special cases that add new entry.
    let Some(oldurl) = oldurl else {
        if add_mode {
            config_add_value(&key, newurl);
        } else {
            repo_config_set(repo, &key, Some(newurl));
        }
        return 0;
    };

    // Old URL specified. Demand that one matches.
    let Ok(old_regex) = Regex::new(oldurl, libc::REG_EXTENDED) else { die!("Invalid old URL pattern: {}", b(oldurl)) };
    let urlset = if push_mode { remote.pushurl.borrow() } else { remote.url.borrow() };
    let matches = urlset.iter().filter(|url| old_regex.is_match(url)).count();
    if !delete_mode && matches == 0 {
        die!("No such URL found: {}", b(oldurl));
    }
    if delete_mode && matches == urlset.len() && !push_mode {
        die!("Will not delete all non-push URLs");
    }
    let value = (!delete_mode).then_some(newurl.as_slice());
    repo_config_set_multivar(repo, &key, value, ValuePattern::Regex(oldurl), delete_mode);
    0
}

pub fn cmd_remote(mut args: Vec<Vec<u8>>, prefix: Prefix, _repo: Option<&'static Repository>) -> i32 {
    let verbose = Cell::new(0);
    let func: Cell<Option<SubcommandFn>> = Cell::new(None);
    let options = [
        opt_verbose(&verbose, "be verbose; must be placed before a subcommand"),
        opt_subcommand("add", &func, add as SubcommandFn),
        opt_subcommand("rename", &func, mv),
        opt_subcommand("rm", &func, rm).flags(PARSE_OPT_NOCOMPLETE),
        opt_subcommand("remove", &func, rm),
        opt_subcommand("set-head", &func, set_head),
        opt_subcommand("set-branches", &func, set_branches),
        opt_subcommand("get-url", &func, get_url),
        opt_subcommand("set-url", &func, set_url),
        opt_subcommand("show", &func, show),
        opt_subcommand("prune", &func, prune),
        opt_subcommand("update", &func, update),
    ];
    parse_options(&mut args, prefix, &options, USAGE, PARSE_OPT_SUBCOMMAND_OPTIONAL);
    let verbose = verbose.get() != 0;
    let ret = match func.get() {
        Some(func) => func(args, prefix, verbose),
        None => {
            if let Some(arg) = args.first() {
                error!("unknown subcommand: `{}'", b(arg));
                usage_with_options(USAGE, &options);
            }
            show_all(verbose)
        }
    };
    (ret != 0) as i32
}
