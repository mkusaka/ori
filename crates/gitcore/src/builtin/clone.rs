//! `git clone`. Ported from builtin/clone.c.
//!
//! Copyright (c) 2007 Kristian Høgsberg <krh@redhat.com>,
//!               2008 Daniel Barkalow <barkalow@iabervon.org>
//!
//! Based on git-commit.sh by Junio C Hamano and Linus Torvalds
//!
//! Clone a repository into a different directory that does not yet exist.

use std::cell::{Cell, RefCell};

use crate::abspath::{absolute_path, is_absolute_path};
use crate::advice::{Advice, advice_enabled, detach_advice};
use crate::branch::install_branch_config;
use crate::bundle::read_bundle_header;
use crate::bundle_uri::{fetch_bundle_list, fetch_bundle_uri};
use crate::commit::lookup_commit_or_die;
use crate::config::*;
use crate::connected::{CheckConnectedOptions, check_connected};
use crate::convert::CheckoutMetadata;
use crate::copy::copy_file_with_time;
use crate::cstdlib::atoi;
use crate::dir::{git_url_basename, is_empty_dir, strip_dir_trailing_slashes};
use crate::environment::{fspathcmp, git_default_config};
use crate::hook::{RunHooksOpt, run_hooks_opt};
use crate::list_objects_filter_options::*;
use crate::lockfile::{LOCK_DIE_ON_ERROR, LockFile};
use crate::odb::compute_alternate_path;
use crate::parse_options::*;
use crate::parse_options_cb::*;
use crate::path::{normalize_path, safe_create_leading_directories};
use crate::pkt_line::packet_trace_identity;
use crate::read_cache::COMMIT_LOCK;
use crate::refs::iterator::IterStatus;
use crate::refs::*;
use crate::refspec::{Refspec, TAG_REFSPEC};
use crate::remote::*;
use crate::repository::{ObjectStorageFormat, RefStorageFormat, Repository, the_repository};
use crate::run_command::{ChildProcess, run_command};
use crate::setup::*;
use crate::stdio::{atexit, exit};
use crate::strbuf;
use crate::string_list::StringList;
use crate::transport::*;
use crate::tree::parse_tree_indirect;
use crate::tree_walk::TreeDesc;
use crate::unpack_trees::{UnpackTreesOptions, oneway_merge, unpack_trees};
use crate::usage::{b, errno, set_errno};
use crate::wrapper::*;
use crate::{dir_iterator, sigchain};

const USAGE: &[&str] = &["git clone [<options>] [--] <repo> [<dir>]"];

// Overall FIXMEs:
//  - respect DB_ENVIRONMENT for .git/objects.
//
// Implementation notes:
//  - dropping use-separate-remote and no-separate-remote compatibility

/// What to remove unless the clone succeeds. Set once each, as signal handlers
/// need them.
mod junk {
    use super::sigchain;
    use crate::dir::{REMOVE_DIR_KEEP_TOPLEVEL, remove_dir_recursively};
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU8, Ordering::SeqCst};

    /// A directory, and whether it existed before.
    type Junk = OnceLock<(Vec<u8>, bool)>;

    pub static WORK_TREE: Junk = Junk::new();
    pub static GIT_DIR: Junk = Junk::new();

    pub const LEAVE_REPO: u8 = 1;
    pub const LEAVE_ALL: u8 = 2;
    pub static MODE: AtomicU8 = AtomicU8::new(0);

    pub fn remove() {
        match MODE.load(SeqCst) {
            LEAVE_REPO => {
                warning!(
                    "Clone succeeded, but checkout failed.\n\
                     You can inspect what was checked out with 'git status'\n\
                     and retry with 'git restore --source=HEAD :/'\n"
                );
                return;
            }
            LEAVE_ALL => return,
            _ => {} // proceed to removal
        }
        for (path, existed) in [&GIT_DIR, &WORK_TREE].into_iter().filter_map(OnceLock::get) {
            remove_dir_recursively(path, if *existed { REMOVE_DIR_KEEP_TOPLEVEL } else { 0 });
        }
    }

    /// Like upstream's, not async-signal-safe: a signal in the middle of an
    /// allocation can block the process.
    pub extern "C" fn remove_on_signal(signo: i32) {
        crate::gettext::in_signal();
        remove();
        sigchain::pop_and_raise(signo);
    }
}

/// `get_repo_path()`: the absolute path of the repository or bundle that `repo`
/// stands for, and whether it is a bundle.
fn get_repo_path(repo: &[u8]) -> Option<(Vec<u8>, bool)> {
    for suffix in ["/.git", "", ".git/.git", ".git"] {
        let path = [repo, suffix.as_bytes()].concat();
        let Some(st) = stat(&path) else { continue };
        if s_isdir(st.st_mode) && is_git_directory(&path) {
            return Some((absolute_path(&path), false));
        } else if s_isreg(st.st_mode) && st.st_size > 8 {
            // Is it a "gitfile"?
            let fd = open(&path, libc::O_RDONLY, 0);
            if fd < 0 {
                continue;
            }
            let mut signature = [0; 8];
            let len = read_in_full(fd, &mut signature);
            close(fd);
            if len == 8
                && signature == *b"gitdir: "
                && let Some(dst) = read_gitfile(&path)
            {
                return Some((absolute_path(&dst), false));
            }
        }
    }
    [".bundle", ""]
        .iter()
        .map(|suffix| [repo, suffix.as_bytes()].concat())
        .find(|path| stat(path).is_some_and(|st| s_isreg(st.st_mode)))
        .map(|path| (absolute_path(&path), true))
}

/// Reads the objects/info/alternates file of the source repository.
///
/// Instead of copying bit-for-bit from the original, we need to append to
/// existing entries so that the already created one via "clone -s" is not lost,
/// and also to turn entries with paths relative to the original absolute, so that
/// they can be used in the new repository.
fn read_alternates(alternates: &mut Vec<Vec<u8>>, src_repo: &[u8]) {
    let path = xstrfmt!("{}/objects/info/alternates", b(src_repo));
    let Some(mut input) = fopen_read(&path) else {
        if errno() == libc::ENOENT {
            return;
        }
        die_errno!("could not read alternates file '{}'", b(&path));
    };
    let mut line = Vec::new();
    while strbuf::getline(&mut line, &mut input) {
        if line.is_empty() || line[0] == b'#' {
            continue;
        }
        let line = strbuf::until_nul(&line);
        if is_absolute_path(line) {
            alternates.push(line.to_vec());
            continue;
        }
        match normalize_path(&xstrfmt!("{}/objects/{}", b(src_repo), b(line))) {
            Some(abs_path) => alternates.push(abs_path),
            None => warning!("skipping invalid relative alternate: {}/{}", b(src_repo), b(line)),
        }
    }
}

fn mkdir_if_missing(pathname: &[u8]) {
    if mkdir(pathname, 0o777) == 0 {
        return;
    }
    if errno() != libc::EEXIST {
        die_errno!("failed to create directory '{}'", b(pathname));
    }
    match stat(pathname) {
        None => die_errno!("failed to stat '{}'", b(pathname)),
        Some(st) if !s_isdir(st.st_mode) => die!("{} exists and is not a directory", b(pathname)),
        Some(_) => {}
    }
}

fn is_using_default_object_storage_format(repo_path: &[u8]) -> bool {
    let mut format = RepositoryFormat::default();
    format.read(&[&get_common_dir(repo_path).0[..], b"/config"].concat());
    format.object_storage_format == ObjectStorageFormat::Files && format.object_storage_payload.is_none()
}

fn find_remote_branch(refs: &[RefPtr], branch: &[u8]) -> Option<RefPtr> {
    ["refs/heads/", "refs/tags/"]
        .iter()
        .find_map(|prefix| find_ref_by_name(refs, &[prefix.as_bytes(), branch].concat()))
}

fn write_remote_refs(local_refs: &[RefPtr]) {
    let mut t = get_main_ref_store(the_repository()).transaction_begin(REF_TRANSACTION_FLAG_INITIAL);
    let mut err = Vec::new();
    for r in local_refs {
        if let Some(peer) = r.peer()
            && t.create(&peer.name, RefValue::Oid(&r.old_oid.get()), 0, None, &mut err).is_err()
        {
            die!("{}", b(&err));
        }
    }
    if t.commit(&mut err).is_err() {
        die!("{}", b(&err));
    }
}

fn write_followtags(refs: &[RefPtr], msg: &[u8]) {
    let repo = the_repository();
    for ref_ in refs {
        let oid = ref_.old_oid.get();
        if ref_.name.starts_with(b"refs/tags/") && !ref_.name.ends_with(b"^{}") && repo.objects().has_object(&oid, 0) {
            get_main_ref_store(repo).update_ref(Some(msg), &ref_.name, &oid, None, 0, ActionOnErr::Die);
        }
    }
}

fn git_sparse_checkout_init(repo: &[u8]) -> bool {
    let mut cmd = ChildProcess { git_cmd: true, ..Default::default() };
    cmd.arg("-C").arg(repo).args(["sparse-checkout", "set"]);

    // We must apply the setting in the current process
    // for the later checkout to use the sparse-checkout file.
    the_repository().cfg().apply_sparse_checkout.set(true);

    if run_command(&mut cmd) != 0 {
        error!("failed to initialize sparse-checkout");
        return false;
    }
    true
}

fn dissociate_from_references() {
    let alternates = crate::path::repo_git_path(the_repository(), "objects/info/alternates");
    if access(&alternates, libc::F_OK) != 0 {
        return;
    }
    let mut cmd = ChildProcess { git_cmd: true, no_stdin: true, ..Default::default() };
    cmd.args(["repack", "-a", "-d"]);
    if run_command(&mut cmd) != 0 {
        die!("cannot repack to clean up");
    }
    if unlink(&alternates) != 0 && errno() != libc::ENOENT {
        die_errno!("cannot unlink temporary alternates file");
    }
}

fn path_exists(path: &[u8]) -> bool {
    stat(path).is_some()
}

fn set_config(key: &str, value: &[u8]) {
    repo_config_set(the_repository(), key.as_bytes(), Some(value));
}

/// What to check out, and how it came to be.
struct Heads {
    /// The branch or tag that HEAD will point at.
    our: Option<RefPtr>,
    /// The HEAD of the remote repository.
    remote: Option<RefPtr>,
    unborn: Option<Vec<u8>>,
}

struct CloneOptions {
    no_checkout: Cell<bool>,
    bare: Cell<bool>,
    mirror: Cell<bool>,
    single_branch: Cell<Option<bool>>,
    local: Cell<Option<bool>>,
    no_hardlinks: Cell<bool>,
    shared: Cell<bool>,
    tags: Cell<bool>,
    shallow_submodules: Cell<bool>,
    /// Unless the configuration does not mention it.
    config_reject_shallow: Cell<Option<bool>>,
    config_filter_submodules: Cell<Option<bool>>,
    /// clone.defaultRemoteName, until `--origin` is known.
    remote_name: RefCell<Option<Vec<u8>>>,
    branch: RefCell<OptString>,
    verbosity: Cell<i32>,
    required_reference: RefCell<StringList>,
    optional_reference: RefCell<StringList>,
    max_jobs: Cell<i32>,
    recurse_submodules: RefCell<StringList>,
    remote_submodules: Cell<bool>,
    filter_options: RefCell<ListObjectsFilterOptions>,
}

impl CloneOptions {
    fn new() -> CloneOptions {
        let mut filter_options = ListObjectsFilterOptions::default();
        filter_options.allow_auto_filter = true;
        CloneOptions {
            no_checkout: Cell::new(false),
            bare: Cell::new(false),
            mirror: Cell::new(false),
            single_branch: Cell::new(None),
            local: Cell::new(None),
            no_hardlinks: Cell::new(false),
            shared: Cell::new(false),
            tags: Cell::new(true), // default enabled
            shallow_submodules: Cell::new(false),
            config_reject_shallow: Cell::new(None),
            config_filter_submodules: Cell::new(None),
            remote_name: RefCell::default(),
            branch: RefCell::default(),
            verbosity: Cell::new(0),
            required_reference: RefCell::default(),
            optional_reference: RefCell::default(),
            max_jobs: Cell::new(-1),
            recurse_submodules: RefCell::default(),
            remote_submodules: Cell::new(false),
            filter_options: RefCell::new(filter_options),
        }
    }

    /// `git_clone_config()`
    fn config(&self, k: &[u8], v: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
        match k {
            b"clone.defaultremotename" => match v {
                None => return config_error_nonbool(k),
                Some(v) => *self.remote_name.borrow_mut() = Some(v.to_vec()),
            },
            b"clone.rejectshallow" => self.config_reject_shallow.set(Some(git_config_bool(k, v))),
            b"clone.filtersubmodules" => self.config_filter_submodules.set(Some(git_config_bool(k, v))),
            _ => {}
        }
        git_default_config(k, v, kvi)
    }

    fn read_config(&self) {
        repo_config(Some(the_repository()), &mut |k, v, kvi| self.config(k, v, kvi));
    }

    fn write_config(&self, config: &StringList) {
        for parameter in config.strings() {
            let written = git_config_parse_parameter(parameter, &mut |k, v, kvi| {
                // give git_clone_config a chance to write config values back to the
                // environment, since repo_config_set_multivar_gently only deals with
                // config-file writes
                match self.config(k, v, kvi) {
                    0 => {
                        let value = Some(v.unwrap_or(b"true"));
                        repo_config_set_multivar_gently(the_repository(), k, value, ValuePattern::Never, false)
                    }
                    failed => failed,
                }
            });
            if written < 0 {
                die!("unable to write parameters to config file");
            }
        }
    }

    fn collect_alternates(&self, local_source_repo: Option<&[u8]>) -> Vec<Vec<u8>> {
        let mut alternates = Vec::new();
        for (references, required) in [(&self.required_reference, true), (&self.optional_reference, false)] {
            for reference in references.borrow().strings() {
                match compute_alternate_path(reference) {
                    Ok(ref_git) => alternates.push([&ref_git[..], b"/objects"].concat()),
                    Err(err) if required => die!("{}", b(&err)),
                    Err(err) => eprintf!(_("info: Could not add alternate for '{}': {}\n"), b(reference), b(&err)),
                }
            }
        }
        if let Some(local_source_repo) = local_source_repo {
            let commondir = get_common_dir(local_source_repo).0;
            if self.shared.get() {
                alternates.push([&commondir[..], b"/objects"].concat());
            } else {
                read_alternates(&mut alternates, &commondir);
            }
        }
        alternates
    }

    fn copy_or_link_directory(&self, src: &[u8], dest: &[u8], src_repo: &[u8]) {
        // Refuse copying directories by default which aren't owned by us. The
        // code that performs either the copying or hardlinking is not prepared
        // to handle various edge cases where an adversary may for example
        // racily swap out files for symlinks. This can cause us to
        // inadvertently use the wrong source file.
        //
        // Furthermore, even if we were prepared to handle such races safely,
        // creating hardlinks across user boundaries is an inherently unsafe
        // operation as the hardlinked files can be rewritten at will by the
        // potentially-untrusted user. We thus refuse to do so by default.
        die_upon_dubious_ownership(None, None, Some(src_repo));

        mkdir_if_missing(dest);

        let Some(mut iter) = dir_iterator::dir_iterator_begin(src, dir_iterator::DIR_ITERATOR_PEDANTIC) else {
            if errno() == libc::ENOTDIR {
                if lstat(src).is_some_and(|st| s_islnk(st.st_mode)) {
                    die!("'{}' is a symlink, refusing to clone with --local", b(src));
                }
                set_errno(libc::ENOTDIR);
            }
            die_errno!("failed to start iterator over '{}'", b(src));
        };

        loop {
            match iter.advance() {
                IterStatus::Ok => {}
                IterStatus::Done => break,
                _ => die!("failed to iterate over '{}'", b(&[src, b"/"].concat())),
            }
            let relative_path = iter.relative_path();
            let src = [src, b"/", relative_path].concat();
            let dest = [dest, b"/", relative_path].concat();

            if s_islnk(iter.st.st_mode) {
                die!("symlink '{}' exists, refusing to clone with --local", b(relative_path));
            }
            if s_isdir(iter.st.st_mode) {
                mkdir_if_missing(&dest);
                continue;
            }

            // Alternates were already handled earlier.
            if fspathcmp(relative_path, b"info/alternates").is_eq() {
                continue;
            }

            if unlink(&dest) != 0 && errno() != libc::ENOENT {
                die_errno!("failed to unlink '{}'", b(&dest));
            }
            if !self.no_hardlinks.get() {
                if link(&src, &dest) == 0 {
                    // Sanity-check whether the created hardlink
                    // actually links to the expected file now. This
                    // catches time-of-check-time-of-use bugs in
                    // case the source file was meanwhile swapped.
                    let Some(st) = lstat(&dest) else { die!("hardlink cannot be checked at '{}'", b(&dest)) };
                    let identity =
                        |st: &libc::stat| (st.st_mode, st.st_ino, st.st_dev, st.st_size, st.st_uid, st.st_gid);
                    if identity(&st) != identity(&iter.st) {
                        die!("hardlink different from source at '{}'", b(&dest));
                    }
                    continue;
                }
                if self.local.get() == Some(true) {
                    die_errno!("failed to create link '{}'", b(&dest));
                }
                self.no_hardlinks.set(true);
            }
            if !copy_file_with_time(the_repository(), &dest, &src, 0o666) {
                die_errno!("failed to copy file to '{}'", b(&dest));
            }
        }
    }

    fn clone_local(&self, src_repo: &[u8], dest_repo: &[u8]) {
        if !self.shared.get() {
            let objects = |repo: &[u8]| [&get_common_dir(repo).0[..], b"/objects"].concat();
            self.copy_or_link_directory(&objects(src_repo), &objects(dest_repo), src_repo);
        }
        if self.verbosity.get() >= 0 {
            eprintf!(_("done.\n"));
        }
    }

    fn wanted_peer_refs(&self, wants_head: bool, refs: &[RefPtr], refspec: &Refspec) -> RefList {
        let mut local_refs = RefList::new();
        let single_branch = self.single_branch.get() == Some(true);
        let mut only = None;
        if wants_head {
            let head = find_ref_by_name(refs, b"HEAD").map(|head| copy_ref(&head));
            if single_branch {
                only = Some(guess_remote_head(head.as_ref(), refs, REMOTE_GUESS_HEAD_QUIET));
            }
            local_refs.extend(head);
        } else if single_branch {
            let branch = find_remote_branch(refs, self.branch.borrow().as_deref().unwrap_or_default());
            only = Some(branch.map(|branch| copy_ref(&branch)).into_iter().collect());
        }
        for item in &refspec.items {
            get_fetch_map(only.as_deref().unwrap_or(refs), item, &mut local_refs, false);
        }
        local_refs
    }

    fn update_remote_refs(
        &self,
        refs: &[RefPtr],
        mapped_refs: &[RefPtr],
        remote_head_points_at: Option<&RefPtr>,
        branch_top: &[u8],
        msg: &[u8],
        transport: &mut Transport,
        check_connectivity: bool,
    ) {
        if check_connectivity {
            let self_contained = transport.smart_options().is_some_and(|options| options.self_contained_and_connected);
            let mut lockfiles = transport.pack_lockfiles.strings();
            let lockfile = match (self_contained, lockfiles.next(), lockfiles.next()) {
                (true, Some(lockfile), None) => Some(lockfile),
                _ => None,
            };
            let opt = CheckConnectedOptions {
                self_contained_pack_lockfile: lockfile,
                progress: transport.progress,
                ..Default::default()
            };
            // Skip anything missing a peer_ref, which we are not
            // actually going to write a ref for.
            let mut oids = mapped_refs.iter().filter(|ref_| ref_.peer().is_some()).map(|ref_| ref_.old_oid.get());
            if check_connected(the_repository(), &mut || oids.next(), &opt) != 0 {
                die!("remote did not send all necessary objects");
            }
        }

        if !refs.is_empty() {
            write_remote_refs(mapped_refs);
            if self.single_branch.get() == Some(true) && self.tags.get() {
                write_followtags(refs, msg);
            }
        }

        if !self.bare.get()
            && let Some(peer) = remote_head_points_at.and_then(|head| head.peer())
        {
            let head_ref = [branch_top, b"HEAD"].concat();
            if get_main_ref_store(the_repository()).update_symref(&head_ref, &peer.name, Some(msg)) < 0 {
                die!("unable to update {}", b(&head_ref));
            }
        }
    }

    fn update_head(&self, detach: bool, heads: &Heads, remote_name: &[u8], msg: &[u8]) {
        let refs = get_main_ref_store(the_repository());
        let update = |oid, flags| refs.update_ref(Some(msg), b"HEAD", oid, None, flags, ActionOnErr::Die);
        let point_at = |name: &[u8]| {
            if refs.update_symref(b"HEAD", name, None) < 0 {
                die!("unable to update HEAD");
            }
        };
        if let Some(our) = &heads.our {
            if !detach && let Some(head) = our.name.strip_prefix(b"refs/heads/") {
                // Local default branch link
                point_at(&our.name);
                if !self.bare.get() {
                    update(&our.old_oid.get(), 0);
                    install_branch_config(0, head, Some(remote_name), &our.name);
                }
            } else {
                // --branch specifies a non-branch (i.e. tags), detach HEAD
                let c = lookup_commit_or_die(&our.old_oid.get(), &our.name);
                update(&c.object.oid, REF_NO_DEREF);
            }
        } else if let Some(remote) = &heads.remote {
            // We know remote HEAD points to a non-branch, or
            // HEAD points to a branch but we don't know which one.
            // Detach HEAD in all these cases.
            update(&remote.old_oid.get(), REF_NO_DEREF);
        } else if let Some(unborn) = &heads.unborn
            && let Some(head) = unborn.strip_prefix(b"refs/heads/")
        {
            // Unborn head from remote; same as "our" case above except
            // that we have no ref to update.
            point_at(unborn);
            if !self.bare.get() {
                install_branch_config(0, head, Some(remote_name), unborn);
            }
        }
    }

    fn checkout(
        &self,
        submodule_progress: bool,
        filter_submodules: bool,
        ref_storage_format: RefStorageFormat,
        object_storage_format: ObjectStorageFormat,
    ) -> i32 {
        if self.no_checkout.get() {
            return 0;
        }
        let repo = the_repository();
        let Ok(head) = get_main_ref_store(repo).resolve_ref_unsafe(b"HEAD", RESOLVE_REF_READING) else {
            warning!("remote HEAD refers to nonexistent ref, unable to checkout");
            return 0;
        };
        let oid = head.oid;
        let head = if head.name == b"HEAD" {
            if advice_enabled(Advice::DetachedHead) {
                detach_advice(oid.to_string().as_bytes());
            }
            None
        } else if head.name.starts_with(b"refs/heads/") {
            Some(head.name)
        } else {
            die!("HEAD not found below refs/heads!");
        };

        // We need to be in the new work tree for the checkout
        setup_work_tree(repo);

        let mut lock_file = LockFile::new();
        repo.hold_locked_index(&mut lock_file, LOCK_DIE_ON_ERROR);

        let index = repo.index();
        let mut opts = UnpackTreesOptions::new(index.clone());
        opts.dst_index = Some(index.clone());
        opts.update = true;
        opts.merge = true;
        opts.clone = true;
        opts.preserve_ignored = false;
        opts.func = Some(Box::new(oneway_merge));
        opts.verbose_update = self.verbosity.get() >= 0;
        opts.meta = CheckoutMetadata::new(head.as_deref(), Some(&oid), None);

        let Some(tree) = parse_tree_indirect(repo, &oid) else { die!("unable to parse commit {}", oid) };
        if tree.parse(repo) < 0 {
            exit(128);
        }
        let buffer = tree.buffer().unwrap_or_default();
        if unpack_trees(&[TreeDesc::new(repo.hash_algo(), &buffer)], &opts) < 0 {
            die!("unable to checkout working tree");
        }

        if !index.write_locked(&mut lock_file, COMMIT_LOCK) {
            die!("unable to write new index file");
        }

        let mut hook_opt = RunHooksOpt::force_serial();
        hook_opt.args = vec![repo.hash_algo().null_oid().to_string().into(), oid.to_string().into(), b"1".to_vec()];
        let err = run_hooks_opt(Some(repo), "post-checkout", hook_opt);
        if err != 0 || self.recurse_submodules.borrow().is_empty() {
            return err;
        }
        self.update_submodules(submodule_progress, filter_submodules, ref_storage_format, object_storage_format)
    }

    fn update_submodules(
        &self,
        progress: bool,
        filter: bool,
        ref_storage_format: RefStorageFormat,
        object_storage_format: ObjectStorageFormat,
    ) -> i32 {
        let mut cmd = ChildProcess { git_cmd: true, ..Default::default() };
        cmd.args(["submodule", "update", "--require-init", "--recursive"]);
        if self.shallow_submodules.get() {
            cmd.arg("--depth=1");
        }
        if self.max_jobs.get() != -1 {
            cmd.arg(format!("--jobs={}", self.max_jobs.get()));
        }
        if progress {
            cmd.arg("--progress");
        }
        if self.verbosity.get() < 0 {
            cmd.arg("--quiet");
        }
        if self.remote_submodules.get() {
            cmd.args(["--remote", "--no-fetch"]);
        }
        if ref_storage_format != RefStorageFormat::Unknown {
            cmd.arg(format!("--ref-storage-format={}", ref_storage_format.name()));
        }
        if object_storage_format != ObjectStorageFormat::Unknown {
            cmd.arg(format!("--object-storage-format={}", object_storage_format.name()));
        }
        let mut filter_options = self.filter_options.borrow_mut();
        if filter && filter_options.choice != ListObjectsFilterChoice::Disabled {
            cmd.arg(xstrfmt!("--filter={}", b(filter_options.expand_spec())));
        }
        match self.single_branch.get() {
            Some(true) => _ = cmd.arg("--single-branch"),
            Some(false) => _ = cmd.arg("--no-single-branch"),
            None => {}
        }
        run_command(&mut cmd)
    }

    fn write_refspec_config(
        &self,
        remote_name: &[u8],
        src_ref_prefix: &str,
        our_head_points_at: Option<&RefPtr>,
        remote_head_points_at: Option<&RefPtr>,
        branch_top: &[u8],
    ) {
        let mirror = self.mirror.get();
        if self.bare.get() && !mirror {
            return;
        }
        let value = if self.single_branch.get() == Some(true) && !mirror {
            if let (Some(branch), Some(our)) = (&*self.branch.borrow(), our_head_points_at) {
                if our.name.starts_with(b"refs/tags/") {
                    xstrfmt!("+{}:{}", b(&our.name), b(&our.name))
                } else {
                    xstrfmt!("+{}:{}{}", b(&our.name), b(branch_top), b(branch))
                }
            } else if let Some(remote_head) = remote_head_points_at {
                let Some(head) = remote_head.name.strip_prefix(b"refs/heads/") else {
                    BUG!("remote HEAD points at non-head?")
                };
                xstrfmt!("+{}:{}{}", b(&remote_head.name), b(branch_top), b(head))
            } else {
                // otherwise, the next "git fetch" will
                // simply fetch from HEAD without updating
                // any remote-tracking branch, which is what
                // we want.
                return;
            }
        } else {
            xstrfmt!("+{}*:{}*", src_ref_prefix, b(branch_top))
        };
        // Configure the remote
        let repo = the_repository();
        let key = xstrfmt!("remote.{}.fetch", b(remote_name));
        repo_config_set_multivar(repo, &key, Some(&value), ValuePattern::Regex(b"^$"), false);
        if mirror {
            repo_config_set(repo, &xstrfmt!("remote.{}.mirror", b(remote_name)), Some(b"true"));
        }
    }

    /// Adds the settings that make the submodules follow the clone.
    fn configure_submodules(&self, config: &mut StringList) {
        let mut submodules = self.recurse_submodules.borrow_mut();
        if submodules.is_empty() {
            return;
        }
        // remove duplicates
        submodules.sort_u();

        // NEEDSWORK: In a multi-working-tree world, this needs to be
        // set in the per-worktree config.
        for pathspec in submodules.strings() {
            config.append(xstrfmt!("submodule.active={}", b(pathspec)));
        }
        if the_repository().config_get_bool("submodule.stickyrecursiveclone") == Some(true) {
            config.append("submodule.recurse=true");
        }

        let required = !self.required_reference.borrow().is_empty();
        let optional = !self.optional_reference.borrow().is_empty();
        if required && optional {
            die!("clone --recursive is not compatible with both --reference and --reference-if-able");
        }
        if required || optional {
            config.append("submodule.alternateLocation=superproject");
            config.append(format!("submodule.alternateErrorStrategy={}", if required { "die" } else { "info" }));
        }
    }
}

/// Runs `fetch` with `the_repository()` matching the cloned repository. The state
/// of the remotes is kept.
fn with_cloned_repository(git_dir: &[u8], work_tree: Option<&[u8]>, fetch: impl FnOnce(&'static Repository)) {
    let repo = the_repository();
    let state = repo.remote_state.take();
    repo.clear();
    if repo.init(git_dir, work_tree) {
        fetch(repo);
    } else {
        warning!("failed to initialize the repo, skipping bundle URI");
    }
    repo.remote_state.replace(state);
}

pub fn cmd_clone(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let repository = the_repository();
    let opts = CloneOptions::new();
    let string = || RefCell::<OptString>::new(None);
    let list = || RefCell::new(StringList::default());
    let [template, depth, since, origin, real_git_dir, bundle_uri, revision] = std::array::from_fn(|_| string());
    let [ref_storage_format_uri, object_storage_format_uri] = std::array::from_fn(|_| string());
    let upload_pack: RefCell<OptString> = RefCell::new(Some(b"git-upload-pack".to_vec()));
    let [not, config, server_options] = std::array::from_fn(|_| list());
    let [progress, option_reject_shallow, option_filter_submodules] = [const { Cell::new(None) }; 3];
    let [sparse_checkout, dissociate] = [const { Cell::new(false) }; 2];
    let family = Cell::new(TransportFamily::All);

    packet_trace_identity(b"clone");

    opts.read_config();

    let mut options = Vec::from(opt_verbosity(&opts.verbosity));
    options.extend([
        opt_bool(0, "progress", &progress, "force progress reporting"),
        opt_bool(0, "reject-shallow", &option_reject_shallow, "don't clone shallow repository"),
        opt_bool(b'n', "no-checkout", &opts.no_checkout, "don't create a checkout"),
        opt_bool(0, "bare", &opts.bare, "create a bare repository"),
        opt_hidden_bool(0, "naked", &opts.bare, "create a bare repository"),
        opt_bool(0, "mirror", &opts.mirror, "create a mirror repository (implies --bare)"),
        opt_bool(b'l', "local", &opts.local, "to clone from a local repository"),
        opt_bool(0, "no-hardlinks", &opts.no_hardlinks, "don't use local hardlinks, always copy"),
        opt_bool(b's', "shared", &opts.shared, "setup as shared repository"),
        opt_callback(0, "recurse-submodules", "pathspec", "initialize submodules in the clone", |_, arg, unset| {
            let mut submodules = opts.recurse_submodules.borrow_mut();
            if unset {
                submodules.clear();
            } else {
                submodules.append(arg.unwrap_or(b"."));
            }
            0
        })
        .flags(PARSE_OPT_OPTARG),
        opt_alias(0, "recursive", "recurse-submodules"),
        opt_integer(b'j', "jobs", &opts.max_jobs, "number of submodules cloned in parallel"),
        opt_string(0, "template", &template, "template-directory", "directory from which templates will be used"),
        opt_string_list(0, "reference", &opts.required_reference, "repo", "reference repository"),
        opt_string_list(0, "reference-if-able", &opts.optional_reference, "repo", "reference repository"),
        opt_bool(0, "dissociate", &dissociate, "use --reference only while cloning"),
        opt_string(b'o', "origin", &origin, "name", "use <name> instead of 'origin' to track upstream"),
        opt_string(b'b', "branch", &opts.branch, "branch", "checkout <branch> instead of the remote's HEAD"),
        opt_string(0, "revision", &revision, "rev", "clone single revision <rev> and check out"),
        opt_string(b'u', "upload-pack", &upload_pack, "path", "path to git-upload-pack on the remote"),
        opt_string(0, "depth", &depth, "depth", "create a shallow clone of that depth"),
        opt_string(0, "shallow-since", &since, "time", "create a shallow clone since a specific time"),
        opt_string_list(0, "shallow-exclude", &not, "ref", "deepen history of shallow clone, excluding ref"),
        opt_bool(0, "single-branch", &opts.single_branch, "clone only one branch, HEAD or --branch"),
        opt_bool(0, "tags", &opts.tags, "clone tags, and make later fetches not to follow them"),
        opt_bool(0, "shallow-submodules", &opts.shallow_submodules, "any cloned submodules will be shallow"),
        opt_string(0, "separate-git-dir", &real_git_dir, "gitdir", "separate git dir from working tree"),
        opt_string(
            0,
            "ref-storage-format",
            &ref_storage_format_uri,
            "format",
            "specify the reference storage format to use",
        ),
        opt_string(
            0,
            "object-storage-format",
            &object_storage_format_uri,
            "format",
            "specify the object storage format to use",
        ),
        opt_alias(0, "ref-format", "ref-storage-format").flags(PARSE_OPT_HIDDEN),
        opt_string_list(b'c', "config", &config, "key=value", "set config inside the new repository"),
        opt_string_list(0, "server-option", &server_options, "server-specific", "option to transmit"),
    ]);
    options.extend(opt_ipversion(&family, TransportFamily::Ipv4, TransportFamily::Ipv6));
    options.extend([
        opt_parse_list_objects_filter(&opts.filter_options),
        opt_bool(0, "also-filter-submodules", &option_filter_submodules, "apply partial clone filters to submodules"),
        opt_bool(
            0,
            "remote-submodules",
            &opts.remote_submodules,
            "any cloned submodules will use their remote-tracking branch",
        ),
        opt_bool(0, "sparse", &sparse_checkout, "initialize sparse-checkout file to include only files at root"),
        opt_string(
            0,
            "bundle-uri",
            &bundle_uri,
            "uri",
            "a URI for downloading bundles before fetching from origin remote",
        ),
    ]);

    let argc = parse_options(&mut args, prefix, &options, USAGE, 0);
    if argc > 2 {
        usage_msg_opt(tr!("Too many arguments."), USAGE, &options);
    }
    if argc == 0 {
        usage_msg_opt(tr!("You must specify a repository to clone."), USAGE, &options);
    }
    drop(options);

    let [template, depth, since, origin] = [template, depth, since, origin].map(RefCell::into_inner);
    let [real_git_dir, bundle_uri, revision] = [real_git_dir, bundle_uri, revision].map(RefCell::into_inner);
    let [ref_storage_format_uri, object_storage_format_uri] =
        [ref_storage_format_uri, object_storage_format_uri].map(RefCell::into_inner);
    let [not, mut config, server_options] = [not, config, server_options].map(RefCell::into_inner);
    let real_git_dir = real_git_dir.as_deref();
    let option_branch = opts.branch.borrow().clone();
    let option_branch = option_branch.as_deref();
    let filtered = opts.filter_options.borrow().choice != ListObjectsFilterChoice::Disabled;

    let deepen = depth.is_some() || since.is_some() || !not.is_empty();
    // Submodules are told what this is, too.
    let single_branch = opts.single_branch.get().unwrap_or(deepen);
    opts.single_branch.set(Some(single_branch));

    let ref_storage_format = ref_storage_format_uri.as_deref().map_or(RefStorageFormat::Unknown, |uri| {
        match RefStorageFormat::by_uri(uri).0 {
            RefStorageFormat::Unknown => die!("unknown ref storage format '{}'", b(uri)),
            format => format,
        }
    });
    let object_storage_format = object_storage_format_uri.as_deref().map_or(ObjectStorageFormat::Unknown, |uri| {
        match ObjectStorageFormat::by_uri(uri).0 {
            ObjectStorageFormat::Unknown => die!("unknown object storage format '{}'", b(uri)),
            format => format,
        }
    });

    if opts.mirror.get() {
        opts.bare.set(true);
        opts.tags.set(false);
    }
    let bare = opts.bare.get();
    if bare {
        if real_git_dir.is_some() {
            die!("options '{}' and '{}' cannot be used together", "--bare", "--separate-git-dir");
        }
        opts.no_checkout.set(true);
    }

    if bundle_uri.is_some() && deepen {
        die!(
            "options '{}' and '{}' cannot be used together",
            "--bundle-uri",
            "--depth/--shallow-since/--shallow-exclude"
        );
    }

    let repo_name = &args[0][..];
    let found = get_repo_path(repo_name);
    let mut is_bundle = found.as_ref().is_some_and(|(_, is_bundle)| *is_bundle);
    let (repo, display_repo) = if found.is_some() {
        let repo = absolute_path(repo_name);
        (repo.clone(), repo)
    } else if repo_name.contains(&b':') {
        (repo_name.to_vec(), transport_anonymize_url(repo_name))
    } else {
        die!("repository '{}' does not exist", b(repo_name));
    };

    // no need to be strict, transport_set_option() will validate it again
    if let Some(depth) = depth.as_deref()
        && atoi(depth) < 1
    {
        die!("depth {} is not a positive number", b(depth));
    }

    let mut dir = args.get(1).cloned().unwrap_or_else(|| git_url_basename(repo_name, is_bundle, bare));
    strip_dir_trailing_slashes(&mut dir);

    let dest_exists = path_exists(&dir);
    if dest_exists && !is_empty_dir(&dir) {
        die!("destination path '{}' already exists and is not an empty directory.", b(&dir));
    }
    let real_dest_exists = real_git_dir.is_some_and(|real_git_dir| {
        let exists = path_exists(real_git_dir);
        if exists && !is_empty_dir(real_git_dir) {
            die!("repository path '{}' already exists and is not an empty directory.", b(real_git_dir));
        }
        exists
    });

    let reflog_msg = xstrfmt!("clone: from {}", b(&display_repo));

    let work_tree_env = if bare { None } else { getenv("GIT_WORK_TREE") };
    if let Some(work_tree) = &work_tree_env
        && path_exists(work_tree)
    {
        die!("working tree '{}' already exists.", b(work_tree));
    }
    let mut git_dir = if bare || work_tree_env.is_some() { dir.clone() } else { xstrfmt!("{}/.git", b(&dir)) };
    let work_tree = if bare { None } else { Some(work_tree_env.unwrap_or_else(|| dir.clone())) };
    let work_tree = work_tree.as_deref();

    atexit(junk::remove);
    sigchain::push_common(junk::remove_on_signal);

    if let Some(work_tree) = work_tree {
        if safe_create_leading_directories(None, work_tree).is_err() {
            die_errno!("could not create leading directories of '{}'", b(work_tree));
        }
        if !dest_exists && mkdir(work_tree, 0o777) != 0 {
            die_errno!("could not create work tree dir '{}'", b(work_tree));
        }
        _ = junk::WORK_TREE.set((work_tree.to_vec(), dest_exists));
    }
    _ = junk::GIT_DIR.set(match real_git_dir {
        Some(real_git_dir) => (real_git_dir.to_vec(), real_dest_exists),
        None => (git_dir.clone(), dest_exists),
    });
    if safe_create_leading_directories(None, &git_dir).is_err() {
        die!("could not create leading directories of '{}'", b(&git_dir));
    }

    if opts.verbosity.get() >= 0 {
        if bare {
            eprintf!(_("Cloning into bare repository '{}'...\n"), b(&dir));
        } else {
            eprintf!(_("Cloning into '{}'...\n"), b(&dir));
        }
    }

    opts.configure_submodules(&mut config);

    // Initialize the repository, but skip initializing the reference
    // database. We do not yet know about the object format of the
    // repository, and reference backends may persist that information into
    // their on-disk data structures.
    create_repository(
        repository,
        &CreateRepository {
            git_dir: &git_dir,
            real_git_dir,
            worktree: work_tree,
            template_dir: template.as_deref(),
            ref_storage_format_uri: ref_storage_format_uri.as_deref(),
            object_storage_format_uri: object_storage_format_uri.as_deref(),
            ..Default::default()
        },
    );
    if let Some(real_git_dir) = real_git_dir {
        git_dir = real_git_dir.to_vec();
    }

    // We have a chicken-and-egg situation between initializing the refdb
    // and spawning transport helpers:
    //
    //   - Initializing the refdb requires us to know about the object
    //     format. We thus have to spawn the transport helper to learn
    //     about it.
    //
    //   - The transport helper may want to access the Git repository. But
    //     because the refdb has not been initialized, we don't have "HEAD"
    //     or "refs/". Thus, the helper cannot find the Git repository.
    //
    // Ideally, we would have structured the helper protocol such that it's
    // mandatory for the helper to first announce its capabilities without
    // yet assuming a fully initialized repository. Like that, we could
    // have added a "lazy-refdb-init" capability that announces whether the
    // helper is ready to handle not-yet-initialized refdbs. If any helper
    // didn't support them, we would have fully initialized the refdb with
    // the SHA1 object format, but later on bailed out if we found out that
    // the remote repository used a different object format.
    //
    // But we didn't, and thus we use the following workaround to partially
    // initialize the repository's refdb such that it can be discovered by
    // Git commands. To do so, we:
    //
    //   - Create an invalid HEAD ref pointing at "refs/heads/.invalid".
    //
    //   - Create the "refs/" directory.
    //
    //   - Set up the ref storage format and repository version as
    //     required.
    //
    // This is sufficient for Git commands to discover the Git directory.
    let set_version = |algo| {
        let formats = (repository.ref_storage_format.get(), repository.object_storage_format.get());
        initialize_repository_version(repository, algo, formats.0, formats.1, true);
    };
    set_version(None);
    refs_create_refdir_stubs(repository, &git_dir, None);

    // additional config can be injected with -c, make sure it's included
    // after init_db, which clears the entire config environment.
    opts.write_config(&config);

    // re-read config after init_db and write_config to pick up any config
    // injected by --template and --config, respectively.
    opts.read_config();

    // The options on the command line override the configuration.
    let reject_shallow = option_reject_shallow.get().or(opts.config_reject_shallow.get()) == Some(true);
    let filter_submodules = option_filter_submodules.get().or(opts.config_filter_submodules.get()) == Some(true);

    // Exit if the user seems to be doing something silly with submodule
    // filter flags (but not with filter configs, as those should be
    // set-and-forget).
    if option_filter_submodules.get() == Some(true) {
        if !filtered {
            die!("the option '{}' requires '{}'", "--also-filter-submodules", "--filter");
        }
        if opts.recurse_submodules.borrow().is_empty() {
            die!("the option '{}' requires '{}'", "--also-filter-submodules", "--recurse-submodules");
        }
    }

    // apply the remote name provided by --origin only after this second
    // call to git_config, to ensure it overrides all config-based values.
    let remote_name = origin.or_else(|| opts.remote_name.take()).unwrap_or_else(|| b"origin".to_vec());
    let remote_name = &remote_name[..];
    if !valid_remote_name(remote_name) {
        die!("'{}' is not a valid remote name", b(remote_name));
    }

    let src_ref_prefix = if opts.mirror.get() { "refs/" } else { "refs/heads/" };
    let mut branch_top = Vec::new();
    if bare {
        branch_top.extend_from_slice(src_ref_prefix.as_bytes());
        set_config("core.bare", b"true");
    } else if revision.is_none() {
        branch_top = xstrfmt!("refs/remotes/{}/", b(remote_name));
    }

    repo_config_set(repository, &xstrfmt!("remote.{}.url", b(remote_name)), Some(&repo));
    if !opts.tags.get() {
        repo_config_set(repository, &xstrfmt!("remote.{}.tagOpt", b(remote_name)), Some(b"--no-tags"));
    }

    let Some(remote) = remote_get_early(Some(remote_name)) else {
        die!("'{}' is not a valid remote name", b(remote_name));
    };
    if revision.is_none() {
        remote.fetch.borrow_mut().append(&xstrfmt!("+{}*:{}*", src_ref_prefix, b(&branch_top)));
    }

    let url = remote.url.borrow()[0].clone();
    let path = get_repo_path(&url).map(|(path, bundle)| {
        is_bundle = bundle;
        path
    });
    let mut local_path = path.as_deref().filter(|_| opts.local.get() != Some(false) && !is_bundle);
    if let Some(path) = local_path {
        if depth.is_some() {
            warning!("--depth is ignored in local clones; use file:// instead.");
        }
        if since.is_some() {
            warning!("--shallow-since is ignored in local clones; use file:// instead.");
        }
        if !not.is_empty() {
            warning!("--shallow-exclude is ignored in local clones; use file:// instead.");
        }
        if filtered {
            warning!("--filter is ignored in local clones; use file:// instead.");
        }
        if access(&[path, b"/shallow"].concat(), libc::F_OK) == 0 {
            if reject_shallow {
                die!("source repository is shallow, reject to clone.");
            }
            if opts.local.get() == Some(true) {
                warning!("source repository is shallow, ignoring --local");
            }
            local_path = None;
        }
    }

    // Local clones copy or hardlink the object directory of the source repository
    // into the destination. This only works when both repositories use the "files"
    // object storage format.
    if let Some(path) = local_path
        && (!is_using_default_object_storage_format(path) || !is_using_default_object_storage_format(&git_dir))
    {
        if opts.local.get() == Some(true) {
            die!("cannot perform local clone with non-default object storage format");
        }
        warning!("falling back to non-local clone because of non-default object storage format");
        local_path = None;
    }

    if opts.local.get() == Some(true) && local_path.is_none() {
        warning!("--local is ignored");
    }

    create_object_database(repository, &opts.collect_alternates(local_path));

    let mut transport = Transport::new(remote, Some(path.as_deref().unwrap_or(&url)));
    transport.set_verbosity(opts.verbosity.get(), progress.get());
    transport.family = family.get();
    transport.cloning = true;

    if is_bundle && let Some((fd, header)) = read_bundle_header(path.as_deref().unwrap_or_default()) {
        if fd > 0 {
            close(fd);
        }
        if header.filter.choice != ListObjectsFilterChoice::Disabled {
            die!("cannot clone from filtered bundle");
        }
    }

    transport.set_option(TRANS_OPT_KEEP, Some(b"yes"));

    die_for_incompatible_opts(&[(revision.is_some(), "--revision"), (option_branch.is_some(), "--branch")]);
    die_for_incompatible_opts(&[(revision.is_some(), "--revision"), (opts.mirror.get(), "--mirror")]);

    if reject_shallow {
        transport.set_option(TRANS_OPT_REJECT_SHALLOW, Some(b"1"));
    }
    if depth.is_some() {
        transport.set_option(TRANS_OPT_DEPTH, depth.as_deref());
    }
    if since.is_some() {
        transport.set_option(TRANS_OPT_DEEPEN_SINCE, since.as_deref());
    }
    if !not.is_empty() {
        transport.set_deepen_not(&not);
    }
    let mut wants_head = true;
    if single_branch {
        transport.set_option(TRANS_OPT_FOLLOWTAGS, Some(b"1"));
        if option_branch.is_some() {
            wants_head = false;
        }
    }

    if let Some(upload_pack) = upload_pack.borrow().as_deref() {
        transport.set_option(TRANS_OPT_UPLOADPACK, Some(upload_pack));
    }
    if !server_options.is_empty() {
        transport.server_options = Some(server_options);
    }

    if filtered {
        let spec = opts.filter_options.borrow_mut().expand_spec().to_vec();
        transport.set_option(TRANS_OPT_LIST_OBJECTS_FILTER, Some(&spec));
        transport.set_option(TRANS_OPT_FROM_PROMISOR, Some(b"1"));
    }

    if !deepen
        && !filtered
        && let Some(options) = transport.smart_options()
    {
        options.check_self_contained_and_connected = true;
    }

    if let Some(revision) = &revision {
        opts.tags.set(false);
        opts.single_branch.set(Some(false));
        wants_head = false;
        remote.fetch.borrow_mut().append(revision);
    }

    if opts.tags.get() || option_branch.is_some() {
        // Add tags refspec when user asked for tags (implicitly) or
        // specified --branch, whose argument might be a tag.
        remote.fetch.borrow_mut().append(TAG_REFSPEC.as_bytes());
    }

    let mut ls_refs_options = TransportLsRefsOptions::default();
    remote.fetch.borrow().ref_prefixes(&mut ls_refs_options.ref_prefixes);
    if let Some(branch) = option_branch {
        expand_ref_prefix(&mut ls_refs_options.ref_prefixes, branch);
    }

    // As part of transport_get_remote_refs() the server tells us the hash
    // algorithm, which we require to initialize the repo. But calling that
    // function without any ref prefix, will cause the server to announce
    // all known refs. If the argument passed to --revision was a hex oid,
    // ref_prefixes will be empty so we fall back to asking about HEAD to
    // reduce traffic from the server.
    if wants_head || ls_refs_options.ref_prefixes.is_empty() {
        ls_refs_options.ref_prefixes.push(b"HEAD".to_vec());
    }

    let refs = transport.get_remote_refs(Some(&mut ls_refs_options));

    // Now that we know what algorithm the remote side is using, let's set
    // ours to the same thing.
    set_version(Some(transport.hash_algo));
    repository.set_hash_algo(transport.hash_algo);
    create_reference_database(repository, None, true);
    set_have_repository();

    // Before fetching from the remote, download and install bundle
    // data from the --bundle-uri option.
    if let Some(bundle_uri) = &bundle_uri {
        with_cloned_repository(&git_dir, work_tree, |repo| {
            let (failed, has_heuristic) = fetch_bundle_uri(repo, bundle_uri);
            if failed != 0 {
                warning!("failed to fetch objects from bundle URI '{}'", b(bundle_uri));
            } else if has_heuristic {
                repo_config_set_gently(repo, b"fetch.bundleuri", Some(bundle_uri));
            }
        });
    } else {
        // Populate transport.bundles. We might get nothing.
        transport.get_remote_bundle_uri();
        if !transport.bundles.is_empty() {
            with_cloned_repository(&git_dir, work_tree, |repo| {
                if fetch_bundle_list(repo, &mut transport.bundles) != 0 {
                    warning!("failed to fetch advertised bundles");
                }
            });
        }
    }

    let mapped_refs =
        if refs.is_empty() { RefList::new() } else { opts.wanted_peer_refs(wants_head, &refs, &remote.fetch.borrow()) };

    // transport_get_remote_refs() may return refs with null sha-1
    // in mapped_refs (see [`Transport::get_remote_refs`]).
    // In that case we need fetch it early because
    // remote_head code below relies on it.
    //
    // for normal clones, transport_get_remote_refs() should
    // return reliable ref set, we can delay cloning until after
    // remote HEAD check.
    let complete_refs_before_fetch = mapped_refs.is_empty() || !refs.iter().any(|ref_| ref_.old_oid.get().is_null());
    let fetch_refs = |transport: &mut Transport| {
        if transport.fetch_refs(&mapped_refs) != 0 {
            die!("remote transport reported error");
        }
    };
    if !complete_refs_before_fetch && local_path.is_none() {
        fetch_refs(&mut transport);
    }

    let mut heads = Heads { our: None, remote: find_ref_by_name(&refs, b"HEAD"), unborn: None };
    let remote_head_points_at =
        guess_remote_head(heads.remote.as_ref(), &mapped_refs, REMOTE_GUESS_HEAD_QUIET).into_iter().next();

    if let Some(branch) = option_branch {
        heads.our = find_remote_branch(&mapped_refs, branch);
        if heads.our.is_none() {
            die!("Remote branch {} not found in upstream {}", b(branch), b(remote_name));
        }
    } else if let Some(revision) = &revision {
        heads.our = mapped_refs.first().cloned();
        if heads.our.is_none() {
            die!("Remote revision {} not found in upstream {}", b(revision), b(remote_name));
        }
    } else if remote_head_points_at.is_some() {
        heads.our.clone_from(&remote_head_points_at);
    } else if heads.remote.is_none() {
        if mapped_refs.is_empty() {
            warning!("You appear to have cloned an empty repository.");
            opts.no_checkout.set(true);
        }
        let target = ls_refs_options
            .unborn_head_target
            .take()
            .filter(|target| check_refname_format(target, 0) && target.starts_with(b"refs/heads/"));
        let unborn =
            target.unwrap_or_else(|| [&b"refs/heads/"[..], &repo_default_branch_name(repository, false)].concat());

        // We may have selected a local default branch name "foo",
        // and even though the remote's HEAD does not point there,
        // it may still have a "foo" branch. If so, set it up so
        // that we can follow the usual checkout code later.
        //
        // Note that for an empty repo we'll already have set
        // no_checkout above, which would work against us here.
        // But for an empty repo, find_remote_branch() can never find
        // a match.
        heads.our = find_remote_branch(&mapped_refs, &unborn[b"refs/heads/".len()..]);
        heads.unborn = Some(unborn);
    }

    if revision.is_none() {
        opts.write_refspec_config(
            remote_name,
            src_ref_prefix,
            heads.our.as_ref(),
            remote_head_points_at.as_ref(),
            &branch_top,
        );
    }

    if filtered {
        partial_clone_register(remote_name, &mut opts.filter_options.borrow_mut());
    }

    if let Some(path) = local_path {
        opts.clone_local(path, &git_dir);
    } else if !mapped_refs.is_empty() && complete_refs_before_fetch {
        fetch_refs(&mut transport);
    }

    opts.update_remote_refs(
        &refs,
        &mapped_refs,
        remote_head_points_at.as_ref(),
        &branch_top,
        &reflog_msg,
        &mut transport,
        local_path.is_none(),
    );

    opts.update_head(revision.is_some(), &heads, remote_name, &reflog_msg);

    // We want to show progress for recursive submodule clones iff
    // we did so for the main clone. But only the transport knows
    // the final decision for this flag, so we need to rescue the value
    // before we free the transport.
    let submodule_progress = transport.progress;

    transport.unlock_pack();
    transport.disconnect();

    if dissociate.get() {
        repository.objects().close();
        dissociate_from_references();
    }

    if sparse_checkout.get() && !git_sparse_checkout_init(&dir) {
        return 1;
    }

    junk::MODE.store(junk::LEAVE_REPO, std::sync::atomic::Ordering::SeqCst);
    let err = opts.checkout(submodule_progress, filter_submodules, ref_storage_format, object_storage_format);
    junk::MODE.store(junk::LEAVE_ALL, std::sync::atomic::Ordering::SeqCst);
    err
}
