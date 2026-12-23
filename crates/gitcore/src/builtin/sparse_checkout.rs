//! `git sparse-checkout`. Ported from builtin/sparse-checkout.c, which carries
//! no notice of its own.

use crate::abspath::is_directory;
use crate::config::{repo_config, repo_config_set_worktree_gently};
use crate::ctype::is_glob_special;
use crate::dir::*;
use crate::environment::git_default_config;
use crate::lockfile::{LOCK_DIE_ON_ERROR, LockFile};
use crate::object::s_issparsedir;
use crate::object_name::repo_get_oid;
use crate::pager::isatty;
use crate::parse_options::*;
use crate::parse_options_cb::{opt_dry_run, opt_force, opt_verbose};
use crate::path::{normalize_path, repo_file_exists, safe_create_leading_directories};
use crate::pathspec::{PATHSPEC_GLOB, parse_pathspec};
use crate::quote::{quote_c_style, unquote_c_style, write_name_quoted};
use crate::read_cache::{COMMIT_LOCK, SparseIndexMode};
use crate::repository::{Repository, the_repository};
use crate::setup::{prefix_path, setup_work_tree};
use crate::sparse_index::{GIVE_ADVICE_ON_EXPANSION, SPARSE_INDEX_MEMORY_ONLY, set_sparse_index_config};
use crate::stdio::{Stream, stdin, stdout};
use crate::strbuf;
use crate::unpack_trees::{
    UnpackTreesOptions, UpdateSparsityResult, clear_unpack_trees_porcelain, setup_unpack_trees_porcelain,
    update_sparsity,
};
use crate::usage::b;
use crate::worktree::init_worktree_config;
use crate::wrapper::{xfopen_read, xfopen_write};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

type Args = Vec<Vec<u8>>;
type Prefix = Option<&'static [u8]>;
type Repo = &'static Repository;

const USAGE: &[&str] =
    &["git sparse-checkout (init | list | set | add | reapply | disable | check-rules | clean) [<options>]"];

fn write_patterns_to_file(fp: &mut Stream, pl: &PatternList) {
    for p in &pl.patterns {
        if p.flags & PATTERN_FLAG_NEGATIVE != 0 {
            fp.write(b"!");
        }
        fp.write(&p.pattern);
        if p.flags & PATTERN_FLAG_MUSTBEDIR != 0 {
            fp.write(b"/");
        }
        fp.write(b"\n");
    }
}

fn sort_u(mut list: Vec<&[u8]>) -> Vec<&[u8]> {
    list.sort_unstable();
    list.dedup();
    list
}

const LIST_USAGE: &[&str] = &["git sparse-checkout list"];

fn list(mut args: Args, prefix: Prefix, _repo: Repo) -> i32 {
    let cfg = the_repository().cfg();
    setup_work_tree(the_repository());
    if !cfg.apply_sparse_checkout.get() {
        die!("this worktree is not sparse");
    }
    parse_options(&mut args, prefix, &[], LIST_USAGE, 0);

    let Some(pl) = get_sparse_checkout_patterns() else {
        warning!("this worktree is not sparse (sparse-checkout file may not exist)");
        return 0;
    };

    if pl.use_cone_patterns {
        // The patterns start with "/", skip it
        for dir in sort_u(pl.recursive_hashmap.iter().map(|p| &p[1..]).collect()) {
            let mut line = Vec::new();
            quote_c_style(dir, &mut line, 0);
            printf!("{}\n", b(&line));
        }
    } else {
        write_patterns_to_file(&mut stdout(), &pl);
    }
    0
}

fn clean_tracked_sparse_directories(r: Repo) {
    // If we are not using cone mode patterns, then we cannot
    // delete directories outside of the sparse cone.
    let index = r.index();
    let Some(worktree) = r.worktree.get() else { return };
    if !sparse_checkout_patterns(&index).is_some_and(|pl| pl.use_cone_patterns) {
        return;
    }

    // Use the sparse index as a data structure to assist finding
    // directories that are safe to delete. This conversion to a
    // sparse index will not delete directories that contain
    // conflicted entries or submodules.
    let was_full = index.sparse_index.get() == SparseIndexMode::Expanded;
    if was_full {
        index.convert_to_sparse(SPARSE_INDEX_MEMORY_ONLY);
        // If something, such as a merge conflict or other concern,
        // prevents us from converting to a sparse index, then there
        // are no sparse directories, and nothing is deleted.
    }

    let mut path = worktree.to_vec();
    strbuf::complete(&mut path, b'/');
    let pathlen = path.len();

    // Collect directories that have gone out of scope but also
    // exist on disk, so there is some work to be done. We need to
    // store the entries in a list before exploring, since that might
    // expand the sparse-index again.
    let entries = (0..index.nr()).map(|i| index.ce(i));
    let sparse_dirs: Vec<_> = entries.filter(|ce| s_issparsedir(ce.mode()) && repo_file_exists(r, ce.name())).collect();

    for ce in &sparse_dirs {
        path.truncate(pathlen);
        path.extend_from_slice(ce.name());

        let mut dir = DirStruct::new(DIR_SHOW_IGNORED_TOO);
        dir.setup_standard_excludes();
        let p = parse_pathspec(PATHSPEC_GLOB, 0, None, std::slice::from_ref(&path));
        fill_directory(&mut dir, &index, &p);

        if !dir.entries.is_empty() {
            warning!("directory '{}' contains untracked files, but is not in the sparse-checkout cone", b(ce.name()));
        } else if remove_dir_recursively(&path, 0) != 0 {
            // Removal is "best effort". If something blocks
            // the deletion, then continue with a warning.
            warning!("failed to remove directory '{}'", b(ce.name()));
        }
    }

    if was_full {
        index.ensure_full_index();
    }
}

fn update_working_directory(r: Repo, pl: Option<Rc<PatternList>>) -> UpdateSparsityResult {
    let index = r.index();
    // If no branch has been checked out, there are no updates to make.
    if index.is_unborn() {
        return UpdateSparsityResult::Success;
    }

    let old_pl = index.sparse_checkout_patterns.replace(pl.clone());

    let mut o = UnpackTreesOptions::new(index.clone());
    o.verbose_update = isatty(2);
    o.update = true;
    o.dst_index = Some(index.clone());

    setup_work_tree(the_repository());

    let mut lock_file = LockFile::new();
    r.hold_locked_index(&mut lock_file, LOCK_DIE_ON_ERROR);

    setup_unpack_trees_porcelain(&mut o, "sparse-checkout");
    let mut result = update_sparsity(&o, pl);
    clear_unpack_trees_porcelain(&mut o);

    if result == UpdateSparsityResult::Warnings {
        // We don't do any special handling of warnings from untracked
        // files in the way or dirty entries that can't be removed.
        result = UpdateSparsityResult::Success;
    }
    if result == UpdateSparsityResult::Success {
        // Upstream goes on as well, but silently.
        if !index.write_locked(&mut lock_file, COMMIT_LOCK) {
            error!("unable to write new index file");
        }
    } else {
        lock_file.rollback();
    }

    clean_tracked_sparse_directories(r);

    index.sparse_checkout_patterns.replace(old_pl);
    result
}

fn escaped_pattern(pattern: &[u8]) -> Vec<u8> {
    let mut escaped = Vec::with_capacity(pattern.len());
    for &c in pattern {
        if is_glob_special(c) {
            escaped.push(b'\\');
        }
        escaped.push(c);
    }
    escaped
}

fn write_cone_to_file(fp: &mut Stream, pl: &PatternList) {
    let parents = pl.parent_hashmap.iter();
    let parents = parents.filter(|p| !pl.recursive_hashmap.contains(p) && !pl.recursive_hashmap.contains_parent(p));

    fp.write(b"/*\n!/*/\n");
    for pattern in sort_u(parents.collect()) {
        let pattern = escaped_pattern(pattern);
        if !pattern.is_empty() {
            fp.printf(format_args!("{0}/\n!{0}/*/\n", b(&pattern)));
        }
    }

    let recursive = pl.recursive_hashmap.iter().filter(|p| !pl.recursive_hashmap.contains_parent(p));
    for pattern in sort_u(recursive.collect()) {
        fp.printf(format_args!("{}/\n", b(&escaped_pattern(pattern))));
    }
}

fn write_patterns_and_update(repo: Repo, pl: PatternList) -> i32 {
    let pl = Rc::new(pl);
    let sparse_filename = get_sparse_checkout_filename();

    if safe_create_leading_directories(Some(repo), &sparse_filename).is_err() {
        die!("failed to create directory for sparse-checkout file");
    }

    let mut lk = LockFile::new();
    lk.hold(repo, &sparse_filename, LOCK_DIE_ON_ERROR);

    let result = update_working_directory(repo, Some(pl.clone()));
    if result != UpdateSparsityResult::Success {
        lk.rollback();
        update_working_directory(repo, None);
        return result as i32;
    }

    let fp = lk.fdopen();
    if the_repository().cfg().core_sparse_checkout_cone.get() {
        write_cone_to_file(fp, &pl);
    } else {
        write_patterns_to_file(fp, &pl);
    }

    if !lk.commit() {
        die_errno!("unable to write {}", b(&sparse_filename));
    }
    0
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SparseCheckoutMode {
    Off,
    All,
    Cone,
}

fn set_config(repo: Repo, mode: SparseCheckoutMode) -> i32 {
    // Update to use worktree config, if not already.
    if init_worktree_config(repo) != 0 {
        error!("failed to initialize worktree config");
        return 1;
    }

    let set = |key: &str, value| {
        let value: &[u8] = if value { b"true" } else { b"false" };
        repo_config_set_worktree_gently(repo, key.as_bytes(), Some(value)) != 0
    };
    if set("core.sparseCheckout", mode != SparseCheckoutMode::Off)
        || set("core.sparseCheckoutCone", mode == SparseCheckoutMode::Cone)
    {
        return 1;
    }

    if mode == SparseCheckoutMode::Off {
        return set_sparse_index_config(repo, false);
    }
    0
}

fn update_cone_mode(cone_mode: &Cell<i32>) -> SparseCheckoutMode {
    let cfg = the_repository().cfg();
    // If not specified, use previous definition of cone mode
    if cone_mode.get() == -1 && cfg.apply_sparse_checkout.get() {
        cone_mode.set(cfg.core_sparse_checkout_cone.get().into());
    }

    // Set cone/non-cone mode appropriately
    cfg.apply_sparse_checkout.set(true);
    let cone = cone_mode.get() != 0;
    cfg.core_sparse_checkout_cone.set(cone);
    if cone { SparseCheckoutMode::Cone } else { SparseCheckoutMode::All }
}

/// The options that several subcommands have; -1 if not given.
struct Modes {
    cone_mode: Cell<i32>,
    sparse_index: Cell<i32>,
}

impl Modes {
    fn new() -> Modes {
        Modes { cone_mode: Cell::new(-1), sparse_index: Cell::new(-1) }
    }

    fn options(&self) -> [Opt<'_>; 2] {
        [
            opt_bool(0, "cone", &self.cone_mode, "initialize the sparse-checkout in cone mode"),
            opt_bool(0, "sparse-index", &self.sparse_index, "toggle the use of a sparse index"),
        ]
    }

    /// `update_modes()`
    fn update(&self, repo: Repo) -> i32 {
        // Determine if we need to record the mode; ensure sparse checkout on
        let record_mode = self.cone_mode.get() != -1 || !the_repository().cfg().apply_sparse_checkout.get();

        let mode = update_cone_mode(&self.cone_mode);
        if record_mode && set_config(repo, mode) != 0 {
            return 1;
        }

        // Set sparse-index/non-sparse-index mode if specified
        if self.sparse_index.get() >= 0 {
            let enable = self.sparse_index.get() != 0;
            if set_sparse_index_config(repo, enable) < 0 {
                die!("failed to modify sparse-index config");
            }

            // force an index rewrite
            repo.read_index();
            repo.index().updated_workdir.set(true);

            if !enable {
                repo.index().ensure_full_index();
            }
        }
        0
    }
}

const INIT_USAGE: &[&str] = &["git sparse-checkout init [--cone] [--[no-]sparse-index]"];

fn init(mut args: Args, prefix: Prefix, repo: Repo) -> i32 {
    setup_work_tree(the_repository());
    repo.read_index();

    let modes = Modes::new();
    parse_options(&mut args, prefix, &modes.options(), INIT_USAGE, 0);

    if modes.update(repo) != 0 {
        return 1;
    }

    let sparse_filename = get_sparse_checkout_filename();
    let mut pl = PatternList::default();

    // If we already have a sparse-checkout file, use it.
    if pl.add_from_file(&sparse_filename, b"", None, 0) {
        return update_working_directory(repo, None) as i32;
    }

    if repo_get_oid(repo, b"HEAD").is_none() {
        // assume we are in a fresh repo, but update the sparse-checkout file
        if safe_create_leading_directories(Some(repo), &sparse_filename).is_err() {
            die!("unable to create leading directories of {}", b(&sparse_filename));
        }
        let mut fp = xfopen_write(&sparse_filename, false);
        fp.write(b"/*\n!/*/\n");
        fp.close();
        return 0;
    }

    pl.add_pattern(b"/*", &b"".as_slice().into(), 0);
    pl.add_pattern(b"!/*/", &b"".as_slice().into(), 0);
    pl.use_cone_patterns = modes.cone_mode.get() != 0;

    write_patterns_and_update(repo, pl)
}

fn insert_recursive_pattern(pl: &mut PatternList, path: Vec<u8>) {
    let mut parents = &path[..];
    while let Some(slash @ 1..) = parents.iter().rposition(|&c| c == b'/') {
        parents = &parents[..slash];
        if !pl.parent_hashmap.contains(parents) {
            pl.parent_hashmap.add(parents.to_vec());
        }
    }
    pl.recursive_hashmap.add(path);
}

fn strbuf_to_cone_pattern(line: &[u8], pl: &mut PatternList) {
    let mut line = line.to_vec();
    strbuf::trim(&mut line);
    strbuf::trim_trailing_dir_sep(&mut line);

    let Some(mut path) = normalize_path(&line) else { die!("could not normalize path {}", b(&line)) };
    if path.is_empty() {
        return;
    }
    if path[0] != b'/' {
        path.insert(0, b'/');
    }
    insert_recursive_pattern(pl, path);
}

/// A line that is quoted if it starts with a double quote.
fn unquote_line(line: &[u8]) -> Vec<u8> {
    if line.first() != Some(&b'"') {
        return line.to_vec();
    }
    match unquote_c_style(line) {
        Some((unquoted, [])) => strbuf::until_nul(&unquoted).to_vec(),
        _ => die!("unable to unquote C-style string '{}'", b(line)),
    }
}

/// Uses the lines of the file, if given, and otherwise `args`.
fn add_patterns_from_input(pl: &mut PatternList, args: &[Vec<u8>], file: Option<&mut Stream>) {
    let cone = the_repository().cfg().core_sparse_checkout_cone.get();
    if cone {
        pl.recursive_hashmap = ConeSet::default();
        pl.parent_hashmap = ConeSet::default();
        pl.use_cone_patterns = true;
    }
    let mut add = |pattern: &[u8], quoted: bool| {
        if !cone {
            pl.add_pattern(strbuf::until_nul(pattern), &b"".as_slice().into(), 0);
        } else if quoted {
            strbuf_to_cone_pattern(&unquote_line(pattern), pl);
        } else {
            strbuf_to_cone_pattern(pattern, pl);
        }
    };
    match file {
        Some(file) => {
            let mut line = Vec::new();
            while strbuf::getline(&mut line, file) {
                add(&line, true);
            }
        }
        None => args.iter().for_each(|arg| add(arg, false)),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModifyType {
    Replace,
    Add,
}

fn add_patterns_cone_mode(args: &[Vec<u8>], pl: &mut PatternList, use_stdin: bool) {
    add_patterns_from_input(pl, args, use_stdin.then(stdin).as_deref_mut());

    let Some(existing) = get_sparse_checkout_patterns() else {
        die!("unable to load existing sparse-checkout patterns");
    };
    if !existing.use_cone_patterns {
        die!("existing sparse-checkout patterns do not use cone mode");
    }

    for pattern in existing.recursive_hashmap.iter() {
        if !pl.recursive_hashmap.contains_parent(pattern) || !pl.parent_hashmap.contains_parent(pattern) {
            insert_recursive_pattern(pl, pattern.to_vec());
        }
    }
}

fn add_patterns_literal(args: &[Vec<u8>], pl: &mut PatternList, use_stdin: bool) {
    if !pl.add_from_file(&get_sparse_checkout_filename(), b"", None, 0) {
        die!("unable to load existing sparse-checkout patterns");
    }
    add_patterns_from_input(pl, args, use_stdin.then(stdin).as_deref_mut());
}

fn modify_pattern_list(repo: Repo, args: &[Vec<u8>], use_stdin: bool, m: ModifyType) -> i32 {
    let cfg = the_repository().cfg();
    let mut pl = PatternList::default();
    match m {
        ModifyType::Add if cfg.core_sparse_checkout_cone.get() => add_patterns_cone_mode(args, &mut pl, use_stdin),
        ModifyType::Add => add_patterns_literal(args, &mut pl, use_stdin),
        ModifyType::Replace => add_patterns_from_input(&mut pl, args, use_stdin.then(stdin).as_deref_mut()),
    }

    let changed_config = !cfg.apply_sparse_checkout.get();
    if changed_config {
        set_config(repo, SparseCheckoutMode::All);
        cfg.apply_sparse_checkout.set(true);
    }

    let result = write_patterns_and_update(repo, pl);
    if result != 0 && changed_config {
        set_config(repo, SparseCheckoutMode::Off);
    }
    result
}

fn sanitize_paths(repo: Repo, args: &mut [Vec<u8>], prefix: Prefix, skip_checks: bool) {
    if args.is_empty() {
        return;
    }
    let cone = the_repository().cfg().core_sparse_checkout_cone.get();
    let in_subdirectory = prefix.is_some_and(|p| !p.is_empty());

    if in_subdirectory && cone {
        // The args are not pathspecs, so unfortunately we
        // cannot imitate how cmd_add() uses parse_pathspec().
        for arg in &mut *args {
            *arg = prefix_path(the_repository(), prefix, arg);
        }
    }

    if skip_checks {
        return;
    }

    if in_subdirectory && !cone {
        die!("please run from the toplevel directory in non-cone mode");
    }

    if cone {
        for arg in &*args {
            if arg.starts_with(b"/") {
                die!("specify directories rather than patterns (no leading slash)");
            }
            if arg.starts_with(b"!") {
                die!(
                    "specify directories rather than patterns.  If your directory starts with a '!', pass --skip-checks"
                );
            }
            if arg.iter().any(|c| b"*?[]".contains(c)) {
                die!(
                    "specify directories rather than patterns.  If your directory really has any of '*?[]\\' in it, pass --skip-checks"
                );
            }
        }
    }

    let index = repo.index();
    for arg in &*args {
        let Ok(pos) = index.name_pos(arg) else { continue };
        if s_issparsedir(index.ce(pos).mode()) {
            continue;
        }

        if cone {
            die!("'{}' is not a directory; to treat it as a directory anyway, rerun with --skip-checks", b(arg));
        }
        warning!(
            "pass a leading slash before paths such as '{}' if you want a single file (see NON-CONE PROBLEMS in the git-sparse-checkout manual).",
            b(arg)
        );
    }
}

const SKIP_CHECKS_HELP: &str = "skip some sanity checks on the given paths that might give false positives";
const ADD_USAGE: &[&str] = &["git sparse-checkout add [--skip-checks] (--stdin | <patterns>)"];

fn add(mut args: Args, prefix: Prefix, repo: Repo) -> i32 {
    let [skip_checks, use_stdin] = [const { Cell::new(false) }; 2];
    let options = [
        opt_bool(0, "skip-checks", &skip_checks, SKIP_CHECKS_HELP).flags(PARSE_OPT_NOARG | PARSE_OPT_NONEG),
        opt_bool(0, "stdin", &use_stdin, "read patterns from standard in"),
    ];

    setup_work_tree(the_repository());
    if !the_repository().cfg().apply_sparse_checkout.get() {
        die!("no sparse-checkout to add to");
    }

    repo.read_index();

    parse_options(&mut args, prefix, &options, ADD_USAGE, 0);
    sanitize_paths(repo, &mut args, prefix, skip_checks.get());

    modify_pattern_list(repo, &args, use_stdin.get(), ModifyType::Add)
}

const SET_USAGE: &[&str] =
    &["git sparse-checkout set [--[no-]cone] [--[no-]sparse-index] [--skip-checks] (--stdin | <patterns>)"];

fn set(mut args: Args, prefix: Prefix, repo: Repo) -> i32 {
    let modes = Modes::new();
    let [skip_checks, use_stdin] = [const { Cell::new(false) }; 2];
    let [cone, sparse_index] = modes.options();
    let options = [
        cone,
        sparse_index,
        opt_bool(0, "skip-checks", &skip_checks, SKIP_CHECKS_HELP).flags(PARSE_OPT_NOARG | PARSE_OPT_NONEG),
        opt_bool(0, "stdin", &use_stdin, "read patterns from standard in").flags(PARSE_OPT_NOARG | PARSE_OPT_NONEG),
    ];

    setup_work_tree(the_repository());
    repo.read_index();

    parse_options(&mut args, prefix, &options, SET_USAGE, 0);

    if modes.update(repo) != 0 {
        return 1;
    }

    // Cone mode automatically specifies the toplevel directory.  For
    // non-cone mode, if nothing is specified, manually select just the
    // top-level directory (much as 'init' would do).
    if !the_repository().cfg().core_sparse_checkout_cone.get() && !use_stdin.get() && args.is_empty() {
        args = vec![b"/*".to_vec(), b"!/*/".to_vec()];
    } else {
        sanitize_paths(repo, &mut args, prefix, skip_checks.get());
    }

    modify_pattern_list(repo, &args, use_stdin.get(), ModifyType::Replace)
}

const REAPPLY_USAGE: &[&str] = &["git sparse-checkout reapply [--[no-]cone] [--[no-]sparse-index]"];

fn reapply(mut args: Args, prefix: Prefix, repo: Repo) -> i32 {
    setup_work_tree(the_repository());
    if !the_repository().cfg().apply_sparse_checkout.get() {
        die!("must be in a sparse-checkout to reapply sparsity patterns");
    }

    let modes = Modes::new();
    parse_options(&mut args, prefix, &modes.options(), REAPPLY_USAGE, 0);

    repo.read_index();

    if modes.update(repo) != 0 {
        return 1;
    }

    update_working_directory(repo, None) as i32
}

const CLEAN_USAGE: &[&str] = &["git sparse-checkout clean [-n|--dry-run]"];

fn clean(mut args: Args, prefix: Prefix, repo: Repo) -> i32 {
    let [force, dry_run, verbose] = [const { Cell::new(0) }; 3];
    let options = [
        opt_dry_run(&dry_run, "dry run"),
        opt_force(&force, "force", PARSE_OPT_NOCOMPLETE),
        opt_verbose(&verbose, "report each affected file, not just directories"),
    ];

    setup_work_tree(the_repository());
    let cfg = the_repository().cfg();
    if !cfg.apply_sparse_checkout.get() {
        die!("must be in a sparse-checkout to clean directories");
    }
    if !cfg.core_sparse_checkout_cone.get() {
        die!("must be in a cone-mode sparse-checkout to clean directories");
    }

    parse_options(&mut args, prefix, &options, CLEAN_USAGE, 0);

    let require_force = repo.config_get_bool("clean.requireforce").unwrap_or(true);
    let dry_run = dry_run.get() != 0;
    if require_force && force.get() == 0 && !dry_run {
        die!("for safety, refusing to clean without one of --force or --dry-run");
    }

    let report = |path: &[u8]| printf!("{} {}\n", if dry_run { "Would remove" } else { "Removing" }, b(path));

    repo.read_index();
    let index = repo.index();
    index.convert_to_sparse(SPARSE_INDEX_MEMORY_ONLY);
    if index.sparse_index.get() == SparseIndexMode::Expanded {
        die!("failed to convert index to a sparse index; resolve merge conflicts and try again");
    }

    let mut full_path = [repo.worktree.get().unwrap_or_default(), b"/"].concat();
    let worktree_len = full_path.len();

    for ce in (0..index.nr()).map(|i| index.ce(i)).filter(|ce| s_issparsedir(ce.mode())) {
        full_path.truncate(worktree_len);
        full_path.extend_from_slice(ce.name());

        if !is_directory(&full_path) {
            continue;
        }

        if verbose.get() != 0 {
            for_each_file_in_dir(&mut ce.name().to_vec(), &mut |path| {
                report(path);
                0
            });
        } else {
            report(ce.name());
        }

        if !dry_run && remove_dir_recursively(&full_path, 0) != 0 {
            warning_errno!("failed to remove '{}'", b(ce.name()));
        }
    }
    0
}

const DISABLE_USAGE: &[&str] = &["git sparse-checkout disable"];

fn disable(mut args: Args, prefix: Prefix, repo: Repo) -> i32 {
    // We do not exit early if sparse checkout is not enabled; due to the
    // ability for users to manually muck things up between
    //   direct editing of .git/info/sparse-checkout
    //   running read-tree -m u HEAD or update-index --skip-worktree
    //   direct toggling of config options
    // users might end up with an index with SKIP_WORKTREE bit set on
    // some files and not know how to undo it.  So, here we just
    // forcibly return to a dense checkout regardless of initial state.
    setup_work_tree(the_repository());
    parse_options(&mut args, prefix, &[], DISABLE_USAGE, 0);

    // Disable the advice message for expanding a sparse index, as we
    // are expecting to do that when disabling sparse-checkout.
    GIVE_ADVICE_ON_EXPANSION.set(false);
    repo.read_index();

    let mut pl = PatternList::default();
    the_repository().cfg().apply_sparse_checkout.set(true);
    pl.add_pattern(b"/*", &b"".as_slice().into(), 0);

    repo.settings_mut().sparse_index = false;

    if update_working_directory(repo, Some(Rc::new(pl))) != UpdateSparsityResult::Success {
        die!("error while refreshing working directory");
    }

    set_config(repo, SparseCheckoutMode::Off)
}

const CHECK_RULES_USAGE: &[&str] =
    &["git sparse-checkout check-rules [-z] [--skip-checks][--[no-]cone] [--rules-file <file>]"];

fn check_rules(mut args: Args, prefix: Prefix, repo: Repo) -> i32 {
    let null_termination = Cell::new(false);
    let cone_mode = Cell::new(-1);
    let rules_file = RefCell::<OptString>::new(None);
    let options = [
        opt_bool(b'z', "", &null_termination, "terminate input and output files by a NUL character"),
        opt_bool(0, "cone", &cone_mode, "when used with --rules-file interpret patterns as cone mode patterns"),
        opt_filename(0, "rules-file", &rules_file, "use patterns in <file> instead of the current ones."),
    ];
    parse_options(&mut args, prefix, &options, CHECK_RULES_USAGE, 0);
    let rules_file = rules_file.borrow();

    if rules_file.is_some() && cone_mode.get() < 0 {
        cone_mode.set(1);
    }

    update_cone_mode(&cone_mode);
    let pl = if let Some(rules_file) = &*rules_file {
        let use_cone_patterns = the_repository().cfg().core_sparse_checkout_cone.get();
        let mut pl = PatternList { use_cone_patterns, ..PatternList::default() };
        add_patterns_from_input(&mut pl, &args, Some(&mut xfopen_read(rules_file)));
        pl
    } else {
        get_sparse_checkout_patterns().unwrap_or_else(|| die!("unable to load existing sparse-checkout patterns"))
    };

    let index = repo.index();
    index.sparse_checkout_patterns.replace(Some(Rc::new(pl)));
    let null_terminated = null_termination.get();
    let mut line = Vec::new();
    loop {
        let found = match null_terminated {
            true => strbuf::getdelim(&mut line, &mut stdin(), 0),
            false => strbuf::getline(&mut line, &mut stdin()),
        };
        if !found {
            return 0;
        }
        let path = if null_terminated { line.clone() } else { unquote_line(&line) };
        let path = strbuf::until_nul(&path);
        if path_in_sparse_checkout(path, &index) {
            write_name_quoted(path, &mut stdout(), if null_terminated { 0 } else { b'\n' });
        }
    }
}

pub fn cmd_sparse_checkout(mut args: Args, prefix: Prefix, repo: Option<&'static Repository>) -> i32 {
    type SubcommandFn = fn(Args, Prefix, Repo) -> i32;
    let func: Cell<Option<SubcommandFn>> = Cell::new(None);
    let options = [
        opt_subcommand("list", &func, list as SubcommandFn),
        opt_subcommand("init", &func, init),
        opt_subcommand("set", &func, set),
        opt_subcommand("add", &func, add),
        opt_subcommand("reapply", &func, reapply),
        opt_subcommand("clean", &func, clean),
        opt_subcommand("disable", &func, disable),
        opt_subcommand("check-rules", &func, check_rules),
    ];
    parse_options(&mut args, prefix, &options, USAGE, 0);

    repo_config(Some(the_repository()), &mut git_default_config);

    let repo = repo.unwrap_or_else(the_repository);
    repo.settings_mut().command_requires_full_index = false;

    let Some(func) = func.get() else { BUG!("parse_options() requires a subcommand") };
    func(args, prefix, repo)
}
