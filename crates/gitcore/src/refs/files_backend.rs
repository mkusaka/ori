//! The files backend: loose references, overlaid on packed ones, and reflogs.
//! Ported from refs/files-backend.c.

use super::internal::*;
use super::iterator::*;
use super::packed_backend::{
    is_packed_transaction_needed, packed_ref_store_init, packed_refs_lock, packed_refs_size, packed_refs_unlock,
};
use super::ref_cache::{RefCache, RefDir, cache_ref_iterator_begin};
use super::*;
use crate::abspath::{absolute_path, realpath};
use crate::chdir_notify::{self, reparent_relative_path};
use crate::config::repo_config;
use crate::copy::copy_file;
use crate::cstdlib::StrCase;
use crate::dir::{REMOVE_DIR_EMPTY_ONLY, get_dtype, read_dir, remove_dir_recursively, remove_path};
use crate::dir_iterator::{DIR_ITERATOR_SORTED, DirIterator, dir_iterator_begin};
use crate::environment::FSYNC_COMPONENT_REFERENCE;
use crate::hash::HashAlgo;
use crate::hex::parse_oid_hex;
use crate::ident::git_committer_info;
use crate::lockfile::{LOCK_DIE_ON_ERROR, LOCK_NO_DEREF, LockFile, unable_to_lock_message};
use crate::parse::strtoumax;
use crate::path::{ScldError, adjust_shared_perm, normalize_path, safe_create_dir, safe_create_leading_directories};
use crate::stdio::Stream;
use crate::strbuf;
use crate::usage::set_errno;
use crate::wrapper::*;
use crate::write_or_die::fsync_component;
use std::any::Any;
use std::cell::OnceCell;
use std::collections::HashMap;
use std::rc::Rc;

// Backend-specific flags of an update.

/// The loose reference is to be pruned.
const REF_IS_PRUNING: u32 = 1 << 4;
/// The reference should be deleted.
const REF_DELETING: u32 = 1 << 5;
/// The lock file has the new value and needs to be committed.
const REF_NEEDS_COMMIT: u32 = 1 << 6;
/// The update was via an update to HEAD.
const REF_UPDATE_VIA_HEAD: u32 = 1 << 8;
/// The reference has been deleted and its parent directories may need cleanup.
const REF_DELETED_RMDIR: u32 = 1 << 9;
/// The log-only update has been created by `split_head_update()`.
const REF_LOG_VIA_SPLIT: u32 = 1 << 14;

struct RefLock {
    ref_name: Vec<u8>,
    lk: LockFile,
    old_oid: ObjectId,
    /// Number of updates that use the lock.
    count: u32,
}

/// Options for writing references. They are read lazily, so that we don't have
/// to access the configuration to open a store.
struct WriteOptions {
    log_all_ref_updates: Option<LogRefsConfig>,
    prefer_symlink_refs: bool,
}

struct FilesRefStore {
    store_flags: u32,
    gitcommondir: RefCell<Vec<u8>>,
    loose: RefCell<Option<Rc<RefCache>>>,
    packed_ref_store: Refs,
    write_options: OnceCell<WriteOptions>,
    notify: Cell<usize>,
}

pub(crate) fn files_ref_store_init(
    repo: &'static Repository,
    payload: Option<&[u8]>,
    gitdir: &[u8],
    flags: u32,
) -> Refs {
    let (refdir, ref_common_dir, _) = refs_compute_filesystem_location(gitdir, payload);
    let be = FilesRefStore {
        store_flags: flags,
        packed_ref_store: packed_ref_store_init(repo, &ref_common_dir, flags),
        gitcommondir: RefCell::new(ref_common_dir),
        loose: RefCell::default(),
        write_options: OnceCell::new(),
        notify: Cell::new(0),
    };
    let ref_store = RefStore::alloc(repo, &refdir, Box::new(be));
    let refs = files_downcast(ref_store, 0, "init");
    refs.notify.set(chdir_notify::register(|old_cwd, new_cwd| {
        ref_store.set_gitdir(&reparent_relative_path(old_cwd, new_cwd, ref_store.gitdir()));
        let gitcommondir = reparent_relative_path(old_cwd, new_cwd, &refs.gitcommondir.borrow());
        refs.gitcommondir.replace(gitcommondir);
    }));
    ref_store
}

/// The backend of a store, which must be of this type and support at least
/// `required_flags`.
fn files_downcast(ref_store: Refs, required_flags: u32, caller: &str) -> &'static FilesRefStore {
    let Some(refs) = ref_store.be.as_any().downcast_ref::<FilesRefStore>() else {
        BUG!("ref_store is type \"{}\" not \"files\" in {}", ref_store.backend_name(), caller)
    };
    if refs.store_flags & required_flags != required_flags {
        BUG!("operation {} requires abilities 0x{:x}, but only have 0x{:x}", caller, required_flags, refs.store_flags);
    }
    refs
}

/// Parses the contents of a loose reference. Returns what follows the object
/// name; FETCH_HEAD has additional data there. The error is an `errno`.
pub(crate) fn parse_loose_ref_contents<'a>(
    algo: HashAlgo,
    buf: &'a [u8],
    oid: &mut ObjectId,
    referent: &mut Vec<u8>,
    type_: &mut u32,
) -> Result<&'a [u8], i32> {
    // Upstream works on a C string.
    let buf = &buf[..buf.iter().position(|&c| c == 0).unwrap_or(buf.len())];
    if let Some(mut target) = buf.strip_prefix(b"ref:") {
        while let Some((_, rest)) = target.split_first().filter(|(c, _)| isspace(**c)) {
            target = rest;
        }
        referent.clear();
        referent.extend_from_slice(target);
        *type_ |= REF_ISSYMREF;
        return Ok(b"");
    }
    match parse_oid_hex(buf, algo) {
        Some((value, trailing)) if trailing.first().is_none_or(|&c| isspace(c)) => {
            *oid = value;
            Ok(trailing)
        }
        _ => {
            *type_ |= REF_ISBROKEN;
            Err(libc::EINVAL)
        }
    }
}

/// Creates a file at `path` with `f`, which returns whether it succeeded and
/// sets `errno` otherwise. Leading directories are created on ENOENT, and empty
/// directories in the way are removed on EISDIR; then `f` is called again. This
/// is repeated a few times in case we are racing with another process that is
/// cleaning up. The result and `errno` are those of the last call.
fn raceproof_create_file(repo: &'static Repository, path: &[u8], f: &mut dyn FnMut(&[u8]) -> bool) -> bool {
    // If another process is racily creating directories that conflict with us,
    // we don't want to fight against it.
    let mut remove_directories_remaining = 1;
    let mut create_directories_remaining = 3;
    'retry_fn: loop {
        if f(path) {
            return true;
        }
        let save_errno = errno();
        if save_errno == libc::EISDIR && remove_directories_remaining > 0 {
            remove_directories_remaining -= 1;
            if remove_dir_recursively(path, REMOVE_DIR_EMPTY_ONLY) == 0 {
                continue;
            }
        } else if save_errno == libc::ENOENT && create_directories_remaining > 0 {
            create_directories_remaining -= 1;
            loop {
                match safe_create_leading_directories(Some(repo), path) {
                    Ok(()) => continue 'retry_fn,
                    Err(ScldError::Vanished) if create_directories_remaining > 0 => create_directories_remaining -= 1,
                    Err(_) => break,
                }
            }
        }
        set_errno(save_errno);
        return false;
    }
}

const REMOVE_EMPTY_PARENTS_REF: u32 = 0x01;
const REMOVE_EMPTY_PARENTS_REFLOG: u32 = 0x02;

/// To avoid cross device rename errors, the temporary renamed log must live in
/// logs/refs, which may be a symbolic link.
const TMP_RENAMED_LOG: &[u8] = b"refs/.tmp-renamed-log";

fn close_ref_gently(lock: &mut RefLock) -> bool {
    lock.lk.close()
}

fn commit_ref(lock: &mut RefLock) -> bool {
    let path = lock.lk.locked_path();
    if lstat(&path).is_some_and(|st| s_isdir(st.st_mode)) {
        // Hopefully the directory is empty. If this fails, committing will also
        // fail and will report the problem.
        remove_dir_recursively(&path, REMOVE_DIR_EMPTY_ONLY);
    }
    lock.lk.commit()
}

/// Drops one use of the lock and releases it after the last one.
fn unlock_ref(slot: &mut Option<RefLock>) {
    if let Some(lock) = slot {
        lock.count -= 1;
        if lock.count == 0 {
            lock.lk.rollback();
            *slot = None;
        }
    }
}

/// Writes `oid` into the open lock file and closes it.
fn write_ref_to_lockfile(lock: &mut RefLock, oid: &ObjectId, err: &mut Vec<u8>) -> RefResult {
    let fd = lock.lk.fd();
    if !write_in_full(fd, oid.to_string().as_bytes())
        || !write_in_full(fd, b"\n")
        || fsync_component(FSYNC_COMPONENT_REFERENCE, fd) < 0
        || !close_ref_gently(lock)
    {
        addf!(*err, "couldn't write '{}'", b(lock.lk.path()));
        return Err(RefTransactionError::Generic);
    }
    Ok(())
}

fn create_ref_symlink(lock: &RefLock, target: &[u8]) -> bool {
    static WARNED: OnceLock<()> = OnceLock::new();
    let ref_path = lock.lk.locked_path();
    unlink(&ref_path);
    let ok = symlink(target, &ref_path) == 0;
    if !ok {
        eprintf!("no symlink - falling back to symbolic ref\n");
    }
    WARNED.get_or_init(|| {
        warning!(
            "'core.preferSymlinkRefs=true' is nominated for removal.\n\
             hint: The use of symbolic links for symbolic refs is deprecated\n\
             hint: and will be removed in Git 3.0. The configuration that\n\
             hint: tells Git to use them is thus going away. You can unset\n\
             hint: it with:\n\
             hint:\n\
             hint:\tgit config unset core.preferSymlinkRefs\n\
             hint:\n\
             hint: Git will then use the textual symref format instead."
        );
    });
    ok
}

fn create_symref_lock(lock: &mut RefLock, target: &[u8], err: &mut Vec<u8>) -> RefResult {
    let fp = lock.lk.fdopen();
    fp.printf(format_args!("ref: {}\n", b(target)));
    if fp.error() {
        addf!(*err, "unable to write to {}: {}", b(lock.lk.path()), strerror(errno()));
        return Err(RefTransactionError::Generic);
    }
    Ok(())
}

fn log_ref_write_fd(fd: i32, old_oid: &ObjectId, new_oid: &ObjectId, committer: Option<&[u8]>, msg: &[u8]) -> bool {
    let committer = committer.map_or_else(|| git_committer_info(0), <[u8]>::to_vec);
    let mut sb = xstrfmt!("{} {} {}", old_oid, new_oid, b(&committer));
    if !msg.is_empty() {
        sb.push(b'\t');
        sb.extend_from_slice(msg);
    }
    sb.push(b'\n');
    write_in_full(fd, &sb)
}

/// Calls `f` for the entry in `line`, unless it is corrupt.
fn show_one_reflog_ent(
    refs: Refs,
    refname: &[u8],
    line: &[u8],
    f: &mut dyn FnMut(&ReflogEnt<'_>) -> i32,
) -> Option<i32> {
    // old SP new SP name <email> SP time TAB msg LF
    let algo = refs.repo.hash_algo();
    let line = line.strip_suffix(b"\n").map(|_| line)?;
    let (old_oid, p) = parse_oid_hex(line, algo)?;
    let (new_oid, p) = parse_oid_hex(p.strip_prefix(b" ")?, algo)?;
    let p = p.strip_prefix(b" ")?;
    // The following is a C string upstream.
    let p = &p[..p.iter().position(|&c| c == 0).unwrap_or(p.len())];
    let email_end = p.iter().position(|&c| c == b'>')? + 1;
    let time = p[email_end..].strip_prefix(b" ")?;
    let (timestamp, len) = strtoumax(time, 10);
    let message = &time[len..];
    let [b' ', sign @ (b'+' | b'-'), tz @ ..] = message else { return None };
    let digits = tz.get(..4).filter(|_| timestamp != 0)?;
    if !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    // More digits may follow, which count as well.
    let tz_value = strtoumax(tz, 10).0 as i32;
    let msg = &tz[4..];
    Some(f(&ReflogEnt {
        refname,
        old_oid,
        new_oid,
        committer: &p[..email_end],
        timestamp,
        tz: if *sign == b'-' { tz_value.wrapping_neg() } else { tz_value },
        msg: msg.strip_prefix(b"\t").unwrap_or(msg),
    }))
}

struct FilesRefIterator {
    iter0: Box<dyn RefIterator>,
    repo: &'static Repository,
    flags: u32,
}

impl RefIterator for FilesRefIterator {
    fn advance(&mut self) -> IterStatus {
        loop {
            let ok = self.iter0.advance();
            if ok != IterStatus::Ok {
                return ok;
            }
            let r = self.iter0.current();
            if self.flags & REFS_FOR_EACH_PER_WORKTREE_ONLY != 0
                && parse_worktree_ref(r.name).0 != RefWorktreeType::Current
            {
                continue;
            }
            const DANGLING: u32 = REF_ISSYMREF | REF_ISBROKEN;
            if self.flags & REFS_FOR_EACH_OMIT_DANGLING_SYMREFS != 0 && r.flags & DANGLING == DANGLING {
                continue;
            }
            if self.flags & REFS_FOR_EACH_INCLUDE_BROKEN == 0
                && !ref_resolves_to_object(r.name, self.repo, &r.oid, r.flags)
            {
                continue;
            }
            return IterStatus::Ok;
        }
    }

    fn seek(&mut self, refname: &[u8], flags: u32) -> bool {
        self.iter0.seek(refname, flags)
    }

    fn current(&self) -> Reference<'_> {
        self.iter0.current()
    }
}

struct FilesReflogIterator {
    dir_iterator: DirIterator,
    null: ObjectId,
}

impl RefIterator for FilesReflogIterator {
    fn advance(&mut self) -> IterStatus {
        loop {
            let ok = self.dir_iterator.advance();
            if ok != IterStatus::Ok
                || (s_isreg(self.dir_iterator.st.st_mode)
                    && check_refname_format(self.dir_iterator.basename(), REFNAME_ALLOW_ONELEVEL))
            {
                return ok;
            }
        }
    }

    fn seek(&mut self, _refname: &[u8], _flags: u32) -> bool {
        BUG!("ref_iterator_seek() called for reflog_iterator")
    }

    fn current(&self) -> Reference<'_> {
        let name = self.dir_iterator.relative_path();
        Reference { name, target: None, oid: self.null, peeled_oid: None, flags: 0 }
    }
}

fn reflog_iterator_begin(refs: Refs, gitdir: &[u8]) -> Box<dyn RefIterator> {
    match dir_iterator_begin(&[gitdir, b"/logs"].concat(), DIR_ITERATOR_SORTED) {
        Some(dir_iterator) => Box::new(FilesReflogIterator { dir_iterator, null: refs.repo.hash_algo().null_oid() }),
        None => empty_ref_iterator_begin(),
    }
}

fn append_errno_message(err: &mut Vec<u8>, what: &str, path: &[u8]) {
    addf!(*err, "{} '{}': {}", what, b(path), strerror(errno()));
}

/// Puts the text in front of the message in `err`.
fn prefix_err(err: &mut Vec<u8>, prefix: Vec<u8>) {
    err.splice(0..0, prefix);
}

impl FilesRefStore {
    fn clear_loose_ref_cache(&self) {
        self.loose.replace(None);
    }

    fn write_options(&self, refs: Refs) -> &WriteOptions {
        self.write_options.get_or_init(|| {
            let mut opts = WriteOptions { log_all_ref_updates: None, prefer_symlink_refs: false };
            repo_config(Some(refs.repo), &mut |var, value, _| {
                match var {
                    b"core.prefersymlinkrefs" => opts.prefer_symlink_refs = git_config_bool(var, value),
                    b"core.logallrefupdates" => {
                        opts.log_all_ref_updates = Some(refs_parse_log_all_ref_updates_config(value));
                    }
                    _ => {}
                }
                0
            });
            opts
        })
    }

    /// `caller` is only allowed for the store of the repository itself.
    fn assert_main_repository(&self, caller: &str) {
        if self.store_flags & REF_STORE_MAIN == 0 {
            BUG!("operation {} only allowed for main ref store", caller);
        }
    }

    /// The path of `refname` below the directory it belongs to; `infix` is put
    /// in between.
    fn path_of(&self, refs: Refs, infix: &[u8], refname: &[u8]) -> Vec<u8> {
        let (type_, wtname, bare_refname) = parse_worktree_ref(refname);
        let common = self.gitcommondir.borrow();
        match type_ {
            RefWorktreeType::Current => [refs.gitdir(), infix, refname].concat(),
            RefWorktreeType::Shared | RefWorktreeType::Main => [&common, infix, bare_refname].concat(),
            RefWorktreeType::Other => {
                [&common, b"/worktrees/".as_slice(), wtname.unwrap_or_default(), infix, bare_refname].concat()
            }
        }
    }

    fn reflog_path(&self, refs: Refs, refname: &[u8]) -> Vec<u8> {
        self.path_of(refs, b"/logs/", refname)
    }

    fn ref_path(&self, refs: Refs, refname: &[u8]) -> Vec<u8> {
        self.path_of(refs, b"/", refname)
    }

    /// Reads the loose references in the namespace `dirname`, which ends with a
    /// slash, into `dir`, without recursing. As in C, each entry is looked at and
    /// its reference is read before the next entry is taken, so that little time
    /// passes between the two.
    fn fill_ref_dir(&self, refs: Refs, dir: &RefDir, dirname: &[u8]) {
        let path = self.ref_path(refs, dirname);
        let Some(d) = read_dir(&path) else { return };
        for de in d {
            if de.name.starts_with(b".") || de.name.ends_with(LOCK_SUFFIX) {
                continue;
            }
            let refname = [dirname, &de.name].concat();
            match get_dtype(&de, &path, true) {
                libc::DT_DIR => dir.add_dir(&[refname.as_slice(), b"/"].concat()),
                libc::DT_REG => fill_ref_dir_regular_file(refs, &refname, dir),
                _ => {}
            }
        }
        // These are per-worktree and might not appear in the directory listing
        // of the main repository.
        if dirname == b"refs/" {
            for prefix in [b"refs/bisect/".as_slice(), b"refs/worktree/", b"refs/rewritten/"] {
                if !dir.contains(prefix) {
                    dir.add_dir(prefix);
                }
            }
        }
    }

    /// Calls `f` for the files that follow the syntax of root references, until
    /// it returns nonzero. The directory stays open meanwhile: `f` may remove
    /// files, and an entry is looked at only when its turn comes.
    fn for_each_root_ref(&self, refs: Refs, f: &mut dyn FnMut(&[u8]) -> i32) -> i32 {
        let path = self.ref_path(refs, b"");
        let Some(d) = read_dir(&path) else { return -1 };
        for de in d {
            if de.name.starts_with(b".") || de.name.ends_with(LOCK_SUFFIX) {
                continue;
            }
            if get_dtype(&de, &path, true) == libc::DT_REG && is_root_ref(&de.name) {
                let ret = f(&de.name);
                if ret != 0 {
                    return ret;
                }
            }
        }
        0
    }

    fn get_loose_ref_cache(&'static self, refs: Refs) -> Rc<RefCache> {
        if let Some(cache) = &*self.loose.borrow() {
            return cache.clone();
        }
        let cache = RefCache::new(Some(Box::new(move |dir, dirname| self.fill_ref_dir(refs, dir, dirname))));
        // We're going to fill the top level ourselves, with the only
        // subdirectory that can hold references.
        cache.root().set_complete();
        cache.root().add_dir(b"refs/");
        self.loose.replace(Some(cache.clone()));
        cache
    }

    /// Root references are kept out of the cache of loose ones because they are
    /// only included in an iteration on request.
    fn create_root_ref_cache(&self, refs: Refs) -> Rc<RefCache> {
        let cache = RefCache::new(None);
        cache.root().set_complete();
        self.for_each_root_ref(refs, &mut |refname| {
            fill_ref_dir_regular_file(refs, refname, cache.root());
            0
        });
        cache
    }

    fn read_ref_internal(
        &self,
        refs: Refs,
        refname: &[u8],
        oid: &mut ObjectId,
        referent: &mut Vec<u8>,
        type_: &mut u32,
        skip_packed_refs: bool,
    ) -> Result<(), i32> {
        *type_ = 0;
        let path = self.ref_path(refs, refname);
        let read_packed = |oid: &mut ObjectId, type_: &mut u32, missing: i32| {
            if skip_packed_refs {
                return Err(missing);
            }
            self.packed_ref_store.read_raw_ref(refname, oid, &mut Vec::new(), type_).map_err(|_| missing)
        };
        let mut myerr = 0;
        // If somebody changes the type of the file between lstat() and reading,
        // we don't want to report that as an error but rather try again. The
        // number of retries is limited to avoid an infinite loop.
        for _ in 0..3 {
            let Some(st) = lstat(&path) else {
                let e = errno();
                return if e == libc::ENOENT { read_packed(oid, type_, e) } else { Err(e) };
            };
            let is_link = s_islnk(st.st_mode);
            // Follow "normalized" - ie "refs/.." symlinks by hand.
            if is_link {
                let Some(target) = strbuf::readlink(&path) else {
                    myerr = errno();
                    if [libc::ENOENT, libc::EINVAL].contains(&myerr) {
                        continue; // inconsistent with lstat
                    }
                    return Err(myerr);
                };
                if target.starts_with(b"refs/") && check_refname_format(&target, 0) {
                    *referent = target;
                    *type_ |= REF_ISSYMREF;
                    return Ok(());
                }
                // It doesn't look like a name, so read whatever it points to.
            }
            if s_isdir(st.st_mode) {
                // There could still be a packed reference.
                return read_packed(oid, type_, libc::EISDIR);
            }
            let fd = open(&path, libc::O_RDONLY, 0);
            if fd < 0 {
                myerr = errno();
                if myerr == libc::ENOENT && !is_link {
                    continue; // inconsistent with lstat
                }
                return Err(myerr);
            }
            let mut contents = Vec::new();
            let n = strbuf::read(&mut contents, fd, 256);
            let e = errno();
            close(fd);
            if n < 0 {
                return Err(e);
            }
            strbuf::rtrim(&mut contents);
            return parse_loose_ref_contents(refs.repo.hash_algo(), &contents, oid, referent, type_).map(|_| ());
        }
        Err(myerr)
    }

    /// Locks `refname`, without following symbolic references, and reads it.
    /// The name must be safe.
    ///
    /// If the reference does not exist, it is locked anyway unless `mustexist`
    /// is set, and added to `refnames_to_check`, for a later check whether it
    /// conflicts with packed references.
    fn lock_raw_ref(
        &self,
        refs: Refs,
        transaction: &mut RefTransaction,
        update_idx: usize,
        mustexist: bool,
        refnames_to_check: &mut StringList<usize>,
        referent: &mut Vec<u8>,
        err: &mut Vec<u8>,
    ) -> RefResult<RefLock> {
        self.assert_main_repository("lock_raw_ref");
        let refname = transaction.updates[update_idx].refname.clone();
        let mut type_ = 0;
        let mut lock = RefLock {
            ref_name: refname.clone(),
            lk: LockFile::new(),
            old_oid: refs.repo.hash_algo().null_oid(),
            count: 1,
        };
        let ref_file = self.ref_path(refs, &refname);
        let missing = |err: &mut Vec<u8>| {
            err.clear();
            addf!(*err, "unable to resolve reference '{}'", b(&refname));
            RefTransactionError::NonexistentRef
        };

        // First lock the file so it can't change out from under us.
        let mut attempts_remaining = 3;
        let result = loop {
            match safe_create_leading_directories(Some(refs.repo), &ref_file) {
                Ok(()) => {}
                Err(ScldError::Exists) => {
                    // A non-directory is in the way. This is probably a
                    // conflict with another reference such as "refs/foo", which
                    // is not transitory.
                    if refs.verify_refname_available(&refname, Some(&transaction.refnames), None, err).is_err() {
                        // To the user the relevant error is that a reference
                        // that must exist is missing.
                        return Err(if mustexist { missing(err) } else { RefTransactionError::NameConflict });
                    }
                    addf!(*err, "unable to create lock file {}.lock; non-directory in the way", b(&ref_file));
                    return Err(RefTransactionError::Generic);
                }
                // Maybe another process was tidying up. Try again.
                Err(ScldError::Vanished) if attempts_remaining > 1 => {
                    attempts_remaining -= 1;
                    continue;
                }
                Err(_) => {
                    addf!(*err, "unable to create directory for {}", b(&ref_file));
                    return Err(RefTransactionError::Generic);
                }
            }
            let timeout = get_files_ref_lock_timeout_ms(transaction.ref_store.repo);
            if let Some(result) = read_after_hold(
                || lock.lk.hold_timeout(refs.repo, &ref_file, LOCK_NO_DEREF, timeout),
                || self.read_ref_internal(refs, &refname, &mut lock.old_oid, referent, &mut type_, false),
            ) {
                break result;
            }
            let myerr = errno();
            // Maybe somebody just deleted one of the leading directories.
            if myerr == libc::ENOENT && attempts_remaining > 1 {
                attempts_remaining -= 1;
                continue;
            }
            err.extend_from_slice(&unable_to_lock_message(&ref_file, myerr));
            if myerr != libc::EEXIST {
                return Err(RefTransactionError::Generic);
            }
            // On case-insensitive filesystems, conflicts within a transaction
            // show like this. A lock of another process should not fail all
            // batched updates either.
            let conflict = refs.repo.ignore_case()
                && transaction.updates[..update_idx].iter().any(|u| u.refname.strcaseeq(&refname));
            return Err(if conflict { RefTransactionError::CaseConflict } else { RefTransactionError::CreateExists });
        };
        transaction.updates[update_idx].type_ = type_;
        let Err(failure_errno) = result else { return Ok(lock) };
        let error = match failure_errno {
            libc::ENOENT | libc::EISDIR if mustexist => Err(missing(err)),
            // This is OK. There is no conflict with another loose reference, as
            // we could create the lock file and there is no directory.
            libc::ENOENT => Ok(()),
            // The directory might have contained references that have been
            // deleted. Remove it so that it doesn't cause trouble later.
            libc::EISDIR if remove_dir_recursively(&ref_file, REMOVE_DIR_EMPTY_ONLY) == 0 => Ok(()),
            libc::EISDIR => {
                if refs.verify_refname_available(&refname, Some(&transaction.refnames), None, err).is_ok() {
                    // There may be a lock file in the directory, or the
                    // filesystem is case-insensitive and the directory has a
                    // reference that conflicts with the update.
                    let (dir, name) = (b(&ref_file), b(&refname));
                    addf!(*err, "there is a non-empty directory '{dir}' blocking reference '{name}'");
                }
                Err(RefTransactionError::NameConflict)
            }
            _ => {
                addf!(*err, "unable to resolve reference '{}': ", b(&refname));
                if failure_errno == libc::EINVAL && type_ & REF_ISBROKEN != 0 {
                    err.extend_from_slice(b"reference broken");
                } else {
                    err.extend_from_slice(strerror(failure_errno).as_bytes());
                }
                Err(RefTransactionError::Generic)
            }
        };
        if let Err(e) = error {
            lock.lk.rollback();
            return Err(e);
        }
        // On case-insensitive filesystems, we should also check for conflicts
        // between 'foo' and 'Foo/bar'.
        let name = if refs.repo.ignore_case() { refname.to_ascii_lowercase() } else { refname };
        refnames_to_check.append(name).util = Some(update_idx);
        Ok(lock)
    }

    /// Locks a reference outside of a transaction.
    fn lock_ref_oid_basic(&self, refs: Refs, refname: &[u8], err: &mut Vec<u8>) -> Option<RefLock> {
        self.assert_main_repository("lock_ref_oid_basic");
        let ref_file = self.ref_path(refs, refname);
        // Make sure there is no existing packed reference in the directory of
        // our name, or whose directory would be ours.
        self.packed_ref_store.verify_refname_available(refname, None, None, err).ok()?;
        let null = refs.repo.hash_algo().null_oid();
        let mut lock = RefLock { ref_name: refname.to_vec(), lk: LockFile::new(), old_oid: null, count: 1 };
        let timeout = get_files_ref_lock_timeout_ms(refs.repo);
        if !raceproof_create_file(refs.repo, &ref_file, &mut |path| {
            lock.lk.hold_timeout(refs.repo, path, LOCK_NO_DEREF, timeout) >= 0
        }) {
            err.extend_from_slice(&unable_to_lock_message(&ref_file, errno()));
            return None;
        }
        lock.old_oid = refs.resolve_ref_unsafe(refname, 0).map_or(null, |r| r.oid);
        Some(lock)
    }

    /// Removes empty parent directories of the reference and/or its reflog, but
    /// spares [logs/]refs/ and immediate subdirectories.
    fn try_remove_empty_parents(&self, refs: Refs, refname: &[u8], mut flags: u32) {
        let mut start = 0;
        for _ in 0..2 {
            // refs/{heads,tags,...}/
            start += refname[start..].iter().take_while(|&&c| c != b'/').count();
            // Tolerate duplicate slashes.
            start += refname[start..].iter().take_while(|&&c| c == b'/').count();
        }
        let mut end = refname.len();
        while flags != 0 {
            // C stops at the slash; here `end` is cut there, so look below it.
            end = refname[..end].iter().rposition(|&c| c == b'/').map_or(start, |slash| slash.max(start));
            while end > start && refname[end - 1] == b'/' {
                end -= 1;
            }
            if end == start {
                break;
            }
            let name = &refname[..end];
            if flags & REMOVE_EMPTY_PARENTS_REF != 0 && rmdir(&self.ref_path(refs, name)) != 0 {
                flags &= !REMOVE_EMPTY_PARENTS_REF;
            }
            if flags & REMOVE_EMPTY_PARENTS_REFLOG != 0 && rmdir(&self.reflog_path(refs, name)) != 0 {
                flags &= !REMOVE_EMPTY_PARENTS_REFLOG;
            }
        }
    }

    /// Makes sure that nobody touched the loose reference, and removes it.
    fn prune_ref(&self, refs: Refs, name: &[u8], oid: &ObjectId) {
        if !check_refname_format(name, 0) {
            return;
        }
        let mut transaction = refs.transaction_begin(0);
        transaction.add_update(&NewUpdate {
            refname: name,
            flags: REF_NO_DEREF | REF_HAVE_NEW | REF_HAVE_OLD | REF_IS_PRUNING,
            new_oid: Some(&refs.repo.hash_algo().null_oid()),
            old_oid: Some(oid),
            ..Default::default()
        });
        let mut err = Vec::new();
        if transaction.commit(&mut err).is_err() {
            error!("{}", b(&err));
        }
    }

    fn should_pack_ref(&self, refs: Refs, ref_: &Reference<'_>, opts: &RefsOptimizeOpts<'_>) -> bool {
        // Do not pack per-worktree, symbolic or broken references.
        parse_worktree_ref(ref_.name).0 == RefWorktreeType::Shared
            && ref_.flags & REF_ISSYMREF == 0
            && ref_resolves_to_object(ref_.name, refs.repo, &ref_.oid, ref_.flags)
            && !(opts.excluded)(ref_.name)
            && opts.includes.strings().any(|pattern| wildmatch(pattern, ref_.name, 0))
    }

    /// Calls `f` for each loose reference that should be packed until it returns
    /// false.
    fn for_each_ref_to_pack(
        &'static self,
        refs: Refs,
        opts: &RefsOptimizeOpts<'_>,
        f: &mut dyn FnMut(&Reference<'_>) -> bool,
    ) {
        let mut iter = cache_ref_iterator_begin(&self.get_loose_ref_cache(refs), b"", false);
        loop {
            match iter.advance() {
                IterStatus::Ok => {}
                IterStatus::Done => return,
                IterStatus::Error => die!("error while iterating over references"),
            }
            let ref_ = iter.current();
            if self.should_pack_ref(refs, &ref_, opts) && !f(&ref_) {
                return;
            }
        }
    }

    fn should_pack_refs(&'static self, refs: Refs, opts: &RefsOptimizeOpts<'_>) -> bool {
        if opts.flags & REFS_OPTIMIZE_AUTO == 0 {
            return true;
        }
        let Some(packed_size) = packed_refs_size(self.packed_ref_store) else {
            die!("cannot determine packed-refs size")
        };
        // Packing scales with the number of references we're about to write. So
        // we weigh the size of the packed-refs file against the number of loose
        // references, in order not to repack too often in repositories with a
        // huge number of references.
        //
        // As a heuristic, we repack if there are more than
        // `log2(nr_packed_refs) * 5` loose references, where we estimate
        // `nr_packed_refs = packed_size / 100`: 33 for 10kB, 66 for 1MB and 99
        // for 100MB.
        let limit = (packed_size / 100).checked_ilog2().unwrap_or(0) * 5;
        let limit = limit.max(16);
        let mut refcount = 0;
        self.for_each_ref_to_pack(refs, opts, &mut |_| {
            refcount += 1;
            refcount < limit
        });
        refcount >= limit
    }

    fn rename_tmp_log(&self, refs: Refs, newrefname: &[u8]) -> bool {
        let path = self.reflog_path(refs, newrefname);
        let tmp = self.reflog_path(refs, TMP_RENAMED_LOG);
        let mut true_errno = 0;
        let ok = raceproof_create_file(refs.repo, &path, &mut |path| {
            if rename(&tmp, path) == 0 {
                return true;
            }
            // Renaming to an existing directory ought to result in EISDIR, but
            // some systems give ENOTDIR.
            true_errno = errno();
            if true_errno == libc::ENOTDIR {
                set_errno(libc::EISDIR);
            }
            false
        });
        if !ok {
            if errno() == libc::EISDIR {
                error!("directory not empty: {}", b(&path));
            } else {
                error!("unable to move logfile {} to {}: {}", b(&tmp), b(&path), strerror(true_errno));
            }
        }
        ok
    }

    /// Writes `oid` to `refname`, which is locked for that. The last step of
    /// renaming a reference and of undoing it.
    fn write_renamed_ref(
        &self,
        refs: Refs,
        mut lock: RefLock,
        oid: &ObjectId,
        logmsg: Option<&[u8]>,
        flags: u32,
        err: &mut Vec<u8>,
    ) -> bool {
        let ok = write_ref_to_lockfile(&mut lock, oid, err).is_ok()
            && self.commit_ref_update(refs, &mut lock, oid, logmsg, flags, err);
        lock.lk.rollback();
        ok
    }

    fn copy_or_rename_ref(&self, refs: Refs, oldref: &[u8], newref: &[u8], logmsg: &[u8], copy: bool) -> i32 {
        files_downcast(refs, REF_STORE_WRITE, "rename_ref");
        let oldlog = self.reflog_path(refs, oldref);
        let newlog = self.reflog_path(refs, newref);
        let tmp_log = self.reflog_path(refs, TMP_RENAMED_LOG);
        let (old, new) = (b(oldref), b(newref));
        let loginfo = lstat(&oldlog);
        let log = loginfo.is_some();
        if loginfo.is_some_and(|st| s_islnk(st.st_mode)) {
            return error!("reflog for {} is a symlink", old);
        }
        let read_flags = RESOLVE_REF_READING | RESOLVE_REF_NO_RECURSE;
        let Ok(orig) = refs.resolve_ref_unsafe(oldref, read_flags) else {
            return error!(raw "refname {} not found", old);
        };
        if orig.flags & REF_ISSYMREF != 0 {
            if copy {
                return error!(raw "refname {} is a symbolic ref, copying it is not supported", old);
            }
            return error!(raw "refname {} is a symbolic ref, renaming it is not supported", old);
        }
        if !refs_rename_ref_available(refs, oldref, newref) {
            return 1;
        }
        if !copy && log && rename(&oldlog, &tmp_log) != 0 {
            return error!(raw "unable to move logfile logs/{} to logs/refs/.tmp-renamed-log: {}", old, strerror(errno()));
        }
        if copy && log && !copy_file(refs.repo, &tmp_log, &oldlog, 0o644) {
            return error!(raw "unable to copy logfile logs/{} to logs/refs/.tmp-renamed-log: {}", old, strerror(errno()));
        }

        let mut logmoved = false;
        let mut err = Vec::new();
        let mut rename = || {
            if !copy && refs.delete_ref(Some(logmsg), oldref, Some(&orig.oid), REF_NO_DEREF) != 0 {
                error!("unable to delete old {}", old);
                return false;
            }
            // We want to delete the reference whatever its current value.
            if !copy
                && refs.resolve_ref_unsafe(newref, read_flags).is_ok()
                && refs.delete_ref(None, newref, None, REF_NO_DEREF) != 0
            {
                if errno() != libc::EISDIR {
                    error!("unable to delete existing {}", new);
                    return false;
                }
                if remove_dir_recursively(&self.ref_path(refs, newref), REMOVE_DIR_EMPTY_ONLY) != 0 {
                    error!("Directory not empty: {}", new);
                    return false;
                }
            }
            if log && !self.rename_tmp_log(refs, newref) {
                return false;
            }
            logmoved = log;
            let Some(mut lock) = self.lock_ref_oid_basic(refs, newref, &mut err) else {
                if copy {
                    error!(raw "unable to copy '{}' to '{}': {}", old, new, b(&err));
                } else {
                    error!(raw "unable to rename '{}' to '{}': {}", old, new, b(&err));
                }
                return false;
            };
            lock.old_oid = orig.oid;
            if !self.write_renamed_ref(refs, lock, &orig.oid, Some(logmsg), 0, &mut err) {
                error!("unable to write current sha1 into {}: {}", new, b(&err));
                return false;
            }
            true
        };
        if rename() {
            return 0;
        }

        // Roll back.
        let mut err = Vec::new();
        match self.lock_ref_oid_basic(refs, oldref, &mut err) {
            None => _ = error!("unable to lock {} for rollback: {}", old, b(&err)),
            Some(lock) => {
                if !self.write_renamed_ref(refs, lock, &orig.oid, None, REF_SKIP_CREATE_REFLOG, &mut err) {
                    error!("unable to write current sha1 into {}: {}", old, b(&err));
                }
            }
        }
        if logmoved && crate::wrapper::rename(&newlog, &oldlog) != 0 {
            error!("unable to restore logfile {} from {}: {}", old, new, strerror(errno()));
        }
        if !logmoved && log && crate::wrapper::rename(&tmp_log, &oldlog) != 0 {
            error!(raw "unable to restore logfile {} from logs/refs/.tmp-renamed-log: {}", old, strerror(errno()));
        }
        1
    }

    /// Opens the reflog for appending. It is created with `force_create` or if
    /// the configuration says so. `None` if there is no reflog and we decided
    /// not to create one.
    fn log_ref_setup(
        &self,
        refs: Refs,
        refname: &[u8],
        force_create: bool,
        err: &mut Vec<u8>,
    ) -> RefResult<Option<i32>> {
        let log_refs_cfg = self
            .write_options(refs)
            .log_all_ref_updates
            .unwrap_or_else(|| if refs.repo.is_bare() { LogRefsConfig::None } else { LogRefsConfig::Normal });
        let logfile = self.reflog_path(refs, refname);
        let mut fd = -1;
        if force_create || should_autocreate_reflog(log_refs_cfg, refname) {
            if !raceproof_create_file(refs.repo, &logfile, &mut |path| {
                fd = open(path, libc::O_APPEND | libc::O_WRONLY | libc::O_CREAT, 0o666);
                fd >= 0
            }) {
                match errno() {
                    libc::ENOENT => append_errno_message(err, "unable to create directory for", &logfile),
                    libc::EISDIR => addf!(*err, "there are still logs under '{}'", b(&logfile)),
                    _ => append_errno_message(err, "unable to append to", &logfile),
                }
                return Err(RefTransactionError::Generic);
            }
        } else {
            fd = open(&logfile, libc::O_APPEND | libc::O_WRONLY, 0);
            if fd < 0 {
                // That the logfile doesn't exist only means that we won't write
                // log entries to it.
                if [libc::ENOENT, libc::EISDIR].contains(&errno()) {
                    return Ok(None);
                }
                append_errno_message(err, "unable to append to", &logfile);
                return Err(RefTransactionError::Generic);
            }
        }
        adjust_shared_perm(refs.repo, &logfile);
        Ok(Some(fd))
    }

    fn log_ref_write(
        &self,
        refs: Refs,
        refname: &[u8],
        old_oid: &ObjectId,
        new_oid: &ObjectId,
        committer_info: Option<&[u8]>,
        msg: &[u8],
        flags: u32,
        err: &mut Vec<u8>,
    ) -> RefResult {
        if flags & REF_SKIP_CREATE_REFLOG != 0 {
            return Ok(());
        }
        let Some(logfd) = self.log_ref_setup(refs, refname, flags & REF_FORCE_CREATE_REFLOG != 0, err)? else {
            return Ok(());
        };
        if !log_ref_write_fd(logfd, old_oid, new_oid, committer_info, msg) {
            append_errno_message(err, "unable to append to", &self.reflog_path(refs, refname));
            close(logfd);
            return Err(RefTransactionError::Generic);
        }
        if close(logfd) != 0 {
            append_errno_message(err, "unable to append to", &self.reflog_path(refs, refname));
            return Err(RefTransactionError::Generic);
        }
        Ok(())
    }

    /// Commits a change that has already been written to the lock file, and
    /// updates the reflogs if necessary. The caller releases the lock.
    fn commit_ref_update(
        &self,
        refs: Refs,
        lock: &mut RefLock,
        oid: &ObjectId,
        logmsg: Option<&[u8]>,
        flags: u32,
        err: &mut Vec<u8>,
    ) -> bool {
        self.assert_main_repository("commit_ref_update");
        self.clear_loose_ref_cache();
        let msg = logmsg.unwrap_or_default();
        let log =
            |name: &[u8], err: &mut Vec<u8>| self.log_ref_write(refs, name, &lock.old_oid, oid, None, msg, flags, err);
        if log(&lock.ref_name, err).is_err() {
            prefix_err(err, xstrfmt!("cannot update the ref '{}': ", b(&lock.ref_name)));
            return false;
        }
        // If a branch is updated directly and HEAD points to it, then logically
        // the reflog of HEAD should be updated too. Finding all symbolic
        // references pointing to the branch would be rather costly for this
        // rare event.
        if lock.ref_name != b"HEAD"
            && refs
                .resolve_ref_unsafe(b"HEAD", RESOLVE_REF_READING)
                .is_ok_and(|head| head.flags & REF_ISSYMREF != 0 && head.name == lock.ref_name)
        {
            let mut log_err = Vec::new();
            if log(b"HEAD", &mut log_err).is_err() {
                error!("{}", b(&log_err));
            }
        }
        if !commit_ref(lock) {
            addf!(*err, "couldn't set '{}'", b(&lock.ref_name));
            return false;
        }
        true
    }
}

fn fill_ref_dir_regular_file(refs: Refs, refname: &[u8], dir: &RefDir) {
    let null = refs.repo.hash_algo().null_oid();
    let (mut oid, mut flag, referent) = match refs.resolve_ref_unsafe(refname, RESOLVE_REF_READING) {
        // It is so unlikely that this is the name of an actual object that we
        // consider its appearance to be corruption.
        Ok(r) if r.oid.is_null() => (r.oid, r.flags | REF_ISBROKEN, Some(r.name)),
        Ok(r) => (r.oid, r.flags, Some(r.name)),
        Err(flags) => (null, flags | REF_ISBROKEN, None),
    };
    if !check_refname_format(refname, REFNAME_ALLOW_ONELEVEL) {
        if !refname_is_safe(refname) {
            die!("loose refname is dangerous: {}", b(refname));
        }
        oid = null;
        flag |= REF_BAD_NAME | REF_ISBROKEN;
    }
    dir.add_ref(refname, referent.as_deref().filter(|_| flag & REF_ISSYMREF != 0), &oid, flag);
}

/// Emits a better error message than locking would in case there is a conflict
/// with another existing reference. This is not safe against races.
fn refs_rename_ref_available(refs: Refs, old_refname: &[u8], new_refname: &[u8]) -> bool {
    let mut skip = StringList::new();
    skip.insert(old_refname);
    let mut err = Vec::new();
    let ok = refs.verify_refname_available(new_refname, None, Some(&skip), &mut err).is_ok();
    if !ok {
        error!("{}", b(&err));
    }
    ok
}

#[cfg(kani)]
mod locked;
mod order;

struct FilesEffects<'a> {
    store: &'a FilesRefStore,
    refs: Refs,
    transaction: &'a mut RefTransaction,
    data: &'a mut FilesTransactionData,
    err: &'a mut Vec<u8>,
}

impl order::Prepare for FilesEffects<'_> {
    type Error = RefTransactionError;

    fn stage(&mut self) -> RefResult {
        self.store.do_prepare(self.refs, self.transaction, self.data, self.err)
    }

    fn count(&self) -> usize {
        self.transaction.updates.len()
    }

    fn release(&mut self, index: usize) {
        let update = &mut self.transaction.updates[index];
        if let Some(lock) = update.lock.take() {
            unlock_ref(&mut self.data.locks[lock]);
            self.store.try_remove_empty_parents(self.refs, &update.refname, REMOVE_EMPTY_PARENTS_REF);
        }
    }

    fn close(&mut self) {
        if let Some(packed_transaction) = self.data.packed_transaction.take() {
            let mut err = Vec::new();
            if packed_transaction.abort(&mut err).is_err() {
                error!("error aborting transaction: {}", b(&err));
            }
        }
        if self.data.packed_refs_locked {
            packed_refs_unlock(self.store.packed_ref_store);
        }
        self.transaction.state = RefTransactionState::Closed;
    }
}

impl order::Finish for FilesEffects<'_> {
    type Error = RefTransactionError;

    fn update(&mut self, index: usize, prefer_symlink_refs: bool) -> RefResult {
        let update = &mut self.transaction.updates[index];
        if update.rejection.is_some() {
            return Ok(());
        }
        if update.flags & (REF_NEEDS_COMMIT | REF_LOG_ONLY) != 0 {
            self.store.parse_and_write_reflog(self.refs, update, self.data, self.err)?;
        }
        let Some(lock_idx) = update.lock else { return Ok(()) };
        let lock = self.data.lock(lock_idx);
        // Fall back to a regular symbolic reference if creating a symlink fails.
        if let Some(new_target) = update.new_target.as_ref().filter(|_| prefer_symlink_refs)
            && create_ref_symlink(lock, new_target)
        {
            return Ok(());
        }
        if update.flags & REF_NEEDS_COMMIT != 0 {
            self.store.clear_loose_ref_cache();
            if !commit_ref(lock) {
                addf!(*self.err, "couldn't set '{}'", b(&lock.ref_name));
                unlock_ref(&mut self.data.locks[lock_idx]);
                update.lock = None;
                return Err(RefTransactionError::Generic);
            }
        }
        Ok(())
    }

    fn delete_reflogs(&mut self) {
        // On error a reference without a reflog is less bad than the opposite.
        for update in self.transaction.updates.iter().filter(|u| u.rejection.is_none()) {
            if update.flags & REF_DELETING != 0
                && update.flags & (REF_LOG_ONLY | REF_IS_PRUNING) == 0
                && unlink_or_warn(&self.store.reflog_path(self.refs, &update.refname)) == 0
            {
                self.store.try_remove_empty_parents(self.refs, &update.refname, REMOVE_EMPTY_PARENTS_REFLOG);
            }
        }
    }

    fn packed(&mut self) -> RefResult {
        publish_packed(&mut self.data.packed_transaction, self.err)
    }

    fn count(&self) -> usize {
        self.transaction.updates.len()
    }

    fn loose(&mut self, index: usize) -> RefResult {
        delete_loose(self.store, self.refs, &mut self.transaction.updates[index], self.err)
    }
}

fn publish_packed(packed: &mut Option<RefTransaction>, err: &mut Vec<u8>) -> RefResult {
    if let Some(mut packed_transaction) = packed.take() {
        packed_transaction.commit(err)?;
    }
    Ok(())
}

fn delete_loose(store: &FilesRefStore, refs: Refs, update: &mut RefUpdate, err: &mut Vec<u8>) -> RefResult {
    if update.rejection.is_none() && update.flags & REF_DELETING != 0 && update.flags & REF_LOG_ONLY == 0 {
        update.flags |= REF_DELETED_RMDIR;
        if update.type_ & REF_ISPACKED == 0 || update.type_ & REF_ISSYMREF != 0 {
            let path = store.ref_path(refs, &update.refname);
            if unlink(&path) != 0 && errno() != libc::ENOENT {
                append_errno_message(err, "unable to unlink", &path);
                return Err(RefTransactionError::Generic);
            }
        }
    }
    Ok(())
}

// Exercise the real deletion callbacks and their ordering without reflog I/O.
#[cfg(kani)]
pub(super) fn finish_shadowed(tx: &mut RefTransaction, packed: RefTransaction) -> RefResult {
    struct Deletion<'a> {
        tx: &'a mut RefTransaction,
        packed: Option<RefTransaction>,
        err: Vec<u8>,
    }
    impl order::Finish for Deletion<'_> {
        type Error = RefTransactionError;
        fn update(&mut self, _: usize, _: bool) -> RefResult {
            Ok(())
        }
        fn delete_reflogs(&mut self) {}
        fn packed(&mut self) -> RefResult {
            publish_packed(&mut self.packed, &mut self.err)
        }
        fn count(&self) -> usize {
            self.tx.updates.len()
        }
        fn loose(&mut self, i: usize) -> RefResult {
            delete_loose(crate::proofs::never_read(), self.tx.ref_store, &mut self.tx.updates[i], &mut self.err)
        }
    }
    tx.updates[0].flags |= REF_DELETING;
    let mut effects = Deletion { tx, packed: Some(packed), err: Vec::new() };
    order::finish(&mut effects, false)
}

#[cfg(kani)]
fn shadow_path(_store: &FilesRefStore, _refs: Refs, name: &[u8]) -> Vec<u8> {
    name.to_vec()
}

#[derive(Default)]
struct FilesTransactionData {
    packed_transaction: Option<RefTransaction>,
    packed_refs_locked: bool,
    /// Each lock may be used by several updates.
    locks: Vec<Option<RefLock>>,
    ref_locks: HashMap<Vec<u8>, usize>,
}

impl FilesTransactionData {
    fn lock(&mut self, idx: usize) -> &mut RefLock {
        held_lock(&mut self.locks, idx)
    }
}

fn held_lock(locks: &mut [Option<RefLock>], idx: usize) -> &mut RefLock {
    locks[idx].as_mut().unwrap_or_else(|| BUG!("lock of a reference was released"))
}

/// Check a direct reference, including the target of a split symbolic update.
fn check_locked_oid(
    transaction: &RefTransaction,
    idx: usize,
    locks: &mut [Option<RefLock>],
    lock_idx: usize,
    referent: &[u8],
    err: &mut Vec<u8>,
) -> RefResult {
    let old_oid = held_lock(locks, lock_idx).old_oid;
    check_old_oid(transaction, idx, &old_oid, referent, err)?;
    // If this update is happening indirectly because of a symbolic
    // reference, record the old value in the parent updates.
    let mut parent = transaction.updates[idx].parent_update;
    while let Some(p) = parent {
        if let Some(parent_lock) = transaction.updates[p].lock {
            held_lock(locks, parent_lock).old_oid = old_oid;
        }
        parent = transaction.updates[p].parent_update;
    }
    Ok(())
}

/// If `update` is a direct update of `head_ref`, the reference pointed to by
/// HEAD, then adds an extra log-only update for HEAD.
fn split_head_update(transaction: &mut RefTransaction, idx: usize, head_ref: &[u8], err: &mut Vec<u8>) -> RefResult {
    let update = &transaction.updates[idx];
    if update.flags & (REF_LOG_ONLY | REF_SKIP_CREATE_REFLOG | REF_IS_PRUNING | REF_UPDATE_VIA_HEAD) != 0
        || update.refname != head_ref
    {
        return Ok(());
    }
    if transaction.refnames.has_string(b"HEAD") {
        let name = b(&update.refname);
        addf!(*err, "multiple updates for 'HEAD' (including one via its referent '{name}') are not allowed");
        return Err(RefTransactionError::NameConflict);
    }
    let (new_oid, old_oid, peeled) = (update.new_oid, update.old_oid, update.peeled);
    let (committer_info, msg) = (update.committer_info.clone(), update.msg.clone());
    let new_update = transaction.add_update(&NewUpdate {
        refname: b"HEAD",
        flags: update.flags | REF_LOG_ONLY | REF_NO_DEREF | REF_LOG_VIA_SPLIT,
        new_oid: Some(&new_oid),
        old_oid: Some(&old_oid),
        peeled: Some(&peeled),
        committer_info: committer_info.as_deref(),
        msg: Some(&msg),
        ..Default::default()
    });
    transaction.updates[new_update].parent_update = Some(idx);
    Ok(())
}

/// The update is for a symbolic reference that points at `referent` and shall
/// be followed. Splits it into a log-only update of the symbolic reference and
/// a new one for the referent, which can itself be subject to splitting.
fn split_symref_update(transaction: &mut RefTransaction, idx: usize, referent: &[u8], err: &mut Vec<u8>) -> RefResult {
    let update = &transaction.updates[idx];
    if transaction.refnames.has_string(referent) {
        let (referent, name) = (b(referent), b(&update.refname));
        addf!(*err, "multiple updates for '{referent}' (including one via symref '{name}') are not allowed");
        return Err(RefTransactionError::NameConflict);
    }
    // Record that the new update came via HEAD, so that we don't try to add
    // another reflog update for HEAD when processing it.
    let via_head = if update.refname == b"HEAD" { REF_UPDATE_VIA_HEAD } else { 0 };
    let (new_oid, old_oid, peeled) = (update.new_oid, update.old_oid, update.peeled);
    let (new_target, old_target) = (update.new_target.clone(), update.old_target.clone());
    let msg = update.msg.clone();
    let new_update = transaction.add_update(&NewUpdate {
        refname: referent,
        flags: update.flags | via_head,
        new_oid: new_target.is_none().then_some(&new_oid),
        old_oid: old_target.is_none().then_some(&old_oid),
        peeled: Some(&peeled),
        new_target: new_target.as_deref(),
        old_target: old_target.as_deref(),
        committer_info: None,
        msg: Some(&msg),
    });
    transaction.updates[new_update].parent_update = Some(idx);
    // The old value will be checked when the new update is processed.
    transaction.updates[idx].flags |= REF_LOG_ONLY | REF_NO_DEREF;
    Ok(())
}

/// Checks whether the expected old value agrees with `oid`, the current one.
fn check_old_oid(
    transaction: &RefTransaction,
    idx: usize,
    oid: &ObjectId,
    referent: &[u8],
    err: &mut Vec<u8>,
) -> RefResult {
    let update = &transaction.updates[idx];
    if !needs_old_oid(update.flags) {
        return Ok(());
    }
    let name = b(transaction.original_update_refname(idx));
    let old_oid = &update.old_oid;
    match compare_old_oid(update.flags, oid, old_oid, referent) {
        OldOidCheck::Match => Ok(()),
        OldOidCheck::Dangling => {
            addf!(*err, "cannot lock ref '{name}': dangling symref already exists");
            Err(RefTransactionError::CreateExists)
        }
        OldOidCheck::Exists => {
            addf!(*err, "cannot lock ref '{name}': reference already exists");
            Err(RefTransactionError::CreateExists)
        }
        OldOidCheck::Missing => {
            addf!(*err, "cannot lock ref '{name}': reference is missing but expected {old_oid}");
            Err(RefTransactionError::NonexistentRef)
        }
        OldOidCheck::Different => {
            addf!(*err, "cannot lock ref '{name}': is at {oid} but expected {old_oid}");
            Err(RefTransactionError::IncorrectOldValue)
        }
    }
}

impl FilesRefStore {
    /// Prepares for carrying out an update: locks and reads the reference,
    /// checks that its old value is correct and records it for the reflog. An
    /// update that shall follow a symbolic reference is split up, and an
    /// update of `head_ref` gets a corresponding log-only one of HEAD. Writes
    /// the new value to the lock file.
    fn lock_ref_for_update(
        &self,
        refs: Refs,
        transaction: &mut RefTransaction,
        idx: usize,
        data: &mut FilesTransactionData,
        head_ref: Option<&[u8]>,
        refnames_to_check: &mut StringList<usize>,
        err: &mut Vec<u8>,
    ) -> RefResult {
        self.assert_main_repository("lock_ref_for_update");
        let mut referent = Vec::new();
        let mustexist = transaction.updates[idx].expects_existing_old_ref();
        let update = &mut transaction.updates[idx];
        if update.flags & REF_HAVE_NEW != 0 && update.has_null_new_value() {
            update.flags |= REF_DELETING;
        }
        let refname = update.refname.clone();
        if let Some(head_ref) = head_ref {
            split_head_update(transaction, idx, head_ref, err)?;
        }

        let lock_idx = match data.ref_locks.get(&refname) {
            Some(&lock_idx) => {
                data.lock(lock_idx).count += 1;
                lock_idx
            }
            None => {
                let lock = self.lock_raw_ref(refs, transaction, idx, mustexist, refnames_to_check, &mut referent, err);
                let lock = lock.inspect_err(|_| {
                    let name = b(transaction.original_update_refname(idx));
                    prefix_err(err, xstrfmt!("cannot lock ref '{}': ", name));
                })?;
                data.locks.push(Some(lock));
                data.ref_locks.insert(refname.clone(), data.locks.len() - 1);
                data.locks.len() - 1
            }
        };
        transaction.updates[idx].lock = Some(lock_idx);

        let update = &transaction.updates[idx];
        let have_old = update.flags & REF_HAVE_OLD != 0;
        if update.flags & REF_LOG_VIA_SPLIT != 0 {
            let Some(parent) = update.parent_update.map(|parent| &transaction.updates[parent]) else {
                BUG!("split update without a parent")
            };
            // Check that "HEAD" didn't racily change since we have looked it
            // up. If it did we must refuse to write the reflog entry. This does
            // not catch the case that it was changed to point to one of the
            // other references of the transaction.
            if update.type_ & REF_ISSYMREF == 0 || parent.refname != referent {
                err.extend_from_slice(b"HEAD has been racily updated");
                return Err(RefTransactionError::Generic);
            }
            let old_oid = match parent.lock {
                Some(parent_lock) if !have_old => data.lock(parent_lock).old_oid,
                _ => update.old_oid,
            };
            data.lock(lock_idx).old_oid = old_oid;
        } else if update.type_ & REF_ISSYMREF != 0 {
            if update.flags & REF_NO_DEREF != 0 {
                // We won't be reading the referent as part of the transaction,
                // so we have to read it here to record and possibly check the
                // old value.
                match refs.resolve_ref_unsafe(&referent, 0) {
                    Ok(r) => data.lock(lock_idx).old_oid = r.oid,
                    Err(_) if have_old => {
                        let name = b(transaction.original_update_refname(idx));
                        addf!(*err, "cannot lock ref '{name}': error reading reference");
                        return Err(RefTransactionError::Generic);
                    }
                    Err(_) => {}
                }
                if update.old_target.is_some() {
                    transaction.check_old_target(&referent, idx, err)?;
                } else {
                    check_old_oid(transaction, idx, &data.lock(lock_idx).old_oid, &referent, err)?;
                }
            } else {
                // The old value is recorded and verified when processing the
                // split-off update.
                split_symref_update(transaction, idx, &referent, err)?;
            }
        } else {
            if let Some(old_target) = &update.old_target {
                let (name, old_target) = (b(transaction.original_update_refname(idx)), b(old_target));
                addf!(
                    *err,
                    _("cannot lock ref '{name}': expected symref with target '{old_target}': but is a regular ref")
                );
                return Err(RefTransactionError::ExpectedSymref);
            }
            check_locked_oid(transaction, idx, &mut data.locks, lock_idx, &referent, err)?;
        }

        let update = &mut transaction.updates[idx];
        let lock = data.lock(lock_idx);
        let log_only = update.flags & REF_LOG_ONLY != 0;
        if let Some(new_target) = update.new_target.as_ref().filter(|_| !log_only) {
            create_symref_lock(lock, new_target, err)?;
            update.flags |= REF_NEEDS_COMMIT;
        } else if update.flags & REF_HAVE_NEW != 0
            && update.flags & REF_DELETING == 0
            && !log_only
            // Otherwise the reference already has the desired value.
            && (update.type_ & REF_ISSYMREF != 0 || lock.old_oid != update.new_oid)
        {
            if let Err(e) = write_ref_to_lockfile(lock, &update.new_oid, err) {
                prefix_err(err, xstrfmt!("cannot update ref '{}': ", b(&update.refname)));
                unlock_ref(&mut data.locks[lock_idx]);
                update.lock = None;
                return Err(e);
            }
            update.flags |= REF_NEEDS_COMMIT;
        }
        // Free up the file descriptor.
        if !close_ref_gently(lock) {
            addf!(*err, "couldn't close '{}.lock'", b(&update.refname));
            return Err(RefTransactionError::Generic);
        }
        Ok(())
    }

    /// Unlocks any references that are still locked, and closes the transaction.
    fn transaction_cleanup(&self, refs: Refs, transaction: &mut RefTransaction, mut data: FilesTransactionData) {
        order::cleanup(&mut FilesEffects { store: self, refs, transaction, data: &mut data, err: &mut Vec::new() });
    }

    fn do_prepare(
        &self,
        refs: Refs,
        transaction: &mut RefTransaction,
        data: &mut FilesTransactionData,
        err: &mut Vec<u8>,
    ) -> RefResult {
        if transaction.updates.iter().any(|u| u.flags & REF_IS_PRUNING != 0 && u.flags & REF_NO_DEREF == 0) {
            BUG!("REF_IS_PRUNING set without REF_NO_DEREF");
        }
        // If a branch is updated directly and HEAD points to it, then the
        // reflog of HEAD should be updated too; see `commit_ref_update()`.
        let head_ref = refs
            .resolve_ref_unsafe(b"HEAD", RESOLVE_REF_NO_RECURSE)
            .ok()
            .filter(|head| head.flags & REF_ISSYMREF != 0)
            .map(|head| head.name);

        // Acquire all locks, verify old values, check that new values are valid,
        // and write them to the lock files. Only keep one lock file open at a
        // time to avoid running out of file descriptors. More updates might be
        // appended meanwhile.
        let mut refnames_to_check = StringList::new();
        let mut i = 0;
        while i < transaction.updates.len() {
            let idx = i;
            i += 1;
            let result = self.lock_ref_for_update(
                refs,
                transaction,
                idx,
                data,
                head_ref.as_deref(),
                &mut refnames_to_check,
                err,
            );
            if let Err(e) = result {
                if transaction.maybe_set_rejected(idx, e, err) {
                    continue;
                }
                return Err(e);
            }
            let update = &transaction.updates[idx];
            // Root references are never packed.
            if update.flags & REF_DELETING != 0
                && update.flags & (REF_LOG_ONLY | REF_IS_PRUNING) == 0
                && !is_root_ref(&update.refname)
            {
                let flags = transaction.flags;
                data.packed_transaction
                    .get_or_insert_with(|| self.packed_ref_store.transaction_begin(flags))
                    .add_update(&NewUpdate {
                        refname: &update.refname,
                        flags: REF_HAVE_NEW | REF_NO_DEREF,
                        new_oid: Some(&update.new_oid),
                        ..Default::default()
                    });
            }
        }

        // Verify that none of the loose references that we're about to write
        // conflict with any existing packed ones. We accept a race here, since
        // users rely on there not being a global lock.
        self.packed_ref_store.verify_refnames_available(
            &refnames_to_check,
            None,
            None,
            Some(transaction),
            false,
            err,
        )?;

        if let Some(mut packed_transaction) = data.packed_transaction.take() {
            packed_refs_lock(self.packed_ref_store, 0, err)?;
            data.packed_refs_locked = true;
            if is_packed_transaction_needed(self.packed_ref_store, &packed_transaction) {
                // A failure during this step aborts by itself.
                packed_transaction.prepare(err)?;
                data.packed_transaction = Some(packed_transaction);
            } else {
                // We can skip rewriting the file. But we do need to leave it
                // locked, so that somebody else doesn't pack a reference that
                // we are trying to delete.
                packed_transaction.abort(err)?;
            }
        }
        Ok(())
    }

    fn parse_and_write_reflog(
        &self,
        refs: Refs,
        update: &mut RefUpdate,
        data: &mut FilesTransactionData,
        err: &mut Vec<u8>,
    ) -> RefResult {
        let Some(lock_idx) = update.lock else { BUG!("update without a lock") };
        let lock = data.lock(lock_idx);
        let mut old_oid = &lock.old_oid;
        if update.flags & REF_LOG_USE_PROVIDED_OIDS != 0 {
            const COMPLETE: u32 = REF_HAVE_OLD | REF_HAVE_NEW | REF_LOG_ONLY;
            if update.flags & COMPLETE != COMPLETE {
                addf!(*err, _("trying to write reflog for '{}' with incomplete values"), b(&update.refname));
                return Err(RefTransactionError::Generic);
            }
            old_oid = &update.old_oid;
        }
        if let Some(new_target) = &update.new_target {
            // We want to get the resolved value for the target, to ensure that
            // the correct one is added to the reflog. There are no entries for
            // dangling symbolic references.
            match refs.resolve_ref_unsafe(new_target, RESOLVE_REF_READING) {
                Ok(r) => update.new_oid = r.oid,
                Err(_) => return Ok(()),
            }
        }
        let committer = update.committer_info.as_deref();
        let result = self.log_ref_write(
            refs,
            &lock.ref_name,
            old_oid,
            &update.new_oid,
            committer,
            &update.msg,
            update.flags,
            err,
        );
        if result.is_err() {
            prefix_err(err, xstrfmt!("cannot update the ref '{}': ", b(&lock.ref_name)));
            unlock_ref(&mut data.locks[lock_idx]);
            update.lock = None;
        }
        result
    }

    fn do_finish(
        &self,
        refs: Refs,
        transaction: &mut RefTransaction,
        data: &mut FilesTransactionData,
        err: &mut Vec<u8>,
    ) -> RefResult {
        let prefer_symlink_refs = self.write_options(refs).prefer_symlink_refs;

        order::finish(&mut FilesEffects { store: self, refs, transaction, data, err }, prefer_symlink_refs)?;
        self.clear_loose_ref_cache();
        Ok(())
    }

    fn do_finish_initial(&self, refs: Refs, transaction: &mut RefTransaction, err: &mut Vec<u8>) -> RefResult {
        if transaction.state != RefTransactionState::Prepared {
            BUG!("commit called for transaction that is not prepared");
        }
        // It's really undefined to do this in an active repository or when there
        // are existing references: we only lock and change packed-refs. But some
        // remote helpers create the remote "HEAD" and "master" branches before,
        // so we only check that none of the references already exists.
        let opts = RefsForEachRefOptions { flags: REFS_FOR_EACH_INCLUDE_BROKEN, ..Default::default() };
        let names = &transaction.refnames;
        if refs.for_each_ref_ext(&opts, &mut |ref_| i32::from(names.has_string(ref_.name))) != 0 {
            BUG!("initial ref transaction called with existing refs");
        }

        let mut packed_transaction = self.packed_ref_store.transaction_begin(transaction.flags);
        let mut loose_transaction: Option<RefTransaction> = None;
        let mut refnames_to_check = StringList::new();
        for (idx, update) in transaction.updates.iter().enumerate() {
            let log_only = update.flags & REF_LOG_ONLY != 0;
            if !log_only && update.flags & REF_HAVE_OLD != 0 && !update.old_oid.is_null() {
                BUG!("initial ref transaction with old_sha1 set");
            }
            refnames_to_check.append(update.refname.as_slice()).util = Some(idx);
            let mut new_update = NewUpdate {
                refname: &update.refname,
                flags: update.flags & !REF_HAVE_OLD,
                new_oid: Some(&update.new_oid),
                peeled: Some(&update.peeled),
                committer_info: update.committer_info.as_deref(),
                ..Default::default()
            };
            // The packed-refs file doesn't support symbolic references, root
            // references and reflogs.
            if !log_only && update.new_target.is_none() && !is_root_ref(&update.refname) {
                packed_transaction.add_update(&new_update);
                continue;
            }
            if log_only {
                new_update.flags = update.flags;
                new_update.old_oid = Some(&update.old_oid);
                new_update.msg = Some(&update.msg);
            } else if let Some(new_target) = &update.new_target {
                new_update.new_oid = None;
                new_update.new_target = Some(new_target);
            }
            loose_transaction.get_or_insert_with(|| refs.transaction_begin(0)).add_update(&new_update);
        }

        packed_refs_lock(self.packed_ref_store, 0, err)?;
        let affected = StringList::new();
        if let Err(e) =
            refs.verify_refnames_available(&refnames_to_check, Some(&affected), None, Some(transaction), true, err)
        {
            packed_refs_unlock(self.packed_ref_store);
            return Err(e);
        }
        // After a failure the lock stays until the process exits.
        packed_transaction.commit(err).map_err(|_| RefTransactionError::Generic)?;
        packed_refs_unlock(self.packed_ref_store);
        if let Some(mut loose_transaction) = loose_transaction {
            loose_transaction
                .prepare(err)
                .and_then(|()| loose_transaction.commit(err))
                .map_err(|_| RefTransactionError::Generic)?;
        }
        Ok(())
    }
}

impl RefStorageBe for FilesRefStore {
    fn name(&self) -> &'static str {
        "files"
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn release(&self, _refs: Refs) {
        self.clear_loose_ref_cache();
        self.packed_ref_store.release();
        chdir_notify::unregister(self.notify.get());
    }

    fn create_on_disk(&self, refs: Refs, flags: u32, _err: &mut Vec<u8>) -> i32 {
        files_downcast(refs, REF_STORE_WRITE, "create");
        // We need to create a "refs" directory in any case so that older
        // versions of Git can tell that this is a repository. Otherwise they may
        // end up detecting one in a parent directory instead of complaining
        // about an unknown reference format.
        let dir = [refs.gitdir(), b"/refs"].concat();
        let _ = safe_create_leading_directories(None, &dir);
        safe_create_dir(refs.repo, &dir, true);
        adjust_shared_perm(refs.repo, &dir);
        // Common references are not stored in a worktree.
        if flags & REF_STORE_CREATE_ON_DISK_IS_WORKTREE == 0 {
            safe_create_dir(refs.repo, &self.ref_path(refs, b"refs/heads"), true);
            safe_create_dir(refs.repo, &self.ref_path(refs, b"refs/tags"), true);
        }
        0
    }

    fn remove_on_disk(&self, refs: Refs, err: &mut Vec<u8>) -> i32 {
        files_downcast(refs, REF_STORE_WRITE, "remove");
        let mut ret = 0;
        for name in ["refs", "logs"] {
            if remove_dir_recursively(&xstrfmt!("{}/{}", b(refs.gitdir()), name), 0) < 0 {
                addf!(*err, "could not delete {}: {}", name, strerror(errno()));
                ret = -1;
            }
        }
        if self.for_each_root_ref(refs, &mut |refname| {
            let ret = unlink(&[refs.gitdir(), b"/", refname].concat());
            if ret < 0 {
                addf!(*err, "could not delete {}: {}\n", b(refname), strerror(errno()));
            }
            ret
        }) < 0
        {
            ret = -1;
        }
        // Not via the generic function, which would clear the stubs of another
        // backend.
        if self.packed_ref_store.be.remove_on_disk(self.packed_ref_store, err) < 0 {
            ret = -1;
        }
        ret
    }

    fn transaction_prepare(&self, refs: Refs, transaction: &mut RefTransaction, err: &mut Vec<u8>) -> RefResult {
        files_downcast(refs, REF_STORE_WRITE, "ref_transaction_prepare");
        if transaction.flags & REF_TRANSACTION_FLAG_INITIAL == 0 && !transaction.updates.is_empty() {
            let mut data = FilesTransactionData::default();
            order::prepare(&mut FilesEffects { store: self, refs, transaction, data: &mut data, err })?;
            transaction.backend_data = Some(Box::new(data));
        }
        transaction.state = RefTransactionState::Prepared;
        Ok(())
    }

    fn transaction_finish(&self, refs: Refs, transaction: &mut RefTransaction, err: &mut Vec<u8>) -> RefResult {
        self.write_options(refs);
        if transaction.flags & REF_TRANSACTION_FLAG_INITIAL != 0 {
            let result = self.do_finish_initial(refs, transaction, err);
            transaction.state = RefTransactionState::Closed;
            return result;
        }
        let Some(data) = transaction.backend_data.take() else {
            transaction.state = RefTransactionState::Closed;
            return Ok(());
        };
        let mut data = data.downcast::<FilesTransactionData>().unwrap_or_else(|_| BUG!("foreign transaction data"));
        let result = self.do_finish(refs, transaction, &mut data, err);
        self.transaction_cleanup(refs, transaction, *data);
        // This can only work because we have already removed the lock files.
        for update in transaction.updates.iter().filter(|u| u.flags & REF_DELETED_RMDIR != 0) {
            self.try_remove_empty_parents(refs, &update.refname, REMOVE_EMPTY_PARENTS_REF);
        }
        result
    }

    fn transaction_abort(&self, refs: Refs, transaction: &mut RefTransaction, _err: &mut Vec<u8>) -> RefResult {
        let data = transaction.backend_data.take().and_then(|data| data.downcast().ok());
        self.transaction_cleanup(refs, transaction, data.map_or_else(FilesTransactionData::default, |data| *data));
        Ok(())
    }

    fn optimize(&self, refs: Refs, opts: &RefsOptimizeOpts<'_>) -> i32 {
        let this = files_downcast(refs, REF_STORE_WRITE | REF_STORE_ODB, "pack_refs");
        if !this.should_pack_refs(refs, opts) {
            return 0;
        }
        let mut transaction = self.packed_ref_store.transaction_begin(0);
        let mut err = Vec::new();
        let _ = packed_refs_lock(self.packed_ref_store, LOCK_DIE_ON_ERROR, &mut err);
        let mut refs_to_prune = Vec::new();
        this.for_each_ref_to_pack(refs, opts, &mut |ref_| {
            let new = Some(RefValue::Oid(&ref_.oid));
            if transaction.update(ref_.name, new, None, REF_NO_DEREF, None, &mut err).is_err() {
                die!("failure preparing to create packed reference {}: {}", b(ref_.name), b(&err));
            }
            // Schedule the loose reference for pruning if requested.
            if opts.flags & REFS_OPTIMIZE_PRUNE != 0 {
                refs_to_prune.push((ref_.name.to_vec(), ref_.oid));
            }
            true
        });
        if transaction.commit(&mut err).is_err() {
            die!("unable to write new packed-refs: {}", b(&err));
        }
        packed_refs_unlock(self.packed_ref_store);
        for (name, oid) in refs_to_prune.iter().rev() {
            self.prune_ref(refs, name, oid);
        }
        0
    }

    fn optimize_required(&self, refs: Refs, opts: &RefsOptimizeOpts<'_>) -> Result<bool, i32> {
        Ok(files_downcast(refs, REF_STORE_READ, "optimize_required").should_pack_refs(refs, opts))
    }

    fn rename_ref(&self, refs: Refs, oldref: &[u8], newref: &[u8], logmsg: &[u8]) -> i32 {
        self.copy_or_rename_ref(refs, oldref, newref, logmsg, false)
    }

    fn copy_ref(&self, refs: Refs, oldref: &[u8], newref: &[u8], logmsg: &[u8]) -> i32 {
        self.copy_or_rename_ref(refs, oldref, newref, logmsg, true)
    }

    fn iterator_begin(
        &self,
        refs: Refs,
        prefix: &[u8],
        exclude_patterns: &[Vec<u8>],
        flags: u32,
    ) -> Box<dyn RefIterator> {
        let odb = if flags & REFS_FOR_EACH_INCLUDE_BROKEN == 0 { REF_STORE_ODB } else { 0 };
        let this = files_downcast(refs, REF_STORE_READ | odb, "ref_iterator_begin");

        // We must make sure that all loose references are read before accessing
        // the packed-refs file; this avoids a race condition if they are packed
        // by a simultaneous process, but our in-memory view is from before that.
        // So the loose references are read into the cache first. The packed
        // backend checks whether its snapshot is up to date.
        let mut loose_iter = cache_ref_iterator_begin(&this.get_loose_ref_cache(refs), prefix, true);
        if flags & REFS_FOR_EACH_INCLUDE_ROOT_REFS != 0 {
            let root_iter = cache_ref_iterator_begin(&self.create_root_ref_cache(refs), prefix, false);
            loose_iter = overlay_ref_iterator_begin(root_iter, loose_iter);
        }
        // The packed-refs file might contain broken references. This is OK as
        // long as there is a corresponding loose reference that overrides it. So
        // ask for all of them, and check for broken ones after merging.
        let packed_iter =
            self.packed_ref_store.ref_iterator_begin(prefix, exclude_patterns, 0, REFS_FOR_EACH_INCLUDE_BROKEN);
        let iter0 = overlay_ref_iterator_begin(loose_iter, packed_iter);
        Box::new(FilesRefIterator { iter0, repo: refs.repo, flags })
    }

    fn read_raw_ref(
        &self,
        refs: Refs,
        refname: &[u8],
        oid: &mut ObjectId,
        referent: &mut Vec<u8>,
        type_: &mut u32,
    ) -> Result<(), i32> {
        files_downcast(refs, REF_STORE_READ, "read_raw_ref");
        self.read_ref_internal(refs, refname, oid, referent, type_, false)
    }

    fn read_symbolic_ref(&self, refs: Refs, refname: &[u8], referent: &mut Vec<u8>) -> i32 {
        files_downcast(refs, REF_STORE_READ, "read_raw_ref");
        let mut oid = refs.repo.hash_algo().null_oid();
        let mut type_ = 0;
        match self.read_ref_internal(refs, refname, &mut oid, referent, &mut type_, true) {
            Ok(()) if type_ & REF_ISSYMREF == 0 => NOT_A_SYMREF,
            Ok(()) => 0,
            Err(_) => -1,
        }
    }

    fn reflog_iterator_begin(&self, refs: Refs) -> Box<dyn RefIterator> {
        files_downcast(refs, REF_STORE_READ, "reflog_iterator_begin");
        let common = reflog_iterator_begin(refs, &self.gitcommondir.borrow());
        if refs.gitdir() == *self.gitcommondir.borrow() {
            return common;
        }
        merge_ref_iterator_begin(reflog_iterator_begin(refs, refs.gitdir()), common, ref_iterator_select)
    }

    fn for_each_reflog_ent(&self, refs: Refs, refname: &[u8], f: &mut dyn FnMut(&ReflogEnt<'_>) -> i32) -> i32 {
        files_downcast(refs, REF_STORE_READ, "for_each_reflog_ent");
        let Some(mut logfp) = fopen_read(&self.reflog_path(refs, refname)) else { return -1 };
        let mut line = Vec::new();
        while strbuf::getwholeline(&mut line, &mut logfp, b'\n') {
            let ret = show_one_reflog_ent(refs, refname, &line, f).unwrap_or(0);
            if ret != 0 {
                return ret;
            }
        }
        0
    }

    fn for_each_reflog_ent_reverse(&self, refs: Refs, refname: &[u8], f: &mut dyn FnMut(&ReflogEnt<'_>) -> i32) -> i32 {
        files_downcast(refs, REF_STORE_READ, "for_each_reflog_ent_reverse");
        let Some(mut logfp) = fopen_read(&self.reflog_path(refs, refname)) else { return -1 };
        for_each_line_reverse(&mut logfp, refname, &mut |line| show_one_reflog_ent(refs, refname, line, f).unwrap_or(0))
    }

    fn reflog_exists(&self, refs: Refs, refname: &[u8]) -> bool {
        files_downcast(refs, REF_STORE_READ, "reflog_exists");
        lstat(&self.reflog_path(refs, refname)).is_some_and(|st| s_isreg(st.st_mode))
    }

    fn create_reflog(&self, refs: Refs, refname: &[u8], err: &mut Vec<u8>) -> i32 {
        files_downcast(refs, REF_STORE_WRITE, "create_reflog");
        match self.log_ref_setup(refs, refname, true, err) {
            Ok(fd) => {
                fd.map(close);
                0
            }
            Err(_) => -1,
        }
    }

    fn delete_reflog(&self, refs: Refs, refname: &[u8]) -> i32 {
        files_downcast(refs, REF_STORE_WRITE, "delete_reflog");
        remove_path(&self.reflog_path(refs, refname))
    }

    fn reflog_expire(&self, refs: Refs, refname: &[u8], flags: u32, policy: &mut dyn ReflogExpiryPolicy) -> i32 {
        files_downcast(refs, REF_STORE_WRITE, "reflog_expire");
        // The reflog file is locked by holding the lock on the reference
        // itself, plus we might need to update the reference.
        let mut err = Vec::new();
        let Some(mut lock) = self.lock_ref_oid_basic(refs, refname, &mut err) else {
            return error!("cannot lock ref '{}': {}", b(refname), b(&err));
        };
        let status = self.expire_locked(refs, refname, flags, policy, &mut lock);
        lock.lk.rollback();
        status
    }

    fn fsck(&self, refs: Refs, o: &mut dyn FsckRefReporter, wt: &Worktree) -> i32 {
        files_downcast(refs, REF_STORE_READ, "fsck");
        let mut ret = 0;
        if self.fsck_refs_dir(refs, o, wt) < 0 {
            ret = -1;
        }
        if self.for_each_root_ref(refs, &mut |refname| {
            let refname = fsck_refname(wt, refname);
            let path = [&self.gitcommondir.borrow(), b"/".as_slice(), &refname].concat();
            match stat(&path) {
                Some(st) => fsck_ref(refs, o, &refname, &path, st.st_mode),
                None if errno() == libc::ENOENT => 0,
                None => error_errno!("failed to read ref: '{}'", b(&path)),
            }
        }) < 0
        {
            ret = -1;
        }
        if self.packed_ref_store.be.fsck(self.packed_ref_store, o, wt) < 0 {
            ret = -1;
        }
        ret
    }
}

/// Calls `f` for each line, which includes the newline, from the last to the
/// first one, until it returns nonzero.
fn for_each_line_reverse(logfp: &mut Stream, refname: &[u8], f: &mut dyn FnMut(&[u8]) -> i32) -> i32 {
    let cannot_seek = || error!("cannot seek back reflog for {}: {}", b(refname), strerror(errno()));
    // Jump to the end
    let Some(mut pos) = logfp.seek(0, libc::SEEK_END) else { return cannot_seek() };
    // The end of a line whose beginning has not been read yet.
    let mut rest: Vec<u8> = Vec::new();
    let mut at_tail = true;
    while pos > 0 {
        // Fill next block from the end
        let cnt = pos.min(i64::from(libc::BUFSIZ));
        if logfp.seek(pos - cnt, libc::SEEK_SET).is_none() {
            return cannot_seek();
        }
        let mut buf = vec![0; cnt as usize];
        if logfp.read(&mut buf) != buf.len() {
            return error!("cannot read {} bytes from reflog for {}: {}", cnt, b(refname), strerror(errno()));
        }
        pos -= cnt;

        let mut endp = buf.len();
        // Looking at the final LF at the end of the file
        let mut scanp = endp - usize::from(at_tail && buf.ends_with(b"\n"));
        at_tail = false;
        if scanp == 0 {
            break; // The file is one LF, which is not a line.
        }
        // The newline is the end of the previous line, so we have the complete
        // line that starts after it, apart from what was read before.
        while let Some(bp) = buf[..scanp].iter().rposition(|&c| c == b'\n') {
            let line = [&buf[bp + 1..endp], &rest].concat();
            rest.clear();
            (scanp, endp) = (bp, bp + 1);
            let ret = f(&line);
            if ret != 0 {
                return ret;
            }
        }
        // To be combined with the data from the next read. A newline at the very
        // beginning is the exact end of the previous line.
        buf.truncate(endp);
        buf.append(&mut rest);
        rest = buf;
        if scanp > 0 && pos == 0 {
            return f(&rest);
        }
    }
    if !rest.is_empty() {
        BUG!("reverse reflog parser had leftover data");
    }
    0
}

impl FilesRefStore {
    fn expire_locked(
        &self,
        refs: Refs,
        refname: &[u8],
        flags: u32,
        policy: &mut dyn ReflogExpiryPolicy,
        lock: &mut RefLock,
    ) -> i32 {
        // When references are deleted, their reflog is deleted before the
        // reference itself, as there is no separate lock for it. If the reflog
        // doesn't exist after we've acquired the lock, somebody else deleted it
        // and we've got nothing more to do.
        if !refs.reflog_exists(refname) {
            return 0;
        }
        let dry_run = flags & EXPIRE_REFLOGS_DRY_RUN != 0;
        let log_file = self.reflog_path(refs, refname);
        let mut reflog_lock = LockFile::new();
        if !dry_run {
            // This lock has no locking implications, but it does a lot of the
            // work we need, including cleaning up if the program exits
            // unexpectedly.
            if reflog_lock.hold(refs.repo, &log_file, 0) < 0 {
                return error!("{}", b(&unable_to_lock_message(&log_file, errno())));
            }
            reflog_lock.fdopen();
        }

        policy.prepare(refname, &lock.old_oid);
        let mut last_kept_oid = refs.repo.hash_algo().null_oid();
        refs.for_each_reflog_ent(refname, &mut |ent| {
            let mut ent = *ent;
            if flags & EXPIRE_REFLOGS_REWRITE != 0 {
                ent.old_oid = last_kept_oid;
            }
            if policy.should_prune(&ent) || dry_run {
                return 0;
            }
            if let Some(newlog) = reflog_lock.fp() {
                let (old, new, committer, msg) = (ent.old_oid, ent.new_oid, b(ent.committer), b(ent.msg));
                newlog.printf(format_args!("{old} {new} {committer} {} {:+05}\t{msg}", ent.timestamp, ent.tz));
            }
            last_kept_oid = ent.new_oid;
            0
        });
        policy.cleanup();
        if dry_run {
            return 0;
        }

        // It doesn't make sense to adjust a reference pointed to by a symbolic
        // one based on expiring entries in the reflog of the latter. Nor can we
        // update a reference if there are no remaining entries.
        let update = flags & EXPIRE_REFLOGS_UPDATE_REF != 0
            && !last_kept_oid.is_null()
            && refs.resolve_ref_unsafe(refname, RESOLVE_REF_NO_RECURSE).is_ok_and(|r| r.flags & REF_ISSYMREF == 0);
        if !reflog_lock.close() {
            let status = error!("couldn't write {}: {}", b(&log_file), strerror(errno()));
            reflog_lock.rollback();
            return status;
        }
        if update
            && (!write_in_full(lock.lk.fd(), last_kept_oid.to_string().as_bytes())
                || !write_in_full(lock.lk.fd(), b"\n")
                || !close_ref_gently(lock))
        {
            let status = error!("couldn't write {}", b(lock.lk.path()));
            reflog_lock.rollback();
            return status;
        }
        if !reflog_lock.commit() {
            return error!("unable to write reflog '{}' ({})", b(&log_file), strerror(errno()));
        }
        if update && !commit_ref(lock) {
            return error!("couldn't set {}", b(&lock.ref_name));
        }
        0
    }

    fn fsck_refs_dir(&self, refs: Refs, o: &mut dyn FsckRefReporter, wt: &Worktree) -> i32 {
        let dir = [refs.gitdir(), b"/refs"].concat();
        let Some(mut iter) = dir_iterator_begin(&dir, 0) else {
            if errno() == libc::ENOENT && !wt.is_main() {
                return 0;
            }
            return error_errno!("cannot open directory {}", b(&dir));
        };
        let mut ret = 0;
        loop {
            match iter.advance() {
                IterStatus::Ok => {}
                IterStatus::Done => return ret,
                IterStatus::Error => return error!("failed to iterate over '{}'", b(&dir)),
            }
            // Ignore lock files, but not names that are invalid anyway.
            let filename = iter.basename();
            if s_isdir(iter.st.st_mode) || (!filename.starts_with(b".") && filename.ends_with(LOCK_SUFFIX)) {
                continue;
            }
            let refname = fsck_refname(wt, &[b"refs/", iter.relative_path()].concat());
            if fsck_ref(refs, o, &refname, &iter.path, iter.st.st_mode) < 0 {
                ret = -1;
            }
        }
    }
}

/// The name of a reference of a worktree as seen from the main one.
fn fsck_refname(wt: &Worktree, refname: &[u8]) -> Vec<u8> {
    match &wt.id {
        Some(id) => [b"worktrees/", id.as_slice(), b"/", refname].concat(),
        None => refname.to_vec(),
    }
}

fn fsck_symref_target(o: &mut dyn FsckRefReporter, refname: &[u8], referent: &mut Vec<u8>, symbolic_link: bool) -> i32 {
    let mut ret = 0;
    if !symbolic_link {
        let orig_len = referent.len();
        let ends_with_newline = referent.last() == Some(&b'\n');
        strbuf::rtrim(referent);
        if referent.len() == orig_len || !ends_with_newline {
            ret |= o.report_ref(refname, FsckRefMsg::RefMissingNewline, b"misses LF at the end");
        }
        if referent.len() != orig_len && referent.len() != orig_len - 1 {
            let message = b"has trailing whitespaces or newlines";
            ret |= o.report_ref(refname, FsckRefMsg::TrailingRefContent, message);
        }
    }
    ret |= refs_fsck_symref(o, refname, refname, referent);
    if ret != 0 { -1 } else { 0 }
}

fn fsck_refs_content(refs: Refs, o: &mut dyn FsckRefReporter, refname: &[u8], path: &[u8], mode: libc::mode_t) -> i32 {
    if s_islnk(mode) {
        let message = b"use deprecated symbolic link for symref";
        let ret = o.report_ref(refname, FsckRefMsg::SymlinkRef, message);
        let gitdir = absolute_path(refs.repo.git_dir());
        let mut abs_gitdir = normalize_path(&gitdir).unwrap_or(gitdir);
        strbuf::complete(&mut abs_gitdir, b'/');
        let target = realpath(path);
        let mut referent = target.strip_prefix(abs_gitdir.as_slice()).unwrap_or(&target).to_vec();
        return ret | fsck_symref_target(o, refname, &mut referent, true);
    }
    let mut content = Vec::new();
    if strbuf::read_file(&mut content, path) < 0 {
        // It could be removed by another concurrent process.
        if errno() == libc::ENOENT {
            return 0;
        }
        return error_errno!("cannot read ref file '{}'", b(path));
    }
    let mut oid = refs.repo.hash_algo().null_oid();
    let mut referent = Vec::new();
    let mut type_ = 0;
    match parse_loose_ref_contents(refs.repo.hash_algo(), &content, &mut oid, &mut referent, &mut type_) {
        Err(_) => {
            strbuf::rtrim(&mut content);
            let len = content.iter().position(|&c| c == 0).unwrap_or(content.len());
            o.report_ref(refname, FsckRefMsg::BadRefContent, &content[..len])
        }
        Ok(_) if type_ & REF_ISSYMREF != 0 => fsck_symref_target(o, refname, &mut referent, false),
        Ok(b"") => o.report_ref(refname, FsckRefMsg::RefMissingNewline, b"misses LF at the end"),
        Ok(b"\n") => refs_fsck_ref(o, refname, &oid),
        Ok(trailing) => {
            let message = xstrfmt!("has trailing garbage: '{}'", b(trailing));
            o.report_ref(refname, FsckRefMsg::TrailingRefContent, &message)
        }
    }
}

fn fsck_ref(refs: Refs, o: &mut dyn FsckRefReporter, refname: &[u8], path: &[u8], mode: libc::mode_t) -> i32 {
    if o.verbose() {
        eprintf!("Checking {}\n", b(refname));
    }
    let mut ret = 0;
    if !s_isreg(mode) && !s_islnk(mode) {
        if o.report_ref(refname, FsckRefMsg::BadRefFiletype, b"unexpected file type") != 0 {
            ret = -1;
        }
        return ret;
    }
    if !is_root_ref(refname)
        && !check_refname_format(refname, 0)
        && o.report_ref(refname, FsckRefMsg::BadRefName, b"invalid refname format") != 0
    {
        ret = -1;
    }
    if fsck_refs_content(refs, o, refname, path, mode) != 0 {
        ret = -1;
    }
    ret
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_in_reverse() {
        let long = |len: usize| [vec![b'x'; len], b"\n".to_vec()].concat();
        let block = libc::BUFSIZ as usize;
        let mut contents = vec![b"\n".to_vec(), b"a\n".to_vec(), b"a\nb\n\nc\n".to_vec(), b"a\nno newline".to_vec()];
        // The end of a line at each place around the limits of blocks
        for len in (block - 3..block + 3).chain(3 * block - 3..3 * block + 3) {
            contents.push([long(len), b"last\n".to_vec()].concat());
            contents.push([b"first\n".to_vec(), long(len)].concat());
            contents.push([b"first\n".to_vec(), long(1), long(len), long(7)].concat());
        }
        for content in contents {
            let mut file = crate::tempfile::mks_tempfile_tsm(b"ori-XXXXXX", 0, 0o600).unwrap();
            assert!(write_in_full(file.fd(), &content));
            let mut lines = Vec::new();
            let mut fp = fopen_read(file.path()).unwrap();
            assert_eq!(for_each_line_reverse(&mut fp, b"x", &mut |line| (lines.push(line.to_vec()), 0).1), 0);
            lines.reverse();
            // A file of one newline has no line.
            assert_eq!(lines.concat(), if content == b"\n" { b"" } else { &content[..] });
            assert!(lines.iter().rev().skip(1).all(|line| line.iter().filter(|&&c| c == b'\n').count() == 1));
            file.delete();
        }
    }
}
