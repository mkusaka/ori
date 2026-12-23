//! Writing index entries to the working tree. Ported from entry.c.

use crate::cache_entry::{CE_MATCHED, CE_SKIP_WORKTREE, CE_UPDATE_IN_BASE, CE_VALID, CE_WT_REMOVE, CacheEntry, CeRef};
use crate::convert::{
    CeDelayState, CheckoutMetadata, ConvAttrs, DelayedCheckout, async_convert_to_working_tree_ca,
    async_query_available_blobs, convert_to_working_tree_ca, get_stream_filter_ca,
};
use crate::dir::{paths_collide, read_dir};
use crate::object::{ObjectType, S_IFDIR, S_IFGITLINK, S_IFLNK, S_IFMT, S_IFREG, s_isgitlink};
use crate::odb::streaming::StreamFilter;
use crate::parallel_checkout::{PcStatus, enqueue_checkout, parallel_checkout_status};
use crate::progress::start_delayed_progress;
use crate::read_cache::{CE_ENTRY_CHANGED, CE_MATCH_IGNORE_SKIP_WORKTREE, CE_MATCH_IGNORE_VALID, IndexState};
use crate::repository::the_repository;
use crate::string_list::StringList;
use crate::submodule::{
    SUBMODULE_MOVE_HEAD_FORCE, is_submodule_populated_gently, submodule_from_ce, submodule_move_head,
};
use crate::symlinks::{LeadingPath, check_leading_path, has_dirs_only_path, schedule_dir_for_removal};
use crate::usage::{b, errno, set_errno};
use crate::wrapper::{
    close, fstat, git_mkstemps_mode, lstat, mkdir, open, rmdir, rmdir_or_warn, symlink, unlink, unlink_or_warn,
    write_in_full,
};
use libc::stat as Stat;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Counts the entries that were checked out. Delayed entries are counted later.
pub type CheckoutCounter = Rc<Cell<i32>>;

/// `struct checkout`
#[derive(Default)]
pub struct Checkout {
    pub istate: Option<Rc<IndexState>>,
    /// Prepended to the names of all files.
    pub base_dir: Vec<u8>,
    pub super_prefix: Option<Vec<u8>>,
    /// Taken out while in use.
    pub delayed_checkout: RefCell<Option<DelayedCheckout>>,
    pub meta: CheckoutMetadata,
    pub force: bool,
    pub quiet: bool,
    pub not_new: bool,
    pub clone: bool,
    pub refresh_cache: bool,
}

fn create_directories(path: &[u8], state: &Checkout) {
    for (len, _) in path.iter().enumerate().skip(1).filter(|(_, c)| **c == b'/') {
        let dir = &path[..len];
        // For 'checkout-index --prefix=<dir>', <dir> is allowed to be a symlink
        // to an existing directory, therefore we test the path components of the
        // prefix with the stat() function instead of the lstat() function.
        if has_dirs_only_path(dir, state.base_dir.len()) {
            continue; // ok, it is already a directory.
        }

        // If this mkdir() would fail, it could be that there is already a symlink
        // or something else exists there, therefore we then try to unlink it and
        // try one more time to create the directory.
        if mkdir(dir, 0o777) != 0 {
            if errno() == libc::EEXIST && state.force && unlink_or_warn(dir) == 0 && mkdir(dir, 0o777) == 0 {
                continue;
            }
            die_errno!("cannot create directory at '{}'", b(dir));
        }
    }
}

fn remove_subtree(path: &mut Vec<u8>) {
    let Some(dir) = read_dir(path) else { die_errno!(raw "cannot opendir '{}'", b(path)) };
    let origlen = path.len();
    for de in dir {
        path.push(b'/');
        path.extend_from_slice(&de.name);
        let Some(st) = lstat(path) else { die_errno!("cannot lstat '{}'", b(path)) };
        if u32::from(st.st_mode) & S_IFMT == S_IFDIR {
            remove_subtree(path);
        } else if unlink(path) != 0 {
            die_errno!(raw "cannot unlink '{}'", b(path));
        }
        path.truncate(origlen);
    }
    if rmdir(path) != 0 {
        die_errno!("cannot rmdir '{}'", b(path));
    }
}

fn create_file(path: &[u8], mode: u32) -> i32 {
    let mode = if mode & 0o100 != 0 { 0o777 } else { 0o666 };
    open(path, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL, mode)
}

pub fn read_blob_entry(ce: &CacheEntry) -> Option<Vec<u8>> {
    let (type_, data) = the_repository().objects().read_object(&ce.oid())?;
    (type_ == ObjectType::Blob).then_some(data)
}

/// Where an entry is written to.
enum Output<'a> {
    Path(&'a [u8]),
    /// Receives the name of a temporary file.
    Temp(&'a mut Vec<u8>),
}

impl Output<'_> {
    fn path(&self) -> &[u8] {
        match self {
            Output::Path(path) => path,
            Output::Temp(path) => path,
        }
    }

    fn is_temp(&self) -> bool {
        matches!(self, Output::Temp(_))
    }

    /// `open_output_fd()`
    fn open(&mut self, ce: &CacheEntry) -> i32 {
        match self {
            Output::Path(path) => create_file(path, if ce.is_reg() { ce.mode() } else { 0o666 }),
            Output::Temp(path) => {
                path.clear();
                path.extend_from_slice(if ce.is_reg() { b".merge_file_XXXXXX" } else { b".merge_link_XXXXXX" });
                git_mkstemps_mode(path, 0, 0o600)
            }
        }
    }
}

/// The state of the file that was just written, if that is of use.
pub fn fstat_checkout_output(fd: i32, state: &Checkout) -> Option<Stat> {
    // use fstat() only when path == ce->name
    if state.refresh_cache && state.base_dir.is_empty() { fstat(fd) } else { None }
}

/// `Err` if the file could not be written this way.
fn streaming_write_entry(
    ce: &CacheEntry,
    output: &mut Output<'_>,
    filter: Box<dyn StreamFilter>,
    state: &Checkout,
) -> Result<Option<Stat>, ()> {
    let fd = output.open(ce);
    if fd < 0 {
        return Err(());
    }
    let mut result = the_repository().objects().stream_blob_to_fd(fd, &ce.oid(), Some(filter), true);
    let st = fstat_checkout_output(fd, state);
    result |= close(fd);
    if result != 0 {
        unlink(output.path());
        return Err(());
    }
    Ok(st)
}

pub fn enable_delayed_checkout(state: &Checkout) {
    state
        .delayed_checkout
        .borrow_mut()
        .get_or_insert_with(|| DelayedCheckout { state: CeDelayState::CanDelay, ..Default::default() });
}

/// Writes what the filters have delayed. Returns nonzero after an error.
pub fn finish_delayed_checkout(state: &Checkout, show_progress: bool) -> i32 {
    let mut errs = 0;
    let (mut processed_paths, mut filtered_bytes) = (0u64, 0u64);
    let Some(mut dco) = state.delayed_checkout.take() else { return errs };
    dco.state = CeDelayState::Retry;
    let mut progress = show_progress
        .then(|| start_delayed_progress(the_repository(), tr!("Filtering content"), dco.paths.len() as u64));
    let mut filters: Vec<Option<Vec<u8>>> = dco.filters.items.drain(..).map(|item| Some(item.string)).collect();
    state.delayed_checkout.replace(Some(dco));
    while !filters.is_empty() {
        for filter in &mut filters {
            let mut available_paths: StringList = StringList::new();
            let Some(cmd) = filter.as_deref() else { continue };
            if !async_query_available_blobs(cmd, &mut available_paths) {
                // Filter reported an error
                errs = 1;
                *filter = None;
                continue;
            }
            if available_paths.is_empty() {
                // Filter responded with no entries. That means the filter is
                // done and we can remove the filter from the list.
                *filter = None;
                continue;
            }

            // We store a list of all delayed paths. The filter just send us a
            // list of available paths. Remove them from the list.
            let counters: Vec<Option<CheckoutCounter>> = {
                let mut dco = state.delayed_checkout.borrow_mut();
                let paths = dco.as_mut().map(|dco| &mut dco.paths);
                let Some(paths) = paths else { BUG!("the delayed checkout is gone") };
                available_paths.strings().map(|path| paths.remove(path).and_then(|item| item.util)).collect()
            };

            for (path, counter) in available_paths.strings().zip(&counters) {
                let Some(counter) = counter else {
                    error!(
                        "external filter '{}' signaled that '{}' \
                         is now available although it has not been \
                         delayed earlier",
                        filter.as_deref().map_or(b("(null)".as_bytes()), b),
                        b(path)
                    );
                    errs |= 1;

                    // Do not ask the filter for available blobs, again, as the
                    // filter is likely buggy.
                    *filter = None;
                    continue;
                };
                let istate = state.istate.as_ref().unwrap_or_else(|| BUG!("a delayed checkout needs an index"));
                let Some(ce) = istate.file_exists(path, false) else {
                    errs = 1;
                    continue;
                };
                processed_paths += 1;
                if let Some(progress) = &mut progress {
                    progress.display(processed_paths);
                }
                errs |= checkout_entry(&ce, state, None, Some(counter));
                filtered_bytes += u64::from(ce.stat_data.get().size);
                if let Some(progress) = &mut progress {
                    progress.throughput(filtered_bytes);
                }
            }
        }
        filters.retain(Option::is_some);
    }
    if let Some(progress) = progress {
        progress.stop();
    }

    // At this point we should not have any delayed paths anymore.
    if let Some(dco) = state.delayed_checkout.take() {
        errs |= dco.paths.len() as i32;
        for path in dco.paths.strings() {
            error!("'{}' was not filtered properly", b(path));
        }
    }
    errs
}

pub fn update_ce_after_write(state: &Checkout, ce: &CacheEntry, st: &Stat) {
    if state.refresh_cache {
        let Some(istate) = &state.istate else { BUG!("no index to refresh") };
        istate.fill_stat_cache_info(ce, st);
        ce.set_flags(CE_UPDATE_IN_BASE);
        istate.mark_fsmonitor_invalid(ce);
        istate.mark_changed(CE_ENTRY_CHANGED);
    }
}

fn finish_write(ce: &CacheEntry, st: Option<Stat>, state: &Checkout, nr_checkouts: Option<&CheckoutCounter>) -> i32 {
    if state.refresh_cache {
        let Some(st) = st.or_else(|| lstat(ce.name())) else {
            return error_errno!("unable to stat just-written file {}", b(ce.name()));
        };
        update_ce_after_write(state, ce, &st);
    }
    if let Some(n) = nr_checkouts {
        n.set(n.get() + 1);
    }
    0
}

/// Note: `ca` is used (and required) iff the entry refers to a regular file.
fn write_entry(
    ce: &CacheEntry,
    mut output: Output<'_>,
    ca: Option<&ConvAttrs>,
    state: &Checkout,
    nr_checkouts: Option<&CheckoutCounter>,
) -> i32 {
    let meta = state.meta.with_blob(&ce.oid());
    let read_blob = || {
        let blob = read_blob_entry(ce);
        if blob.is_none() {
            error!("unable to read sha1 file of {} ({})", b(ce.name()), ce.oid());
        }
        blob
    };

    let new_blob = match ce.mode() & S_IFMT {
        S_IFLNK => {
            let Some(target) = read_blob() else { return -1 };
            // If we can't make a real symlink, write out a regular file entry
            // with the symlink destination as its contents.
            let r = state.istate.as_ref().map_or_else(the_repository, |istate| istate.repo);
            if r.has_symlinks() && !output.is_temp() {
                let target = target.split(|&c| c == 0).next().unwrap_or_default();
                if symlink(target, output.path()) != 0 {
                    return error_errno!("unable to create symlink {}", b(output.path()));
                }
                return finish_write(ce, None, state, nr_checkouts);
            }
            target
        }
        S_IFREG => {
            let Some(ca) = ca else { BUG!("no attributes for the file '{}'", b(ce.name())) };
            if let Some(filter) = get_stream_filter_ca(ca, &ce.oid())
                && let Ok(st) = streaming_write_entry(ce, &mut output, filter, state)
            {
                return finish_write(ce, st, state, nr_checkouts);
            }

            let dco_state = state.delayed_checkout.borrow().as_ref().map(|dco| dco.state);
            // We do not send the blob in case of a retry, so do not bother
            // reading it at all.
            let blob = if dco_state == Some(CeDelayState::Retry) {
                Vec::new()
            } else {
                let Some(blob) = read_blob() else { return -1 };
                blob
            };

            // Convert from git internal format to working tree format
            let converted = if dco_state.is_some_and(|s| s != CeDelayState::NoDelay) {
                let mut dco = state.delayed_checkout.take();
                let ret = async_convert_to_working_tree_ca(ca, ce.name(), &blob, Some(&meta), dco.as_mut());
                let item = dco.as_mut().and_then(|dco| dco.paths.lookup_mut(ce.name())).filter(|_| ret.is_some());
                let delayed = item.is_some();
                if let Some(item) = item {
                    item.util = Some(nr_checkouts.cloned().unwrap_or_default());
                }
                state.delayed_checkout.replace(dco);
                if delayed {
                    return 0;
                }
                ret
            } else {
                convert_to_working_tree_ca(ca, ce.name(), &blob, Some(&meta))
            };
            // Errors from convert are OK at this point. If the error would have
            // been fatal (e.g. filter is required), then we would have died
            // already.
            converted.unwrap_or(blob)
        }
        S_IFGITLINK => {
            if output.is_temp() {
                return error!("cannot create temporary submodule {}", b(ce.name()));
            }
            if mkdir(output.path(), 0o777) < 0 {
                return error!("cannot create submodule directory {}", b(output.path()));
            }
            if submodule_from_ce(ce).is_some() {
                return submodule_move_head(
                    ce.name(),
                    state.super_prefix.as_deref(),
                    None,
                    Some(ce.oid().to_string().as_bytes()),
                    if state.force { SUBMODULE_MOVE_HEAD_FORCE } else { 0 },
                );
            }
            return finish_write(ce, None, state, nr_checkouts);
        }
        _ => return error!("unknown file mode for {} in index", b(ce.name())),
    };

    let fd = output.open(ce);
    if fd < 0 {
        return error_errno!("unable to create file {}", b(output.path()));
    }
    let wrote = write_in_full(fd, &new_blob);
    let st = if output.is_temp() { None } else { fstat_checkout_output(fd, state) };
    close(fd);
    if !wrote {
        return error!(raw "unable to write file {}", b(output.path()));
    }
    finish_write(ce, st, state, nr_checkouts)
}

/// This is like `lstat()`, except it refuses to follow symlinks in the path,
/// after skipping `skiplen`.
fn check_path(path: &[u8], skiplen: usize) -> Option<Stat> {
    let slash = path.iter().rposition(|&c| c == b'/').unwrap_or(0);
    if !has_dirs_only_path(&path[..slash], skiplen) {
        set_errno(libc::ENOENT);
        return None;
    }
    lstat(path)
}

fn mark_colliding_entries(istate: &IndexState, ce: &CeRef, st: &Stat) {
    let trust_ino = the_repository().cfg().check_stat.get();
    ce.set_flags(CE_MATCHED);

    istate.ensure_full_index();
    for i in 0..istate.nr() {
        let dup = istate.ce(i);
        if dup.is(ce) {
            // Parallel checkout doesn't create the files in index order. So the
            // other side of the collision may appear after the given cache entry
            // in the array.
            if parallel_checkout_status() == PcStatus::Running {
                continue;
            }
            break;
        }
        if dup.has(CE_MATCHED | CE_VALID | CE_SKIP_WORKTREE) {
            continue;
        }
        if (trust_ino && dup.stat_data.get().compare(st) == 0) || paths_collide(ce.name(), dup.name()) {
            dup.set_flags(CE_MATCHED);
            break;
        }
    }
}

/// Writes the contents of `ce` out to the working tree.
///
/// With `topath`, instead of writing to the working tree file named by `ce`, a
/// temporary file is created by this function and its name is returned.
///
/// Callers can optionally pass the attributes (to avoid reloading them), when
/// `ce` refers to a regular file. Otherwise the attributes will be loaded
/// internally when (and if) needed.
pub fn checkout_entry_ca(
    ce: &CeRef,
    ca: Option<&ConvAttrs>,
    state: &Checkout,
    topath: Option<&mut Vec<u8>>,
    nr_checkouts: Option<&CheckoutCounter>,
) -> i32 {
    let ca_buf;
    let istate = state.istate.as_deref();
    if ce.has(CE_WT_REMOVE) {
        if topath.is_some() {
            // No content and thus no path to create, so we have no pathname to
            // return.
            BUG!("Can't remove entry to a path");
        }
        unlink_entry(ce, state.super_prefix.as_deref());
        return 0;
    }

    if let Some(topath) = topath {
        let ca = match ca {
            None if ce.is_reg() => {
                ca_buf = ConvAttrs::new(istate, ce.name());
                Some(&ca_buf)
            }
            ca => ca,
        };
        return write_entry(ce, Output::Temp(topath), ca, state, nr_checkouts);
    }

    let mut path = [&state.base_dir[..], ce.name()].concat();
    if let Some(st) = check_path(&path, state.base_dir.len()) {
        let Some(istate) = istate else { BUG!("a checkout needs an index") };
        let changed = istate.ie_match_stat(ce, &st, CE_MATCH_IGNORE_VALID | CE_MATCH_IGNORE_SKIP_WORKTREE);
        let is_dir = u32::from(st.st_mode) & S_IFMT == S_IFDIR;
        // Needs to be checked before !changed returns early, as the possibly
        // empty directory was not changed
        if submodule_from_ce(ce).is_some() {
            let new_head = ce.oid().to_string();
            let (old_head, flags) = if is_submodule_populated_gently(ce.name()).is_err() {
                if lstat(ce.name()).is_none() {
                    die!("could not stat file '{}'", b(ce.name()));
                }
                // As upstream, this leaves sockets and block devices alone, too.
                if u32::from(st.st_mode) & S_IFDIR == 0 {
                    unlink_or_warn(ce.name());
                }
                (None, 0)
            } else {
                (Some(&b"HEAD"[..]), if state.force { SUBMODULE_MOVE_HEAD_FORCE } else { 0 })
            };
            return submodule_move_head(
                ce.name(),
                state.super_prefix.as_deref(),
                old_head,
                Some(new_head.as_bytes()),
                flags,
            );
        }

        if changed == 0 {
            return 0;
        }
        if !state.force {
            if !state.quiet {
                eprintf!("{} already exists, no checkout\n", b(&path));
            }
            return -1;
        }
        if state.clone {
            mark_colliding_entries(istate, ce, &st);
        }

        // We unlink the old file, to get the new one with the right permissions
        // (including umask, which is nasty to emulate by hand - much easier to
        // let the system just do the right thing)
        if is_dir {
            // If it is a gitlink, leave it alone!
            if ce.is_gitlink() {
                return 0;
            }
            // We must avoid replacing submodules' leading directories with
            // symbolic links, lest recursive clones can write into arbitrary
            // locations.
            //
            // Technically, this logic is not limited to recursive clones, or for
            // that matter to submodules' paths colliding with symbolic links'
            // paths. Yet it strikes a balance in favor of simplicity, and if
            // paths are colliding, we might just as well keep the directories
            // during a clone.
            if state.clone && ce.mode() & S_IFMT == S_IFLNK {
                return 0;
            }
            remove_subtree(&mut path);
        } else if unlink(&path) != 0 {
            return error_errno!("unable to unlink old '{}'", b(&path));
        }
    } else if state.not_new {
        return 0;
    }

    create_directories(&path, state);

    let ca = match ca {
        None if ce.is_reg() => {
            ca_buf = ConvAttrs::new(istate, ce.name());
            Some(&ca_buf)
        }
        ca => ca,
    };
    if enqueue_checkout(ce, ca, nr_checkouts) {
        return 0;
    }
    write_entry(ce, Output::Path(&path), ca, state, nr_checkouts)
}

pub fn checkout_entry(
    ce: &CeRef,
    state: &Checkout,
    topath: Option<&mut Vec<u8>>,
    nr_checkouts: Option<&CheckoutCounter>,
) -> i32 {
    checkout_entry_ca(ce, None, state, topath, nr_checkouts)
}

/// Unlinks the last component and schedules the leading directories for removal,
/// such that empty directories get removed.
pub fn unlink_entry(ce: &CacheEntry, super_prefix: Option<&[u8]>) {
    if submodule_from_ce(ce).is_some() {
        // state.force is set at the caller.
        submodule_move_head(ce.name(), super_prefix, Some(b"HEAD"), None, SUBMODULE_MOVE_HEAD_FORCE);
    }
    if check_leading_path(ce.name(), true) != LeadingPath::Directory {
        return;
    }
    if remove_or_warn(ce.mode(), ce.name()) != 0 {
        return;
    }
    schedule_dir_for_removal(ce.name());
}

/// Removes a file, or a directory if `mode` is that of a submodule.
pub fn remove_or_warn(mode: u32, file: &[u8]) -> i32 {
    if s_isgitlink(mode) { rmdir_or_warn(file) } else { unlink_or_warn(file) }
}
