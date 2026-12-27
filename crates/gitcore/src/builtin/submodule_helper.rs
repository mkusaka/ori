//! `git submodule--helper`. Ported from builtin/submodule--helper.c, which
//! carries no notice of its own.

mod add;
mod update;

use crate::abspath::{absolute_path, is_absolute_path, is_dir_sep, is_directory};
use crate::advice::{Advice, advice_enabled};
use crate::branch::{CreateBranch, create_branches_recursively};
use crate::config::{
    repo_config, repo_config_rename_section_in_file, repo_config_set_gently, repo_config_set_in_file,
    repo_config_set_in_file_gently,
};
use crate::cstdlib::atoi;
use crate::diff::*;
use crate::diff_lib::{DIFF_INDEX_CACHED, run_diff_files, run_diff_index};
use crate::diffcore::DiffFilepair;
use crate::dir::{
    connect_work_tree_and_git_dir, count_slashes, is_empty_dir, match_pathspec, read_dir, remove_dir_recursively,
    report_path_error, starts_with_dot_dot_slash, starts_with_dot_slash,
};
use crate::environment::{BranchTrack, git_default_config};
use crate::gettext::translated;
use crate::hash::ObjectId;
use crate::list_objects_filter_options::{
    ListObjectsFilterChoice, ListObjectsFilterOptions, opt_parse_list_objects_filter,
};
use crate::object::{ObjectType, s_isgitlink};
use crate::object_file::{hash_object_file, index_fd};
use crate::object_name::repo_get_oid;
use crate::odb::compute_alternate_path;
use crate::parse_options::*;
use crate::parse_options_cb::*;
use crate::path::{file_exists, relative_path, repo_git_path, safe_create_leading_directories, submodule_git_path};
use crate::pathspec::{PATHSPEC_PREFER_FULL, Pathspec, parse_pathspec};
use crate::precompose_utf8::precompose_argv_prefix;
use crate::quote::sq_quote_buf;
use crate::read_cache::CeRef;
use crate::refs::{get_main_ref_store, repo_get_submodule_ref_store};
use crate::refspec::Refspec;
use crate::remote::{
    RemoteOrigin, count_refspec_match, get_local_heads, pushremote_get, relative_url, repo_default_remote,
    repo_remote_from_url,
};
use crate::repository::{ObjectStorageFormat, RefStorageFormat, Repository, the_repository};
use crate::revision::{RevInfo, setup_revisions};
use crate::run_command::{ChildProcess, capture_command, check_pipe, run_command};
use crate::setup::{is_git_directory, is_nonbare_repository_dir, read_gitfile, setup_work_tree};
use crate::stdio::exit;
use crate::strbuf;
use crate::submodule::*;
use crate::submodule_config::*;
use crate::url::{is_casefolding_rfc3986_unreserved, is_rfc3986_unreserved};
use crate::usage::b;
use crate::wrapper::{fstat, mkdir, open, s_islnk, s_isreg, stat, unlink, unlink_or_warn, xgetcwd};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const OPT_QUIET: u32 = 1 << 0;
const OPT_CACHED: u32 = 1 << 1;
const OPT_RECURSIVE: u32 = 1 << 2;
const OPT_FORCE: u32 = 1 << 3;

type Args = Vec<Vec<u8>>;
type Prefix = Option<&'static [u8]>;

/// `die(NULL)` if the path is not valid; the reason has been reported.
fn validate_submodule_path_or_die(path: &[u8]) {
    if !validate_submodule_path(path) {
        exit(128);
    }
}

fn url_is_relative(url: &[u8]) -> bool {
    starts_with_dot_dot_slash(url) || starts_with_dot_slash(url)
}

fn set_config(key: &[u8], value: &[u8]) -> bool {
    repo_config_set_gently(the_repository(), key, Some(value)) == 0
}

/// A git command to run in the submodule at `path`.
fn git_in_submodule(path: &[u8]) -> ChildProcess {
    let mut cp = ChildProcess { git_cmd: true, dir: Some(path.to_vec()), ..Default::default() };
    prepare_submodule_repo_env(&mut cp.env);
    cp
}

fn resolve_relative_url(rel_url: &[u8], up_path: Option<&[u8]>, quiet: bool) -> Vec<u8> {
    let remotesb = xstrfmt!("remote.{}.url", b(&repo_default_remote(the_repository())));
    let remoteurl = config_string(the_repository(), &remotesb).unwrap_or_else(|| {
        if !quiet {
            warning!(
                "could not look up configuration '{}'. Assuming this repository is its own authoritative upstream.",
                b(&remotesb)
            );
        }
        xgetcwd()
    });
    relative_url(&remoteurl, rel_url, up_path)
}

fn get_default_remote_submodule(module_path: &[u8]) -> Result<Vec<u8>, i32> {
    let url = submodule_from_path(the_repository(), None, module_path).and_then(|sub| sub.url.clone());
    // Possibly a url relative to parent
    let url = url.map(|url| if url_is_relative(&url) { resolve_relative_url(&url, None, true) } else { url });

    let subrepo = Repository::submodule_init(the_repository(), module_path, None)
        .ok_or_else(|| die_message!("could not get a repository handle for submodule '{}'", b(module_path)))?;
    // Look up by URL first
    let by_url = url.and_then(|url| repo_remote_from_url(subrepo, &url));
    Ok(by_url.map_or_else(|| repo_default_remote(subrepo), <[u8]>::to_vec))
}

fn module_get_default_remote(mut args: Args, prefix: Prefix, _repo: &'static Repository) -> i32 {
    let usage = ["git submodule--helper get-default-remote <path>"];
    parse_options(&mut args, prefix, &[], &usage, 0);
    let [path] = args.as_slice() else { usage_with_options(&usage, &[]) };
    let path = match prefix {
        Some(prefix) if !is_absolute_path(path) => [prefix, path].concat(),
        _ => path.clone(),
    };
    match get_default_remote_submodule(&path) {
        Ok(default_remote) => {
            printf!("{}\n", b(&default_remote));
            0
        }
        Err(code) => code,
    }
}

fn get_submodule_displaypath(path: &[u8], prefix: Option<&[u8]>, super_prefix: Option<&[u8]>) -> Vec<u8> {
    match (prefix, super_prefix) {
        (Some(prefix), Some(super_prefix)) => {
            BUG!("cannot have prefix '{}' and superprefix '{}'", b(prefix), b(super_prefix))
        }
        (Some(prefix), None) => relative_path(path, Some(prefix)).into_owned(),
        (None, Some(super_prefix)) => [super_prefix, path].concat(),
        (None, None) => path.to_vec(),
    }
}

fn compute_rev_name(sub_path: &[u8], object_id: &ObjectId) -> Option<Vec<u8>> {
    let describe_argv: [&[&str]; 4] = [&[], &["--tags"], &["--contains"], &["--all", "--always"]];
    let mut sb = Vec::new();
    for argv in describe_argv {
        let mut cp = git_in_submodule(sub_path);
        cp.no_stderr = true;
        cp.arg("describe").args(argv).arg(object_id.to_string());
        if capture_command(&mut cp, &mut sb, 0) == 0 {
            if sb.last() == Some(&b'\n') {
                sb.pop();
            }
            return Some(sb);
        }
    }
    None
}

/// The submodules in the index that match, or `None` if a pathspec did not match
/// anything.
fn module_list_compute(args: &[Vec<u8>], prefix: Prefix, pathspec: &mut Pathspec) -> Option<Vec<CeRef>> {
    *pathspec = parse_pathspec(0, PATHSPEC_PREFER_FULL, prefix, args);
    let mut ps_matched = vec![0; pathspec.items.len()];
    the_repository().read_index();
    let istate = the_repository().index();
    let mut list: Vec<CeRef> = Vec::new();
    for ce in istate.entries().iter() {
        // Skip entries with the same name in different stages
        // to make sure an entry is returned only once.
        if list.last().is_some_and(|last| last.name() == ce.name()) {
            continue;
        }
        if match_pathspec(Some(&istate), pathspec, ce.name(), 0, Some(&mut ps_matched), true) != 0 && ce.is_gitlink() {
            list.push(ce.clone());
        }
    }
    (report_path_error(&ps_matched, pathspec) == 0).then_some(list)
}

fn module_list_active(list: &mut Vec<CeRef>) {
    list.retain(|ce| is_submodule_active(the_repository(), ce.name()));
}

fn get_up_path(path: &[u8]) -> Vec<u8> {
    let mut sb = b"../".repeat(count_slashes(path));
    // Check if 'path' ends with slash or not
    // for having the same output for dir/sub_dir
    // and dir/sub_dir/
    if !path.last().is_some_and(|&c| is_dir_sep(c)) {
        sb.extend_from_slice(b"../");
    }
    sb
}

struct ForeachCb {
    argv: Args,
    prefix: Prefix,
    super_prefix: OptString,
    quiet: bool,
    recursive: bool,
}

fn runcommand_in_submodule(list_item: &CeRef, info: &ForeachCb) {
    let path = list_item.name();
    validate_submodule_path_or_die(path);
    let displaypath = get_submodule_displaypath(path, info.prefix, info.super_prefix.as_deref());
    let Some(sub) = submodule_from_path(the_repository(), None, path) else {
        die!("No url found for submodule path '{}' in .gitmodules", b(&displaypath));
    };
    if is_submodule_populated_gently(path).is_err() {
        return;
    }

    // For the purpose of executing <command> in the submodule,
    // separate shell is used for the purpose of running the
    // child process.
    let mut cp = ChildProcess { git_cmd: false, use_shell: true, ..git_in_submodule(path) };

    // NEEDSWORK: the command currently has access to the variables $name,
    // $sm_path, $displaypath, $sha1 and $toplevel only when the command
    // contains a single argument. This is done for maintaining a faithful
    // translation from shell script.
    if let [command] = info.argv.as_slice() {
        cp.env(xstrfmt!("name={}", b(&sub.name)));
        cp.env(xstrfmt!("sm_path={}", b(path)));
        cp.env(xstrfmt!("displaypath={}", b(&displaypath)));
        cp.env(xstrfmt!("sha1={}", list_item.oid()));
        cp.env(xstrfmt!("toplevel={}", b(&xgetcwd())));

        // Since the path variable was accessible from the script
        // before porting, it is also made available after porting.
        // The environment variable "PATH" has a very special purpose
        // on windows. And since environment variables are
        // case-insensitive in windows, it interferes with the
        // existing PATH variable. Hence, to avoid that, we expose
        // path via the args strvec and not via env.
        let mut quoted = Vec::new();
        sq_quote_buf(&mut quoted, path);
        cp.arg(xstrfmt!("path={}; {}", b(&quoted), b(command)));
    } else {
        cp.args(&info.argv);
    }

    if !info.quiet {
        printf!(_("Entering '{}'\n"), b(&displaypath));
    }
    if !info.argv.is_empty() && run_command(&mut cp) != 0 {
        die!("run_command returned non-zero status for {}\n.", b(&displaypath));
    }

    if info.recursive {
        let mut cpr = git_in_submodule(path);
        cpr.args(["submodule--helper", "foreach", "--recursive"]);
        cpr.arg(xstrfmt!("--super-prefix={}/", b(&displaypath)));
        if info.quiet {
            cpr.arg("--quiet");
        }
        cpr.arg("--").args(&info.argv);
        if run_command(&mut cpr) != 0 {
            die!(
                "run_command returned non-zero status while recursing in the nested submodules of {}\n.",
                b(&displaypath)
            );
        }
    }
}

fn module_foreach(mut args: Args, prefix: Prefix, _repo: &'static Repository) -> i32 {
    let super_prefix: RefCell<OptString> = RefCell::default();
    let (quiet, recursive) = (Cell::new(0), Cell::new(false));
    let options = [
        opt_super_prefix(&super_prefix),
        opt_quiet(&quiet, "suppress output of entering each submodule command"),
        opt_bool(0, "recursive", &recursive, "recurse into nested submodules"),
    ];
    parse_options(&mut args, prefix, &options, &["git submodule foreach [--quiet] [--recursive] [--] <command>"], 0);
    let Some(list) = module_list_compute(&[], prefix, &mut Pathspec::default()) else { return 1 };
    let info = ForeachCb {
        argv: args,
        prefix,
        super_prefix: super_prefix.take(),
        quiet: quiet.get() != 0,
        recursive: recursive.get(),
    };
    list.iter().for_each(|ce| runcommand_in_submodule(ce, &info));
    0
}

fn validate_and_set_submodule_gitdir(gitdir_path: &[u8], submodule_name: &[u8]) -> bool {
    if !validate_submodule_git_dir(gitdir_path, submodule_name) {
        return false;
    }
    let key = xstrfmt!("submodule.{}.gitdir", b(submodule_name));
    // Nothing to do if the config already exists.
    config_string(the_repository(), &key).is_some() || set_config(&key, gitdir_path)
}

fn create_default_gitdir_config(submodule_name: &[u8]) {
    let valid = |gitdir: Vec<u8>| validate_and_set_submodule_gitdir(&gitdir, submodule_name);
    let in_modules = |name: &[u8]| repo_git_path(the_repository(), [b"modules/", name].concat());
    let encoded = |allow: fn(u8) -> bool, suffix: &[u8]| {
        let mut gitdir_path = in_modules(b"");
        strbuf::addstr_urlencode(&mut gitdir_path, submodule_name, allow);
        gitdir_path.extend_from_slice(suffix);
        valid(gitdir_path)
    };

    // Case 1: try the plain module name
    if valid(in_modules(submodule_name)) {
        return;
    }
    // Case 2.1: Try URI-safe (RFC3986) encoding first, this fixes nested gitdirs
    if encoded(is_rfc3986_unreserved, b"") {
        return;
    }
    // Case 2.2: Try extended uppercase URI (RFC3986) encoding, to fix case-folding
    if encoded(is_casefolding_rfc3986_unreserved, b"") {
        return;
    }
    // Case 2.3: Try some derived gitdir names, see if one sticks
    for c in b'0'..=b'9' {
        if encoded(is_rfc3986_unreserved, &[c]) || encoded(is_casefolding_rfc3986_unreserved, &[c]) {
            return;
        }
    }
    // Case 2.4: If all the above failed, try a hash of the name as a last resort
    let hash = hash_object_file(the_repository().hash_algo(), submodule_name, ObjectType::Blob);
    if valid(in_modules(hash.to_string().as_bytes())) {
        return;
    }
    // Case 3: nothing worked, error out
    let name = b(submodule_name);
    die!(
        "failed to set a valid default config for 'submodule.{}.gitdir'. \
         Please ensure it is set, for example by running something like: \
         'git config submodule.{}.gitdir .git/modules/{}'",
        name,
        name,
        name
    );
}

fn init_submodule(path: &[u8], prefix: Prefix, super_prefix: Option<&[u8]>, quiet: bool) {
    let repo = the_repository();
    let displaypath = get_submodule_displaypath(path, prefix, super_prefix);
    let no_url = || -> ! { die!("No url found for submodule path '{}' in .gitmodules", b(&displaypath)) };
    let Some(sub) = submodule_from_path(repo, None, path) else { no_url() };

    // NEEDSWORK: In a multi-working-tree world, this needs to be
    // set in the per-worktree config.
    //
    // Set active flag for the submodule being initialized
    if !is_submodule_active(repo, path) {
        set_config(&xstrfmt!("submodule.{}.active", b(&sub.name)), b"true");
    }

    // Copy url setting when it is not set yet.
    // To look up the url in .git/config, we must not fall back to
    // .gitmodules, so look it up directly.
    let key = xstrfmt!("submodule.{}.url", b(&sub.name));
    if config_string(repo, &key).is_none() {
        let Some(url) = &sub.url else { no_url() };
        // Possibly a url relative to parent
        let url = if url_is_relative(url) { resolve_relative_url(url, None, false) } else { url.clone() };
        if !set_config(&key, &url) {
            die!("Failed to register url for submodule path '{}'", b(&displaypath));
        }
        if !quiet {
            eprintf!(_("Submodule '{}' ({}) registered for path '{}'\n"), b(&sub.name), b(&url), b(&displaypath));
        }
    }

    // Copy "update" setting when it is not set yet
    let key = xstrfmt!("submodule.{}.update", b(&sub.name));
    if config_string(repo, &key).is_none() && sub.update_strategy != SubmoduleUpdateStrategy::Unspecified {
        let upd = if let SubmoduleUpdateStrategy::Command(_) = sub.update_strategy {
            eprintf!(_("warning: command update mode suggested for submodule '{}'\n"), b(&sub.name));
            "none"
        } else {
            sub.update_strategy.type_name()
        };
        if !set_config(&key, upd.as_bytes()) {
            die!("Failed to register update mode for submodule path '{}'", b(&displaypath));
        }
    }

    if repo.repository_format_submodule_path_cfg.get() {
        create_default_gitdir_config(&sub.name);
    }
}

/// If there are no path args and submodule.active is set then,
/// by default, only initialize 'active' modules.
fn init_modules(args: &[Vec<u8>], prefix: Prefix, super_prefix: Option<&[u8]>, quiet: bool) -> i32 {
    let Some(mut list) = module_list_compute(args, prefix, &mut Pathspec::default()) else { return 1 };
    if args.is_empty() && the_repository().config_get_value("submodule.active").is_some() {
        module_list_active(&mut list);
    }
    list.iter().for_each(|ce| init_submodule(ce.name(), prefix, super_prefix, quiet));
    0
}

fn module_init(mut args: Args, prefix: Prefix, _repo: &'static Repository) -> i32 {
    let quiet = Cell::new(0);
    let options = [opt_quiet(&quiet, "suppress output for initializing a submodule")];
    parse_options(&mut args, prefix, &options, &["git submodule init [<options>] [<path>]"], 0);
    init_modules(&args, prefix, None, quiet.get() != 0)
}

/// What the callbacks of status, sync and deinit are given.
struct CbInfo {
    prefix: Prefix,
    super_prefix: OptString,
    flags: u32,
}

impl CbInfo {
    fn has(&self, flag: u32) -> bool {
        self.flags & flag != 0
    }

    fn displaypath(&self, path: &[u8]) -> Vec<u8> {
        get_submodule_displaypath(path, self.prefix, self.super_prefix.as_deref())
    }
}

fn print_status(info: &CbInfo, state: char, path: &[u8], oid: &ObjectId, displaypath: &[u8]) {
    if info.has(OPT_QUIET) {
        return;
    }
    printf!("{}{} {}", state, oid, b(displaypath));
    if (state == ' ' || state == '+')
        && let Some(name) = compute_rev_name(path, oid)
    {
        printf!(" ({})", b(&name));
    }
    printf!("\n");
}

fn status_submodule(ce: &CeRef, info: &CbInfo) {
    let repo = the_repository();
    let path = ce.name();
    validate_submodule_path_or_die(path);
    if submodule_from_path(repo, None, path).is_none() {
        die!("no submodule mapping found in .gitmodules for path '{}'", b(path));
    }
    let displaypath = info.displaypath(path);
    let print = |state, oid: &ObjectId| print_status(info, state, path, oid, &displaypath);
    let ce_oid = ce.oid();

    if ce.stage() != 0 {
        print('U', &repo.hash_algo().null_oid());
        return;
    }

    let dot_git = [path, b"/.git"].concat();
    let git_dir = read_gitfile(&dot_git).unwrap_or(dot_git);
    if !is_submodule_active(repo, path) || !is_git_directory(&git_dir) {
        print('-', &ce_oid);
        return;
    }

    repo_config(Some(repo), &mut git_diff_basic_config);
    let mut rev = RevInfo::new(repo, None);
    rev.abbrev = 0;
    let diff_files_args: [&[u8]; 5] = [b"diff-files", b"--ignore-submodules=dirty", b"--quiet", b"--", path];
    setup_revisions(diff_files_args.map(<[u8]>::to_vec).to_vec(), &mut rev, None);
    run_diff_files(&mut rev, 0);

    if diff_result_code(&rev.diffopt) == 0 {
        print(' ', &ce_oid);
    } else if !info.has(OPT_CACHED) {
        let Some(refs) = repo_get_submodule_ref_store(repo, path) else {
            print('-', &ce_oid);
            return;
        };
        let mut oid = repo.hash_algo().null_oid();
        let mut handle_submodule_head_ref = |r: &crate::refs::Reference<'_>| {
            oid = r.oid;
            0
        };
        if refs.head_ref(&mut handle_submodule_head_ref) != 0 {
            die!("could not resolve HEAD ref inside the submodule '{}'", b(path));
        }
        print('+', &oid);
    } else {
        print('+', &ce_oid);
    }

    if info.has(OPT_RECURSIVE) {
        let mut cpr = git_in_submodule(path);
        cpr.args(["submodule--helper", "status", "--recursive"]);
        cpr.arg(xstrfmt!("--super-prefix={}/", b(&displaypath)));
        if info.has(OPT_CACHED) {
            cpr.arg("--cached");
        }
        if info.has(OPT_QUIET) {
            cpr.arg("--quiet");
        }
        let res = run_command(&mut cpr);
        if res == libc::SIGPIPE + 128 {
            check_pipe(libc::EPIPE);
        } else if res != 0 {
            die!("failed to recurse into submodule '{}'", b(path));
        }
    }
}

fn module_status(mut args: Args, prefix: Prefix, _repo: &'static Repository) -> i32 {
    let super_prefix: RefCell<OptString> = RefCell::default();
    let (quiet, flags) = (Cell::new(0), Cell::new(0));
    let options = [
        opt_super_prefix(&super_prefix),
        opt_quiet(&quiet, "suppress submodule status output"),
        opt_bit(
            0,
            "cached",
            &flags,
            "use commit stored in the index instead of the one stored in the submodule HEAD",
            OPT_CACHED,
        ),
        opt_bit(0, "recursive", &flags, "recurse into nested submodules", OPT_RECURSIVE),
    ];
    parse_options(
        &mut args,
        prefix,
        &options,
        &["git submodule status [--quiet] [--cached] [--recursive] [<path>...]"],
        0,
    );
    let Some(list) = module_list_compute(&args, prefix, &mut Pathspec::default()) else { return 1 };
    let quiet = if quiet.get() != 0 { OPT_QUIET } else { 0 };
    let info = CbInfo { prefix, super_prefix: super_prefix.take(), flags: flags.get() | quiet };
    list.iter().for_each(|ce| status_submodule(ce, &info));
    0
}

struct ModuleCb {
    mod_src: u32,
    mod_dst: u32,
    oid_src: ObjectId,
    oid_dst: ObjectId,
    status: u8,
    sm_path: Vec<u8>,
}

struct SummaryCb {
    argv: Args,
    prefix: Prefix,
    cached: bool,
    for_status: bool,
    summary_limit: i32,
}

fn verify_submodule_committish(sm_path: &[u8], committish: &ObjectId) -> Option<Vec<u8>> {
    let mut cp_rev_parse = git_in_submodule(sm_path);
    cp_rev_parse.args(["rev-parse", "-q", "--short"]).arg(xstrfmt!("{}^0", committish)).arg("--");
    let mut result = Vec::new();
    if capture_command(&mut cp_rev_parse, &mut result, 0) != 0 {
        return None;
    }
    strbuf::trim_trailing_newline(&mut result);
    Some(result)
}

fn print_submodule_summary(
    info: &SummaryCb,
    errmsg: Option<&[u8]>,
    total_commits: i32,
    displaypath: &[u8],
    src_abbrev: &[u8],
    dst_abbrev: &[u8],
    p: &ModuleCb,
) {
    let (path, src, dst) = (b(displaypath), b(src_abbrev), b(dst_abbrev));
    if p.status == b'T' {
        if s_isgitlink(p.mod_dst) {
            printf!(_("* {} {}(blob)->{}(submodule)"), path, src, dst);
        } else {
            printf!(_("* {} {}(submodule)->{}(blob)"), path, src, dst);
        }
    } else {
        printf!("* {} {}...{}", path, src, dst);
    }

    if total_commits < 0 {
        printf!(":\n");
    } else {
        printf!(" ({}):\n", total_commits);
    }

    if let Some(errmsg) = errmsg {
        printf!(_("{}"), b(errmsg));
    } else if total_commits > 0 {
        let mut cp_log = git_in_submodule(&p.sm_path);
        cp_log.arg("log");
        if s_isgitlink(p.mod_src) && s_isgitlink(p.mod_dst) {
            if info.summary_limit > 0 {
                cp_log.arg(xstrfmt!("-{}", info.summary_limit));
            }
            cp_log.args(["--pretty=  %m %s", "--first-parent"]).arg(xstrfmt!("{}...{}", src, dst));
        } else if s_isgitlink(p.mod_dst) {
            cp_log.args(["--pretty=  > %s", "-1"]).arg(dst_abbrev);
        } else {
            cp_log.args(["--pretty=  < %s", "-1"]).arg(src_abbrev);
        }
        run_command(&mut cp_log);
    }
    printf!("\n");
}

fn generate_submodule_summary(info: &SummaryCb, p: &mut ModuleCb) {
    let repo = the_repository();
    if !info.cached && p.oid_dst.is_null() {
        // Of the format bits, a mode has as many as libc's type holds.
        let mode = p.mod_dst as libc::mode_t;
        if s_isgitlink(p.mod_dst) {
            if let Some(refs) = repo_get_submodule_ref_store(repo, &p.sm_path) {
                refs.head_ref(&mut |r| {
                    p.oid_dst = r.oid;
                    0
                });
            }
        } else if s_islnk(mode) || s_isreg(mode) {
            let fd = open(&p.sm_path, libc::O_RDONLY, 0);
            let st = if fd < 0 { None } else { fstat(fd) };
            match st.and_then(|st| index_fd(&repo.index(), fd, &st, ObjectType::Blob, Some(&p.sm_path), 0)) {
                Some(oid) => p.oid_dst = oid,
                None => {
                    error!("couldn't hash object from '{}'", b(&p.sm_path));
                }
            }
        } else if p.mod_dst != 0 {
            // for a submodule removal (mode:0000000), don't warn
            warning!("unexpected mode {:o}", p.mod_dst);
        }
    }

    // When a side does not point to a submodule, or `rev-parse` fails, we fall
    // back to abbreviating the hash, as we might still need the abbreviated hash
    // in cases like a submodule add, removal, type change, etc.
    let abbreviate = |oid: &ObjectId| oid.to_string().as_bytes()[..7].to_vec();
    let src_abbrev = (s_isgitlink(p.mod_src) && p.status != b'D')
        .then(|| verify_submodule_committish(&p.sm_path, &p.oid_src))
        .flatten();
    let missing_src = s_isgitlink(p.mod_src) && src_abbrev.is_none();
    let src_abbrev = src_abbrev.unwrap_or_else(|| abbreviate(&p.oid_src));

    let dst_abbrev = s_isgitlink(p.mod_dst).then(|| verify_submodule_committish(&p.sm_path, &p.oid_dst)).flatten();
    let missing_dst = s_isgitlink(p.mod_dst) && dst_abbrev.is_none();
    let dst_abbrev = dst_abbrev.unwrap_or_else(|| abbreviate(&p.oid_dst));

    let displaypath = get_submodule_displaypath(&p.sm_path, info.prefix, None);
    let mut total_commits = -1;
    let mut errmsg = None;
    if !missing_src && !missing_dst {
        let mut cp_rev_list = git_in_submodule(&p.sm_path);
        cp_rev_list.args(["rev-list", "--first-parent", "--count"]);
        if s_isgitlink(p.mod_src) && s_isgitlink(p.mod_dst) {
            cp_rev_list.arg(xstrfmt!("{}...{}", b(&src_abbrev), b(&dst_abbrev)));
        } else {
            cp_rev_list.arg(if s_isgitlink(p.mod_src) { &src_abbrev } else { &dst_abbrev });
        }
        cp_rev_list.arg("--");
        let mut sb_rev_list = Vec::new();
        if capture_command(&mut cp_rev_list, &mut sb_rev_list, 0) == 0 {
            total_commits = atoi(&sb_rev_list);
        }
    } else if s_isgitlink(p.mod_dst) {
        // Don't give error msg for modification whose dst is not
        // submodule, i.e., deleted or changed to blob
        errmsg = Some(if missing_src && missing_dst {
            xstrfmt!("  Warn: {} doesn't contain commits {} and {}\n", b(&displaypath), p.oid_src, p.oid_dst)
        } else {
            let missing = if missing_src { &p.oid_src } else { &p.oid_dst };
            xstrfmt!("  Warn: {} doesn't contain commit {}\n", b(&displaypath), missing)
        });
    }

    print_submodule_summary(info, errmsg.as_deref(), total_commits, &displaypath, &src_abbrev, &dst_abbrev, p);
}

fn prepare_submodule_summary(info: &SummaryCb, list: &mut [ModuleCb]) {
    let repo = the_repository();
    for p in list {
        if p.status == b'D' || p.status == b'T' {
            generate_submodule_summary(info, p);
            continue;
        }

        if info.for_status
            && p.status != b'A'
            && let Some(sub) = submodule_from_path(repo, None, &p.sm_path)
        {
            let value = submodule_config_string(repo, &sub.name, "ignore").or_else(|| sub.ignore.clone());
            if value.as_deref() == Some(b"all") {
                continue;
            }
        }

        // Also show added or modified modules which are checked out
        if is_nonbare_repository_dir(&p.sm_path) {
            generate_submodule_summary(info, p);
        }
    }
}

fn submodule_summary_callback(list: &RefCell<Vec<ModuleCb>>, p: &DiffFilepair) {
    let (one, two) = (&p.one, &p.two);
    if !s_isgitlink(one.mode.get()) && !s_isgitlink(two.mode.get()) {
        return;
    }
    list.borrow_mut().push(ModuleCb {
        mod_src: one.mode.get(),
        mod_dst: two.mode.get(),
        oid_src: one.oid.get(),
        oid_dst: two.oid.get(),
        status: p.status.get(),
        sm_path: one.path.borrow().to_vec(),
    });
}

/// Compares the index with the commit, or with the work tree if there is none.
fn compute_summary_module_list(head_oid: Option<&ObjectId>, info: &SummaryCb) {
    let repo = the_repository();
    let mut diff_args: Args = Vec::new();
    let mut push = |arg: &[u8]| diff_args.push(arg.to_vec());
    push(if head_oid.is_some() { b"diff-index" } else { b"diff-files" });
    if info.cached {
        push(b"--cached");
    }
    push(b"--ignore-submodules=dirty");
    push(b"--raw");
    if let Some(head_oid) = head_oid {
        push(head_oid.to_string().as_bytes());
    }
    push(b"--");
    diff_args.extend_from_slice(&info.argv);

    repo_config(Some(repo), &mut git_diff_basic_config);
    let mut rev = RevInfo::new(repo, info.prefix);
    rev.abbrev = 0;
    precompose_argv_prefix(&mut diff_args, None);
    setup_revisions(diff_args, &mut rev, None);
    let list: Rc<RefCell<Vec<ModuleCb>>> = Rc::default();
    let sink = list.clone();
    rev.diffopt.output_format = DIFF_FORMAT_NO_OUTPUT | DIFF_FORMAT_CALLBACK;
    rev.diffopt.format_callback =
        Some(Rc::new(move |q, _| q.iter().for_each(|p| submodule_summary_callback(&sink, p))));

    if info.cached {
        repo.read_index();
    } else {
        if head_oid.is_some() {
            setup_work_tree(repo);
        }
        repo.read_index_preload(Some(&rev.diffopt.pathspec), 0);
    }

    if head_oid.is_some() {
        run_diff_index(&mut rev, if info.cached { DIFF_INDEX_CACHED } else { 0 });
    } else {
        run_diff_files(&mut rev, 0);
    }
    prepare_submodule_summary(info, &mut list.take());
}

fn module_summary(mut args: Args, prefix: Prefix, _repo: &'static Repository) -> i32 {
    let repo = the_repository();
    let [cached, files, for_status] = [(); 3].map(|()| Cell::new(false));
    let summary_limit = Cell::new(-1);
    let options = [
        opt_bool(0, "cached", &cached, "use the commit stored in the index instead of the submodule HEAD"),
        opt_bool(0, "files", &files, "compare the commit in the index with that in the submodule HEAD"),
        opt_bool(0, "for-status", &for_status, "skip submodules with 'ignore_config' value set to 'all'"),
        opt_integer(b'n', "summary-limit", &summary_limit, "limit the summary size"),
    ];
    parse_options(&mut args, prefix, &options, &["git submodule summary [<options>] [<commit>] [--] [<path>]"], 0);

    if summary_limit.get() == 0 {
        return 0;
    }

    let take_first = |args: &mut Args| drop(args.drain(..args.len().min(1)));
    let head_oid = match repo_get_oid(repo, args.first().map_or(b"HEAD", |arg| arg.as_slice())) {
        Some(oid) => {
            take_first(&mut args);
            oid
        }
        // before the first commit: compare with an empty tree
        None if args.first().is_none_or(|arg| arg == b"HEAD") => {
            take_first(&mut args);
            *repo.hash_algo().empty_tree()
        }
        None => repo_get_oid(repo, b"HEAD").unwrap_or_else(|| die!("could not fetch a revision for HEAD")),
    };

    if files.get() && cached.get() {
        die!("options '{}' and '{}' cannot be used together", "--cached", "--files");
    }

    let info = SummaryCb {
        argv: args,
        prefix,
        cached: cached.get(),
        for_status: for_status.get(),
        summary_limit: summary_limit.get(),
    };
    compute_summary_module_list((!files.get()).then_some(&head_oid), &info);
    0
}

fn module_gitdir(args: Args, _prefix: Prefix, repo: &'static Repository) -> i32 {
    let [_, name] = args.as_slice() else { usagef!("git submodule--helper gitdir <name>") };
    printf!("{}\n", b(&submodule_name_to_gitdir(repo, name)));
    0
}

fn module_migrate(_args: Args, _prefix: Prefix, repo: &'static Repository) -> i32 {
    let module_dir = repo_git_path(repo, "modules/");
    let Some(dir) = read_dir(&module_dir) else { die!("could not open '{}'", b(&module_dir)) };
    for de in dir {
        if is_git_directory(&[module_dir.as_slice(), b"/", &de.name].concat())
            // If it already has a gitdir config, nothing to do.
            && submodule_config_string(repo, &de.name, "gitdir").is_none()
        {
            create_default_gitdir_config(&de.name);
        }
    }

    if repo.config_get_int("core.repositoryformatversion").unwrap_or(0) == 0
        && !set_config(b"core.repositoryformatversion", b"1")
    {
        die!(
            "could not set core.repositoryformatversion to 1.\n\
             Please set it for migration to work, for example:\n\
             git config core.repositoryformatversion 1"
        );
    }
    if !set_config(b"extensions.submodulePathConfig", b"true") {
        die!(
            "could not enable submodulePathConfig extension. It is required\n\
             for migration to work. Please enable it in the root repo:\n\
             git config extensions.submodulePathConfig true"
        );
    }
    repo.repository_format_submodule_path_cfg.set(true);
    0
}

fn sync_submodule(path: &[u8], info: &CbInfo) {
    let repo = the_repository();
    if !is_submodule_active(repo, path) {
        return;
    }
    validate_submodule_path_or_die(path);
    let Some(sub) = submodule_from_path(repo, None, path) else { BUG!("active submodule '{}' unknown", b(path)) };

    let url = sub.url.clone().unwrap_or_default();
    let (sub_origin_url, super_config_url) = if url_is_relative(&url) {
        (resolve_relative_url(&url, Some(&get_up_path(path)), true), resolve_relative_url(&url, None, true))
    } else {
        (url.clone(), url)
    };

    let displaypath = info.displaypath(path);
    if !info.has(OPT_QUIET) {
        printf!(_("Synchronizing submodule url for '{}'\n"), b(&displaypath));
    }
    if !set_config(&xstrfmt!("submodule.{}.url", b(&sub.name)), &super_config_url) {
        die!("failed to register url for submodule path '{}'", b(&displaypath));
    }

    if is_submodule_populated_gently(path).is_err() {
        return;
    }
    let default_remote = get_default_remote_submodule(path).unwrap_or_else(|code| exit(code));
    let remote_key = xstrfmt!("remote.{}.url", b(&default_remote));
    let mut config = submodule_to_gitdir(repo, path).unwrap_or_default();
    config.extend_from_slice(b"/config");
    if repo_config_set_in_file_gently(repo, Some(&config), &remote_key, None, Some(&sub_origin_url)) != 0 {
        die!("failed to update remote for submodule '{}'", b(path));
    }

    if info.has(OPT_RECURSIVE) {
        let mut cpr = git_in_submodule(path);
        cpr.args(["submodule--helper", "sync", "--recursive"]);
        cpr.arg(xstrfmt!("--super-prefix={}/", b(&displaypath)));
        if info.has(OPT_QUIET) {
            cpr.arg("--quiet");
        }
        if run_command(&mut cpr) != 0 {
            die!("failed to recurse into submodule '{}'", b(path));
        }
    }
}

fn module_sync(mut args: Args, prefix: Prefix, _repo: &'static Repository) -> i32 {
    let super_prefix: RefCell<OptString> = RefCell::default();
    let (quiet, recursive) = (Cell::new(0), Cell::new(false));
    let options = [
        opt_super_prefix(&super_prefix),
        opt_quiet(&quiet, "suppress output of synchronizing submodule url"),
        opt_bool(0, "recursive", &recursive, "recurse into nested submodules"),
    ];
    parse_options(&mut args, prefix, &options, &["git submodule sync [--quiet] [--recursive] [<path>]"], 0);
    let Some(list) = module_list_compute(&args, prefix, &mut Pathspec::default()) else { return 1 };
    let mut flags = 0;
    if quiet.get() != 0 {
        flags |= OPT_QUIET;
    }
    if recursive.get() {
        flags |= OPT_RECURSIVE;
    }
    let info = CbInfo { prefix, super_prefix: super_prefix.take(), flags };
    list.iter().for_each(|ce| sync_submodule(ce.name(), &info));
    0
}

fn deinit_submodule(path: &[u8], info: &CbInfo) {
    validate_submodule_path_or_die(path);
    let Some(sub) = submodule_from_path(the_repository(), None, path) else { return };
    let displaypath = info.displaypath(path);
    let displaypath = b(&displaypath);
    let quiet = info.has(OPT_QUIET);

    // remove the submodule work tree (unless the user already did it)
    if is_directory(path) {
        if is_directory(&[path, b"/.git"].concat()) {
            if !quiet {
                warning!(
                    "Submodule work tree '{}' contains a .git directory. \
                     This will be replaced with a .git file by using absorbgitdirs.",
                    displaypath
                );
            }
            absorb_git_dir_into_superproject(path, None);
        }

        if !info.has(OPT_FORCE) {
            let mut cp_rm = ChildProcess { git_cmd: true, ..Default::default() };
            cp_rm.args(["rm", "-qn"]).arg(path);
            if run_command(&mut cp_rm) != 0 {
                die!("Submodule work tree '{}' contains local modifications; use '-f' to discard them", displaypath);
            }
        }

        let removed = remove_dir_recursively(path, 0) == 0;
        if !quiet {
            if removed {
                printf!(_("Cleared directory '{}'\n"), displaypath);
            } else {
                printf!(_("Could not remove submodule work tree '{}'\n"), displaypath);
            }
        }
        submodule_unset_core_worktree(&sub);
    }

    if mkdir(path, 0o777) != 0 {
        printf!(_("could not create empty submodule directory {}"), displaypath);
    }

    let mut cp_config = ChildProcess { git_cmd: true, ..Default::default() };
    cp_config.args(["config", "--get-regexp"]).arg(xstrfmt!("submodule.{}\\.", b(&sub.name)));

    // remove the .git/config entries (unless the user already did it)
    let mut sb_config = Vec::new();
    if capture_command(&mut cp_config, &mut sb_config, 0) == 0 && !sb_config.is_empty() {
        // remove the whole section so we have a clean state when
        // the user later decides to init this submodule again
        let sub_key = xstrfmt!("submodule.{}", b(&sub.name));
        repo_config_rename_section_in_file(the_repository(), None, &sub_key, None);
        if !quiet {
            let url = sub.url.as_deref().unwrap_or(b"(null)");
            printf!(_("Submodule '{}' ({}) unregistered for path '{}'\n"), b(&sub.name), b(url), displaypath);
        }
    }
}

fn module_deinit(mut args: Args, prefix: Prefix, _repo: &'static Repository) -> i32 {
    let (quiet, force, all) = (Cell::new(0), Cell::new(0), Cell::new(false));
    let options = [
        opt_quiet(&quiet, "suppress submodule status output"),
        opt_force(&force, "remove submodule working trees even if they contain local changes", 0),
        opt_bool(0, "all", &all, "unregister all submodules"),
    ];
    let usage = ["git submodule deinit [--quiet] [-f | --force] [--all | [--] [<path>...]]"];
    parse_options(&mut args, prefix, &options, &usage, 0);

    if all.get() && !args.is_empty() {
        error!("pathspec and --all are incompatible");
        usage_with_options(&usage, &options);
    }
    if args.is_empty() && !all.get() {
        die!("Use '--all' if you really want to deinitialize all submodules");
    }

    let Some(list) = module_list_compute(&args, prefix, &mut Pathspec::default()) else { return 1 };
    let mut flags = 0;
    if quiet.get() != 0 {
        flags |= OPT_QUIET;
    }
    if force.get() != 0 {
        flags |= OPT_FORCE;
    }
    let info = CbInfo { prefix, super_prefix: None, flags };
    list.iter().for_each(|ce| deinit_submodule(ce.name(), &info));
    0
}

struct ModuleCloneData {
    path: Vec<u8>,
    name: Vec<u8>,
    url: Vec<u8>,
    reference: Vec<Vec<u8>>,
    depth: i32,
    filter_spec: Option<Vec<u8>>,
    ref_storage_format: RefStorageFormat,
    object_storage_format: ObjectStorageFormat,
    quiet: bool,
    progress: bool,
    dissociate: bool,
    require_init: bool,
    single_branch: i32,
}

/// `expand_list_objects_filter_spec()` if a filter has been chosen.
fn chosen_filter_spec(filter_options: &RefCell<ListObjectsFilterOptions>) -> Option<Vec<u8>> {
    let mut options = filter_options.borrow_mut();
    (options.choice != ListObjectsFilterChoice::Disabled).then(|| options.expand_spec().to_vec())
}

fn parse_ref_storage_format(name: OptString) -> RefStorageFormat {
    name.map_or(RefStorageFormat::Unknown, |name| {
        RefStorageFormat::by_name(&name).unwrap_or_else(|| die!("unknown ref storage format '{}'", b(&name)))
    })
}

fn parse_object_storage_format(name: OptString) -> ObjectStorageFormat {
    name.map_or(ObjectStorageFormat::Unknown, |name| {
        ObjectStorageFormat::by_name(&name).unwrap_or_else(|| die!("unknown object storage format '{}'", b(&name)))
    })
}

fn push_storage_formats(args: &mut Args, refs: RefStorageFormat, objects: ObjectStorageFormat) {
    if refs != RefStorageFormat::Unknown {
        args.push(xstrfmt!("--ref-storage-format={}", refs.name()));
    }
    if objects != ObjectStorageFormat::Unknown {
        args.push(xstrfmt!("--object-storage-format={}", objects.name()));
    }
}

fn single_branch_arg(single_branch: i32) -> Option<&'static str> {
    (single_branch >= 0).then_some(if single_branch != 0 { "--single-branch" } else { "--no-single-branch" })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SubmoduleAlternateErrorMode {
    Die,
    Info,
    Ignore,
}

const ALTERNATE_ERROR_ADVICE: &str = "An alternate computed from a superproject's alternate is invalid.\n\
    To allow Git to clone without an alternate in such a case, set\n\
    submodule.alternateErrorStrategy to 'info' or, equivalently, clone with\n\
    '--reference-if-able' instead of '--reference'.";

fn add_possible_reference_from_superproject(
    abspath: &[u8],
    submodule_name: &[u8],
    error_mode: SubmoduleAlternateErrorMode,
    reference: &mut Vec<Vec<u8>>,
) {
    // If the alternate object store is another repository, try the
    // standard layout with .git/(modules/<name>)+/objects
    let Some(gitdir) = abspath.strip_suffix(b"/objects") else { return };
    let Some(alternate) = Repository::open(gitdir, None) else {
        die!("could not get a repository handle for gitdir '{}'", b(gitdir));
    };

    // We need to end the new path with '/' to mark it as a dir,
    // otherwise a submodule name containing '/' will be broken
    // as the last part of a missing submodule reference would
    // be taken as a file name.
    let mut sb = submodule_name_to_gitdir(alternate, submodule_name);
    sb.push(b'/');
    let Err(err) = compute_alternate_path(&sb) else {
        reference.push(sb);
        return;
    };
    match error_mode {
        SubmoduleAlternateErrorMode::Die => {
            if advice_enabled(Advice::SubmoduleAlternateErrorStrategyDie) {
                advise!("{}", translated(ALTERNATE_ERROR_ADVICE));
            }
            die!("submodule '{}' cannot add alternate: {}", b(submodule_name), b(&err));
        }
        SubmoduleAlternateErrorMode::Info => {
            eprintf_ln!(_("submodule '{}' cannot add alternate: {}"), b(submodule_name), b(&err));
        }
        SubmoduleAlternateErrorMode::Ignore => {}
    }
}

fn prepare_possible_alternates(sm_name: &[u8], reference: &mut Vec<Vec<u8>>) {
    let repo = the_repository();
    let Some(sm_alternate) = repo.config_get_string("submodule.alternateLocation") else { return };
    let error_strategy = repo.config_get_string("submodule.alternateErrorStrategy").unwrap_or_else(|| b"die".to_vec());
    let error_mode = match error_strategy.as_slice() {
        b"die" => SubmoduleAlternateErrorMode::Die,
        b"info" => SubmoduleAlternateErrorMode::Info,
        b"ignore" => SubmoduleAlternateErrorMode::Ignore,
        _ => die!("Value '{}' for submodule.alternateErrorStrategy is not recognized", b(&error_strategy)),
    };
    match sm_alternate.as_slice() {
        b"superproject" => {
            repo.objects().for_each_alternate(|alt_odb| {
                add_possible_reference_from_superproject(alt_odb.abspath(), sm_name, error_mode, reference);
                0
            });
        }
        b"no" => {}
        _ => die!("Value '{}' for submodule.alternateLocation is not recognized", b(&sm_alternate)),
    }
}

fn dir_contains_only_dotgit(path: &[u8]) -> bool {
    let Some(mut dir) = read_dir(path) else { return false };
    let Some(first) = dir.next() else { return false };
    let unexpected = if first.name != b".git" { Some(first) } else { dir.next() };
    if let Some(e) = &unexpected {
        error!("unexpected item '{}' in '{}'", b(&e.name), b(path));
    }
    unexpected.is_none()
}

fn clone_submodule(clone_data: &mut ModuleCloneData) {
    let repo = the_repository();
    let sm_gitdir = absolute_path(&submodule_name_to_gitdir(repo, &clone_data.name));
    validate_submodule_path_or_die(&clone_data.path);

    let clone_data_path = if is_absolute_path(&clone_data.path) {
        clone_data.path.clone()
    } else {
        [repo.work_tree().unwrap_or(b"(null)"), b"/", &clone_data.path].concat()
    };
    let path = b(&clone_data_path);
    let not_empty = || -> ! { die!("directory not empty: '{}'", path) };
    let must_be_empty = || {
        if clone_data.require_init && stat(&clone_data_path).is_some() && !is_empty_dir(&clone_data_path) {
            not_empty();
        }
    };

    if !file_exists(&sm_gitdir) {
        must_be_empty();
        if safe_create_leading_directories(Some(repo), &sm_gitdir).is_err() {
            die!("could not create directory '{}'", b(&sm_gitdir));
        }
        prepare_possible_alternates(&clone_data.name, &mut clone_data.reference);

        let mut cp = ChildProcess { git_cmd: true, no_stdin: true, ..Default::default() };
        prepare_submodule_repo_env(&mut cp.env);
        cp.args(["clone", "--no-checkout"]);
        if clone_data.quiet {
            cp.arg("--quiet");
        }
        if clone_data.progress {
            cp.arg("--progress");
        }
        if clone_data.depth > 0 {
            cp.arg(xstrfmt!("--depth={}", clone_data.depth));
        }
        for item in &clone_data.reference {
            cp.arg("--reference").arg(item);
        }
        push_storage_formats(&mut cp.args, clone_data.ref_storage_format, clone_data.object_storage_format);
        if clone_data.dissociate {
            cp.arg("--dissociate");
        }
        cp.arg("--separate-git-dir").arg(&sm_gitdir);
        if let Some(spec) = &clone_data.filter_spec {
            cp.arg(xstrfmt!("--filter={}", b(spec)));
        }
        cp.args(single_branch_arg(clone_data.single_branch));
        cp.arg("--").arg(&clone_data.url).arg(&clone_data_path);
        if run_command(&mut cp) != 0 {
            die!("clone of '{}' into submodule path '{}' failed", b(&clone_data.url), path);
        }

        if clone_data.require_init && stat(&clone_data_path).is_some() && !dir_contains_only_dotgit(&clone_data_path) {
            unlink(&[clone_data_path.as_slice(), b"/.git"].concat());
            not_empty();
        }
    } else {
        must_be_empty();
        if safe_create_leading_directories(Some(repo), &clone_data_path).is_err() {
            die!("could not create directory '{}'", path);
        }
        unlink_or_warn(&[sm_gitdir.as_slice(), b"/index"].concat());
    }

    // We already performed this check at the beginning of this function,
    // before cloning the objects. This tries to detect racy behavior e.g.
    // in parallel clones, where another process could easily have made the
    // gitdir nested _after_ it was created.
    //
    // To prevent further harm coming from this unintentionally-nested
    // gitdir, let's disable it by deleting the `HEAD` file.
    if !validate_submodule_git_dir(&sm_gitdir, &clone_data.name) {
        unlink(&[sm_gitdir.as_slice(), b"/HEAD"].concat());
        die!(
            "refusing to create/use '{}' in another submodule's git dir. \
             Enabling extensions.submodulePathConfig should fix this.",
            b(&sm_gitdir)
        );
    }

    connect_work_tree_and_git_dir(&clone_data_path, &sm_gitdir, false);

    let Some(git_dir) = submodule_to_gitdir(repo, &clone_data_path) else {
        die!("could not get submodule directory for '{}'", path);
    };
    let config = submodule_git_path(&git_dir, "config");

    // setup alternateLocation and alternateErrorStrategy in the cloned submodule if needed
    for key in ["submodule.alternateLocation", "submodule.alternateErrorStrategy"] {
        if let Some(value) = repo.config_get_string(key) {
            repo_config_set_in_file(repo, &config, key.as_bytes(), Some(&value));
        }
    }
}

fn module_clone(mut args: Args, prefix: Prefix, _repo: &'static Repository) -> i32 {
    let [ignored_prefix, path, name, url, ref_storage_format, object_storage_format] =
        [(); 6].map(|()| RefCell::<OptString>::default());
    let reference: RefCell<Vec<Vec<u8>>> = RefCell::default();
    let filter_options: RefCell<ListObjectsFilterOptions> = RefCell::default();
    let [dissociate, progress, require_init] = [(); 3].map(|()| Cell::new(false));
    let (quiet, depth, single_branch) = (Cell::new(0), Cell::new(0), Cell::new(-1));
    let options = [
        opt_string(0, "prefix", &ignored_prefix, "path", "alternative anchor for relative paths"),
        opt_string(0, "path", &path, "path", "where the new submodule will be cloned to"),
        opt_string(0, "name", &name, "string", "name of the new submodule"),
        opt_string(0, "url", &url, "string", "url where to clone the submodule from"),
        opt_strvec(0, "reference", &reference, "repo", "reference repository"),
        opt_string(
            0,
            "ref-storage-format",
            &ref_storage_format,
            "format",
            "specify the reference storage format to use",
        ),
        opt_alias(0, "ref-format", "ref-storage-format").flags(PARSE_OPT_HIDDEN),
        opt_string(
            0,
            "object-storage-format",
            &object_storage_format,
            "format",
            "specify the object storage format to use",
        ),
        opt_bool(0, "dissociate", &dissociate, "use --reference only while cloning"),
        opt_integer(0, "depth", &depth, "depth for shallow clones"),
        opt_quiet(&quiet, "suppress output for cloning a submodule"),
        opt_bool(0, "progress", &progress, "force cloning progress"),
        opt_bool(0, "require-init", &require_init, "disallow cloning into non-empty directory"),
        opt_bool(0, "single-branch", &single_branch, "clone only one branch, HEAD or --branch"),
        opt_parse_list_objects_filter(&filter_options),
    ];
    let usage = ["git submodule--helper clone [--prefix=<path>] [--quiet] \
                  [--reference <repository>] [--name <name>] [--depth <depth>] \
                  [--single-branch] [--filter <filter-spec>] \
                  --url <url> --path <path>"];
    parse_options(&mut args, prefix, &options, &usage, 0);

    let ref_storage_format = parse_ref_storage_format(ref_storage_format.take());
    let object_storage_format = parse_object_storage_format(object_storage_format.take());
    let (Some(url), Some(path), true) = (url.take(), path.take().filter(|path| !path.is_empty()), args.is_empty())
    else {
        usage_with_options(&usage, &options);
    };

    clone_submodule(&mut ModuleCloneData {
        path,
        name: name.take().unwrap_or_else(|| die!("a submodule name is required")),
        url,
        reference: reference.take(),
        depth: depth.get(),
        filter_spec: chosen_filter_spec(&filter_options),
        ref_storage_format,
        object_storage_format,
        quiet: quiet.get() != 0,
        progress: progress.get(),
        dissociate: dissociate.get(),
        require_init: require_init.get(),
        single_branch: single_branch.get(),
    });
    0
}

fn push_check(args: Args, _prefix: Prefix, _repo: &'static Repository) -> i32 {
    // superproject's resolved head ref.
    // if HEAD then the superproject is in a detached head state, otherwise
    // it will be the resolved head ref.
    let [_, superproject_head, remote_name, refspecs @ ..] = args.as_slice() else {
        die!("submodule--helper push-check requires at least 2 arguments");
    };
    // Get the submodule's head ref and determine if it is detached
    let Ok(head) = get_main_ref_store(the_repository()).resolve_ref_unsafe(b"HEAD", 0) else {
        die!("Failed to resolve HEAD as a valid ref.");
    };
    let detached_head = head.name == b"HEAD";

    // The remote must be configured.
    // This is to avoid pushing to the exact same URL as the parent.
    if pushremote_get(Some(remote_name)).is_none_or(|remote| remote.origin.get() == RemoteOrigin::Unconfigured) {
        die!("remote '{}' not configured", b(remote_name));
    }

    // Check the refspec
    if !refspecs.is_empty() {
        let local_refs = get_local_heads();
        let mut refspec = Refspec::new_push(the_repository().hash_algo());
        refspec.append_all(refspecs);
        for rs in &refspec.items {
            if rs.pattern || rs.matching {
                continue;
            }
            // LHS must match a single ref
            let src = rs.src.as_deref().unwrap_or_default();
            match count_refspec_match(src, &local_refs).0 {
                1 => {}
                // If LHS matches 'HEAD' then we need to ensure
                // that it matches the same named branch
                // checked out in the superproject.
                0 if src == b"HEAD" => {
                    if detached_head || head.name != *superproject_head {
                        die!("HEAD does not match the named branch in the superproject");
                    }
                }
                _ => die!("src refspec '{}' must name a ref", b(src)),
            }
        }
    }
    0
}

fn absorb_git_dirs(mut args: Args, prefix: Prefix, _repo: &'static Repository) -> i32 {
    let super_prefix: RefCell<OptString> = RefCell::default();
    let options = [opt_super_prefix(&super_prefix)];
    parse_options(&mut args, prefix, &options, &["git submodule absorbgitdirs [<options>] [<path>...]"], 0);
    let Some(list) = module_list_compute(&args, prefix, &mut Pathspec::default()) else { return 1 };
    for ce in list {
        absorb_git_dir_into_superproject(ce.name(), super_prefix.borrow().as_deref());
    }
    0
}

fn submodule_at(path: &[u8]) -> Rc<Submodule> {
    submodule_from_path(the_repository(), None, path)
        .unwrap_or_else(|| die!("no submodule mapping found in .gitmodules for path '{}'", b(path)))
}

fn module_set_url(mut args: Args, prefix: Prefix, _repo: &'static Repository) -> i32 {
    let quiet = Cell::new(0);
    let options = [opt_quiet(&quiet, "suppress output for setting url of a submodule")];
    let usage = ["git submodule set-url [--quiet] <path> <newurl>"];
    parse_options(&mut args, prefix, &options, &usage, 0);
    let [path, newurl] = args.as_slice() else { usage_with_options(&usage, &options) };

    let sub = submodule_at(path);
    let config_name = xstrfmt!("submodule.{}.url", b(&sub.name));
    let ret = config_set_in_gitmodules_file_gently(the_repository(), &config_name, Some(newurl));
    if ret == 0 {
        repo_read_gitmodules(the_repository(), false);
        let flags = if quiet.get() != 0 { OPT_QUIET } else { 0 };
        sync_submodule(path, &CbInfo { prefix, super_prefix: None, flags });
    }
    i32::from(ret != 0)
}

fn module_set_branch(mut args: Args, prefix: Prefix, _repo: &'static Repository) -> i32 {
    let opt_default = Cell::new(false);
    let opt_branch: RefCell<OptString> = RefCell::default();
    let options = [
        // We accept the `quiet` option for uniformity across subcommands,
        // though there is nothing to make less verbose in this subcommand.
        opt_noop_noarg(b'q', "quiet"),
        opt_bool(b'd', "default", &opt_default, "set the default tracking branch to master"),
        opt_string(b'b', "branch", &opt_branch, "branch", "set the default tracking branch"),
    ];
    let usage = [
        "git submodule set-branch [-q|--quiet] (-d|--default) <path>",
        "git submodule set-branch [-q|--quiet] (-b|--branch) <branch> <path>",
    ];
    parse_options(&mut args, prefix, &options, &usage, 0);
    match (opt_branch.borrow().is_some(), opt_default.get()) {
        (false, false) => die!("--branch or --default required"),
        (true, true) => die!("options '{}' and '{}' cannot be used together", "--branch", "--default"),
        _ => {}
    }
    let [path] = args.as_slice() else { usage_with_options(&usage, &options) };

    let config_name = xstrfmt!("submodule.{}.branch", b(&submodule_at(path).name));
    let ret = config_set_in_gitmodules_file_gently(the_repository(), &config_name, opt_branch.borrow().as_deref());
    i32::from(ret != 0)
}

fn module_create_branch(mut args: Args, prefix: Prefix, _repo: &'static Repository) -> i32 {
    let repo = the_repository();
    let (quiet, force, reflog, dry_run) = (Cell::new(0), Cell::new(0), Cell::new(false), Cell::new(false));
    repo_config(Some(repo), &mut git_default_config);
    let track = Cell::new(repo.cfg().branch_track.get());
    let options = [
        opt_quiet(&quiet, "print only error messages"),
        opt_force(&force, "force creation", 0),
        opt_bool(0, "create-reflog", &reflog, "create the branch's reflog"),
        opt_callback(
            b't',
            "track",
            "(direct|inherit)",
            "set branch tracking configuration",
            parse_opt_tracking_mode(&track, [BranchTrack::Never, BranchTrack::Explicit, BranchTrack::Inherit]),
        )
        .flags(PARSE_OPT_OPTARG),
        opt_dry_run(&dry_run, "show whether the branch would be created"),
    ];
    let usage = ["git submodule--helper create-branch [-f|--force] [--create-reflog] [-q|--quiet] \
                  [-t|--track] [-n|--dry-run] <name> <start-oid> <start-name>"];
    parse_options(&mut args, prefix, &options, &usage, 0);
    let [name, start_oid, start_name] = args.as_slice() else { usage_with_options(&usage, &options) };

    let o = CreateBranch {
        force: force.get() != 0,
        clobber_head_ok: false,
        reflog: reflog.get(),
        quiet: quiet.get() != 0,
        track: track.get(),
        dry_run: dry_run.get(),
    };
    if !o.quiet && !o.dry_run {
        printf!("{}\n", tr!("creating branch '{}'", b(name)));
    }
    create_branches_recursively(repo, name, start_oid, Some(start_name), &o);
    0
}

pub fn cmd_submodule_helper(mut args: Args, prefix: Prefix, repo: Option<&'static Repository>) -> i32 {
    type SubcommandFn = fn(Args, Prefix, &'static Repository) -> i32;
    let func: Cell<Option<SubcommandFn>> = Cell::new(None);
    let options = [
        opt_subcommand("migrate-gitdir-configs", &func, module_migrate as SubcommandFn),
        opt_subcommand("gitdir", &func, module_gitdir),
        opt_subcommand("clone", &func, module_clone),
        opt_subcommand("add", &func, add::module_add),
        opt_subcommand("update", &func, update::module_update),
        opt_subcommand("foreach", &func, module_foreach),
        opt_subcommand("init", &func, module_init),
        opt_subcommand("status", &func, module_status),
        opt_subcommand("sync", &func, module_sync),
        opt_subcommand("deinit", &func, module_deinit),
        opt_subcommand("summary", &func, module_summary),
        opt_subcommand("push-check", &func, push_check),
        opt_subcommand("absorbgitdirs", &func, absorb_git_dirs),
        opt_subcommand("set-url", &func, module_set_url),
        opt_subcommand("set-branch", &func, module_set_branch),
        opt_subcommand("create-branch", &func, module_create_branch),
        opt_subcommand("get-default-remote", &func, module_get_default_remote),
    ];
    parse_options(&mut args, prefix, &options, &["git submodule--helper <command>"], 0);
    let Some(func) = func.get() else { BUG!("parse_options() requires a subcommand") };
    func(args, prefix, repo.unwrap_or_else(the_repository))
}
