//! `git mv`. Ported from builtin/mv.c, which carries the notice "Copyright (C)
//! 2006 Johannes Schindelin".

use crate::abspath::{is_dir_sep, is_directory};
use crate::advice::{advise_on_moving_dirty_path, advise_on_updating_sparse_paths};
use crate::config::repo_config;
use crate::dir::{
    connect_work_tree_and_git_dir, path_in_cone_mode_sparse_checkout, path_in_sparse_checkout, remove_dir_recursively,
};
use crate::entry::{Checkout, checkout_entry};
use crate::environment::git_default_config;
use crate::gettext::Translated;
use crate::lockfile::{LOCK_DIE_ON_ERROR, LockFile};
use crate::object::s_isgitlink;
use crate::parse_options::*;
use crate::parse_options_cb::{opt_dry_run, opt_force, opt_verbose};
use crate::path::safe_create_leading_directories;
use crate::read_cache::{CE_SKIP_WORKTREE, COMMIT_LOCK, IndexState, SKIP_IF_UNCHANGED};
use crate::repository::{Repository, the_repository};
use crate::setup::{prefix_path, read_gitfile};
use crate::submodule::{is_staging_gitmodules_ok, stage_updated_gitmodules, update_path_in_gitmodules};
use crate::symlinks::has_symlink_leading_path;
use crate::usage::{b, errno};
use crate::wrapper::{lstat, rename, s_isdir, s_islnk, s_isreg, unlink_or_warn};
use std::cell::Cell;
use std::collections::HashSet;

const USAGE: &[&str] = &[
    "git mv [-v] [-f] [-n] [-k] <source> <destination>",
    "git mv [-v] [-f] [-n] [-k] <source>... <destination-directory>",
];

// `enum update_mode`
const WORKING_DIRECTORY: u32 = 1 << 1;
const INDEX: u32 = 1 << 2;
const SPARSE: u32 = 1 << 3;
const SKIP_WORKTREE_DIR: u32 = 1 << 4;
/// A file gets moved implicitly via a move of one of its parent
/// directories. This flag causes us to skip the check that we don't try
/// to move a file and any of its parent directories at the same point
/// in time.
const MOVE_VIA_PARENT_DIR: u32 = 1 << 5;

fn needs_worktree_rename(mode: u32, dst_mode: u32) -> bool {
    mode & (INDEX | SPARSE | SKIP_WORKTREE_DIR) == 0 && dst_mode & (SKIP_WORKTREE_DIR | SPARSE) == 0
}

const DUP_BASENAME: u32 = 1;
const KEEP_TRAILING_SLASH: u32 = 2;

fn internal_prefix_pathspec(
    repo: &'static Repository,
    prefix: Option<&[u8]>,
    pathspec: &[Vec<u8>],
    flags: u32,
) -> Vec<Vec<u8>> {
    let prefixed = |path: &Vec<u8>| {
        let mut path = &path[..];
        while flags & KEEP_TRAILING_SLASH == 0
            && let [head @ .., c] = path
            && is_dir_sep(*c)
        {
            path = head;
        }
        if flags & DUP_BASENAME != 0 {
            path = match path.rsplit(|&c| is_dir_sep(c)).next() {
                None | Some(b"") => b".",
                Some(base) => base,
            };
        }
        prefix_path(repo, prefix, path)
    };
    pathspec.iter().map(prefixed).collect()
}

fn add_slash(path: &[u8]) -> Vec<u8> {
    let mut path = path.to_vec();
    if path.last().is_some_and(|&c| c != b'/') {
        path.push(b'/');
    }
    path
}

#[derive(Clone)]
enum Gitfile {
    /// `SUBMODULE_WITH_GITDIR`
    WithGitdir,
    Path(Vec<u8>),
}

fn submodule_gitfile_path(index: &IndexState, src: &[u8], first: usize) -> Gitfile {
    if !s_isgitlink(index.ce(first).mode()) {
        die!("Directory {} is in index and no submodule?", b(src));
    }
    if !is_staging_gitmodules_ok(index) {
        die!("Please stage your changes to .gitmodules or stash them to proceed");
    }
    read_gitfile(&[src, b"/.git"].concat()).map_or(Gitfile::WithGitdir, Gitfile::Path)
}

fn index_range_of_same_dir(index: &IndexState, src: &[u8]) -> std::ops::Range<usize> {
    let mut src_w_slash = add_slash(src);
    if src_w_slash.len() == src.len() {
        // C compares one byte more than the length of the source, which is NUL if
        // no slash was added. So nothing is below a source that ends with one.
        src_w_slash.push(0);
    }
    let Err(first) = index.name_pos(&src_w_slash) else { die!("{} is in index", b(&src_w_slash)) };
    let last = (first..index.nr()).find(|&i| !index.ce(i).name().starts_with(&src_w_slash));
    first..last.unwrap_or_else(|| index.nr())
}

/// Given the path of a directory that does not exist on-disk, check whether the
/// directory contains any entries in the index with the SKIP_WORKTREE flag
/// enabled.
fn empty_dir_has_sparse_contents(index: &IndexState, name: &[u8]) -> bool {
    let with_slash = add_slash(name);
    let Err(pos) = index.name_pos(&with_slash) else { return false };
    index.get(pos).is_some_and(|ce| ce.name().starts_with(&with_slash) && ce.skip_worktree())
}

fn remove_empty_src_dirs(index: &IndexState, src_dir: &[Vec<u8>]) {
    for dir in src_dir {
        // if entries under dir are all moved away,
        // recursively remove dir to cleanup
        if index_range_of_same_dir(index, dir).is_empty() {
            remove_dir_recursively(dir, 0);
        }
    }
}

struct Move {
    src: Vec<u8>,
    dst: Vec<u8>,
    mode: u32,
    submodule_gitfile: Option<Gitfile>,
}

/// What to do with a source after checking it.
enum Check {
    Ok,
    Bad(Translated),
    /// Only matches paths outside of the sparse-checkout.
    Remove,
}

struct Mv {
    repo: &'static Repository,
    force: bool,
    verbose: bool,
    ignore_sparse: bool,
    dst_mode: u32,
    moves: Vec<Move>,
    src_dir: Vec<Vec<u8>>,
    src_for_dst: HashSet<Vec<u8>>,
    moved_dirs: HashSet<Vec<u8>>,
    only_match_skip_worktree: Vec<Vec<u8>>,
    /// The mode of the last file that was there: for sources that are missing
    /// directories, upstream looks at what lstat() left behind.
    st_mode: libc::mode_t,
}

impl Mv {
    /// The key of `moved_dirs`; `fspathhash()`.
    fn key(&self, path: &[u8]) -> Vec<u8> {
        if self.repo.ignore_case() { path.to_ascii_lowercase() } else { path.to_vec() }
    }

    fn check(&mut self, i: usize) -> Check {
        let index = self.repo.index();
        let (src, dst) = (self.moves[i].src.clone(), self.moves[i].dst.clone());
        if let Some(st) = lstat(&src) {
            self.st_mode = st.st_mode;
            if dst.strip_prefix(&src[..]).is_some_and(|rest| matches!(rest, [] | [b'/', ..])) {
                return Check::Bad(tr!("can not move directory into itself"));
            }
            if s_isdir(self.st_mode) && lstat(&dst).is_some() {
                return Check::Bad(tr!("destination already exists"));
            }
        } else {
            let Ok(pos) = index.name_pos(&src) else {
                if !path_in_sparse_checkout(&add_slash(&src), &index) && empty_dir_has_sparse_contents(&index, &src) {
                    self.moves[i].mode |= SKIP_WORKTREE_DIR;
                    return self.check_entry(i, &index, &src, &dst);
                }
                // only error if existence is expected.
                return if self.moves[i].mode & SPARSE != 0 { Check::Ok } else { Check::Bad(tr!("bad source")) };
            };
            if !index.ce(pos).skip_worktree() {
                return Check::Bad(tr!("bad source"));
            }
            if !self.ignore_sparse {
                self.only_match_skip_worktree.push(src);
                return Check::Ok;
            }
            // Check if dst exists in index
            if index.name_pos(&dst).is_ok() && !self.force {
                return Check::Bad(tr!("destination exists"));
            }
            self.moves[i].mode |= SPARSE;
            return Check::Ok;
        }
        self.check_entry(i, &index, &src, &dst)
    }

    /// The part of the checks from `dir_check` on.
    fn check_entry(&mut self, i: usize, index: &IndexState, src: &[u8], dst: &[u8]) -> Check {
        if s_isdir(self.st_mode) {
            if let Ok(first) = index.name_pos(src) {
                self.moves[i].submodule_gitfile = Some(submodule_gitfile_path(index, src, first));
                return Check::Ok;
            }
            let range = index_range_of_same_dir(index, src);
            if range.is_empty() {
                return Check::Bad(tr!("source directory is empty"));
            }
            self.moved_dirs.insert(self.key(src));
            self.moves[i].mode |= WORKING_DIRECTORY;
            self.src_dir.push(src.to_vec());

            let dst_with_slash = add_slash(dst);
            for ce in range.map(|pos| index.ce(pos)) {
                self.moves.push(Move {
                    src: ce.name().to_vec(),
                    dst: prefix_path(self.repo, Some(&dst_with_slash), &ce.name()[src.len() + 1..]),
                    mode: MOVE_VIA_PARENT_DIR | if ce.skip_worktree() { SPARSE } else { INDEX },
                    submodule_gitfile: None,
                });
            }
            return Check::Ok;
        }
        let Some(ce) = index.file_exists(src, false) else { return Check::Bad(tr!("not under version control")) };
        if ce.stage() != 0 {
            return Check::Bad(tr!("conflicted"));
        }
        if let Some(st) = lstat(dst) {
            self.st_mode = st.st_mode;
            if !self.repo.ignore_case() || !src.eq_ignore_ascii_case(dst) {
                if !self.force {
                    return Check::Bad(tr!("destination exists"));
                }
                // only files can overwrite each other:
                // check both source and destination
                if !s_isreg(st.st_mode) && !s_islnk(st.st_mode) {
                    return Check::Bad(tr!("Cannot overwrite"));
                }
                if self.verbose {
                    warning!("overwriting '{}'", b(dst));
                }
                return Check::Ok;
            }
        }
        if self.src_for_dst.contains(dst) {
            return Check::Bad(tr!("multiple sources for the same target"));
        }
        if dst.last().is_some_and(|&c| is_dir_sep(c)) {
            return Check::Bad(tr!("destination directory does not exist"));
        }
        if has_symlink_leading_path(dst) {
            return Check::Bad(tr!("destination is beyond a symbolic link"));
        }

        // If we are going to move SRC to DST on disk, DST's leading
        // directories must already exist.
        if needs_worktree_rename(self.moves[i].mode, self.dst_mode)
            && let Some(slash) = dst.iter().rposition(|&c| c == b'/')
        {
            match lstat(&dst[..slash]) {
                Some(st) if !s_isdir(st.st_mode) => return Check::Bad(tr!("destination is not a directory")),
                Some(_) => {}
                // other errors fall through to rename(),
                // which reports them
                None if matches!(errno(), libc::ENOENT | libc::ENOTDIR) => {
                    return Check::Bad(tr!("destination directory does not exist"));
                }
                None => {}
            }
        }

        if self.ignore_sparse && self.dst_mode & (SKIP_WORKTREE_DIR | SPARSE) != 0 && index.entry_exists(dst) {
            if !self.force {
                return Check::Bad(tr!("destination exists in the index"));
            }
            if self.verbose {
                warning!("overwriting '{}'", b(dst));
            }
        }
        // We check if the paths are in the sparse-checkout
        // definition as a very final check, since that
        // allows us to point the user to the --sparse
        // option as a way to have a successful run.
        if !self.ignore_sparse {
            let outside = [src, dst].into_iter().filter(|path| !path_in_sparse_checkout(path, index));
            let nr = self.only_match_skip_worktree.len();
            self.only_match_skip_worktree.extend(outside.map(<[u8]>::to_vec));
            if self.only_match_skip_worktree.len() != nr {
                return Check::Remove;
            }
        }
        self.src_for_dst.insert(dst.to_vec());
        Check::Ok
    }

    fn check_parents(&self) {
        for Move { src, .. } in self.moves.iter().filter(|m| m.mode & MOVE_VIA_PARENT_DIR == 0) {
            let mut path = &src[..];
            while let Some(slash_pos @ 1..) = path.iter().rposition(|&c| c == b'/') {
                path = &path[..slash_pos];
                if self.moved_dirs.contains(&self.key(path)) {
                    die!("cannot move both '{}' and its parent directory '{}'", b(src), b(path));
                }
            }
        }
    }

    /// Follows the sparse-checkout after the entry was renamed.
    fn update_sparse(&self, m: &Move, dirty: bool, state: &Checkout, dirty_paths: &mut Vec<Vec<u8>>) {
        // NEEDSWORK: we are *not* paying attention to
        // "out-to-out" move (<source> is out-of-cone and
        // <destination> is out-of-cone) at this point. It
        // should be added in a future patch.
        let index = self.repo.index();
        let Ok(dst_pos) = index.name_pos(&m.dst) else { BUG!("could not find destination in index: '{}'", b(&m.dst)) };
        let dst_ce = index.ce(dst_pos);
        let in_sparse_checkout = path_in_sparse_checkout(&m.dst, &index);
        if m.mode & SPARSE != 0 {
            if in_sparse_checkout {
                // from out-of-cone to in-cone
                dst_ce.clear_flags(CE_SKIP_WORKTREE);
                if checkout_entry(&dst_ce, state, None, None) != 0 {
                    die!("cannot checkout {}", b(dst_ce.name()));
                }
            }
        } else if self.dst_mode & (SKIP_WORKTREE_DIR | SPARSE) != 0 && !in_sparse_checkout {
            // from in-cone to out-of-cone
            if !dirty {
                // if src is clean, it will suffice to remove it
                dst_ce.set_flags(CE_SKIP_WORKTREE);
                unlink_or_warn(&m.src);
            } else {
                // if src is dirty, move it to the
                // destination and create leading
                // dirs if necessary
                dirty_paths.push(m.dst.clone());
                let _ = safe_create_leading_directories(Some(self.repo), &m.dst);
                rename(&m.src, &m.dst);
            }
        }
    }
}

pub fn cmd_mv(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let repo = the_repository();
    repo_config(Some(repo), &mut |var, value, kvi| git_default_config(var, value, kvi));

    let [verbose, force] = [const { Cell::new(0) }; 2];
    let [show_only, ignore_errors, ignore_sparse] = [const { Cell::new(false) }; 3];
    let options = [
        opt_verbose(&verbose, "be verbose"),
        opt_dry_run(&show_only, "dry run"),
        opt_force(&force, "force move/rename even if target exists", PARSE_OPT_NOCOMPLETE),
        opt_bool(b'k', "", &ignore_errors, "skip move/rename errors"),
        opt_bool(0, "sparse", &ignore_sparse, "allow updating entries outside of the sparse-checkout cone"),
    ];
    if parse_options(&mut args, prefix, &options, USAGE, 0) < 2 {
        usage_with_options(USAGE, &options);
    }
    let (show_only, ignore_errors) = (show_only.get(), ignore_errors.get());

    let mut lock_file = LockFile::new();
    repo.hold_locked_index(&mut lock_file, LOCK_DIE_ON_ERROR);
    repo.read_index();
    let index = repo.index();

    let Some((dest, argv)) = args.split_last() else { BUG!("no destination") };
    let sources = internal_prefix_pathspec(repo, prefix, argv, 0);

    // Keep trailing slash, needed to let
    // "git mv file no-such-dir/" error out, except in the case
    // "git mv directory no-such-dir/".
    let directory = argv.len() == 1 && is_directory(&argv[0]) && !is_directory(dest);
    let flags = if directory { 0 } else { KEEP_TRAILING_SLASH };
    let dest_paths = internal_prefix_pathspec(repo, prefix, std::slice::from_ref(dest), flags);
    let dest_path = &dest_paths[0];
    let dst_w_slash = add_slash(dest_path);

    let mut dst_mode = 0;
    let dest_st = lstat(dest_path).filter(|_| !dest_path.is_empty());
    let into_dir = || internal_prefix_pathspec(repo, Some(&dst_w_slash), argv, DUP_BASENAME);
    let destinations = if dest_path.is_empty() || dest_st.is_some_and(|st| s_isdir(st.st_mode)) {
        // This includes the special case that "." was normalized to "".
        into_dir()
    } else if !path_in_sparse_checkout(&dst_w_slash, &index) && empty_dir_has_sparse_contents(&index, &dst_w_slash) {
        dst_mode = SKIP_WORKTREE_DIR;
        into_dir()
    } else if argv.len() != 1 {
        die!("destination '{}' is not a directory", b(dest_path));
    } else {
        // <destination> is a file outside of sparse-checkout
        // cone. Insist on cone mode here for backward
        // compatibility. We don't want dst_mode to be assigned
        // for a file when the repo is using no-cone mode (which
        // is deprecated at this point) sparse-checkout. As
        // SPARSE here is only considering cone-mode situation.
        if !path_in_cone_mode_sparse_checkout(dest_path, &index) {
            dst_mode = SPARSE;
        }
        dest_paths.clone()
    };

    let moves = sources.into_iter().zip(destinations);
    let mut mv = Mv {
        repo,
        force: force.get() != 0,
        verbose: verbose.get() != 0,
        ignore_sparse: ignore_sparse.get(),
        dst_mode,
        moves: moves.map(|(src, dst)| Move { src, dst, mode: 0, submodule_gitfile: None }).collect(),
        src_dir: Vec::new(),
        src_for_dst: HashSet::new(),
        moved_dirs: HashSet::new(),
        only_match_skip_worktree: Vec::new(),
        st_mode: dest_st.map_or(libc::S_IFDIR, |st| st.st_mode),
    };

    // Checking
    let mut i = 0;
    while let Some(Move { src, dst, .. }) = mv.moves.get(i) {
        if show_only {
            printf!(_("Checking rename of '{}' to '{}'\n"), b(src), b(dst));
        }
        match mv.check(i) {
            Check::Ok => {
                i += 1;
                continue;
            }
            Check::Bad(bad) if !ignore_errors => {
                let Move { src, dst, .. } = &mv.moves[i];
                die!("{}, source={}, destination={}", bad, b(src), b(dst));
            }
            Check::Bad(_) | Check::Remove => mv.moves.remove(i),
        };
    }

    mv.check_parents();

    if !mv.only_match_skip_worktree.is_empty() {
        advise_on_updating_sparse_paths(&mv.only_match_skip_worktree);
        if !ignore_errors {
            lock_file.rollback();
            return 1;
        }
    }

    let state = Checkout { istate: Some(index.clone()), force: mv.force, ..Checkout::default() };
    let mut gitmodules_modified = false;
    let mut dirty_paths = Vec::new();
    for m in &mv.moves {
        let Move { src, dst, mode, submodule_gitfile } = m;
        if show_only || mv.verbose {
            printf!(_("Renaming {} to {}\n"), b(src), b(dst));
        }
        if show_only {
            continue;
        }
        if needs_worktree_rename(*mode, dst_mode) && rename(src, dst) < 0 {
            if ignore_errors {
                continue;
            }
            die_errno!("renaming '{}' to '{}' failed", b(src), b(dst));
        }
        if let Some(gitfile) = submodule_gitfile {
            gitmodules_modified |= update_path_in_gitmodules(src, dst) == 0;
            if let Gitfile::Path(path) = gitfile {
                connect_work_tree_and_git_dir(dst, path, true);
            }
        }

        if mode & (WORKING_DIRECTORY | SKIP_WORKTREE_DIR) != 0 {
            continue;
        }

        let Ok(pos) = index.name_pos(src) else { BUG!("could not find source in index: '{}'", b(src)) };
        let st = if mode & SPARSE == 0 { lstat(src) } else { None };
        let sparse_and_dirty = st.is_some_and(|st| index.ie_modified(&index.ce(pos), &st, 0) != 0);
        index.rename_entry_at(pos, dst);

        let cfg = repo.cfg();
        if mv.ignore_sparse && cfg.apply_sparse_checkout.get() && cfg.core_sparse_checkout_cone.get() {
            mv.update_sparse(m, sparse_and_dirty, &state, &mut dirty_paths);
        }
    }

    remove_empty_src_dirs(&index, &mv.src_dir);

    if !dirty_paths.is_empty() {
        advise_on_moving_dirty_path(&dirty_paths);
    }

    if gitmodules_modified {
        stage_updated_gitmodules(&index);
    }

    if !index.write_locked(&mut lock_file, COMMIT_LOCK | SKIP_IF_UNCHANGED) {
        die!("Unable to write new index file");
    }
    0
}
