//! `git update-index`. Ported from builtin/update-index.c, which carries the
//! notice "Copyright (C) Linus Torvalds, 2005".

use crate::cache_entry::{
    CE_FSMONITOR_VALID, CE_SKIP_WORKTREE, CE_UPDATE_IN_BASE, CE_VALID, CacheEntry, create_ce_flags,
};
use crate::config::repo_config;
use crate::dir::{add_untracked_cache, remove_dir_recursively, remove_untracked_cache};
use crate::environment::{ASSUME_UNCHANGED, git_default_config};
use crate::fsmonitor_settings::{FsmonitorMode, FsmonitorReason};
use crate::gettext::Translated;
use crate::hash::ObjectId;
use crate::hex::{get_oid_hex, parse_oid_hex};
use crate::lockfile::{LockFile, unable_to_lock_die};
use crate::object::{S_IFDIR, create_ce_mode, s_isdir};
use crate::object_file::{INDEX_WRITE_OBJECT, index_path};
use crate::odb::transaction::odb_transaction_commit_and_finalize_or_die;
use crate::parse::strtoumax;
use crate::parse_options::*;
use crate::pathspec::{PATHSPEC_PREFER_CWD, ce_path_match, parse_pathspec};
use crate::quote::unquote_c_style;
use crate::read_cache::*;
use crate::refs::{get_main_ref_store, repo_resolve_gitlink_ref};
use crate::repository::{Repository, UntrackedCacheSetting, the_repository};
use crate::setup::{prefix_path, setup_work_tree};
use crate::statinfo::StatData;
use crate::stdio::{self, stdin};
use crate::strbuf::getdelim;
use crate::symlinks::has_symlink_leading_path;
use crate::tree_walk::get_tree_entry;
use crate::usage::{b, errno, set_errno, strerror};
use crate::wrapper::*;
use crate::write_or_die::write_or_die;
use libc::stat as Stat;
use std::cell::Cell;
use std::sync::Mutex;

const USAGE: &[&str] = &["git update-index [<options>] [--] [<file>...]"];

const MARK_FLAG: i32 = 1;
const UNMARK_FLAG: i32 = 2;

// Untracked cache mode
const UC_UNSPECIFIED: i32 = -1;
const UC_DISABLE: i32 = 0;
const UC_ENABLE: i32 = 1;
const UC_TEST: i32 = 2;
const UC_FORCE: i32 = 3;

static MTIME_DIR: Mutex<Vec<u8>> = Mutex::new(Vec::new());

fn mtime_dir() -> Vec<u8> {
    MTIME_DIR.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn set_mtime_dir(path: Vec<u8>) {
    *MTIME_DIR.lock().unwrap_or_else(|e| e.into_inner()) = path;
}

fn remove_test_directory() {
    let dir = mtime_dir();
    if !dir.is_empty() {
        remove_dir_recursively(&dir, 0);
    }
}

fn get_mtime_path(path: &str) -> Vec<u8> {
    [&mtime_dir(), &b"/"[..], path.as_bytes()].concat()
}

fn xmkdir(path: &str) {
    let path = get_mtime_path(path);
    if mkdir(&path, 0o700) != 0 {
        die_errno!("failed to create directory {}", b(&path));
    }
}

fn xstat_mtime_dir() -> Stat {
    let dir = mtime_dir();
    stat(&dir).unwrap_or_else(|| die_errno!("failed to stat {}", b(&dir)))
}

fn create_file(path: &str) -> i32 {
    xopen(&get_mtime_path(path), libc::O_CREAT | libc::O_RDWR, 0o644)
}

fn xunlink(path: &str) {
    let path = get_mtime_path(path);
    if unlink(&path) != 0 {
        die_errno!("failed to delete file {}", b(&path));
    }
}

fn xrmdir(path: &[u8]) {
    if rmdir(path) != 0 {
        die_errno!("failed to delete directory {}", b(path));
    }
}

fn avoid_racy() {
    // not use if we could usleep(10) if core.useNanosec is enabled. The
    // field nsec could be there, but the OS could choose to
    // ignore it?
    std::thread::sleep(std::time::Duration::from_secs(1));
}

/// Whether the stat data of the directory changes when, and only when, an entry
/// is added to or removed from it.
fn check_mtime_dir() -> Result<(), Translated> {
    let mut base = StatData::new(&xstat_mtime_dir());
    eprintf!(".");

    avoid_racy();
    let fd = create_file("newfile");
    let st = xstat_mtime_dir();
    if base.compare(&st) == 0 {
        close(fd);
        return Err(tr!("directory stat info does not change after adding a new file"));
    }
    base = StatData::new(&st);
    eprintf!(".");

    avoid_racy();
    xmkdir("new-dir");
    let st = xstat_mtime_dir();
    if base.compare(&st) == 0 {
        close(fd);
        return Err(tr!("directory stat info does not change after adding a new directory"));
    }
    base = StatData::new(&st);
    eprintf!(".");

    avoid_racy();
    write_or_die(fd, b"data");
    close(fd);
    if base.compare(&xstat_mtime_dir()) != 0 {
        return Err(tr!("directory stat info changes after updating a file"));
    }
    eprintf!(".");

    avoid_racy();
    close(create_file("new-dir/new"));
    if base.compare(&xstat_mtime_dir()) != 0 {
        return Err(tr!("directory stat info changes after adding a file inside subdirectory"));
    }
    eprintf!(".");

    avoid_racy();
    xunlink("newfile");
    let st = xstat_mtime_dir();
    if base.compare(&st) == 0 {
        return Err(tr!("directory stat info does not change after deleting a file"));
    }
    base = StatData::new(&st);
    eprintf!(".");

    avoid_racy();
    xunlink("new-dir/new");
    xrmdir(&get_mtime_path("new-dir"));
    if base.compare(&xstat_mtime_dir()) == 0 {
        return Err(tr!("directory stat info does not change after deleting a directory"));
    }
    Ok(())
}

fn test_if_untracked_cache_is_supported() -> bool {
    let mut dir = b"mtime-test-XXXXXX".to_vec();
    if !git_mkdtemp(&mut dir) {
        die_errno!("Could not make temporary directory");
    }
    set_mtime_dir(dir);
    eprintf!(_("Testing mtime in '{}' "), b(&xgetcwd()));
    stdio::atexit(remove_test_directory);

    let supported = match check_mtime_dir() {
        Ok(()) => {
            xrmdir(&mtime_dir());
            eprintf!("{}\n", tr!(" OK"));
            true
        }
        Err(msg) => {
            eprintf!("\n{}\n", msg);
            false
        }
    };
    // Like upstream, leaves the directory behind if the test failed.
    set_mtime_dir(Vec::new());
    supported
}

/// Default to not allowing changes to the list of files. The
/// tool doesn't actually care, but this makes it harder to add
/// files to the revision control by mistake by doing something
/// like "git update-index *" and suddenly having all the object
/// files be revision controlled.
#[derive(Default)]
struct UpdateIndex {
    prefix: Option<&'static [u8]>,
    allow_add: Cell<bool>,
    allow_remove: Cell<bool>,
    allow_replace: Cell<bool>,
    info_only: Cell<bool>,
    force_remove: Cell<bool>,
    verbose: Cell<bool>,
    mark_valid_only: Cell<i32>,
    mark_skip_worktree_only: Cell<i32>,
    mark_fsmonitor_only: Cell<i32>,
    ignore_skip_worktree_entries: Cell<bool>,
    /// '+', '-' or 0
    set_executable_bit: Cell<u8>,
    refresh_flags: Cell<u32>,
    has_errors: Cell<bool>,
}

macro_rules! report {
    ($self:expr, $($arg:tt)*) => {
        if $self.verbose.get() {
            printf!($($arg)*);
            printf!("\n");
        }
    };
}

/// A C string ends at the first NUL.
fn c_str(s: &[u8]) -> &[u8] {
    s.split(|&c| c == 0).next().unwrap_or_default()
}

/// `strtoul()` with an octal number that fits an `unsigned int`, and the rest.
fn parse_mode(s: &[u8]) -> Option<(u32, &[u8])> {
    set_errno(0);
    let (value, len) = strtoumax(s, 8);
    if len == 0 || errno() != 0 {
        return None;
    }
    Some((u32::try_from(value).ok()?, &s[len..]))
}

fn mark_ce_flags(path: &[u8], flag: u32, mark: bool) -> bool {
    let index = the_repository().index();
    let Ok(pos) = index.name_pos(path) else { return false };
    let ce = index.ce(pos);
    index.mark_fsmonitor_invalid(&ce);
    if mark {
        ce.set_flags(flag);
    } else {
        ce.clear_flags(flag);
    }
    ce.set_flags(CE_UPDATE_IN_BASE);
    index.cache_tree_invalidate_path(path);
    index.mark_changed(CE_ENTRY_CHANGED);
    true
}

fn parse_new_style_cacheinfo(arg: Option<&Vec<u8>>) -> Option<(u32, ObjectId, Vec<u8>)> {
    let (mode, rest) = parse_mode(arg?)?;
    let (oid, rest) = parse_oid_hex(rest.strip_prefix(b",")?, the_repository().hash_algo())?;
    Some((mode, oid, rest.strip_prefix(b",")?.to_vec()))
}

impl UpdateIndex {
    fn add_option(&self) -> u32 {
        let mut option = if self.allow_add.get() { ADD_CACHE_OK_TO_ADD } else { 0 };
        if self.allow_replace.get() {
            option |= ADD_CACHE_OK_TO_REPLACE;
        }
        option
    }

    fn remove_one_path(&self, path: &[u8]) -> i32 {
        if !self.allow_remove.get() {
            return error!("{}: does not exist and --remove not passed", b(path));
        }
        the_repository().index().remove_file(path);
        0
    }

    /// Handle a path that couldn't be lstat'ed. It's either:
    ///  - missing file (ENOENT or ENOTDIR). That's ok if we're
    ///    supposed to be removing it and the removal actually
    ///    succeeds.
    ///  - permission error. That's never ok.
    fn process_lstat_error(&self, path: &[u8], err: i32) -> i32 {
        if is_missing_file_error(err) {
            return self.remove_one_path(path);
        }
        error!("lstat(\"{}\"): {}", b(path), strerror(err))
    }

    fn add_one_path(&self, old: Option<&CacheEntry>, path: &[u8], st: &Stat) -> i32 {
        let repo = the_repository();
        let index = repo.index();
        // Was the old index entry already up-to-date?
        if old.is_some_and(|old| old.stage() == 0 && index.ie_match_stat(old, st, 0) == 0) {
            return 0;
        }

        let ce = index.make_empty_entry(path);
        ce.replace_flags(create_ce_flags(0));
        index.fill_stat_cache_info(&ce, st);
        ce.set_mode(ce_mode_from_stat(repo, old, st.st_mode.into()));

        let flags = if self.info_only.get() { 0 } else { INDEX_WRITE_OBJECT };
        match index_path(&index, path, st, flags) {
            Some(oid) => ce.set_oid(&oid),
            None => return -1,
        }
        if !index.add_entry(ce, self.add_option()) {
            return error!("{}: cannot add to the index - missing --add option?", b(path));
        }
        0
    }

    /// Handle a path that was a directory. Four cases:
    ///
    ///  - it's already a gitlink in the index, and we keep it that
    ///    way, and update it if we can (if we cannot find the HEAD,
    ///    we're going to keep it unchanged in the index!)
    ///
    ///  - it's a *file* in the index, in which case it should be
    ///    removed as a file if removal is allowed, since it doesn't
    ///    exist as such any more. If removal isn't allowed, it's
    ///    an error.
    ///
    ///    (NOTE! This is old and arguably fairly strange behaviour.
    ///    We might want to make this an error unconditionally, and
    ///    use "--force-remove" if you actually want to force removal).
    ///
    ///  - it used to exist as a subdirectory (ie multiple files with
    ///    this particular prefix) in the index, in which case it's wrong
    ///    to try to update it as a directory.
    ///
    ///  - it doesn't exist at all in the index, but it is a valid
    ///    git directory, and it should be *added* as a gitlink.
    fn process_directory(&self, path: &[u8], st: &Stat) -> i32 {
        let repo = the_repository();
        let index = repo.index();
        let head = || repo_resolve_gitlink_ref(repo, path, b"HEAD");
        let mut pos = match index.name_pos(path) {
            // Exact match: file or existing gitlink
            Ok(pos) => {
                let ce = index.ce(pos);
                if !ce.is_gitlink() {
                    // Should this be an unconditional error?
                    return self.remove_one_path(path);
                }
                // Do nothing to the index if there is no HEAD!
                return if head().is_none() { 0 } else { self.add_one_path(Some(&ce), path, st) };
            }
            Err(pos) => pos,
        };

        // Inexact match: is there perhaps a subdirectory match?
        while let Some(ce) = index.get(pos) {
            pos += 1;
            let Some(rest) = ce.name().strip_prefix(path) else { break };
            match rest.first() {
                Some(&c) if c > b'/' => break,
                // Subdirectory match - error out
                Some(b'/') => return error!("{}: is a directory - add individual files instead", b(path)),
                _ => {}
            }
        }

        // No match - should we add it as a gitlink?
        if head().is_some() {
            return self.add_one_path(None, path, st);
        }

        // Error out.
        error!("{}: is a directory - add files inside instead", b(path))
    }

    fn process_path(&self, path: &[u8], st: Result<Stat, i32>) -> i32 {
        if has_symlink_leading_path(path) {
            return error!("'{}' is beyond a symbolic link", b(path));
        }

        let index = the_repository().index();
        let ce = index.name_pos(path).ok().map(|pos| index.ce(pos));
        if ce.as_ref().is_some_and(|ce| ce.skip_worktree()) {
            // working directory version is assumed "good"
            // so updating it does not make sense.
            // On the other hand, removing it from index should work
            if !self.ignore_skip_worktree_entries.get() && self.allow_remove.get() {
                index.remove_file(path);
            }
            return 0;
        }

        // First things first: get the stat information, to decide
        // what to do about the pathname!
        match st {
            Err(err) => self.process_lstat_error(path, err),
            Ok(st) if s_isdir(st.st_mode.into()) => self.process_directory(path, &st),
            Ok(st) => self.add_one_path(ce.as_deref(), path, &st),
        }
    }

    fn add_cacheinfo(&self, mode: u32, oid: &ObjectId, path: &[u8], stage: u32) -> i32 {
        if !verify_path(path, mode) {
            return error!("Invalid path '{}'", b(path));
        }

        let index = the_repository().index();
        let ce = index.make_empty_entry(path);
        ce.set_oid(oid);
        ce.replace_flags(create_ce_flags(stage));
        ce.set_mode(create_ce_mode(mode));
        if ASSUME_UNCHANGED.get() {
            ce.set_flags(CE_VALID);
        }
        if !index.add_entry(ce, self.add_option()) {
            return error!("{}: cannot add to the index - missing --add option?", b(path));
        }
        report!(self, "add '{}'", b(path));
        0
    }

    fn chmod_path(&self, flip: u8, path: &[u8]) {
        let index = the_repository().index();
        if !index.name_pos(path).is_ok_and(|pos| index.chmod_entry(&index.ce(pos), flip) >= 0) {
            die!("git update-index: cannot chmod {}x '{}'", char::from(flip), b(path));
        }
        report!(self, "chmod {}x '{}'", char::from(flip), b(path));
    }

    fn update_one(&self, path: &[u8]) {
        let marks = [
            (self.mark_valid_only.get(), CE_VALID),
            (self.mark_skip_worktree_only.get(), CE_SKIP_WORKTREE),
            (self.mark_fsmonitor_only.get(), CE_FSMONITOR_VALID),
        ];
        let mark = marks.into_iter().find(|(mark, _)| *mark != 0);
        let st = if mark.is_some() || self.force_remove.get() { Err(0) } else { lstat(path).ok_or_else(errno) };

        if !verify_path(path, st.map_or(0, |st| st.st_mode.into())) {
            eprintf!("Ignoring path {}\n", b(path));
            return;
        }
        if let Some((mark, flag)) = mark {
            if !mark_ce_flags(path, flag, mark == MARK_FLAG) {
                die!("Unable to mark file {}", b(path));
            }
            return;
        }

        if self.force_remove.get() {
            the_repository().index().remove_file(path);
            report!(self, "remove '{}'", b(path));
            return;
        }
        if self.process_path(path, st) != 0 {
            die!("Unable to process path {}", b(path));
        }
        report!(self, "add '{}'", b(path));
    }

    /// Updates a path given relative to the prefix.
    fn update_arg(&self, path: &[u8]) {
        let p = prefix_path(the_repository(), self.prefix, path);
        self.update_one(&p);
        if self.set_executable_bit.get() != 0 {
            self.chmod_path(self.set_executable_bit.get(), &p);
        }
    }

    fn read_index_info(&self, nul_term_line: bool) {
        let mut line = Vec::new();
        while getdelim(&mut line, &mut stdin(), if nul_term_line { 0 } else { b'\n' }) {
            let buf = c_str(&line);
            let Some((mode, oid, stage, path)) = parse_index_info(buf) else {
                die!("malformed index info {}", b(buf));
            };
            let mut path_name = path.to_vec();
            if !nul_term_line && path.starts_with(b"\"") {
                // Like upstream, does not care what follows.
                let Some((unquoted, _)) = unquote_c_style(path) else {
                    die!("git update-index: bad quoting of path name");
                };
                path_name = c_str(&unquoted).to_vec();
            }

            if !verify_path(&path_name, mode) {
                eprintf!("Ignoring path {}\n", b(&path_name));
                continue;
            }

            if mode == 0 {
                // mode == 0 means there is no such path -- remove
                the_repository().index().remove_file(&path_name);
            } else if self.add_cacheinfo(mode, &oid, &path_name, stage) != 0 {
                die!("git update-index: unable to update {}", b(&path_name));
            }
        }
    }

    fn do_unresolve(&self, args: &[Vec<u8>]) -> bool {
        let repo = the_repository();
        let index = repo.index();
        let mut err = false;
        for arg in args {
            let path = prefix_path(repo, self.prefix, arg);
            // Take the record out: the changes below may add others.
            let ru = index.resolve_undo.borrow_mut().as_mut().and_then(|list| {
                let i = list.find_insert_index(&path).ok()?;
                list.items[i].util.take()
            });
            // no resolve-undo record for the path
            let Some(ru) = ru else { continue };
            err |= !index.unmerge_entry(&path, &ru, 0);
        }
        err
    }

    /// Read HEAD and run update-index on paths that are
    /// merged and already different between index and HEAD.
    fn do_reupdate(&self, paths: &[Vec<u8>]) {
        let repo = the_repository();
        let index = repo.index();
        let pathspec = parse_pathspec(0, PATHSPEC_PREFER_CWD, self.prefix, paths);
        // If there is no HEAD, that means it is an initial
        // commit.  Update everything in the index.
        let head_oid = get_main_ref_store(repo).read_ref(b"HEAD");

        let mut pos = 0;
        while let Some(ce) = index.get(pos) {
            pos += 1;
            if ce.stage() != 0 || ce_path_match(&index, &ce, &pathspec, None) == 0 {
                continue;
            }
            // read_one_ent()
            let old = head_oid
                .and_then(|head| get_tree_entry(repo, &head, ce.name()))
                .filter(|(_, mode)| index.is_sparse() || *mode != S_IFDIR);
            if old.is_some_and(|(oid, mode)| ce.mode() == create_ce_mode(mode) && ce.oid() == oid) {
                continue; // unchanged
            }

            // At this point, we know the contents of the sparse directory are
            // modified with respect to HEAD, so we expand the index and restart
            // to process each path individually
            if ce.is_sparse_dir() {
                index.ensure_full_index();
                pos = 0;
                continue;
            }

            // Be careful.  The working tree may not have the
            // path anymore, in which case, under 'allow_remove',
            // or worse yet 'allow_replace', active_nr may decrease.
            let save_nr = index.nr();
            self.update_one(ce.name());
            if save_nr != index.nr() {
                pos = 0;
            }
        }
    }

    fn refresh(&self, flag: u32) {
        let repo = the_repository();
        setup_work_tree(repo);
        repo.read_index();
        let index = repo.index();
        if index.refresh(self.refresh_flags.get() | flag, None, None, None) {
            self.has_errors.set(true);
        }
        if index.has_racy_timestamp() {
            // Even if nothing else has changed, updating the file
            // increases the chance that racy timestamps become
            // non-racy, helping future run-time performance.
            // We do that even in case of "errors" returned by
            // refresh_index() as these are no actual errors.
            // cmd_status() does the same.
            index.mark_changed(SOMETHING_CHANGED);
        }
    }

    fn cacheinfo_callback(&self, ctx: &mut ParseOptCtx<'_>) -> ParseOptResult {
        if let Some((mode, oid, path)) = parse_new_style_cacheinfo(ctx.args().get(1)) {
            if self.add_cacheinfo(mode, &oid, &path, 0) != 0 {
                die!("git update-index: --cacheinfo cannot add {}", b(&path));
            }
            ctx.advance(1);
            return ParseOptResult::Done;
        }
        if ctx.argc() <= 3 {
            error!("option 'cacheinfo' expects <mode>,<sha1>,<path>");
            return ParseOptResult::Error;
        }
        let args = &ctx.args()[1..4];
        // strtoul_ui()
        let mode = parse_mode(&args[0]).filter(|(_, rest)| rest.is_empty() && !args[0].contains(&b'-'));
        let fail = |arg: &[u8]| -> ! { die!("git update-index: --cacheinfo cannot add {}", b(arg)) };
        let Some((mode, _)) = mode else { fail(&args[0]) };
        let Some(oid) = get_oid_hex(&args[1], the_repository().hash_algo()) else { fail(&args[1]) };
        if self.add_cacheinfo(mode, &oid, &args[2], 0) != 0 {
            fail(&args[2]);
        }
        ctx.advance(3);
        ParseOptResult::Done
    }

    /// Finishes a callback that consumed all remaining arguments.
    fn consumed_all(&self, ctx: &mut ParseOptCtx<'_>, has_errors: bool) -> ParseOptResult {
        self.has_errors.set(has_errors);
        if has_errors {
            the_repository().index().cache_changed.set(0);
        }
        ctx.advance(ctx.argc() - 1);
        ParseOptResult::Done
    }
}

/// This reads lines formatted in one of three formats:
///
/// (1) mode         SP sha1          TAB path
/// The first format is what "git apply --index-info"
/// reports, and used to reconstruct a partial tree
/// that is used for phony merge base tree when falling
/// back on 3-way merge.
///
/// (2) mode SP type SP sha1          TAB path
/// The second format is to stuff "git ls-tree" output
/// into the index file.
///
/// (3) mode         SP sha1 SP stage TAB path
/// This format is to put higher order stages into the
/// index file and matches "git ls-files --stage" output.
fn parse_index_info(buf: &[u8]) -> Option<(u32, ObjectId, u32, &[u8])> {
    let algo = the_repository().hash_algo();
    let (mode, rest) = parse_mode(buf)?;
    if !rest.starts_with(b" ") {
        return None;
    }
    let tab = rest.iter().position(|&c| c == b'\t')?;
    if tab < algo.hexsz() + 1 {
        return None;
    }
    let (mut head, path) = (&rest[..tab], &rest[tab + 1..]);
    let mut stage = 0;
    if let [before @ .., b' ', digit @ b'0'..=b'3'] = head {
        stage = u32::from(digit - b'0');
        head = before;
    }
    let (before, hex) = head.split_at_checked(head.len().checked_sub(algo.hexsz())?)?;
    let oid = get_oid_hex(hex, algo)?;
    before.ends_with(b" ").then_some((mode, oid, stage, path))
}

/// A callback that must be the last argument.
fn check_last_argument(ctx: &ParseOptCtx<'_>, opt: &Opt<'_>) -> bool {
    if ctx.argc() != 1 {
        error!("option '{}' must be the last argument", b(opt.long()));
        return false;
    }
    true
}

pub fn cmd_update_index(args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let r = the_repository();
    let state = UpdateIndex { prefix, ..UpdateIndex::default() };
    let s = &state;
    let [nul_term_line, read_from_stdin, force_write] = [const { Cell::new(false) }; 3];
    let untracked_cache = Cell::new(UC_UNSPECIFIED);
    let preferred_index_format = Cell::new(0i32);
    let [split_index, fsmonitor] = [const { Cell::new(None::<bool>) }; 2];
    let refresh = |flag| {
        move |_: &Opt<'_>, arg: Option<&[u8]>, unset| {
            bug_on_opt_neg(unset);
            bug_on_opt_arg(arg);
            s.refresh(flag);
            0
        }
    };
    let options = [
        opt_bit(b'q', "", &s.refresh_flags, "continue refresh even when index needs update", REFRESH_QUIET),
        opt_bit(0, "ignore-submodules", &s.refresh_flags, "refresh: ignore submodules", REFRESH_IGNORE_SUBMODULES),
        opt_bool(0, "add", &s.allow_add, "do not ignore new files"),
        opt_bool(0, "replace", &s.allow_replace, "let files replace directories and vice-versa"),
        opt_bool(0, "remove", &s.allow_remove, "notice files missing from worktree"),
        opt_bit(0, "unmerged", &s.refresh_flags, "refresh even if index contains unmerged entries", REFRESH_UNMERGED),
        opt_callback(0, "refresh", "", "refresh stat information", refresh(0)).flags(PARSE_OPT_NOARG | PARSE_OPT_NONEG),
        opt_callback(
            0,
            "really-refresh",
            "",
            "like --refresh, but ignore assume-unchanged setting",
            refresh(REFRESH_REALLY),
        )
        .flags(PARSE_OPT_NOARG | PARSE_OPT_NONEG),
        opt_lowlevel_callback(
            0,
            "cacheinfo",
            "<mode>,<object>,<path>",
            "add the specified entry to the index",
            |ctx, _, arg, unset| {
                bug_on_opt_neg(unset);
                bug_on_opt_arg(arg);
                s.cacheinfo_callback(ctx)
            },
        )
        // disallow --cacheinfo=<mode> form
        .flags(PARSE_OPT_NOARG | PARSE_OPT_NONEG | PARSE_OPT_LITERAL_ARGHELP),
        opt_callback(0, "chmod", "(+|-)x", "override the executable bit of the listed files", |_, arg, unset| {
            bug_on_opt_neg(unset);
            let Some([flip @ (b'-' | b'+'), b'x']) = arg else {
                return error!("option 'chmod' expects \"+x\" or \"-x\"");
            };
            s.set_executable_bit.set(*flip);
            0
        })
        .flags(PARSE_OPT_NONEG),
        opt_set_int(0, "assume-unchanged", &s.mark_valid_only, "mark files as \"not changing\"", MARK_FLAG)
            .flags(PARSE_OPT_NONEG),
        opt_set_int(0, "no-assume-unchanged", &s.mark_valid_only, "clear assumed-unchanged bit", UNMARK_FLAG)
            .flags(PARSE_OPT_NONEG),
        opt_set_int(0, "skip-worktree", &s.mark_skip_worktree_only, "mark files as \"index-only\"", MARK_FLAG)
            .flags(PARSE_OPT_NONEG),
        opt_set_int(0, "no-skip-worktree", &s.mark_skip_worktree_only, "clear skip-worktree bit", UNMARK_FLAG)
            .flags(PARSE_OPT_NONEG),
        opt_bool(0, "ignore-skip-worktree-entries", &s.ignore_skip_worktree_entries, "do not touch index-only entries"),
        opt_bool(0, "info-only", &s.info_only, "add to index only; do not add content to object database"),
        opt_bool(0, "force-remove", &s.force_remove, "remove named paths even if present in worktree"),
        opt_bool(b'z', "", &nul_term_line, "with --stdin: input lines are terminated by null bytes"),
        opt_lowlevel_callback(
            0,
            "stdin",
            "",
            "read list of paths to be updated from standard input",
            |ctx, opt, arg, unset| {
                bug_on_opt_neg(unset);
                bug_on_opt_arg(arg);
                if !check_last_argument(ctx, opt) {
                    return ParseOptResult::Error;
                }
                read_from_stdin.set(true);
                ParseOptResult::Done
            },
        )
        .flags(PARSE_OPT_NONEG | PARSE_OPT_NOARG),
        opt_lowlevel_callback(
            0,
            "index-info",
            "",
            "add entries from standard input to the index",
            |ctx, opt, arg, unset| {
                bug_on_opt_neg(unset);
                bug_on_opt_arg(arg);
                if !check_last_argument(ctx, opt) {
                    return ParseOptResult::Error;
                }
                [&s.allow_add, &s.allow_replace, &s.allow_remove].iter().for_each(|allow| allow.set(true));
                s.read_index_info(nul_term_line.get());
                ParseOptResult::Done
            },
        )
        .flags(PARSE_OPT_NONEG | PARSE_OPT_NOARG),
        opt_lowlevel_callback(
            0,
            "unresolve",
            "",
            "repopulate stages #2 and #3 for the listed paths",
            |ctx, _, arg, unset| {
                bug_on_opt_neg(unset);
                bug_on_opt_arg(arg);
                // consume remaining arguments.
                let has_errors = s.do_unresolve(&ctx.args()[1..]);
                s.consumed_all(ctx, has_errors)
            },
        )
        .flags(PARSE_OPT_NONEG | PARSE_OPT_NOARG),
        opt_lowlevel_callback(b'g', "again", "", "only update entries that differ from HEAD", |ctx, _, arg, unset| {
            bug_on_opt_neg(unset);
            bug_on_opt_arg(arg);
            // consume remaining arguments.
            setup_work_tree(r);
            s.do_reupdate(&ctx.args()[1..]);
            s.consumed_all(ctx, false)
        })
        .flags(PARSE_OPT_NONEG | PARSE_OPT_NOARG),
        opt_bit(0, "ignore-missing", &s.refresh_flags, "ignore files missing from worktree", REFRESH_IGNORE_MISSING),
        opt_bool(0, "verbose", &s.verbose, "report actions to standard output"),
        opt_callback(
            0,
            "clear-resolve-undo",
            "",
            "(for porcelains) forget saved unresolved conflicts",
            |_, arg, unset| {
                bug_on_opt_neg(unset);
                bug_on_opt_arg(arg);
                r.index().resolve_undo_clear();
                0
            },
        )
        .flags(PARSE_OPT_NOARG | PARSE_OPT_NONEG),
        opt_integer(0, "index-version", &preferred_index_format, "write index in this format"),
        opt_set_int(0, "show-index-version", &preferred_index_format, "report on-disk index format version", -1),
        opt_bool(0, "split-index", &split_index, "enable or disable split index"),
        opt_bool(0, "untracked-cache", &untracked_cache, "enable/disable untracked cache"),
        opt_set_int(
            0,
            "test-untracked-cache",
            &untracked_cache,
            "test if the filesystem supports untracked cache",
            UC_TEST,
        ),
        opt_set_int(
            0,
            "force-untracked-cache",
            &untracked_cache,
            "enable untracked cache without testing the filesystem",
            UC_FORCE,
        ),
        opt_bool(0, "force-write-index", &force_write, "write out the index even if is not flagged as changed"),
        opt_bool(0, "fsmonitor", &fsmonitor, "enable or disable file system monitor"),
        opt_set_int(0, "fsmonitor-valid", &s.mark_fsmonitor_only, "mark files as fsmonitor valid", MARK_FLAG)
            .flags(PARSE_OPT_NONEG),
        opt_set_int(0, "no-fsmonitor-valid", &s.mark_fsmonitor_only, "clear fsmonitor valid bit", UNMARK_FLAG)
            .flags(PARSE_OPT_NONEG),
    ];

    show_usage_with_options_if_asked(&args, USAGE, &options);
    repo_config(Some(r), &mut git_default_config);
    r.settings_mut().command_requires_full_index = false;

    // we will diagnose later if it turns out that we need to update it
    let mut lock_file = LockFile::new();
    let newfd = r.hold_locked_index(&mut lock_file, 0);
    let lock_error = if newfd < 0 { errno() } else { 0 };

    r.read_index();
    let index = r.index();
    index.updated_skipworktree.set(true);

    // Custom copy of parse_options() because we want to handle
    // filename arguments as they come.
    let mut ctx = parse_options_start(args, prefix, &options, PARSE_OPT_STOP_AT_NON_OPTION);
    let mut parseopt_state = ParseOptResult::Unknown;

    // Allow the object layer to optimize adding multiple objects in
    // a batch.
    let mut transaction = Some(r.objects().transaction_begin_or_die(0));
    while ctx.argc() > 0 {
        if parseopt_state != ParseOptResult::Done {
            parseopt_state = parse_options_step(&mut ctx, &options, USAGE);
        }
        if ctx.argc() == 0 {
            break;
        }
        match parseopt_state {
            ParseOptResult::Help | ParseOptResult::Complete => stdio::exit(0),
            ParseOptResult::HelpError | ParseOptResult::Error => stdio::exit(129),
            ParseOptResult::NonOption | ParseOptResult::Done => {
                // It is possible, though unlikely, that a caller could
                // use the verbose output to synchronize with addition
                // of objects to the object database. The current
                // implementation of ODB transactions leaves objects
                // invisible while a transaction is active, so end the
                // transaction here early before processing the next
                // update. All further updates are performed outside of
                // a transaction.
                if s.verbose.get() {
                    odb_transaction_commit_and_finalize_or_die(transaction.take());
                }
                setup_work_tree(r);
                s.update_arg(&ctx.args()[0]);
                ctx.advance(1);
            }
            ParseOptResult::Unknown => {
                let arg = &ctx.args()[0];
                if arg.get(1) == Some(&b'-') {
                    error!("unknown option '{}'", b(&arg[2..]));
                } else {
                    error!("unknown switch '{}'", b(&ctx.opt.as_deref().unwrap_or_default()[..1]));
                }
                usage_with_options(USAGE, &options);
            }
            ParseOptResult::Subcommand => {}
        }
    }
    parse_options_end(ctx);
    drop(options);

    match preferred_index_format.get() {
        0 => {}
        format if format < 0 => printf!("{}\n", index.version.get()),
        format => {
            if !(INDEX_FORMAT_LB..=INDEX_FORMAT_UB).contains(&(format as u32)) {
                die!("index-version {} not in range: {}..{}", format, INDEX_FORMAT_LB, INDEX_FORMAT_UB);
            }
            let old = index.version.replace(format as u32);
            if old != format as u32 {
                index.mark_changed(SOMETHING_CHANGED);
            }
            report!(s, _("index-version: was {}, set to {}"), old, format);
        }
    }

    if read_from_stdin.get() {
        setup_work_tree(r);
        let nul_term_line = nul_term_line.get();
        let mut buf = Vec::new();
        while getdelim(&mut buf, &mut stdin(), if nul_term_line { 0 } else { b'\n' }) {
            if !nul_term_line && buf.starts_with(b"\"") {
                match unquote_c_style(c_str(&buf)) {
                    Some((unquoted, _)) => buf = unquoted,
                    None => die!("line is badly quoted"),
                }
            }
            s.update_arg(c_str(&buf));
        }
    }

    // By now we have added all of the new objects
    odb_transaction_commit_and_finalize_or_die(transaction.take());

    match split_index.get() {
        Some(true) => {
            if r.config_get_split_index() == Some(false) {
                warning!(
                    "core.splitIndex is set to false; remove or change it, if you really want to enable split index"
                );
            }
            if index.split_index.borrow().is_some() {
                index.mark_changed(SPLIT_INDEX_ORDERED);
            } else {
                index.add_split_index();
            }
        }
        Some(false) => {
            if r.config_get_split_index() == Some(true) {
                warning!(
                    "core.splitIndex is set to true; remove or change it, if you really want to disable split index"
                );
            }
            index.remove_split_index();
        }
        None => {}
    }

    let core_untracked_cache = r.settings().core_untracked_cache;
    match untracked_cache.get() {
        UC_UNSPECIFIED => {}
        UC_DISABLE => {
            if core_untracked_cache == UntrackedCacheSetting::Write {
                warning!(
                    "core.untrackedCache is set to true; remove or change it, if you really want to disable the \
                     untracked cache"
                );
            }
            remove_untracked_cache(&index);
            report!(s, _("Untracked cache disabled"));
        }
        UC_TEST => {
            setup_work_tree(r);
            return i32::from(!test_if_untracked_cache_is_supported());
        }
        UC_ENABLE | UC_FORCE => {
            if core_untracked_cache == UntrackedCacheSetting::Remove {
                warning!(
                    "core.untrackedCache is set to false; remove or change it, if you really want to enable the \
                     untracked cache"
                );
            }
            add_untracked_cache(&index);
            report!(s, _("Untracked cache enabled for '{}'"), b(r.work_tree().unwrap_or(b"(null)")));
        }
        mode => BUG!("bad untracked_cache value: {}", mode),
    }

    match fsmonitor.get() {
        Some(true) => {
            let fsm_mode = r.fsmonitor_mode();
            let reason = r.fsmonitor_reason();
            // The user wants to turn on FSMonitor using the command
            // line argument.  (We don't know (or care) whether that
            // is the IPC or HOOK version.)
            //
            // Use one of the __get routines to force load the FSMonitor
            // config settings into the repo-settings.  That will detect
            // whether the file system is compatible so that we can stop
            // here with a nice error message.
            if reason > FsmonitorReason::Ok {
                die!("{}", b(&r.fsmonitor_incompatible_msg(reason)));
            }
            if fsm_mode == FsmonitorMode::Disabled {
                warning!("core.fsmonitor is unset; set it if you really want to enable fsmonitor");
            }
            index.add_fsmonitor();
            report!(s, _("fsmonitor enabled"));
        }
        Some(false) => {
            if r.fsmonitor_mode() > FsmonitorMode::Disabled {
                warning!("core.fsmonitor is set; remove it if you really want to disable fsmonitor");
            }
            index.remove_fsmonitor();
            report!(s, _("fsmonitor disabled"));
        }
        None => {}
    }

    if index.cache_changed.get() != 0 || force_write.get() {
        if newfd < 0 {
            if s.refresh_flags.get() & REFRESH_QUIET != 0 {
                stdio::exit(128);
            }
            unable_to_lock_die(r.index_file(), lock_error);
        }
        if !index.write_locked(&mut lock_file, COMMIT_LOCK) {
            die!(raw "Unable to write new index file");
        }
    }
    lock_file.rollback();
    i32::from(s.has_errors.get())
}
