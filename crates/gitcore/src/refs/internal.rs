//! Data structures for the internal use of the refs module. Ported from
//! refs/refs-internal.h.

use super::iterator::RefIterator;
use super::{FsckRefReporter, ReflogEnt, ReflogExpiryPolicy, RefsOptimizeOpts};
use crate::hash::ObjectId;
use crate::repository::{Repository, leak};
use crate::string_list::StringList;
use crate::worktree::Worktree;
use std::any::Any;
use std::cell::Cell;

/// The reference should be updated to `new_oid`.
pub(crate) const REF_HAVE_NEW: u32 = 1 << 2;
/// The current value should be checked to agree with `old_oid`.
pub(crate) const REF_HAVE_OLD: u32 = 1 << 3;
/// Log a reference update without performing it. Used when an update of a
/// symbolic reference is split up.
pub(crate) const REF_LOG_ONLY: u32 = 1 << 7;
/// `new_oid` is a tag, and `peeled` is known.
pub(crate) const REF_HAVE_PEELED: u32 = 1 << 15;

/// We allow "recursive" symbolic references. Only within reason, though.
pub(crate) const SYMREF_MAXDEPTH: usize = 5;

pub(crate) const REF_STORE_READ: u32 = 1 << 0;
/// Can perform update operations.
pub(crate) const REF_STORE_WRITE: u32 = 1 << 1;
/// Has access to the object database.
pub(crate) const REF_STORE_ODB: u32 = 1 << 2;
pub(crate) const REF_STORE_MAIN: u32 = 1 << 3;
pub(crate) const REF_STORE_ALL_CAPS: u32 = REF_STORE_READ | REF_STORE_WRITE | REF_STORE_ODB | REF_STORE_MAIN;

/// `enum ref_transaction_error`
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RefTransactionError {
    Generic,
    /// Name conflict like A vs A/B.
    NameConflict,
    /// The reference to be created already exists.
    CreateExists,
    /// The reference is expected but does not exist.
    NonexistentRef,
    /// The given old value does not match the actual one.
    IncorrectOldValue,
    InvalidNewValue,
    /// Expected a symbolic reference, but it is a regular one.
    ExpectedSymref,
    /// Cannot be created due to a case-insensitive file system.
    CaseConflict,
    /// An error of the reftables that belongs to no single update. Upstream returns
    /// the number as it is, although some of them are also those of the others.
    Reftable(crate::reftable::Error),
}

impl RefTransactionError {
    /// The value in upstream, which can become an exit code.
    pub const fn code(self) -> i32 {
        match self {
            RefTransactionError::Generic => -1,
            RefTransactionError::NameConflict => -2,
            RefTransactionError::CreateExists => -3,
            RefTransactionError::NonexistentRef => -4,
            RefTransactionError::IncorrectOldValue => -5,
            RefTransactionError::InvalidNewValue => -6,
            RefTransactionError::ExpectedSymref => -7,
            RefTransactionError::CaseConflict => -8,
            RefTransactionError::Reftable(e) => e.code(),
        }
    }

    /// Whether upstream, which compares numbers, takes this for `other`. An I/O
    /// error of the reftables is also a name conflict, and a corrupt file a
    /// reference that exists.
    pub const fn same_code(self, other: RefTransactionError) -> bool {
        self.code() == other.code()
    }

    /// Whether it is not related to the input of the user.
    pub const fn is_generic(self) -> bool {
        matches!(self, RefTransactionError::Generic | RefTransactionError::Reftable(_))
    }
}

pub type RefResult<T = ()> = Result<T, RefTransactionError>;

/// Information needed for a single reference update.
pub struct RefUpdate {
    pub(crate) refname: Vec<u8>,
    /// With `REF_HAVE_NEW`, set the reference to this value, or delete it if
    /// this is null.
    pub(crate) new_oid: ObjectId,
    /// With `REF_HAVE_OLD`, check that the reference had this value, or did
    /// not exist if this is null.
    pub(crate) old_oid: ObjectId,
    pub(crate) peeled: ObjectId,
    /// Point the reference to this one. Excludes `new_oid`.
    pub(crate) new_target: Option<Vec<u8>>,
    /// Check that the reference pointed to this one. Excludes `old_oid`.
    pub(crate) old_target: Option<Vec<u8>>,
    /// `REF_NO_DEREF`, `REF_FORCE_CREATE_REFLOG`, `REF_HAVE_NEW`,
    /// `REF_HAVE_OLD` or backend-specific flags.
    pub(crate) flags: u32,
    /// The lock of the files backend, as an index into its transaction data.
    pub(crate) lock: Option<usize>,
    pub(crate) type_: u32,
    pub(crate) msg: Vec<u8>,
    pub(crate) committer_info: Option<Vec<u8>>,
    /// Overrides the default order of reflog entries; needed to carry it over
    /// when migrating them.
    pub(crate) index: u64,
    pub(crate) rejection: Option<(RefTransactionError, Vec<u8>)>,
    /// The update this one was split off from. Errors are reported for the
    /// name of the parent, and the old value read is recorded in it.
    pub(crate) parent_update: Option<usize>,
}

impl RefUpdate {
    /// `ref_update_has_null_new_value()`
    pub(crate) fn has_null_new_value(&self) -> bool {
        self.new_target.is_none() && self.new_oid.is_null()
    }

    /// `ref_update_expects_existing_old_ref()`: log-only updates never require
    /// the old state to match.
    pub(crate) fn expects_existing_old_ref(&self) -> bool {
        self.flags & REF_LOG_ONLY == 0
            && self.flags & REF_HAVE_OLD != 0
            && (!self.old_oid.is_null() || self.old_target.is_some())
    }

    /// The new value for a hook or a callback; `None` if there is none.
    pub(crate) fn new_if_set(&self) -> Option<&ObjectId> {
        (self.flags & REF_HAVE_NEW != 0).then_some(&self.new_oid)
    }

    pub(crate) fn old_if_set(&self) -> Option<&ObjectId> {
        (self.flags & REF_HAVE_OLD != 0).then_some(&self.old_oid)
    }
}

/// Arguments of [`RefTransaction::add_update`]. The values only count if the
/// corresponding `REF_HAVE_*` flag is set.
#[derive(Default, Clone, Copy)]
pub(crate) struct NewUpdate<'a> {
    pub refname: &'a [u8],
    pub flags: u32,
    pub new_oid: Option<&'a ObjectId>,
    pub old_oid: Option<&'a ObjectId>,
    pub peeled: Option<&'a ObjectId>,
    pub new_target: Option<&'a [u8]>,
    pub old_target: Option<&'a [u8]>,
    pub committer_info: Option<&'a [u8]>,
    pub msg: Option<&'a [u8]>,
}

/// Transaction states.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RefTransactionState {
    /// New updates can be added. An open transaction can be prepared,
    /// committed or aborted.
    Open,
    /// All references are locked and the updates have no errors. A prepared
    /// transaction can be committed or aborted.
    Prepared,
    /// No longer active; can only be dropped.
    Closed,
}

/// `struct ref_transaction`: checks and updates of multiple references,
/// carried out as atomically as possible.
pub struct RefTransaction {
    pub(crate) ref_store: Refs,
    pub(crate) updates: Vec<RefUpdate>,
    /// Names of all updates that are not log-only with the index of the
    /// update. Generally used by the backends to avoid duplicates.
    pub(crate) refnames: StringList<usize>,
    pub(crate) state: RefTransactionState,
    /// Indices of rejected updates of a batch.
    pub(crate) rejections: Vec<usize>,
    pub(crate) backend_data: Option<Box<dyn Any>>,
    pub(crate) flags: u32,
    pub(crate) max_index: u64,
}

impl RefTransaction {
    pub fn state(&self) -> RefTransactionState {
        self.state
    }

    /// `ref_update_original_update_refname()`: the name the update was
    /// originally requested for.
    pub(crate) fn original_update_refname(&self, mut idx: usize) -> &[u8] {
        while let Some(parent) = self.updates[idx].parent_update {
            idx = parent;
        }
        &self.updates[idx].refname
    }
}

/// The reference store of a repository, a worktree or a submodule.
pub struct RefStore {
    pub(crate) be: Box<dyn RefStorageBe>,
    pub repo: &'static Repository,
    gitdir: Cell<&'static [u8]>,
}

/// Stores live until exit, as other parts of a repository do.
pub type Refs = &'static RefStore;

impl RefStore {
    /// `base_ref_store_init()`
    pub(crate) fn alloc(repo: &'static Repository, gitdir: &[u8], be: Box<dyn RefStorageBe>) -> Refs {
        Box::leak(Box::new(RefStore { be, repo, gitdir: Cell::new(leak(gitdir)) }))
    }

    /// The directory this store applies to. Not necessarily that of the
    /// repository if it has multiple worktrees.
    pub fn gitdir(&self) -> &'static [u8] {
        self.gitdir.get()
    }

    pub(crate) fn set_gitdir(&self, gitdir: &[u8]) {
        self.gitdir.set(leak(gitdir));
    }

    /// The name of the backend.
    pub fn backend_name(&self) -> &'static str {
        self.be.name()
    }
}

/// `struct ref_storage_be`: what a backend implements. `refs` is the store the
/// backend belongs to. Names of references are not validated here.
pub(crate) trait RefStorageBe: Any {
    fn name(&self) -> &'static str;
    fn as_any(&self) -> &dyn Any;

    /// Releases all resources associated with the store.
    fn release(&self, refs: Refs);
    fn create_on_disk(&self, refs: Refs, flags: u32, err: &mut Vec<u8>) -> i32;
    fn remove_on_disk(&self, refs: Refs, err: &mut Vec<u8>) -> i32;

    fn transaction_prepare(&self, refs: Refs, transaction: &mut RefTransaction, err: &mut Vec<u8>) -> RefResult;
    fn transaction_finish(&self, refs: Refs, transaction: &mut RefTransaction, err: &mut Vec<u8>) -> RefResult;
    fn transaction_abort(&self, refs: Refs, transaction: &mut RefTransaction, err: &mut Vec<u8>) -> RefResult;

    fn optimize(&self, refs: Refs, opts: &RefsOptimizeOpts<'_>) -> i32;
    fn optimize_required(&self, refs: Refs, opts: &RefsOptimizeOpts<'_>) -> Result<bool, i32>;
    fn rename_ref(&self, _refs: Refs, _oldref: &[u8], _newref: &[u8], _logmsg: &[u8]) -> i32 {
        BUG!("the {} backend cannot rename references", self.name())
    }
    fn copy_ref(&self, _refs: Refs, _oldref: &[u8], _newref: &[u8], _logmsg: &[u8]) -> i32 {
        BUG!("the {} backend cannot copy references", self.name())
    }

    /// Iterates over the references whose names start with `prefix`, ordered
    /// by name. `prefix` is matched without regard for path separators.
    fn iterator_begin(
        &self,
        refs: Refs,
        prefix: &[u8],
        exclude_patterns: &[Vec<u8>],
        flags: u32,
    ) -> Box<dyn RefIterator>;

    /// Reads a reference non-recursively. For a normal one, fills in `oid`. For
    /// a symbolic one, writes the name it refers to to `referent` and sets
    /// `REF_ISSYMREF` in `type_`. If it exists but is neither, sets
    /// `REF_ISBROKEN`.
    ///
    /// The error has the meaning of `errno`; ENOENT means that the reference
    /// does not exist, EISDIR that the name is a directory and ENOTDIR that a
    /// prefix is not one.
    fn read_raw_ref(
        &self,
        refs: Refs,
        refname: &[u8],
        oid: &mut ObjectId,
        referent: &mut Vec<u8>,
        type_: &mut u32,
    ) -> Result<(), i32>;
    fn read_symbolic_ref(&self, _refs: Refs, _refname: &[u8], _referent: &mut Vec<u8>) -> i32 {
        BUG!("the {} backend has no symbolic references", self.name())
    }

    /// Iterates over the references that have a reflog, in arbitrary order.
    fn reflog_iterator_begin(&self, refs: Refs) -> Box<dyn RefIterator>;
    fn for_each_reflog_ent(&self, _refs: Refs, _refname: &[u8], _f: &mut dyn FnMut(&ReflogEnt<'_>) -> i32) -> i32 {
        BUG!("the {} backend has no reflogs", self.name())
    }
    fn for_each_reflog_ent_reverse(
        &self,
        _refs: Refs,
        _refname: &[u8],
        _f: &mut dyn FnMut(&ReflogEnt<'_>) -> i32,
    ) -> i32 {
        BUG!("the {} backend has no reflogs", self.name())
    }
    fn reflog_exists(&self, _refs: Refs, _refname: &[u8]) -> bool {
        BUG!("the {} backend has no reflogs", self.name())
    }
    fn create_reflog(&self, _refs: Refs, _refname: &[u8], _err: &mut Vec<u8>) -> i32 {
        BUG!("the {} backend has no reflogs", self.name())
    }
    fn delete_reflog(&self, _refs: Refs, _refname: &[u8]) -> i32 {
        BUG!("the {} backend has no reflogs", self.name())
    }
    fn reflog_expire(&self, _refs: Refs, _refname: &[u8], _flags: u32, _policy: &mut dyn ReflogExpiryPolicy) -> i32 {
        BUG!("the {} backend has no reflogs", self.name())
    }

    fn fsck(&self, refs: Refs, o: &mut dyn FsckRefReporter, wt: &Worktree) -> i32;
}
