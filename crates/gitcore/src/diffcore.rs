//! Types shared by diff.c and its transformers; upstream's diffcore.h.

use crate::diffcore_delta::SpanhashTop;
use crate::hash::ObjectId;
use crate::mmap::Mmap;
use crate::object::S_IFMT;
use crate::userdiff::UserdiffDriver;
use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::rc::Rc;

/// A range `[start, end)`. Lines are numbered starting at 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub start: i64,
    pub end: i64,
}

/// A set of ranges. The ranges must always be disjoint and sorted.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RangeSet {
    pub ranges: Vec<Range>,
}

// We internally use unsigned short as the score value,
// and rely on an int capable to hold 32-bits. -B can take
// -Bmerge_score/break_score format and the two scores are
// passed around in one int (high 16-bit for merge and low 16-bit
// for break).
pub const MAX_SCORE: f64 = 60000.0;
/// rename/copy similarity minimum (50%)
pub const DEFAULT_RENAME_SCORE: i32 = 30000;
/// minimum for break to happen (50%)
pub const DEFAULT_BREAK_SCORE: i32 = 30000;
/// maximum for break-merge to happen (60%)
pub const DEFAULT_MERGE_SCORE: i32 = 36000;
/// do not break a file smaller than this
pub const MINIMUM_BREAK_SIZE: u64 = 400;

pub const DIRTY_SUBMODULE_UNTRACKED: u32 = 1;
pub const DIRTY_SUBMODULE_MODIFIED: u32 = 2;

/// The contents of a filespec.
pub enum FileData {
    Mapped(Mmap),
    Owned(Vec<u8>),
    /// Kept by `diff_free_filespec_blob()`, because it could not be read again.
    Lent(Vec<u8>),
    /// A missing or empty file. Unlike the others, `diff_free_filespec_blob()`
    /// keeps it since there is nothing to free.
    Empty,
}

impl Deref for FileData {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            FileData::Mapped(map) => map,
            FileData::Owned(buf) | FileData::Lent(buf) => buf,
            FileData::Empty => b"",
        }
    }
}

/// `struct diff_filespec`: the internal representation for a single file (blob).
/// It records the blob object name (if known -- for a work tree file it typically
/// is a null object name), filemode and pathname.
pub struct DiffFilespec {
    pub oid: Cell<ObjectId>,
    pub path: RefCell<Rc<[u8]>>,
    pub data: RefCell<Option<Rc<FileData>>>,
    /// Computed by diffcore_delta.
    pub cnt_data: RefCell<Option<Rc<SpanhashTop>>>,
    pub size: Cell<u64>,
    /// Count of rename users
    pub rename_used: Cell<i32>,
    /// file mode; 0 if the file does not exist
    pub mode: Cell<u32>,
    /// if true, use oid and trust mode;
    /// if false, use the name and read from the filesystem.
    pub oid_valid: Cell<bool>,
    /// For submodules: its work tree is dirty
    pub dirty_submodule: Cell<u32>,
    pub is_stdin: Cell<bool>,
    /// only appear in combined diff
    pub has_more_entries: Cell<bool>,
    /// data should be considered "binary"; -1 means "don't know yet"
    pub is_binary: Cell<i32>,
    pub driver: RefCell<Option<Rc<UserdiffDriver>>>,
}

impl DiffFilespec {
    /// `alloc_filespec()`
    pub fn new(path: impl Into<Rc<[u8]>>) -> Rc<DiffFilespec> {
        Rc::new(DiffFilespec {
            oid: Cell::new(crate::repository::the_repository().null_oid()),
            path: RefCell::new(path.into()),
            data: RefCell::new(None),
            cnt_data: RefCell::new(None),
            size: Cell::new(0),
            rename_used: Cell::new(0),
            mode: Cell::new(0),
            oid_valid: Cell::new(false),
            dirty_submodule: Cell::new(0),
            is_stdin: Cell::new(false),
            has_more_entries: Cell::new(false),
            is_binary: Cell::new(-1),
            driver: RefCell::new(None),
        })
    }

    /// `fill_filespec()`
    pub fn fill(&self, oid: &ObjectId, oid_valid: bool, mode: u32) {
        if mode != 0 {
            self.mode.set(crate::object::canon_mode(mode));
            self.oid.set(*oid);
            self.oid_valid.set(oid_valid);
        }
    }

    pub fn path(&self) -> Rc<[u8]> {
        self.path.borrow().clone()
    }

    /// `DIFF_FILE_VALID()`
    pub fn valid(&self) -> bool {
        self.mode.get() != 0
    }

    /// The contents, which must have been read.
    pub fn data(&self) -> Rc<FileData> {
        self.data.borrow().clone().unwrap_or_else(|| BUG!("contents of '{}' not read", crate::usage::b(&self.path())))
    }

    /// `diff_free_filespec_blob()`
    pub fn free_blob(&self) {
        let mut data = self.data.borrow_mut();
        if data.as_ref().is_some_and(|d| !matches!(**d, FileData::Lent(_) | FileData::Empty)) {
            *data = None;
        }
    }

    /// `diff_free_filespec_data()`
    pub fn free_data(&self) {
        self.free_blob();
        *self.cnt_data.borrow_mut() = None;
    }
}

/// `struct diff_filepair`: a pair of filespecs. The one in the "old" set (i.e.
/// preimage) is called `one`, and the one in the "new" set (i.e. postimage) is
/// called `two`. A change that represents file creation has an invalid `one`, and
/// file deletion has an invalid `two`.
///
/// A pair starts pointing at `one` and `two` that are from the same
/// filename, but `diffcore_std()` can break pairs and match component filespecs
/// with other filespecs from a different filepair to form new filepair. This is
/// called 'rename detection'.
pub struct DiffFilepair {
    pub one: Rc<DiffFilespec>,
    pub two: Rc<DiffFilespec>,
    /// Tracked line ranges for -L filtering
    pub line_ranges: RefCell<Option<Rc<RangeSet>>>,
    pub score: Cell<u16>,
    /// M C R A D U etc. (see Documentation/diff-format.adoc); 0 if unknown
    pub status: Cell<u8>,
    pub broken_pair: Cell<bool>,
    pub renamed_pair: Cell<bool>,
    pub is_unmerged: Cell<bool>,
    pub done_skip_stat_unmatch: Cell<bool>,
    pub skip_stat_unmatch_result: Cell<bool>,
}

impl DiffFilepair {
    pub fn new(one: Rc<DiffFilespec>, two: Rc<DiffFilespec>) -> Rc<DiffFilepair> {
        Rc::new(DiffFilepair {
            one,
            two,
            line_ranges: RefCell::new(None),
            score: Cell::new(0),
            status: Cell::new(0),
            broken_pair: Cell::new(false),
            renamed_pair: Cell::new(false),
            is_unmerged: Cell::new(false),
            done_skip_stat_unmatch: Cell::new(false),
            skip_stat_unmatch_result: Cell::new(false),
        })
    }

    /// `DIFF_PAIR_BROKEN()`
    pub fn is_broken(&self) -> bool {
        self.one.valid() != self.two.valid() && self.broken_pair.get()
    }

    /// `DIFF_PAIR_TYPE_CHANGED()`
    pub fn type_changed(&self) -> bool {
        self.one.mode.get() & S_IFMT != self.two.mode.get() & S_IFMT
    }

    /// `DIFF_PAIR_MODE_CHANGED()`
    pub fn mode_changed(&self) -> bool {
        self.one.mode.get() != self.two.mode.get()
    }
}

/// `struct diff_queue_struct`
pub type DiffQueue = Vec<Rc<DiffFilepair>>;

/// `diff_queue()`: creates a pair and appends it.
pub fn diff_queue(queue: &mut DiffQueue, one: Rc<DiffFilespec>, two: Rc<DiffFilespec>) -> Rc<DiffFilepair> {
    let pair = DiffFilepair::new(one, two);
    queue.push(pair.clone());
    pair
}
