//! `git prune`. Ported from builtin/prune.c.

use crate::commit::SAVE_COMMIT_BUFFER;
use crate::date::parse_expiry_date;
use crate::dir::{read_dir, remove_dir_recursively};
use crate::hash::ObjectId;
use crate::object::s_isdir;
use crate::object_file::for_each_loose_file_in_source;
use crate::object_name::repo_get_oid;
use crate::pager::isatty;
use crate::parse_options::*;
use crate::parse_options_cb::{opt_dry_run, opt_expiry_date, opt_verbose};
use crate::progress::start_delayed_progress;
use crate::prune_packed::{PRUNE_PACKED_DRY_RUN, prune_packed_objects};
use crate::reachable::mark_reachable_objects;
use crate::replace_object::disable_replace_refs;
use crate::repository::{Repository, the_repository};
use crate::revision::{RevInfo, SEEN};
use crate::shallow::{PRUNE_SHOW_ONLY, is_repository_shallow, prune_shallow};
use crate::usage::{b, errno, strerror};
use crate::wrapper::{lstat, rmdir, unlink_or_warn};
use std::cell::Cell;
use std::sync::atomic::Ordering::Relaxed;

const USAGE: &[&str] = &["git prune [-n] [-v] [--progress] [--expire <time>] [--] [<head>...]"];

struct Prune {
    show_only: bool,
    verbose: bool,
    expire: u64,
    show_progress: bool,
    revs: RevInfo,
    initialized: bool,
}

impl Prune {
    fn expired(&self, mtime: i64) -> bool {
        mtime as u64 <= self.expire
    }

    fn prune_tmp_file(&self, fullpath: &[u8]) {
        let Some(st) = lstat(fullpath) else {
            error!(raw "Could not stat '{}'", b(fullpath));
            return;
        };
        if !self.expired(st.st_mtime) {
            return;
        }
        let is_dir = s_isdir(u32::from(st.st_mode));
        if self.show_only || self.verbose {
            printf!("Removing stale temporary {} {}\n", if is_dir { "directory" } else { "file" }, b(fullpath));
        }
        if self.show_only {
            return;
        }
        if is_dir {
            remove_dir_recursively(fullpath, 0);
        } else {
            unlink_or_warn(fullpath);
        }
    }

    fn perform_reachability_traversal(&mut self) {
        if self.initialized {
            return;
        }
        let mut progress =
            self.show_progress.then(|| start_delayed_progress(self.revs.repo, tr!("Checking connectivity"), 0));
        mark_reachable_objects(&mut self.revs, true, self.expire, progress.as_mut());
        if let Some(progress) = progress {
            progress.stop();
        }
        self.initialized = true;
    }

    fn is_object_reachable(&mut self, oid: &ObjectId) -> bool {
        self.perform_reachability_traversal();
        self.revs.repo.lookup_object(oid).is_some_and(|obj| obj.has(SEEN))
    }

    fn prune_object(&mut self, oid: &ObjectId, fullpath: &[u8]) {
        use crate::prune_packed::decision::{Action, prune};
        let reachable = self.is_object_reachable(oid);
        if reachable {
            return;
        }
        let Some(st) = lstat(fullpath) else {
            // report errors, but do not stop pruning
            error!(raw "Could not stat '{}'", b(fullpath));
            return;
        };
        let action = prune(reachable, st.st_mtime as u64, self.expire, self.show_only);
        if matches!(action, Action::Keep) {
            return;
        }
        if matches!(action, Action::Show) || self.verbose {
            let info = self.revs.repo.objects().object_info(oid);
            printf!("{} {}\n", oid, info.map_or("unknown", |(ty, _)| ty.name()));
        }
        if matches!(action, Action::Delete) {
            unlink_or_warn(fullpath);
        }
    }

    /// Write errors (particularly out of space) can result in
    /// failed temporary packs (and more rarely indexes and other
    /// files beginning with "tmp_") accumulating in the object
    /// and the pack directories.
    fn remove_temporary_files(&self, path: &[u8]) {
        let Some(dir) = read_dir(path) else {
            if errno() != libc::ENOENT {
                eprintf!("Unable to open directory {}: {}\n", b(path), strerror(errno()));
            }
            return;
        };
        for de in dir.filter(|de| de.name.starts_with(b"tmp_")) {
            self.prune_tmp_file(&mkpath!("{}/{}", b(path), b(&de.name)));
        }
    }
}

pub fn cmd_prune(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let repo = the_repository();
    let [show_only, verbose, exclude_promisor_objects] = std::array::from_fn(|_| Cell::new(false));
    let show_progress = Cell::new(None::<bool>);
    let expire = Cell::new(u64::MAX);
    let options = [
        opt_dry_run(&show_only, "do not remove, show only"),
        opt_verbose(&verbose, "report pruned objects"),
        opt_bool(0, "progress", &show_progress, "show progress"),
        opt_expiry_date(0, "expire", &expire, "expire objects older than <time>", parse_expiry_date),
        opt_bool(
            0,
            "exclude-promisor-objects",
            &exclude_promisor_objects,
            "limit traversal to objects outside promisor packfiles",
        ),
    ];

    SAVE_COMMIT_BUFFER.store(false, Relaxed);
    disable_replace_refs();

    parse_options(&mut args, prefix, &options, USAGE, 0);

    let mut revs = RevInfo::new(repo, prefix);
    if repo.repository_format_precious_objects.get() {
        die!("cannot prune in a precious-objects repo");
    }

    for name in &args {
        let Some(oid) = repo_get_oid(repo, name) else { die!(raw "unrecognized argument: {}", b(name)) };
        revs.add_pending_object(Some(repo.parse_object_or_die(&oid, Some(name))), b"");
    }

    if exclude_promisor_objects.get() {
        repo.fetch_if_missing.set(false);
        revs.exclude_promisor_objects = true;
    }
    let show_only = show_only.get();
    let state = std::cell::RefCell::new(Prune {
        show_only,
        verbose: verbose.get(),
        expire: expire.get(),
        show_progress: show_progress.get().unwrap_or_else(|| isatty(2)),
        revs,
        initialized: false,
    });

    for_each_loose_file_in_source(
        repo.objects().source(),
        Some(&mut |oid, path| {
            state.borrow_mut().prune_object(oid, path);
            0
        }),
        Some(&mut |basename, path| {
            if basename.starts_with(b"tmp_obj_") {
                state.borrow().prune_tmp_file(path);
            } else {
                eprintf!("bad sha1 file: {}\n", b(path));
            }
            0
        }),
        Some(&mut |_, path| {
            if !show_only {
                rmdir(path);
            }
            0
        }),
    );
    let mut state = state.into_inner();

    prune_packed_objects(repo, if show_only { PRUNE_PACKED_DRY_RUN } else { 0 });
    let objects = repo.objects().source().base().path().to_vec();
    state.remove_temporary_files(&objects);
    state.remove_temporary_files(&mkpath!("{}/pack", b(&objects)));

    if is_repository_shallow(repo) {
        state.perform_reachability_traversal();
        prune_shallow(if show_only { PRUNE_SHOW_ONLY } else { 0 });
    }
    0
}
