//! The reftable backend. Ported from refs/reftable-backend.c.
//!
//! No borrow of a stack or of its cached iterator is held while other parts of
//! the reference code run: these can read the same stack, and reload it.

use super::*;
use crate::abspath::realpath_gently;
use crate::chdir_notify::{self, reparent_relative_path};
use crate::config::{git_config_bool, git_config_int64, git_config_ulong, repo_config};
use crate::ctype::is_glob_special;
use crate::date::{minutes_to_tz, tz_to_minutes};
use crate::dir::remove_dir_recursively;
use crate::environment::FSYNC_COMPONENT_REFERENCE;
use crate::hash::HashAlgo;
use crate::ident::{IDENT_NO_DATE, IdentSplit, WantIdent, fmt_ident, git_committer_info, split_ident_line};
use crate::lockfile::LOCKFILE_PID_ENABLED;
use crate::parse::{git_env_bool, strtoumax};
use crate::path::{adjust_shared_perm, calc_shared_perm, safe_create_dir, safe_create_leading_directories};
use crate::qsort::qsort_by;
use crate::reftable::record::HashBytes;
use crate::reftable::{
    Addition, Error, Hash, LogRecord, LogUpdate, LogValue, RecordIterator, RefRecord, RefValue as RecordValue, Stack,
    StackOptions, WriteOptions, Writer, fsck, system,
};
use crate::trace2::{self, CounterId};
use crate::write_or_die::fsync_component;
use std::any::Any;
use std::cell::OnceCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::Ordering::Relaxed;

type Result<T = (), E = Error> = std::result::Result<T, E>;

/// Used as a flag of an update when it was via an update to HEAD.
const REF_UPDATE_VIA_HEAD: u32 = 1 << 8;

struct ReftableBackend {
    stack: RefCell<Stack>,
    /// Reused for looking up single references until the stack is reloaded.
    it: Rc<RefCell<Option<RecordIterator<'static>>>>,
}

fn hash_algo_of(hash_id: Hash) -> HashAlgo {
    match hash_id {
        Hash::Sha1 => HashAlgo::Sha1,
        Hash::Sha256 => HashAlgo::Sha256,
    }
}

fn hash_bytes(oid: &ObjectId) -> HashBytes {
    let mut hash = HashBytes::default();
    hash[..oid.raw().len()].copy_from_slice(oid.raw());
    hash
}

impl ReftableBackend {
    fn new(path: &[u8], hash_id: Hash) -> Result<Rc<ReftableBackend>> {
        let it = Rc::new(RefCell::new(None));
        let cached = it.clone();
        let on_reload: Rc<dyn Fn()> = Rc::new(move || _ = cached.take());
        let opts = StackOptions { hash_id, on_reload: Some(on_reload), ..Default::default() };
        Ok(Rc::new(ReftableBackend { stack: RefCell::new(Stack::new(path, &opts)?), it }))
    }

    fn reload(&self) -> Result {
        self.stack.borrow_mut().reload()
    }

    fn next_update_index(&self) -> u64 {
        self.stack.borrow().next_update_index()
    }

    fn log_iterator(&self) -> Result<RecordIterator<'static>> {
        self.stack.borrow().init_log_iterator()
    }

    /// Returns false if the reference does not exist.
    fn read_ref(&self, refname: &[u8], oid: &mut ObjectId, referent: &mut Vec<u8>, type_: &mut u32) -> Result<bool> {
        let mut it = self.it.borrow_mut();
        if it.is_none() {
            *it = Some(self.stack.borrow().init_ref_iterator()?);
        }
        let Some(it) = it.as_mut() else { unreachable!() };
        let mut ref_ = RefRecord::default();
        if !it.seek_ref(refname)? || !it.next_ref(&mut ref_)? || ref_.refname != refname {
            return Ok(false);
        }
        match &ref_.value {
            RecordValue::Deletion => return Ok(false),
            RecordValue::Symref(target) => {
                referent.clone_from(target);
                *type_ |= REF_ISSYMREF;
            }
            RecordValue::Val1(value) | RecordValue::Val2 { value, .. } => {
                *oid = ObjectId::from_raw(value, hash_algo_of(self.stack.borrow().hash_id()));
            }
        }
        Ok(true)
    }

    /// `reftable_stack_add()`: `write_table` runs while the stack is locked, but
    /// not borrowed.
    fn add(&self, opts: &WriteOptions, write_table: impl FnOnce(&mut Writer<'_>) -> Result) -> Result {
        let mut add = self.stack.borrow_mut().new_addition(opts)?;
        add.add(write_table)?;
        add.commit(&mut self.stack.borrow_mut())
    }

    /// Yields the entries of a reflog that are not deleted, the newest first.
    fn log_records(&self, refname: &[u8]) -> Result<LogRecords> {
        let mut it = self.log_iterator()?;
        let done = !it.seek_log(refname)?;
        Ok(LogRecords { it, refname: refname.to_vec(), done })
    }
}

struct LogRecords {
    it: RecordIterator<'static>,
    refname: Vec<u8>,
    done: bool,
}

impl Iterator for LogRecords {
    type Item = Result<LogRecord>;

    fn next(&mut self) -> Option<Result<LogRecord>> {
        while !self.done {
            let mut log = LogRecord::default();
            match self.it.next_log(&mut log) {
                Ok(found) => self.done = !found || log.refname != self.refname,
                Err(e) => {
                    self.done = true;
                    return Some(Err(e));
                }
            }
            if !self.done && !log.is_deletion() {
                return Some(Ok(log));
            }
        }
        None
    }
}

/// Options used when writing to or compacting the stacks.
struct BeWriteOptions {
    opts: WriteOptions,
    log_all_ref_updates: Option<LogRefsConfig>,
}

struct ReftableRefStore {
    /// Refers to the common directory and thus contains common references as
    /// well as those of the main worktree. `None` if there was an error.
    main_backend: RefCell<Option<Rc<ReftableBackend>>>,
    /// Refers to the git directory if the store is opened via a worktree. It
    /// thus contains the per-worktree references.
    worktree_backend: RefCell<Option<Rc<ReftableBackend>>>,
    /// Backends by their worktree names. The map is populated lazily when we
    /// try to resolve `worktrees/$worktree` references.
    worktree_backends: RefCell<HashMap<Vec<u8>, Rc<ReftableBackend>>>,
    hash_id: Hash,
    /// Parsed from the configuration lazily on first use so that we don't have
    /// to access it when initializing the store.
    write_opts: OnceCell<BeWriteOptions>,
    store_flags: u32,
    err: Cell<Result>,
    notify: Cell<usize>,
}

/// The backend of a store, which must be of this type and support at least
/// `required_flags`.
fn reftable_be_downcast(ref_store: Refs, required_flags: u32, caller: &str) -> &'static ReftableRefStore {
    let Some(refs) = ref_store.be.as_any().downcast_ref::<ReftableRefStore>() else {
        BUG!("ref_store is type \"{}\" not \"reftables\" in {}", ref_store.backend_name(), caller)
    };
    if refs.store_flags & required_flags != required_flags {
        BUG!("operation {} requires abilities 0x{:x}, but only have 0x{:x}", caller, required_flags, refs.store_flags);
    }
    refs
}

fn code_of(ret: Result) -> i32 {
    match ret {
        Ok(()) => 0,
        Err(e) => {
            assert!(e != Error::Api, "misuse of the reftable API");
            e.code()
        }
    }
}

pub(crate) fn reftable_be_init(repo: &'static Repository, payload: Option<&[u8]>, gitdir: &[u8], flags: u32) -> Refs {
    let (mut refdir, ref_common_dir, is_worktree) = refs_compute_filesystem_location(gitdir, payload);
    let hash_id = match repo.hash_algo() {
        HashAlgo::Sha1 => Hash::Sha1,
        HashAlgo::Sha256 => Hash::Sha256,
    };
    let be = ReftableRefStore {
        main_backend: RefCell::default(),
        worktree_backend: RefCell::default(),
        worktree_backends: RefCell::default(),
        hash_id,
        write_opts: OnceCell::new(),
        store_flags: flags,
        err: Cell::new(Ok(())),
        notify: Cell::new(0),
    };
    let ref_store = RefStore::alloc(repo, &refdir, Box::new(be));
    let refs = reftable_be_downcast(ref_store, 0, "init");

    // Set up the main stack that is hosted in GIT_COMMON_DIR. It contains both
    // the shared and the main worktree references.
    let mut path = if is_worktree { ref_common_dir } else { realpath_gently(&ref_common_dir).unwrap_or_default() };
    path.extend_from_slice(b"/reftable");
    let result = ReftableBackend::new(&path, hash_id).and_then(|be| {
        refs.main_backend.replace(Some(be));
        // If we're in a worktree we also need to set up the stack that is
        // contained in the per-worktree GIT_DIR. We have no way to figure out
        // the worktree name here, and thus can't also add it to our map.
        if is_worktree {
            refdir.extend_from_slice(b"/reftable");
            refs.worktree_backend.replace(Some(ReftableBackend::new(&refdir, hash_id)?));
        }
        Ok(())
    });
    refs.err.set(result);
    if result.is_ok() {
        refs.notify.set(chdir_notify::register(|old_cwd, new_cwd| {
            ref_store.set_gitdir(&reparent_relative_path(old_cwd, new_cwd, ref_store.gitdir()));
        }));
    }
    code_of(result);
    ref_store
}

/// `fill_reftable_log_record()`
fn log_update(split: &IdentSplit<'_>, message: &[u8], opts: &WriteOptions) -> LogUpdate {
    let (date, tz) = split.date.unwrap_or((b"0", b"+0000"));
    let (sign, digits) = match tz.split_first() {
        Some((b'-', rest)) => (-1, rest),
        Some((b'+', rest)) => (1, rest),
        _ => (1, tz),
    };
    LogUpdate {
        name: split.name.to_vec(),
        email: split.mail.to_vec(),
        // atol() and atoi()
        time: strtoumax(date, 10).0.min(i64::MAX as u64),
        tz_offset: tz_to_minutes((strtoumax(digits, 10).0 as i32).wrapping_mul(sign)) as i16,
        message: Some(message[..message.len().min(opts.block_size as usize / 2)].to_vec()),
        ..Default::default()
    }
}

fn deletion(refname: &[u8], update_index: u64) -> LogRecord {
    LogRecord { refname: refname.to_vec(), update_index, value: LogValue::Deletion }
}

/// The value to write for an object.
fn record_value(oid: &ObjectId, peeled: Option<&ObjectId>) -> RecordValue {
    match peeled {
        Some(peeled) => RecordValue::Val2 { value: hash_bytes(oid), target_value: hash_bytes(peeled) },
        None => RecordValue::Val1(hash_bytes(oid)),
    }
}

/// Updates of one stack in a transaction.
struct TableUpdates {
    be: Rc<ReftableBackend>,
    addition: Addition,
    /// Indices of the updates with the current value of each.
    updates: Vec<(usize, ObjectId)>,
}

/// `struct reftable_transaction_data`: updates can span multiple stacks when
/// they are for references of multiple worktrees.
type TransactionData = Vec<TableUpdates>;

impl ReftableRefStore {
    fn write_options(&self, refs: Refs) -> &BeWriteOptions {
        // What the configuration says now also applies to locks taken later.
        system::set_hooks(system::Hooks {
            fsync: |fd| fsync_component(FSYNC_COMPONENT_REFERENCE, fd),
            adjust_shared_perm: |path| adjust_shared_perm(crate::repository::the_repository(), path),
            lockfile_pid: LOCKFILE_PID_ENABLED.load(Relaxed),
        });
        self.write_opts.get_or_init(|| {
            // SAFETY: umask() has no preconditions; the mask is restored at once.
            let mask = unsafe {
                let mask = libc::umask(0);
                libc::umask(mask);
                mask
            };
            let mut opts = WriteOptions {
                default_permissions: calc_shared_perm(refs.repo, 0o666 & !u32::from(mask)),
                disable_auto_compact: !git_env_bool("GIT_TEST_REFTABLE_AUTOCOMPACTION", true),
                lock_timeout_ms: 100,
                ..Default::default()
            };
            let mut log_all_ref_updates = None;
            repo_config(Some(refs.repo), &mut |var, value, kvi| {
                match var {
                    b"reftable.blocksize" => {
                        let block_size = git_config_ulong(var, value, kvi);
                        if block_size > 16777215 {
                            die!("reftable block size cannot exceed 16MB");
                        }
                        opts.block_size = block_size as u32;
                    }
                    b"reftable.restartinterval" => {
                        let restart_interval = git_config_ulong(var, value, kvi);
                        opts.restart_interval = u16::try_from(restart_interval)
                            .unwrap_or_else(|_| die!("reftable block size cannot exceed {}", u16::MAX));
                    }
                    b"reftable.indexobjects" => opts.skip_index_objects = !git_config_bool(var, value),
                    b"reftable.geometricfactor" => {
                        let factor = git_config_ulong(var, value, kvi);
                        opts.auto_compaction_factor = u8::try_from(factor)
                            .unwrap_or_else(|_| die!("reftable geometric factor cannot exceed {}", u8::MAX));
                    }
                    b"reftable.locktimeout" => {
                        let lock_timeout = git_config_int64(var, value, kvi);
                        if lock_timeout < 0 && lock_timeout != -1 {
                            die!("reftable lock timeout does not support negative values other than -1");
                        }
                        opts.lock_timeout_ms = lock_timeout;
                    }
                    b"core.logallrefupdates" => {
                        log_all_ref_updates = Some(refs_parse_log_all_ref_updates_config(value));
                    }
                    _ => {}
                }
                0
            });
            // We have to mirror the default block size of the reftable library
            // here, as we need the proper one to trim reflog messages so that
            // they fit.
            if opts.block_size == 0 {
                opts.block_size = 4096;
            }
            BeWriteOptions { opts, log_all_ref_updates }
        })
    }

    fn main_backend(&self) -> Result<Rc<ReftableBackend>> {
        self.main_backend.borrow().clone().ok_or_else(|| self.err.get().err().unwrap_or(Error::General))
    }

    /// The stack of the current worktree.
    fn current_backend(&self) -> Result<Rc<ReftableBackend>> {
        // If there is no worktree stack then we're in the main worktree.
        let worktree_backend = self.worktree_backend.borrow().clone();
        worktree_backend.map_or_else(|| self.main_backend(), Ok)
    }

    fn backend_for_worktree(&self, refs: Refs, worktree_name: &[u8]) -> Result<Rc<ReftableBackend>> {
        if let Some(be) = self.worktree_backends.borrow().get(worktree_name) {
            return Ok(be.clone());
        }
        let worktree_dir = [refs.repo.common_dir(), b"/worktrees/", worktree_name, b"/reftable"].concat();
        let be = ReftableBackend::new(&worktree_dir, self.hash_id);
        self.err.set(be.as_ref().map(|_| ()).map_err(|e| *e));
        let be = be?;
        self.worktree_backends.borrow_mut().insert(worktree_name.to_vec(), be.clone());
        Ok(be)
    }

    /// Some references are global to the repository, while others are local to
    /// the worktree (e.g. HEAD, refs/bisect/*). We solve this by having multiple
    /// separate databases, one for the shared references, one for those of the
    /// current worktree, and one for each additional worktree. For reading, we
    /// merge the view of both the shared and the current worktree's references
    /// when necessary.
    ///
    /// Also returns the name that is local to the stack: `worktrees/$name/ref`
    /// is stored in its normalized form.
    fn backend_for<'a>(&self, refs: Refs, refname: &'a [u8], reload: bool) -> Result<(Rc<ReftableBackend>, &'a [u8])> {
        let (worktree_type, wtname, rewritten_ref) = parse_worktree_ref(refname);
        let be = match worktree_type {
            // When this is the current worktree, then we set up its stack
            // twice. This is wasteful, but in the reading case it shouldn't
            // matter. And in the writing case we would notice that the stack is
            // locked already and error out when trying to write via both.
            RefWorktreeType::Other => self.backend_for_worktree(refs, wtname.unwrap_or_default())?,
            RefWorktreeType::Current => self.current_backend()?,
            RefWorktreeType::Main | RefWorktreeType::Shared => self.main_backend()?,
        };
        if reload {
            be.reload()?;
        }
        Ok((be, rewritten_ref))
    }

    /// Finds the updates for the stack of a reference. This locks the stack for
    /// concurrent modification if necessary.
    fn table_for(&self, refs: Refs, tx_data: &mut TransactionData, refname: &[u8], err: &mut Vec<u8>) -> Result<usize> {
        // This gets called in a loop, and we don't want to repeatedly reload
        // the stack. It is reloaded when it gets locked.
        let (be, _) = self.backend_for(refs, refname, false)?;
        if let Some(i) = tx_data.iter().position(|table| Rc::ptr_eq(&table.be, &be)) {
            return Ok(i);
        }
        // Reading the configuration can read HEAD, and thus this stack.
        let opts = &self.write_options(refs).opts;
        let addition = be.stack.borrow_mut().new_addition(opts).inspect_err(|e| {
            if *e == Error::Lock {
                err.extend_from_slice(b"cannot lock references");
            }
        })?;
        tx_data.push(TableUpdates { be, addition, updates: Vec::new() });
        Ok(tx_data.len() - 1)
    }

    fn queue_update(
        &self,
        refs: Refs,
        tx_data: &mut TransactionData,
        transaction: &RefTransaction,
        idx: usize,
        current_oid: ObjectId,
        err: &mut Vec<u8>,
    ) -> RefResult {
        let table = self.table_for(refs, tx_data, &transaction.updates[idx].refname, err);
        let table = table.map_err(|_| RefTransactionError::Generic)?;
        tx_data[table].updates.push((idx, current_oid));
        Ok(())
    }

    fn prepare_single_update(
        &self,
        refs: Refs,
        tx_data: &mut TransactionData,
        transaction: &mut RefTransaction,
        idx: usize,
        refnames_to_check: &mut StringList<usize>,
        head_referent: Option<&[u8]>,
        referent: &mut Vec<u8>,
        err: &mut Vec<u8>,
    ) -> RefResult {
        let refname = transaction.updates[idx].refname.clone();
        let name = b(&refname);
        let flags = transaction.updates[idx].flags;
        let mut current_oid = refs.repo.hash_algo().null_oid();
        // There is no need to reload the stacks here as this happened when they
        // got locked. So there shouldn't have been any concurrent modification.
        let (be, rewritten_ref) = self.backend_for(refs, &refname, false).map_err(|_| RefTransactionError::Generic)?;

        if flags & REF_LOG_USE_PROVIDED_OIDS != 0 {
            if flags & REF_HAVE_OLD == 0 || flags & REF_HAVE_NEW == 0 || flags & REF_LOG_ONLY == 0 {
                addf!(*err, _("trying to write reflog for '{name}' with incomplete values"));
                return Err(RefTransactionError::Generic);
            }
            let old_oid = transaction.updates[idx].old_oid;
            return self.queue_update(refs, tx_data, transaction, idx, old_oid, err);
        }

        // When we update the reference that HEAD points to we enqueue a second
        // log-only update for HEAD so that its reflog is updated accordingly.
        if flags & (REF_LOG_ONLY | REF_UPDATE_VIA_HEAD) == 0 && head_referent == Some(rewritten_ref) {
            // First make sure that HEAD is not already in the transaction.
            if transaction.refnames.has_string(b"HEAD") {
                addf!(*err, _("multiple updates for 'HEAD' (including one via its referent '{name}') are not allowed"));
                return Err(RefTransactionError::NameConflict);
            }
            let u = &transaction.updates[idx];
            let (new_oid, old_oid, peeled, msg) = (u.new_oid, u.old_oid, u.peeled, u.msg.clone());
            transaction.add_update(&NewUpdate {
                refname: b"HEAD",
                flags: flags | REF_LOG_ONLY | REF_NO_DEREF,
                new_oid: Some(&new_oid),
                old_oid: Some(&old_oid),
                peeled: Some(&peeled),
                msg: Some(&msg),
                ..Default::default()
            });
        }

        let mut type_ = transaction.updates[idx].type_;
        let exists = be.read_ref(rewritten_ref, &mut current_oid, referent, &mut type_);
        transaction.updates[idx].type_ = type_;
        if !exists.map_err(|_| RefTransactionError::Generic)? {
            if transaction.updates[idx].expects_existing_old_ref() {
                let original = b(transaction.original_update_refname(idx));
                addf!(*err, _("cannot lock ref '{original}': unable to resolve reference '{name}'"));
                return Err(RefTransactionError::NonexistentRef);
            }
            // The reference does not exist, and we either have no old object ID
            // or expect it to not exist. We can thus skip below checks as well
            // as the splitting. But we do want to verify that there is no
            // conflicting reference so that we can output a proper message
            // instead of failing at a later point.
            refnames_to_check.append(&refname[..]).util = Some(idx);
            // There is no need to write the deletion of what doesn't exist.
            if flags & REF_HAVE_NEW != 0 && !transaction.updates[idx].has_null_new_value() {
                self.queue_update(refs, tx_data, transaction, idx, current_oid, err)?;
            }
            return Ok(());
        }

        if type_ & REF_ISSYMREF != 0 {
            // The stack is locked at this point already, so it is safe to
            // resolve the reference here without causing races.
            let resolved = refs.resolve_ref_unsafe(&refname, 0);
            current_oid = resolved.as_ref().map_or(current_oid, |r| r.oid);
            if flags & REF_NO_DEREF != 0 {
                if flags & REF_HAVE_OLD != 0 && resolved.is_err() {
                    addf!(*err, _("cannot lock ref '{name}': error reading reference"));
                    return Err(RefTransactionError::Generic);
                }
            } else {
                let via_head = if rewritten_ref == b"HEAD" { REF_UPDATE_VIA_HEAD } else { 0 };
                if transaction.refnames.has_string(referent) {
                    let referent = b(referent);
                    addf!(
                        *err,
                        _("multiple updates for '{referent}' (including one via symref '{name}') are not allowed")
                    );
                    return Err(RefTransactionError::NameConflict);
                }
                // If we are updating a symref (e.g. HEAD), we should also update
                // the branch that it points to.
                let u = &transaction.updates[idx];
                let (new_oid, old_oid, peeled) = (u.new_oid, u.old_oid, u.peeled);
                let (new_target, old_target) = (u.new_target.clone(), u.old_target.clone());
                let (committer_info, msg) = (u.committer_info.clone(), u.msg.clone());
                let new_update = transaction.add_update(&NewUpdate {
                    refname: referent,
                    flags: flags | via_head,
                    new_oid: new_target.is_none().then_some(&new_oid),
                    old_oid: old_target.is_none().then_some(&old_oid),
                    peeled: Some(&peeled),
                    new_target: new_target.as_deref(),
                    old_target: old_target.as_deref(),
                    committer_info: committer_info.as_deref(),
                    msg: Some(&msg),
                });
                transaction.updates[new_update].parent_update = Some(idx);
                // Change the symbolic update to log only.
                transaction.updates[idx].flags |= REF_LOG_ONLY | REF_NO_DEREF;
            }
        }

        // Verify that the old value matches our expectations. The messages do
        // not make a lot of sense here as we never lock individual references.
        // But they match what the files backend returns.
        let u = &transaction.updates[idx];
        let original = b(transaction.original_update_refname(idx));
        let old_oid = u.old_oid;
        if let Some(old_target) = &u.old_target {
            if type_ & REF_ISSYMREF == 0 {
                let old_target = b(old_target);
                addf!(
                    *err,
                    _("cannot lock ref '{original}': expected symref with target '{old_target}': but is a regular ref")
                );
                return Err(RefTransactionError::ExpectedSymref);
            }
            transaction.check_old_target(referent, idx, err)?;
        } else if needs_old_oid(u.flags) {
            match compare_old_oid(u.flags, &current_oid, &old_oid, referent) {
                OldOidCheck::Match => {}
                OldOidCheck::Dangling => {
                    addf!(*err, _("cannot lock ref '{original}': dangling symref already exists"));
                    return Err(RefTransactionError::CreateExists);
                }
                OldOidCheck::Exists => {
                    addf!(*err, _("cannot lock ref '{original}': reference already exists"));
                    return Err(RefTransactionError::CreateExists);
                }
                OldOidCheck::Missing => {
                    addf!(*err, _("cannot lock ref '{original}': reference is missing but expected {old_oid}"));
                    return Err(RefTransactionError::NonexistentRef);
                }
                OldOidCheck::Different => {
                    addf!(*err, _("cannot lock ref '{original}': is at {current_oid} but expected {old_oid}"));
                    return Err(RefTransactionError::IncorrectOldValue);
                }
            }
        }

        // Otherwise this is a no-op update that can be skipped. This is not only
        // for the sake of efficiency, but also skips writing unneeded reflog
        // entries.
        if type_ & REF_ISSYMREF != 0
            || u.flags & REF_LOG_ONLY != 0
            || u.flags & REF_HAVE_NEW != 0 && current_oid != u.new_oid
        {
            self.queue_update(refs, tx_data, transaction, idx, current_oid, err)?;
        }
        Ok(())
    }

    /// The part of the preparation whose failure closes the transaction. An
    /// error is reported with its text unless there is a message already.
    fn do_prepare(
        &self,
        refs: Refs,
        transaction: &mut RefTransaction,
        tx_data: &mut TransactionData,
        err: &mut Vec<u8>,
    ) -> Result<(), (RefTransactionError, Error)> {
        let failure = |e: Error| (RefTransactionError::Reftable(e), e);
        self.err.get().map_err(failure)?;
        let count = transaction.updates.len();
        prepare_after_locks(
            (transaction, tx_data, err),
            count,
            |(tx, data, err), i| self.table_for(refs, data, &tx.updates[i].refname, err).map(|_| ()).map_err(failure),
            |(tx, data, err)| self.prepare_locked(refs, tx, data, err),
        )
    }

    fn prepare_locked(
        &self,
        refs: Refs,
        transaction: &mut RefTransaction,
        tx_data: &mut TransactionData,
        err: &mut Vec<u8>,
    ) -> Result<(), (RefTransactionError, Error)> {
        let failure = |e: Error| (RefTransactionError::Reftable(e), e);

        // It's dubious whether we should reload the stack that "HEAD" belongs
        // to. It may happen that we only modify other stacks, so that it may be
        // stale. On the other hand, reloading it without locking it feels wrong,
        // too, as HEAD could be modified concurrently at any point in time.
        let (be, _) = self.backend_for(refs, b"HEAD", false).map_err(failure)?;
        let mut head_oid = refs.repo.hash_algo().null_oid();
        let (mut head_referent, mut head_type) = (Vec::new(), 0);
        be.read_ref(b"HEAD", &mut head_oid, &mut head_referent, &mut head_type).map_err(failure)?;
        let head_referent = (head_type == REF_ISSYMREF).then_some(&head_referent[..]);

        let mut refnames_to_check = StringList::new();
        let mut referent = Vec::new();
        // The loop also gets to the updates that are added by it.
        let mut idx = 0;
        while idx < transaction.updates.len() {
            let to_check = &mut refnames_to_check;
            let ret = self.prepare_single_update(
                refs,
                tx_data,
                transaction,
                idx,
                to_check,
                head_referent,
                &mut referent,
                err,
            );
            if let Err(e) = ret
                && !transaction.maybe_set_rejected(idx, e, err)
            {
                return Err((e, Error::from_code(e.code())));
            }
            idx += 1;
        }
        let initial = transaction.flags & REF_TRANSACTION_FLAG_INITIAL != 0;
        refs.verify_refnames_available(&refnames_to_check, None, None, Some(transaction), initial, err)
            .map_err(|e| (e, Error::from_code(e.code())))
    }

    fn should_write_log(&self, refs: Refs, refname: &[u8]) -> bool {
        let log_refs_cfg = self
            .write_options(refs)
            .log_all_ref_updates
            .unwrap_or_else(|| if refs.repo.is_bare() { LogRefsConfig::None } else { LogRefsConfig::Normal });
        match log_refs_cfg {
            LogRefsConfig::None => refs.reflog_exists(refname),
            LogRefsConfig::Always => true,
            LogRefsConfig::Normal => should_autocreate_reflog(log_refs_cfg, refname) || refs.reflog_exists(refname),
        }
    }

    fn write_transaction_table(
        &self,
        refs: Refs,
        writer: &mut Writer<'_>,
        be: &ReftableBackend,
        updates: &mut [(usize, ObjectId)],
        transaction: &RefTransaction,
    ) -> Result {
        let ts = be.next_update_index();
        let opts = &self.write_options(refs).opts;
        let committer_info = git_committer_info(0);
        let split = |info| split_ident_line(info).unwrap_or_else(|| BUG!("failed splitting committer info"));
        let mut logs = Vec::new();

        // If there is an index set, it should take preference (default is 0).
        // This ensures that updates with indexes are sorted amongst themselves.
        qsort_by(updates, |a, b| {
            let (a, b) = (&transaction.updates[a.0], &transaction.updates[b.0]);
            if a.index != 0 || b.index != 0 { a.index.cmp(&b.index) } else { a.refname.cmp(&b.refname) }
        });

        // During reflog migration, we add indexes for a single reflog with
        // multiple entries. Each entry will contain a different update index,
        // so set the limits accordingly.
        writer.set_limits(ts, ts + transaction.max_index)?;

        for (idx, current_oid) in updates.iter() {
            let u = &transaction.updates[*idx];
            if u.rejection.is_some() {
                continue;
            }
            // Write a reflog entry when updating a reference to point to
            // something new if this is forced or the configuration tells us to.
            // If the reference is about to be deleted, we always want to delete
            // the reflog.
            if u.flags & REF_HAVE_NEW != 0 && u.type_ & REF_ISSYMREF == 0 && u.has_null_new_value() {
                // While it is not strictly required to delete reflogs together
                // with their references, this matches the behaviour of the files
                // backend. We have no better way than to delete all entries one
                // by one.
                for log in be.log_records(&u.refname)? {
                    logs.push(deletion(&u.refname, log?.update_index));
                }
            } else if u.flags & REF_SKIP_CREATE_REFLOG == 0
                && u.flags & REF_HAVE_NEW != 0
                && (u.flags & REF_FORCE_CREATE_REFLOG != 0 || self.should_write_log(refs, &u.refname))
            {
                let new_oid = match &u.new_target {
                    None => Some(u.new_oid),
                    // Creating reflogs for dangling symref updates is skipped. It
                    // would be nice to capture this as zero updates however.
                    Some(target) => refs.resolve_ref_unsafe(target, RESOLVE_REF_READING).ok().map(|r| r.oid),
                };
                if let Some(new_oid) = new_oid {
                    let c = split(u.committer_info.as_deref().unwrap_or(&committer_info));
                    logs.push(LogRecord {
                        refname: u.refname.clone(),
                        // Updates are sorted by the writer. So updates for the
                        // same name need to contain different update indices.
                        update_index: ts + u.index,
                        value: LogValue::Update(LogUpdate {
                            new_hash: hash_bytes(&new_oid),
                            old_hash: hash_bytes(current_oid),
                            ..log_update(&c, &u.msg, opts)
                        }),
                    });
                }
            }

            if u.flags & REF_LOG_ONLY != 0 {
                continue;
            }
            let value = match &u.new_target {
                Some(target) => RecordValue::Symref(target.clone()),
                None if u.flags & REF_HAVE_NEW == 0 => continue,
                None if u.new_oid.is_null() => RecordValue::Deletion,
                None => record_value(&u.new_oid, (u.flags & REF_HAVE_PEELED != 0).then_some(&u.peeled)),
            };
            writer.add_ref(&RefRecord { refname: u.refname.clone(), update_index: ts, value })?;
        }

        // Logs are written at the end so that we do not have intermixed ref and
        // log blocks.
        writer.add_logs(&mut logs)
    }

    fn write_copy_table(
        &self,
        refs: Refs,
        writer: &mut Writer<'_>,
        be: &ReftableBackend,
        oldname: &[u8],
        newname: &[u8],
        logmsg: &[u8],
        delete_old: bool,
    ) -> Result {
        let opts = &self.write_options(refs).opts;
        let committer_info = git_committer_info(0);
        let Some(committer_ident) = split_ident_line(&committer_info) else {
            BUG!("failed splitting committer info");
        };

        let mut old_ref = RefRecord::default();
        if be.stack.borrow().read_ref(oldname, &mut old_ref) != Ok(true) {
            error!("refname {} not found", b(oldname));
            return Err(Error::General);
        }
        let Some(&old_hash) = old_ref.val1() else {
            error!("refname {} is a symbolic ref, copying it is not supported", b(oldname));
            return Err(Error::General);
        };
        // There's nothing to do in case the old and new name are the same.
        if oldname == newname {
            return Ok(());
        }

        // Verify that the new refname is available.
        let mut skip: StringList = StringList::new();
        if delete_old {
            skip.append(oldname);
        }
        let mut errbuf = Vec::new();
        if let Err(e) = refs.verify_refname_available(newname, None, Some(&skip), &mut errbuf) {
            error!("{}", b(&errbuf));
            return Err(Error::from_code(e.code()));
        }

        // When deleting the old reference we have to use two update indices:
        // once to delete it and its reflog, and once to create the new one and
        // its reflog. The new reflog needs to encode both the deletion of the old
        // branch and the creation of the new branch, and we cannot do two changes
        // to a reflog in a single update.
        let deletion_ts = be.next_update_index();
        let creation_ts = deletion_ts + u64::from(delete_old);
        writer.set_limits(deletion_ts, creation_ts)?;

        let mut records = vec![RefRecord { refname: newname.to_vec(), update_index: creation_ts, ..old_ref }];
        let mut logs = Vec::new();
        let ident = || log_update(&committer_ident, logmsg, opts);
        if delete_old {
            let value = RecordValue::Deletion;
            records.push(RefRecord { refname: oldname.to_vec(), update_index: deletion_ts, value });
        }
        writer.add_refs(&mut records)?;

        // When deleting the old branch we need to create a reflog entry on the
        // new branch name that indicates that the old branch has been deleted and
        // then recreated. This is a tad weird, but matches what the files backend
        // does.
        if delete_old {
            let value = LogValue::Update(LogUpdate { old_hash, ..ident() });
            let log = LogRecord { refname: newname.to_vec(), update_index: deletion_ts, value };
            logs.push(log.clone());

            // The files backend appends a reflog entry for HEAD in case it points
            // to the branch that is deleted.
            let mut head_oid = refs.repo.hash_algo().null_oid();
            let (mut head_referent, mut head_type) = (Vec::new(), 0);
            be.read_ref(b"HEAD", &mut head_oid, &mut head_referent, &mut head_type)?;
            if head_type & REF_ISSYMREF != 0 && head_referent == oldname {
                logs.push(LogRecord { refname: b"HEAD".to_vec(), ..log });
            }
        }

        // Create the reflog entry for the newly created branch.
        let value = LogValue::Update(LogUpdate { new_hash: old_hash, ..ident() });
        logs.push(LogRecord { refname: newname.to_vec(), update_index: creation_ts, value });

        // We also copy over all log entries from the old reflog. Last but not
        // least, when renaming we also have to delete all the old entries.
        for old_log in be.log_records(oldname)? {
            let old_log = old_log?;
            if delete_old {
                logs.push(deletion(oldname, old_log.update_index));
            }
            logs.push(LogRecord { refname: newname.to_vec(), ..old_log });
        }
        writer.add_logs(&mut logs)
    }

    fn copy_or_rename(&self, refs: Refs, oldname: &[u8], newname: &[u8], logmsg: &[u8], delete_old: bool) -> Result {
        self.err.get()?;
        let (be, _) = self.backend_for(refs, newname, true)?;
        be.add(&self.write_options(refs).opts, |writer| {
            self.write_copy_table(refs, writer, &be, oldname, newname, logmsg, delete_old)
        })
    }

    fn ref_iterator_for_stack(
        &self,
        refs: Refs,
        be: Result<Rc<ReftableBackend>>,
        prefix: &[u8],
        exclude_patterns: &[Vec<u8>],
        flags: u32,
    ) -> ReftableRefIterator {
        // Patterns with special characters are left to the caller.
        let mut patterns: Vec<_> =
            exclude_patterns.iter().filter(|p| !p.iter().any(|c| is_glob_special(*c))).cloned().collect();
        patterns.sort();
        let null = refs.repo.hash_algo().null_oid();
        let mut iter = ReftableRefIterator {
            refs,
            iter: RecordIterator::empty(),
            ref_: RefRecord::default(),
            oid: null,
            peeled_oid: null,
            target: None,
            ref_flags: 0,
            prefix: Vec::new(),
            exclude_patterns: patterns,
            exclude_patterns_index: 0,
            flags,
            state: Ok(true),
        };
        let init = || {
            self.err.get()?;
            let be = be?;
            be.reload()?;
            be.stack.borrow().init_ref_iterator()
        };
        match init() {
            Ok(it) => {
                iter.iter = it;
                iter.seek(prefix, REF_ITERATOR_SEEK_SET_PREFIX);
            }
            Err(e) => {
                iter.iter = RecordIterator::failed(e);
                iter.state = Err(e);
            }
        }
        iter
    }

    fn reflog_iterator_for_stack(&self, be: Result<Rc<ReftableBackend>>) -> Box<dyn RefIterator> {
        let init = || {
            self.err.get()?;
            let be = be?;
            be.reload()?;
            let mut it = be.log_iterator()?;
            let more = it.seek_log(b"")?;
            Ok((it, more))
        };
        let (iter, state) = match init() {
            Ok((it, more)) => (it, Ok(more)),
            Err(e) => (RecordIterator::empty(), Err(e)),
        };
        let null_oid = hash_algo_of(self.hash_id).null_oid();
        Box::new(ReftableReflogIterator { iter, last_name: Vec::new(), null_oid, state })
    }

    fn do_reflog_expire(&self, refs: Refs, refname: &[u8], flags: u32, policy: &mut dyn ReflogExpiryPolicy) -> Result {
        // We write tombstones for every single entry that is to be expired. This
        // means that the entries are still retrievable by delving into the stack,
        // and expiring entries paradoxically takes extra memory. This memory is
        // only reclaimed when compacting the stack.
        //
        // On the plus side, because we do the expiration per reference, we can
        // easily insert the reflog existence dummies.
        self.err.get()?;
        let (be, refname) = self.backend_for(refs, refname, true)?;
        let opts = &self.write_options(refs).opts;
        let mut add = be.stack.borrow_mut().new_addition(opts)?;
        let ret = self.expire_locked(refs, &be, &mut add, refname, flags, policy);
        // Future improvement: we could skip writing records that were not
        // changed.
        let ret = match ret {
            Ok(()) if flags & EXPIRE_REFLOGS_DRY_RUN == 0 => add.commit(&mut be.stack.borrow_mut()),
            ret => ret,
        };
        policy.cleanup();
        ret
    }

    fn expire_locked(
        &self,
        refs: Refs,
        be: &ReftableBackend,
        add: &mut Addition,
        refname: &[u8],
        flags: u32,
        policy: &mut dyn ReflogExpiryPolicy,
    ) -> Result {
        let algo = refs.repo.hash_algo();
        let mut oid = algo.null_oid();
        let records = be.log_records(refname)?;
        be.read_ref(refname, &mut oid, &mut Vec::new(), &mut 0)?;
        policy.prepare(refname, &oid);

        // Skip over the reflog existence marker. We will add it back in when
        // there are no live records.
        let is_marker = |log: &LogRecord| {
            log.update().is_some_and(|u| u.old_hash == HashBytes::default() && u.new_hash == HashBytes::default())
        };
        let mut records: Vec<LogRecord> =
            records.filter(|log| !log.as_ref().is_ok_and(is_marker)).collect::<Result<_>>()?;

        // Entries that shall be pruned are marked for deletion. For the others we
        // may have to rewrite the chain of entries so that gaps created by
        // just-deleted records get backfilled.
        let mut last_hash = None;
        for log in records.iter_mut().rev() {
            let LogValue::Update(u) = &mut log.value else { unreachable!() };
            let ent = ReflogEnt {
                refname,
                old_oid: ObjectId::from_raw(&u.old_hash, algo),
                new_oid: ObjectId::from_raw(&u.new_hash, algo),
                committer: &u.email,
                timestamp: u.time,
                tz: minutes_to_tz(i32::from(u.tz_offset)),
                msg: u.message.as_deref().unwrap_or_default(),
            };
            if policy.should_prune(&ent) {
                log.value = LogValue::Deletion;
            } else {
                let new_hash = u.new_hash;
                if let Some(last_hash) = last_hash
                    && flags & EXPIRE_REFLOGS_REWRITE != 0
                {
                    u.old_hash = last_hash;
                }
                last_hash = Some(new_hash);
            }
        }

        let update_oid = last_hash
            .filter(|_| flags & EXPIRE_REFLOGS_UPDATE_REF != 0 && !oid.is_null())
            .map(|hash| ObjectId::from_raw(&hash, algo))
            .filter(|oid| !oid.is_null());
        let ts = be.next_update_index();
        add.add(|writer| {
            writer.set_limits(ts, ts)?;
            if let Some(update_oid) = &update_oid {
                let peeled = match refs.repo.peel_object(update_oid, 0) {
                    PeelStatus::Peeled(peeled, _) => Some(peeled),
                    _ => None,
                };
                let value = record_value(update_oid, peeled.as_ref());
                writer.add_ref(&RefRecord { refname: refname.to_vec(), update_index: ts, value })?;
            }
            // When there are no more entries left in the reflog we empty it
            // completely, but write a placeholder entry that indicates that the
            // reflog still exists.
            if records.iter().all(LogRecord::is_deletion) {
                writer.add_log(&existence_marker(refname, ts))?;
            }
            records.iter().try_for_each(|log| writer.add_log(log))
        })
    }

    fn do_fsck(&self, refs: Refs, o: &mut dyn FsckRefReporter, wt: &Worktree) -> i32 {
        let id = wt.id.as_deref();
        let backend = match id {
            None => self.main_backend(),
            Some(id) => match self.backend_for_worktree(refs, id) {
                Ok(backend) => Ok(backend),
                Err(_) => return error!("reftable stack for worktree '{}' is broken", b(id)),
            },
        };
        let mut errors = 0;
        if let Ok(backend) = &backend {
            // Reported when the stack is not borrowed anymore.
            let events = RefCell::new(Vec::new());
            fsck::fsck_check(
                &backend.stack.borrow(),
                &mut |info| {
                    events.borrow_mut().push((Some(info.path.to_vec()), info.msg.as_bytes().to_vec()));
                    0
                },
                &mut |msg| events.borrow_mut().push((None, msg.to_vec())),
            );
            let verbose = o.verbose();
            for (path, msg) in events.take() {
                match path {
                    Some(path) => errors |= o.report_ref(&path, FsckRefMsg::BadReftableTableName, &msg),
                    None if verbose => eprintf!("{}\n", b(&msg)),
                    None => {}
                }
            }
        }

        let mut iter = self.ref_iterator_for_stack(refs, backend, b"", &[], 0);
        let mut ref_ = RefRecord::default();
        loop {
            // This does not look at the state, so it misses the tables from the
            // one on whose first record cannot be read.
            match iter.iter.next_ref(&mut ref_) {
                Ok(true) => {}
                Ok(false) => return if errors != 0 { -1 } else { 0 },
                Err(_) => {
                    return error!("could not read record for worktree '{}'", b(id.unwrap_or(b"(null)")));
                }
            }
            let path = match id {
                Some(id) => [b"worktrees/", id, b"/", &ref_.refname].concat(),
                None => ref_.refname.clone(),
            };
            match &ref_.value {
                RecordValue::Deletion => {}
                RecordValue::Val1(value) | RecordValue::Val2 { value, .. } => {
                    errors |= refs_fsck_ref(o, &path, &ObjectId::from_raw(value, hash_algo_of(self.hash_id)));
                }
                RecordValue::Symref(target) => errors |= refs_fsck_symref(o, &path, &ref_.refname, target),
            }
        }
    }
}

/// An entry with both object IDs null marks that a reflog exists. Our iterators
/// are aware of this and will not present it to their callers.
fn existence_marker(refname: &[u8], update_index: u64) -> LogRecord {
    LogRecord { refname: refname.to_vec(), update_index, value: LogValue::Update(LogUpdate::default()) }
}

fn yield_log_record(refs: Refs, log: &LogRecord, f: &mut dyn FnMut(&ReflogEnt<'_>) -> i32) -> i32 {
    let Some(u) = log.update() else { return 0 };
    let algo = refs.repo.hash_algo();
    let (old_oid, new_oid) = (ObjectId::from_raw(&u.old_hash, algo), ObjectId::from_raw(&u.new_hash, algo));
    if old_oid.is_null() && new_oid.is_null() {
        return 0;
    }
    f(&ReflogEnt {
        refname: &log.refname,
        old_oid,
        new_oid,
        committer: &fmt_ident(Some(&u.name), Some(&u.email), WantIdent::Committer, None, IDENT_NO_DATE),
        timestamp: u.time,
        tz: minutes_to_tz(i32::from(u.tz_offset)),
        msg: u.message.as_deref().unwrap_or_default(),
    })
}

struct ReftableRefIterator {
    refs: Refs,
    iter: RecordIterator<'static>,
    ref_: RefRecord,
    oid: ObjectId,
    peeled_oid: ObjectId,
    /// What a symbolic reference resolves to.
    target: Option<Vec<u8>>,
    ref_flags: u32,
    prefix: Vec<u8>,
    /// Sorted, as the references are.
    exclude_patterns: Vec<Vec<u8>>,
    exclude_patterns_index: usize,
    /// `REFS_FOR_EACH_*`
    flags: u32,
    /// False at the end.
    state: Result<bool>,
}

impl ReftableRefIterator {
    /// Whether the current reference shall not be shown.
    fn should_exclude_current_ref(&mut self) -> bool {
        while let Some(pattern) = self.exclude_patterns.get(self.exclude_patterns_index) {
            let name = &self.ref_.refname;
            match name[..name.len().min(pattern.len())].cmp(pattern) {
                // This won't ever match any of the following references, either.
                std::cmp::Ordering::Greater => self.exclude_patterns_index += 1,
                std::cmp::Ordering::Less => return false,
                std::cmp::Ordering::Equal => {
                    // Skip all references that match the pattern by seeking to
                    // the first one after them. This is done by appending the
                    // highest possible character, which shouldn't ever be in a
                    // name. That reference may also be excluded; the caller is
                    // expected to loop and re-verify it for us.
                    self.state = self.iter.seek_ref(&[&pattern[..], &[0xff]].concat());
                    self.exclude_patterns_index += 1;
                    trace2::counter_add(CounterId::ReftableReseeks, 1);
                    return true;
                }
            }
        }
        false
    }

    /// Reads the next record. Returns whether to yield it.
    fn read_next(&mut self) -> Result<bool> {
        if !self.iter.next_ref(&mut self.ref_)? {
            self.state = Ok(false);
            return Ok(false);
        }
        let repo = self.refs.repo;
        let algo = repo.hash_algo();
        // The files backend only lists references contained in "refs/" unless
        // the root references are to be included. We emulate this here.
        if !self.ref_.refname.starts_with(b"refs/")
            && !(self.flags & REFS_FOR_EACH_INCLUDE_ROOT_REFS != 0 && is_root_ref(&self.ref_.refname))
        {
            return Ok(false);
        }
        if !self.ref_.refname.starts_with(&self.prefix) {
            self.state = Ok(false);
            return Ok(false);
        }
        if self.ref_.is_deletion()
            || self.should_exclude_current_ref()
            || self.flags & REFS_FOR_EACH_PER_WORKTREE_ONLY != 0
                && parse_worktree_ref(&self.ref_.refname).0 != RefWorktreeType::Current
        {
            return Ok(false);
        }

        let mut flags = 0;
        self.target = None;
        match &self.ref_.value {
            RecordValue::Val1(value) => self.oid = ObjectId::from_raw(value, algo),
            RecordValue::Val2 { value, target_value } => {
                self.oid = ObjectId::from_raw(value, algo);
                self.peeled_oid = ObjectId::from_raw(target_value, algo);
            }
            RecordValue::Symref(_) => match self.refs.resolve_ref_unsafe(&self.ref_.refname, RESOLVE_REF_READING) {
                Ok(r) => (self.oid, flags, self.target) = (r.oid, r.flags, Some(r.name)),
                Err(ref_flags) => (self.oid, flags) = (algo.null_oid(), ref_flags),
            },
            RecordValue::Deletion => unreachable!(),
        }
        if self.oid.is_null() {
            flags |= REF_ISBROKEN;
        }
        if !check_refname_format(&self.ref_.refname, REFNAME_ALLOW_ONELEVEL) {
            if !refname_is_safe(&self.ref_.refname) {
                die!("refname is dangerous: {}", b(&self.ref_.refname));
            }
            self.oid = algo.null_oid();
            flags |= REF_BAD_NAME | REF_ISBROKEN;
        }
        if self.flags & REFS_FOR_EACH_OMIT_DANGLING_SYMREFS != 0
            && flags & REF_ISSYMREF != 0
            && flags & REF_ISBROKEN != 0
        {
            return Ok(false);
        }
        self.ref_flags = flags;
        Ok(self.flags & REFS_FOR_EACH_INCLUDE_BROKEN != 0
            || ref_resolves_to_object(&self.ref_.refname, repo, &self.oid, flags))
    }
}

fn iter_status(state: Result<bool>) -> IterStatus {
    match state {
        Ok(true) => IterStatus::Ok,
        Ok(false) => IterStatus::Done,
        Err(_) => IterStatus::Error,
    }
}

impl RefIterator for ReftableRefIterator {
    fn advance(&mut self) -> IterStatus {
        while self.state == Ok(true) {
            match self.read_next() {
                Ok(true) => break,
                Ok(false) => {}
                Err(e) => self.state = Err(e),
            }
        }
        iter_status(self.state)
    }

    fn seek(&mut self, refname: &[u8], flags: u32) -> bool {
        self.prefix = if flags & REF_ITERATOR_SEEK_SET_PREFIX != 0 { refname.to_vec() } else { Vec::new() };
        self.state = self.iter.seek_ref(refname);
        self.state.is_ok()
    }

    fn current(&self) -> Reference<'_> {
        Reference {
            name: &self.ref_.refname,
            target: self.target.as_deref(),
            oid: self.oid,
            peeled_oid: self.ref_.val2().is_some().then_some(self.peeled_oid),
            flags: self.ref_flags,
        }
    }
}

struct ReftableReflogIterator {
    iter: RecordIterator<'static>,
    last_name: Vec<u8>,
    null_oid: ObjectId,
    /// False at the end.
    state: Result<bool>,
}

impl RefIterator for ReftableReflogIterator {
    fn advance(&mut self) -> IterStatus {
        let mut log = LogRecord::default();
        while self.state == Ok(true) {
            self.state = self.iter.next_log(&mut log);
            // We want the names that we have reflogs for, so we skip if we've
            // already produced this name. This could be faster by seeking
            // directly to the oldest entry.
            if self.state == Ok(true)
                && !log.is_deletion()
                && log.refname != self.last_name
                && check_refname_format(&log.refname, REFNAME_ALLOW_ONELEVEL)
            {
                self.last_name = std::mem::take(&mut log.refname);
                break;
            }
        }
        iter_status(self.state)
    }

    fn seek(&mut self, _refname: &[u8], _flags: u32) -> bool {
        BUG!("reftable reflog iterator cannot be seeked")
    }

    fn current(&self) -> Reference<'_> {
        Reference { name: &self.last_name, target: None, oid: self.null_oid, peeled_oid: None, flags: 0 }
    }
}

impl RefStorageBe for ReftableRefStore {
    fn name(&self) -> &'static str {
        "reftable"
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn release(&self, _refs: Refs) {
        self.main_backend.take();
        self.worktree_backend.take();
        self.worktree_backends.take();
        chdir_notify::unregister(self.notify.get());
    }

    fn create_on_disk(&self, refs: Refs, _flags: u32, _err: &mut Vec<u8>) -> i32 {
        reftable_be_downcast(refs, REF_STORE_WRITE, "create");
        let dir = [refs.gitdir(), b"/reftable"].concat();
        let _ = safe_create_leading_directories(None, &dir);
        safe_create_dir(refs.repo, &dir, true);
        0
    }

    fn remove_on_disk(&self, refs: Refs, err: &mut Vec<u8>) -> i32 {
        reftable_be_downcast(refs, REF_STORE_WRITE, "remove");
        self.release(refs);
        if remove_dir_recursively(&[refs.gitdir(), b"/reftable"].concat(), 0) < 0 {
            addf!(*err, "could not delete reftables: {}", strerror(errno()));
            return -1;
        }
        0
    }

    fn transaction_prepare(&self, refs: Refs, transaction: &mut RefTransaction, err: &mut Vec<u8>) -> RefResult {
        reftable_be_downcast(refs, REF_STORE_WRITE | REF_STORE_MAIN, "ref_transaction_prepare");
        let mut tx_data = TransactionData::new();
        if let Err((e, error)) = self.do_prepare(refs, transaction, &mut tx_data, err) {
            transaction.state = RefTransactionState::Closed;
            if err.is_empty() {
                addf!(*err, _("reftable: transaction prepare: {error}"));
            }
            return Err(e);
        }
        transaction.backend_data = Some(Box::new(tx_data));
        transaction.state = RefTransactionState::Prepared;
        Ok(())
    }

    fn transaction_finish(&self, refs: Refs, transaction: &mut RefTransaction, err: &mut Vec<u8>) -> RefResult {
        let tx_data = transaction.backend_data.take().and_then(|data| data.downcast::<TransactionData>().ok());
        let ret = tx_data.map_or(Ok(()), |tx_data| {
            tx_data.into_iter().try_for_each(|TableUpdates { be, mut addition, mut updates }| {
                addition.add(|writer| self.write_transaction_table(refs, writer, &be, &mut updates, transaction))?;
                addition.commit(&mut be.stack.borrow_mut())
            })
        });
        transaction.state = RefTransactionState::Closed;
        code_of(ret);
        ret.map_err(|e| {
            addf!(*err, _("reftable: transaction failure: {e}"));
            RefTransactionError::Generic
        })
    }

    fn transaction_abort(&self, _refs: Refs, transaction: &mut RefTransaction, _err: &mut Vec<u8>) -> RefResult {
        transaction.backend_data = None;
        transaction.state = RefTransactionState::Closed;
        Ok(())
    }

    fn optimize(&self, refs: Refs, opts: &RefsOptimizeOpts<'_>) -> i32 {
        reftable_be_downcast(refs, REF_STORE_WRITE | REF_STORE_ODB, "optimize_refs");
        if let Err(e) = self.err.get() {
            return e.code();
        }
        let be = match self.current_backend() {
            Ok(be) => be,
            Err(e) => return e.code(),
        };
        let write_opts = &self.write_options(refs).opts;
        let mut stack = be.stack.borrow_mut();
        let ret = if opts.flags & REFS_OPTIMIZE_AUTO != 0 {
            stack.auto_compact(write_opts)
        } else {
            stack.compact_all(write_opts, None)
        };
        match ret {
            Ok(()) => code_of(stack.clean()),
            Err(e) => error!("unable to compact stack: {}", e),
        }
    }

    fn optimize_required(&self, refs: Refs, opts: &RefsOptimizeOpts<'_>) -> Result<bool, i32> {
        reftable_be_downcast(refs, REF_STORE_READ, "optimize_refs_required");
        self.err.get().map_err(Error::code)?;
        let be = self.current_backend().map_err(Error::code)?;
        let stack = be.stack.borrow();
        Ok(stack.compaction_required(&self.write_options(refs).opts, opts.flags & REFS_OPTIMIZE_AUTO != 0))
    }

    fn rename_ref(&self, refs: Refs, oldref: &[u8], newref: &[u8], logmsg: &[u8]) -> i32 {
        reftable_be_downcast(refs, REF_STORE_WRITE, "rename_ref");
        code_of(self.copy_or_rename(refs, oldref, newref, logmsg, true))
    }

    fn copy_ref(&self, refs: Refs, oldref: &[u8], newref: &[u8], logmsg: &[u8]) -> i32 {
        reftable_be_downcast(refs, REF_STORE_WRITE, "copy_ref");
        code_of(self.copy_or_rename(refs, oldref, newref, logmsg, false))
    }

    fn iterator_begin(
        &self,
        refs: Refs,
        prefix: &[u8],
        exclude_patterns: &[Vec<u8>],
        flags: u32,
    ) -> Box<dyn RefIterator> {
        let odb = if flags & REFS_FOR_EACH_INCLUDE_BROKEN == 0 { REF_STORE_ODB } else { 0 };
        reftable_be_downcast(refs, REF_STORE_READ | odb, "ref_iterator_begin");
        let main = self.ref_iterator_for_stack(refs, self.main_backend(), prefix, exclude_patterns, flags);
        // The worktree stack is only set when we're in an actual worktree. If we
        // are, we merge both the common and the per-worktree references.
        let Some(worktree) = self.worktree_backend.borrow().clone() else { return Box::new(main) };
        let worktree = self.ref_iterator_for_stack(refs, Ok(worktree), prefix, exclude_patterns, flags);
        merge_ref_iterator_begin(Box::new(worktree), Box::new(main), ref_iterator_select)
    }

    fn read_raw_ref(
        &self,
        refs: Refs,
        refname: &[u8],
        oid: &mut ObjectId,
        referent: &mut Vec<u8>,
        type_: &mut u32,
    ) -> Result<(), i32> {
        reftable_be_downcast(refs, REF_STORE_READ, "read_raw_ref");
        let mut read = || {
            self.err.get()?;
            let (be, refname) = self.backend_for(refs, refname, true)?;
            be.read_ref(refname, oid, referent, type_)
        };
        match read() {
            Ok(true) => Ok(()),
            Ok(false) => Err(libc::ENOENT),
            // As in C, there is no errno for these.
            Err(_) => Err(0),
        }
    }

    fn read_symbolic_ref(&self, refs: Refs, refname: &[u8], referent: &mut Vec<u8>) -> i32 {
        reftable_be_downcast(refs, REF_STORE_READ, "read_symbolic_ref");
        let (be, refname) = match self.backend_for(refs, refname, true) {
            Ok(found) => found,
            Err(e) => return e.code(),
        };
        let mut type_ = 0;
        match be.read_ref(refname, &mut refs.repo.hash_algo().null_oid(), referent, &mut type_) {
            Ok(true) if type_ == REF_ISSYMREF => 0,
            Ok(true) => NOT_A_SYMREF,
            _ => -1,
        }
    }

    fn reflog_iterator_begin(&self, refs: Refs) -> Box<dyn RefIterator> {
        reftable_be_downcast(refs, REF_STORE_READ, "reflog_iterator_begin");
        let main = self.reflog_iterator_for_stack(self.main_backend());
        let Some(worktree) = self.worktree_backend.borrow().clone() else { return main };
        merge_ref_iterator_begin(self.reflog_iterator_for_stack(Ok(worktree)), main, ref_iterator_select)
    }

    fn for_each_reflog_ent(&self, refs: Refs, refname: &[u8], f: &mut dyn FnMut(&ReflogEnt<'_>) -> i32) -> i32 {
        reftable_be_downcast(refs, REF_STORE_READ, "for_each_reflog_ent");
        let read = || {
            self.err.get()?;
            // Upstream has a TODO to reload the stack here.
            let (be, refname) = self.backend_for(refs, refname, false)?;
            be.log_records(refname)?.collect::<Result<Vec<_>>>()
        };
        match read() {
            Ok(logs) => logs.iter().rev().map(|log| yield_log_record(refs, log, f)).find(|ret| *ret != 0).unwrap_or(0),
            Err(e) => code_of(Err(e)),
        }
    }

    fn for_each_reflog_ent_reverse(&self, refs: Refs, refname: &[u8], f: &mut dyn FnMut(&ReflogEnt<'_>) -> i32) -> i32 {
        reftable_be_downcast(refs, REF_STORE_READ, "for_each_reflog_ent_reverse");
        let records = self.err.get().and_then(|()| {
            let (be, refname) = self.backend_for(refs, refname, false)?;
            be.log_records(refname)
        });
        let records = match records {
            Ok(records) => records,
            Err(e) => return code_of(Err(e)),
        };
        for log in records {
            let ret = match log {
                Ok(log) => yield_log_record(refs, &log, f),
                Err(e) => code_of(Err(e)),
            };
            if ret != 0 {
                return ret;
            }
        }
        0
    }

    fn reflog_exists(&self, refs: Refs, refname: &[u8]) -> bool {
        reftable_be_downcast(refs, REF_STORE_READ, "reflog_exists");
        let exists = || {
            self.err.get()?;
            let (be, refname) = self.backend_for(refs, refname, true)?;
            // At least one record that is not deleted.
            be.log_records(refname)?.next().transpose()
        };
        matches!(exists(), Ok(Some(_)))
    }

    fn create_reflog(&self, refs: Refs, refname: &[u8], _err: &mut Vec<u8>) -> i32 {
        reftable_be_downcast(refs, REF_STORE_WRITE, "create_reflog");
        let create = || {
            self.err.get()?;
            let (be, _) = self.backend_for(refs, refname, true)?;
            be.add(&self.write_options(refs).opts, |writer| {
                let ts = be.next_update_index();
                if be.stack.borrow().read_log(refname, &mut LogRecord::default())? {
                    return Ok(());
                }
                writer.set_limits(ts, ts)?;
                writer.add_log(&existence_marker(refname, ts))
            })
        };
        code_of(create())
    }

    fn delete_reflog(&self, refs: Refs, refname: &[u8]) -> i32 {
        reftable_be_downcast(refs, REF_STORE_WRITE, "delete_reflog");
        let delete = || {
            let (be, _) = self.backend_for(refs, refname, true)?;
            be.add(&self.write_options(refs).opts, |writer| {
                let ts = be.next_update_index();
                writer.set_limits(ts, ts)?;
                // We need to delete all entries one by one. The format does not
                // have a better marker right now.
                be.log_records(refname)?.try_for_each(|log| writer.add_log(&deletion(refname, log?.update_index)))
            })
        };
        code_of(delete())
    }

    fn reflog_expire(&self, refs: Refs, refname: &[u8], flags: u32, policy: &mut dyn ReflogExpiryPolicy) -> i32 {
        reftable_be_downcast(refs, REF_STORE_WRITE, "reflog_expire");
        code_of(self.do_reflog_expire(refs, refname, flags, policy))
    }

    fn fsck(&self, refs: Refs, o: &mut dyn FsckRefReporter, wt: &Worktree) -> i32 {
        reftable_be_downcast(refs, REF_STORE_READ, "fsck");
        self.do_fsck(refs, o, wt)
    }
}
