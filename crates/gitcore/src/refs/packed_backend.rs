//! References stored in a `packed-refs` file. Ported from
//! refs/packed-backend.c.
//!
//! It cannot store symbolic references or reflogs, and does not support
//! renaming. On the other hand, it can be locked outside of a transaction; it
//! then remains locked even after the transaction is done.

mod merge;
mod records;

use self::merge::{Merge, merge};
use self::records::{cmp_packed_refname, find_location, find_start_of_record};
use super::internal::*;
use super::iterator::{IterStatus, REF_ITERATOR_SEEK_SET_PREFIX, RefIterator, empty_ref_iterator_begin};
use super::{
    FsckRefMsg, FsckRefReporter, REF_BAD_NAME, REF_ISBROKEN, REF_ISPACKED, REFNAME_ALLOW_ONELEVEL,
    REFS_FOR_EACH_INCLUDE_BROKEN, REFS_FOR_EACH_PER_WORKTREE_ONLY, Reference, RefsOptimizeOpts, check_refname_format,
    is_per_worktree_ref, ref_resolves_to_object, refname_is_safe,
};
use crate::chdir_notify::{self, reparent_relative_path};
use crate::ctype::{is_glob_special, isspace};
use crate::dir::remove_path;
use crate::environment::FSYNC_COMPONENT_REFERENCE;
use crate::hash::{HashAlgo, MAX_HEXSZ, ObjectId};
use crate::hex::{get_oid_hex, parse_oid_hex, to_hex};
use crate::lockfile::{LockFile, unable_to_lock_message};
use crate::mmap::Mmap;
use crate::repository::Repository;
use crate::statinfo::StatValidity;
use crate::stdio::Stream;
use crate::tempfile::{Tempfile, create_tempfile};
use crate::trace2::{self, CounterId};
use crate::usage::{b, errno, set_errno, strerror};
use crate::worktree::Worktree;
use crate::wrapper::*;
use crate::write_or_die::fsync_component;
use std::any::Any;
use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::rc::Rc;

enum Buffer {
    Heap(Vec<u8>),
    Mapped(Mmap),
}

impl Deref for Buffer {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Buffer::Heap(buf) => buf,
            Buffer::Mapped(map) => map,
        }
    }
}

/// What the header tells about peeled values.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Peeled {
    None,
    /// References under `refs/tags/` are peeled if they can be.
    Tags,
    Fully,
}

/// The contents of the `packed-refs` file at one time, sorted by name.
///
/// It is reference counted, to keep it from disappearing while an iterator is
/// still using it. The file itself is only ever replaced, so that it can stay
/// mapped.
struct Snapshot {
    /// For error messages.
    path: Vec<u8>,
    buf: Buffer,
    /// Offset of the first record, after the header line.
    start: usize,
    peeled: Peeled,
    hexsz: usize,
    /// Tells if the file has been replaced since we read it.
    validity: StatValidity,
}

/// References stored in a `packed-refs` file.
pub(crate) struct PackedRefStore {
    store_flags: u32,
    path: RefCell<Vec<u8>>,
    /// The most recent snapshot, if it might still be current.
    snapshot: RefCell<Option<Rc<Snapshot>>>,
    lock: RefCell<LockFile>,
    /// Holds the new contents while the file is rewritten.
    tempfile: RefCell<Option<Tempfile>>,
    notify: Cell<usize>,
}

/// `packed_ref_store_init()`: the file is only in the common directory, which is
/// `gitdir`.
pub(crate) fn packed_ref_store_init(repo: &'static Repository, gitdir: &[u8], flags: u32) -> Refs {
    let be = PackedRefStore {
        store_flags: flags,
        path: RefCell::new([gitdir, b"/packed-refs"].concat()),
        snapshot: RefCell::default(),
        lock: RefCell::default(),
        tempfile: RefCell::default(),
        notify: Cell::new(0),
    };
    let ref_store = RefStore::alloc(repo, gitdir, Box::new(be));
    let refs = packed_downcast(ref_store, 0, "init");
    refs.notify.set(chdir_notify::register(|old_cwd, new_cwd| {
        let path = reparent_relative_path(old_cwd, new_cwd, &refs.path.borrow());
        refs.path.replace(path);
    }));
    ref_store
}

/// The backend of a store, which must be of this type and support at least
/// `required_flags`.
fn packed_downcast(ref_store: Refs, required_flags: u32, caller: &str) -> &'static PackedRefStore {
    let Some(refs) = ref_store.be.as_any().downcast_ref::<PackedRefStore>() else {
        BUG!("ref_store is type \"{}\" not \"packed\" in {}", ref_store.backend_name(), caller)
    };
    if refs.store_flags & required_flags != required_flags {
        BUG!("unallowed operation ({}), requires {:x}, has {:x}\n", caller, required_flags, refs.store_flags);
    }
    refs
}

/// The part of `s` that is a C string.
fn until_nul(s: &[u8]) -> &[u8] {
    s.split(|&c| c == 0).next().unwrap_or_default()
}

fn next_eol(buf: &[u8]) -> Option<usize> {
    memchr(buf, b'\n')
}

fn memchr(buf: &[u8], c: u8) -> Option<usize> {
    buf.iter().position(|&x| x == c)
}

fn die_unterminated_line(path: &[u8], p: &[u8]) -> ! {
    if p.len() < 80 {
        die!(raw "unterminated line in {}: {}", b(path), b(until_nul(p)))
    }
    die!(raw "unterminated line in {}: {}...", b(path), b(until_nul(&p[..75])))
}

fn die_invalid_line(path: &[u8], p: &[u8]) -> ! {
    match next_eol(p) {
        None => die_unterminated_line(path, p),
        Some(eol) if eol < 80 => die!(raw "unexpected line in {}: {}", b(path), b(until_nul(&p[..eol]))),
        _ => die!(raw "unexpected line in {}: {}...", b(path), b(until_nul(&p[..75]))),
    }
}

/// Why the line of a reference cannot be read.
enum BadLine {
    Invalid,
    Unterminated,
}

/// Reads the line of a reference at the start of `record`: its value and its name. The line takes `hexsz + 1 + name.len() + 1` bytes.
fn parse_ref_line(record: &[u8], algo: HashAlgo) -> Result<(ObjectId, &[u8]), BadLine> {
    if record.len() < algo.hexsz() + 2 {
        return Err(BadLine::Invalid);
    }
    let (oid, p) = parse_oid_hex(record, algo).ok_or(BadLine::Invalid)?;
    let (_, p) = p.split_first().filter(|&(&space, _)| isspace(space)).ok_or(BadLine::Invalid)?;
    let eol = next_eol(p).ok_or(BadLine::Unterminated)?;
    Ok((oid, &p[..eol]))
}

/// Reads the line "^<value>" with what the reference before it peels to. It takes `1 + hexsz + 1` bytes.
fn parse_peeled_line(line: &[u8], algo: HashAlgo) -> Option<ObjectId> {
    match parse_oid_hex(&line[1..], algo) {
        Some((peeled, [b'\n', ..])) => Some(peeled),
        _ => None,
    }
}

/// Writes a record; `put` returns whether it could write its part.
fn write_packed_entry(
    refname: &[u8],
    oid: &ObjectId,
    peeled: Option<&ObjectId>,
    mut put: impl FnMut(&[u8]) -> bool,
) -> bool {
    let mut hex = [0; MAX_HEXSZ];
    put(to_hex(oid.raw(), &mut hex).as_bytes())
        && put(b" ")
        && put(refname)
        && put(b"\n")
        && peeled.is_none_or(|peeled| put(b"^") && put(to_hex(peeled.raw(), &mut hex).as_bytes()) && put(b"\n"))
}

const SMALL_FILE_SIZE: usize = 32 * 1024;

/// Maps or reads the contents of the file; `None` if it is empty.
fn allocate_snapshot_buffer(path: &[u8], fd: i32, size: usize) -> Option<Buffer> {
    if size == 0 {
        return None;
    }
    if size > SMALL_FILE_SIZE {
        return Some(Buffer::Mapped(Mmap::map_or_die(fd, 0, size)));
    }
    let mut buf = vec![0; size];
    let n = read_in_full(fd, &mut buf);
    if n != size as isize {
        if n >= 0 {
            set_errno(libc::EIO);
        }
        die_errno!("couldn't read {}", b(path));
    }
    Some(Buffer::Heap(buf))
}

impl Snapshot {
    /// The buffer must be terminated and hold at least one name after `rec`,
    /// which `verify_buffer_safe()` guarantees.
    fn name_at(&self, rec: usize) -> &[u8] {
        self.buf.get(rec + self.hexsz + 1..).unwrap_or_default()
    }

    /// Checks whether the records are sorted, and if not, sorts them into new
    /// memory.
    fn sort(&mut self) {
        let mut records: Vec<std::ops::Range<usize>> = Vec::new();
        let mut sorted = true;
        let mut pos = self.start;
        while pos < self.buf.len() {
            // The safety check should prevent this.
            let Some(len) = next_eol(&self.buf[pos..]) else { BUG!("unterminated line found in packed-refs") };
            if len < self.hexsz + 2 {
                die_invalid_line(&self.path, &self.buf[pos..]);
            }
            let mut end = pos + len + 1;
            if self.buf.get(end) == Some(&b'^') {
                // Keep any peeled line together with its reference.
                let Some(len) = next_eol(&self.buf[end..]) else {
                    BUG!("unterminated peeled line found in packed-refs")
                };
                end += len + 1;
            }
            if sorted && let Some(last) = records.last() {
                sorted = cmp_packed_refname(self.name_at(last.start), self.name_at(pos)).is_lt();
            }
            records.push(pos..end);
            pos = end;
        }
        if sorted {
            return;
        }
        records.sort_by(|x, y| cmp_packed_refname(self.name_at(x.start), self.name_at(y.start)));
        // The header line is not needed anymore.
        let buf = records.into_iter().flat_map(|r| &self.buf[r]).copied().collect();
        self.buf = Buffer::Heap(buf);
        self.start = 0;
    }

    /// We want to be able to compare records quickly, without totally parsing
    /// them. We tolerate not detecting garbage, but want to be sure that we
    /// never read past the end. So this verifies that the last record is
    /// terminated and long enough.
    fn verify_buffer_safe(&self) {
        let eof = self.buf.len();
        if self.start == eof {
            return;
        }
        let last_line = find_start_of_record(&self.buf, self.start, eof - 1);
        if self.buf[eof - 1] != b'\n' || eof - last_line < self.hexsz + 2 {
            die_invalid_line(&self.path, &self.buf[last_line..]);
        }
    }

    /// A binary search over the records. The error is where `refname` would be
    /// inserted.
    fn find_location(&self, refname: &[u8], start: bool) -> Result<usize, usize> {
        find_location(&self.buf, self.start, self.hexsz, refname, start)
    }

    /// The offset of the record of `refname`, which does not have to be a proper
    /// name: a prefix finds the first reference that starts with it.
    fn find_reference_location(&self, refname: &[u8]) -> Result<usize, usize> {
        self.find_location(refname, true)
    }

    /// The offset of the first record after those that start with `refname`.
    fn find_reference_location_end(&self, refname: &[u8]) -> usize {
        self.find_location(refname, false).unwrap_or_else(|end| end)
    }
}

/// Reads the current `packed-refs` file. The header line may contain traits:
///
/// - `peeled`: references under `refs/tags/` that can be peeled are peeled.
///   For others we use a value if there is one.
/// - `fully-peeled`: all references that can be peeled are. More important,
///   those without a peeled value are not peelable.
/// - `sorted`: the references are known to be sorted by name.
fn create_snapshot(path: &[u8], hexsz: usize) -> Snapshot {
    let mut snapshot = Snapshot {
        path: path.to_vec(),
        buf: Buffer::Heap(Vec::new()),
        start: 0,
        peeled: Peeled::None,
        hexsz,
        validity: StatValidity::default(),
    };
    let fd = open(path, libc::O_RDONLY, 0);
    if fd < 0 {
        if errno() == libc::ENOENT {
            // No file has been written yet, which is equivalent to an empty one.
            return snapshot;
        }
        die_errno!("couldn't read {}", b(path));
    }
    snapshot.validity.update(fd);
    let Some(st) = fstat(fd) else { die_errno!("couldn't stat {}", b(path)) };
    let buf = allocate_snapshot_buffer(path, fd, st.st_size as usize);
    close(fd);
    let Some(buf) = buf else { return snapshot };
    snapshot.buf = buf;

    let mut sorted = false;
    if snapshot.buf[0] == b'#' {
        let buf = &snapshot.buf;
        let Some(eol) = next_eol(buf) else { die_unterminated_line(path, buf) };
        let Some(traits) = until_nul(&buf[..eol]).strip_prefix(b"# pack-refs with: ") else {
            die_invalid_line(path, buf)
        };
        let has = |name: &[u8]| traits.split(|&c| c == b' ').any(|t| t == name);
        let peeled = if has(b"fully-peeled") {
            Peeled::Fully
        } else if has(b"peeled") {
            Peeled::Tags
        } else {
            Peeled::None
        };
        sorted = has(b"sorted");
        snapshot.peeled = peeled;
        snapshot.start = eol + 1;
    }
    snapshot.verify_buffer_safe();
    if !sorted {
        snapshot.sort();
        // This might have moved a short record to the end.
        snapshot.verify_buffer_safe();
    }
    snapshot
}

/// Set if the peeled value of the current reference is known; there is none if
/// it is not a tag.
const REF_KNOWS_PEELED: u32 = 0x40;

struct PackedRefIterator {
    snapshot: Rc<Snapshot>,
    prefix: Vec<u8>,
    /// The current position in the buffer.
    pos: usize,
    /// The start of the current record.
    record_start: usize,
    /// Regions to skip, ordered and disjoint.
    jump: Vec<(usize, usize)>,
    jump_cur: usize,
    oid: ObjectId,
    peeled: ObjectId,
    refname: Vec<u8>,
    ref_flags: u32,
    repo: &'static Repository,
    flags: u32,
}

impl PackedRefIterator {
    fn next_record(&mut self) -> IterStatus {
        let snapshot = &*self.snapshot;
        let buf: &[u8] = &snapshot.buf;
        // If the position is contained within a skipped region, jump past it.
        // Each one is considered at most once, since they are ordered.
        while let Some(&(start, end)) = self.jump.get(self.jump_cur) {
            if self.pos < start {
                break;
            }
            self.jump_cur += 1;
            if self.pos < end {
                self.pos = end;
                trace2::counter_add(CounterId::PackedRefsJumps, 1);
                break;
            }
        }
        if self.pos == buf.len() {
            return IterStatus::Done;
        }
        self.record_start = self.pos;
        let record = &buf[self.pos..];
        let algo = self.repo.hash_algo();
        let (oid, name) = match parse_ref_line(record, algo) {
            Ok(line) => line,
            Err(BadLine::Invalid) => die_invalid_line(&snapshot.path, record),
            Err(BadLine::Unterminated) => die_unterminated_line(&snapshot.path, record),
        };
        self.oid = oid;
        self.refname.clear();
        self.refname.extend_from_slice(name);
        self.ref_flags = REF_ISPACKED;
        // The format check would not catch this if the truncated name is valid.
        if self.refname.contains(&0) {
            die!("packed refname contains embedded NULL: {}", b(until_nul(&self.refname)));
        }
        if !check_refname_format(&self.refname, REFNAME_ALLOW_ONELEVEL) {
            if !refname_is_safe(&self.refname) {
                die!("packed refname is dangerous: {}", b(&self.refname));
            }
            self.oid = algo.null_oid();
            self.ref_flags |= REF_BAD_NAME | REF_ISBROKEN;
        }
        if snapshot.peeled == Peeled::Fully
            || (snapshot.peeled == Peeled::Tags && self.refname.starts_with(b"refs/tags/"))
        {
            self.ref_flags |= REF_KNOWS_PEELED;
        }
        self.pos += snapshot.hexsz + 1 + name.len() + 1;
        self.peeled = algo.null_oid();
        if buf.get(self.pos) == Some(&b'^') {
            let line = &buf[self.pos..];
            let Some(peeled) = parse_peeled_line(line, algo) else { die_invalid_line(&snapshot.path, line) };
            self.pos += 1 + snapshot.hexsz + 1;
            // Regardless of what the header said, we know the value of this
            // reference. But we suppress it if the reference is broken.
            if self.ref_flags & REF_ISBROKEN != 0 {
                self.ref_flags &= !REF_KNOWS_PEELED;
            } else {
                self.ref_flags |= REF_KNOWS_PEELED;
                self.peeled = peeled;
            }
        }
        IterStatus::Ok
    }
}

impl RefIterator for PackedRefIterator {
    fn advance(&mut self) -> IterStatus {
        loop {
            let ok = self.next_record();
            if ok != IterStatus::Ok {
                return ok;
            }
            if self.flags & REFS_FOR_EACH_PER_WORKTREE_ONLY != 0 && !is_per_worktree_ref(&self.refname) {
                continue;
            }
            if self.flags & REFS_FOR_EACH_INCLUDE_BROKEN == 0
                && !ref_resolves_to_object(&self.refname, self.repo, &self.oid, self.flags)
            {
                continue;
            }
            if self.refname.starts_with(&self.prefix) {
                return IterStatus::Ok;
            }
            if self.refname < self.prefix {
                BUG!("packed-refs backend yielded reference preceding its prefix");
            }
            return IterStatus::Done;
        }
    }

    fn seek(&mut self, refname: &[u8], flags: u32) -> bool {
        self.pos = if refname.is_empty() {
            self.snapshot.start
        } else {
            self.snapshot.find_reference_location(refname).unwrap_or_else(|pos| pos)
        };
        self.prefix.clear();
        if flags & REF_ITERATOR_SEEK_SET_PREFIX != 0 {
            self.prefix.extend_from_slice(refname);
        }
        true
    }

    fn current(&self) -> Reference<'_> {
        let peeled_oid = (!self.peeled.is_null()).then_some(self.peeled);
        Reference { name: &self.refname, target: None, oid: self.oid, peeled_oid, flags: self.ref_flags }
    }
}

/// The regions of the references that start with one of the patterns.
fn excluded_jump_list(snapshot: &Snapshot, excluded_patterns: &[Vec<u8>]) -> Vec<(usize, usize)> {
    let mut jump: Vec<(usize, usize)> = excluded_patterns
        .iter()
        // We only understand prefix matching. We likewise can't even use the
        // string leading up to the first meta-character, as something like
        // "foo[a]" should not exclude "foobar".
        .filter(|pattern| !pattern.iter().any(|&c| is_glob_special(c)))
        .map(|pattern| {
            let start = snapshot.find_reference_location(pattern).unwrap_or_else(|pos| pos);
            (start, snapshot.find_reference_location_end(pattern))
        })
        .filter(|(start, end)| start != end)
        .collect();
    jump.sort_unstable();
    // Merge adjacent entries to jump as far as possible.
    jump.dedup_by(|ours, last| {
        let overlaps = ours.0 <= last.1;
        if overlaps {
            last.1 = last.1.max(ours.1);
        }
        overlaps
    });
    jump
}

fn packed_ref_iterator_begin(
    ref_store: Refs,
    prefix: &[u8],
    exclude_patterns: &[Vec<u8>],
    flags: u32,
) -> PackedRefIterator {
    let odb = if flags & REFS_FOR_EACH_INCLUDE_BROKEN == 0 { REF_STORE_ODB } else { 0 };
    let refs = packed_downcast(ref_store, REF_STORE_READ | odb, "ref_iterator_begin");
    let snapshot = refs.get_snapshot(ref_store);
    let null = ref_store.repo.hash_algo().null_oid();
    let mut iter = PackedRefIterator {
        jump: excluded_jump_list(&snapshot, exclude_patterns),
        snapshot,
        prefix: Vec::new(),
        pos: 0,
        record_start: 0,
        jump_cur: 0,
        oid: null,
        peeled: null,
        refname: Vec::new(),
        ref_flags: 0,
        repo: ref_store.repo,
        flags,
    };
    iter.seek(prefix, REF_ITERATOR_SEEK_SET_PREFIX);
    iter
}

/// The header line that we write. Earlier versions of Git looked for " trait "
/// in the line, so the space after the colon and the trailing space are
/// required.
const PACKED_REFS_HEADER: &[u8] = b"# pack-refs with: peeled fully-peeled sorted \n";

impl PackedRefStore {
    fn is_locked(&self) -> bool {
        self.lock.borrow().is_locked()
    }

    fn clear_snapshot(&self) {
        self.snapshot.replace(None);
    }

    /// The current snapshot, read again if the file has changed. If we hold the
    /// lock, we assume that it has not.
    fn get_snapshot(&self, ref_store: Refs) -> Rc<Snapshot> {
        let cached = self.snapshot.borrow().clone();
        if let Some(snapshot) = cached
            && (self.is_locked() || snapshot.validity.check(&self.path.borrow()))
        {
            return snapshot;
        }
        let snapshot = Rc::new(create_snapshot(&self.path.borrow(), ref_store.repo.hash_algo().hexsz()));
        self.snapshot.replace(Some(snapshot.clone()));
        snapshot
    }

    fn delete_tempfile(&self) {
        if let Some(mut tempfile) = self.tempfile.take() {
            tempfile.delete();
        }
    }

    fn unlock(&self) {
        self.lock.take().rollback();
    }

    /// Writes the current references to a temporary file, incorporating the
    /// updates of the transaction. The file must be locked and remains so.
    fn write_with_updates(&self, refs: Refs, transaction: &mut RefTransaction, err: &mut Vec<u8>) -> RefResult {
        if !self.is_locked() {
            BUG!("write_with_updates() called while unlocked");
        }
        // If packed-refs is a symlink, we want to overwrite the symlinked-to
        // file. Also, put the staging file next to it.
        let path = [self.lock.borrow().locked_path().as_slice(), b".new"].concat();
        let Some(mut tempfile) = create_tempfile(refs.repo, &path) else {
            addf!(*err, "unable to create file {}: {}", b(&path), strerror(errno()));
            return Err(RefTransactionError::Generic);
        };
        let result = merge_updates(refs, transaction, &mut tempfile, err);
        if result.is_err() {
            tempfile.delete();
            return result;
        }
        let flushed = tempfile.fp().is_none_or(|out| out.flush());
        if !flushed || fsync_component(FSYNC_COMPONENT_REFERENCE, tempfile.fd()) != 0 || !tempfile.close() {
            addf!(*err, "error closing file {}: {}", b(&path), strerror(errno()));
            tempfile.delete();
            return Err(RefTransactionError::Generic);
        }
        self.tempfile.replace(Some(tempfile));
        Ok(())
    }

    fn cleanup(&self, transaction: &mut RefTransaction) {
        if let Some(own_lock) = transaction.backend_data.take() {
            self.delete_tempfile();
            // Whether the transaction owns the lock.
            if own_lock.is::<OwnLock>() && self.is_locked() {
                self.unlock();
            }
        }
        transaction.state = RefTransactionState::Closed;
    }
}

/// Backend data of a transaction that has to release the lock.
struct OwnLock;
struct ForeignLock;

/// What [`merge()`] works on: the snapshot, the transaction and the new file.
struct Merging<'a> {
    iter: PackedRefIterator,
    /// Tells if `iter` is at a record.
    ok: IterStatus,
    transaction: &'a mut RefTransaction,
    out: &'a mut Stream,
    path: Vec<u8>,
    err: &'a mut Vec<u8>,
}

impl Merging<'_> {
    /// The index of the update, whose name is number `i` in the list. Rejected updates are removed from it.
    fn update_idx(&self, i: usize) -> Option<usize> {
        self.transaction.refnames.items.get(i).and_then(|item| item.util)
    }

    fn update(&self, i: usize) -> &RefUpdate {
        let Some(idx) = self.update_idx(i) else { BUG!("there is no update {}", i) };
        &self.transaction.updates[idx]
    }

    fn check_written(&mut self) -> RefResult {
        if self.out.error() {
            addf!(*self.err, "error writing to {}: {}", b(&self.path), strerror(errno()));
            return Err(RefTransactionError::Generic);
        }
        Ok(())
    }
}

impl Merge for Merging<'_> {
    type Error = RefTransactionError;

    fn old_name(&self) -> Option<&[u8]> {
        (self.ok == IterStatus::Ok).then_some(&self.iter.refname)
    }

    fn update_name(&self, i: usize) -> Option<&[u8]> {
        self.update_idx(i).map(|idx| self.transaction.updates[idx].refname.as_slice())
    }

    fn has_new_value(&self, i: usize) -> bool {
        self.update(i).flags & REF_HAVE_NEW != 0
    }

    fn check_old_value(&mut self, i: usize, exists: bool) -> Result<bool, RefTransactionError> {
        let Some(update_idx) = self.update_idx(i) else { return Ok(true) };
        let update = &self.transaction.updates[update_idx];
        if update.flags & REF_HAVE_OLD == 0 {
            return Ok(true);
        }
        let name = b(&update.refname);
        let rejection = if !exists {
            if update.old_oid.is_null() {
                return Ok(true);
            }
            addf!(*self.err, "cannot update ref '{name}': reference is missing but expected {}", update.old_oid);
            RefTransactionError::NonexistentRef
        } else if update.old_oid.is_null() {
            addf!(*self.err, "cannot update ref '{name}': reference already exists");
            RefTransactionError::CreateExists
        } else if update.old_oid != self.iter.oid {
            addf!(*self.err, "cannot update ref '{name}': is at {} but expected {}", self.iter.oid, update.old_oid);
            RefTransactionError::IncorrectOldValue
        } else {
            return Ok(true);
        };
        if self.transaction.maybe_set_rejected(update_idx, rejection, self.err) {
            return Ok(false);
        }
        Err(rejection)
    }

    fn skip_old(&mut self) {
        self.ok = self.iter.advance();
    }

    fn keep_old(&mut self) -> RefResult {
        // Skip any formatting and write the record verbatim.
        self.out.write(&self.iter.snapshot.buf[self.iter.record_start..self.iter.pos]);
        self.ok = self.iter.advance();
        self.check_written()
    }

    fn write_update(&mut self, i: usize) -> RefResult {
        let Some(idx) = self.update_idx(i) else { return Ok(()) };
        let update = &self.transaction.updates[idx];
        if !update.new_oid.is_null() {
            let peeled = (update.flags & REF_HAVE_PEELED != 0).then_some(&update.peeled);
            write_packed_entry(&update.refname, &update.new_oid, peeled, |part| {
                self.out.write(part);
                !self.out.error()
            });
        }
        self.check_written()
    }
}

/// Writes the current references with the updates.
fn merge_updates(refs: Refs, transaction: &mut RefTransaction, out: &mut Tempfile, err: &mut Vec<u8>) -> RefResult {
    let path = out.path().to_vec();
    merge_stream(transaction, out.fdopen(), path, err, || {
        packed_ref_iterator_begin(refs, b"", &[], REFS_FOR_EACH_INCLUDE_BROKEN)
    })
}

/// Open the iterator only after writing the header, as in `merge_updates`.
fn merge_stream(
    transaction: &mut RefTransaction,
    out: &mut Stream,
    path: Vec<u8>,
    err: &mut Vec<u8>,
    begin: impl FnOnce() -> PackedRefIterator,
) -> RefResult {
    out.write(PACKED_REFS_HEADER);
    let mut iter = begin();
    let ok = iter.advance();
    let mut merging = Merging { iter, ok, transaction, out, path, err };
    merge(&mut merging)?;
    if merging.ok != IterStatus::Done {
        merging.err.extend_from_slice(b"unable to write packed-refs file: error iterating over old contents");
        return Err(RefTransactionError::Generic);
    }
    Ok(())
}

/// Locks the file for writing. `flags` are those of a [`LockFile`].
pub(crate) fn packed_refs_lock(ref_store: Refs, flags: u32, err: &mut Vec<u8>) -> RefResult {
    let refs = packed_downcast(ref_store, REF_STORE_WRITE | REF_STORE_MAIN, "packed_refs_lock");
    let timeout = ref_store.repo.config_get_int("core.packedrefstimeout").unwrap_or(1000);
    let path = refs.path.borrow().clone();
    let mut lock = refs.lock.take();
    if lock.hold_timeout(ref_store.repo, &path, flags, timeout.into()) < 0 {
        err.extend_from_slice(&unable_to_lock_message(&path, errno()));
        return Err(RefTransactionError::Generic);
    }
    // Close the lock file immediately because we write new content to a
    // separate temporary file.
    if !lock.close() {
        addf!(*err, "unable to close {}: {}", b(&path), strerror(errno()));
        lock.rollback();
        return Err(RefTransactionError::Generic);
    }
    refs.lock.replace(lock);
    // A new file might have the same attributes such as timestamp, size and
    // inode, but a changed value. This could happen with a very small chance
    // when another process is packing references at the same time. Now that we
    // hold the lock, it is important to read the latest version of the file.
    refs.clear_snapshot();
    refs.get_snapshot(ref_store);
    Ok(())
}

pub(crate) fn packed_refs_unlock(ref_store: Refs) {
    let refs = packed_downcast(ref_store, REF_STORE_READ | REF_STORE_WRITE, "packed_refs_unlock");
    if !refs.is_locked() {
        BUG!("packed_refs_unlock() called when not locked");
    }
    refs.unlock();
}

/// The size of the file in bytes; 0 if there is none.
pub(crate) fn packed_refs_size(ref_store: Refs) -> Option<u64> {
    let refs = packed_downcast(ref_store, REF_STORE_READ, "packed_refs_size");
    match stat(&refs.path.borrow()) {
        Some(st) => Some(st.st_size as u64),
        None => (errno() == libc::ENOENT).then_some(0),
    }
}

/// Returns false for the common, trivial case that references are only being
/// deleted, their old values are not being checked, and the file does not
/// contain any of them. Other cases that could be optimized away do not come up;
/// they do not affect correctness.
pub(crate) fn is_packed_transaction_needed(ref_store: Refs, transaction: &RefTransaction) -> bool {
    let refs = packed_downcast(ref_store, REF_STORE_READ, "is_packed_transaction_needed");
    if !refs.is_locked() {
        BUG!("is_packed_transaction_needed() called while unlocked");
    }
    // Start with the cheap checks.
    let deletes_only = transaction
        .updates
        .iter()
        .all(|u| u.flags & REF_HAVE_OLD == 0 && (u.flags & REF_HAVE_NEW == 0 || u.new_oid.is_null()));
    !deletes_only
        || transaction.updates.iter().filter(|u| u.flags & REF_HAVE_NEW != 0).any(|u| {
            let mut oid = u.new_oid;
            ref_store.read_raw_ref(&u.refname, &mut oid, &mut Vec::new(), &mut 0) != Err(libc::ENOENT)
        })
}

mod publish;

struct PackedPublication<'a> {
    store: &'a PackedRefStore,
    transaction: &'a mut RefTransaction,
    tempfile: &'a mut Tempfile,
    path: &'a [u8],
    err: &'a mut Vec<u8>,
}

impl publish::Publication for PackedPublication<'_> {
    type Error = RefTransactionError;

    fn replace(&mut self) -> RefResult {
        if !self.tempfile.rename(self.path) {
            addf!(*self.err, "error replacing {}: {}", b(&*self.store.path.borrow()), strerror(errno()));
            return Err(RefTransactionError::Generic);
        }
        Ok(())
    }

    fn cleanup(&mut self) {
        self.store.cleanup(self.transaction);
    }
}

impl RefStorageBe for PackedRefStore {
    fn name(&self) -> &'static str {
        "packed"
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn release(&self, _refs: Refs) {
        self.clear_snapshot();
        self.unlock();
        self.delete_tempfile();
        chdir_notify::unregister(self.notify.get());
    }

    fn create_on_disk(&self, _refs: Refs, _flags: u32, _err: &mut Vec<u8>) -> i32 {
        0
    }

    fn remove_on_disk(&self, _refs: Refs, err: &mut Vec<u8>) -> i32 {
        if remove_path(&self.path.borrow()) < 0 {
            err.extend_from_slice(b"could not delete packed-refs");
            return -1;
        }
        0
    }

    /// Transactions without updates are not skipped, because one might be
    /// executed to ensure that all references are peeled or sorted.
    fn transaction_prepare(&self, refs: Refs, transaction: &mut RefTransaction, err: &mut Vec<u8>) -> RefResult {
        packed_downcast(refs, REF_STORE_READ | REF_STORE_WRITE | REF_STORE_ODB, "ref_transaction_prepare");
        transaction.backend_data = Some(Box::new(ForeignLock));
        let mut result = Ok(());
        if !self.is_locked() {
            result = packed_refs_lock(refs, 0, err);
            if result.is_ok() {
                transaction.backend_data = Some(Box::new(OwnLock));
            }
        }
        let result = result.and_then(|()| self.write_with_updates(refs, transaction, err));
        match result {
            Ok(()) => transaction.state = RefTransactionState::Prepared,
            Err(_) => self.cleanup(transaction),
        }
        result
    }

    fn transaction_finish(&self, refs: Refs, transaction: &mut RefTransaction, err: &mut Vec<u8>) -> RefResult {
        packed_downcast(refs, REF_STORE_READ | REF_STORE_WRITE | REF_STORE_ODB, "ref_transaction_finish");
        self.clear_snapshot();
        let packed_refs_path = self.lock.borrow().locked_path();
        let Some(mut tempfile) = self.tempfile.take() else { BUG!("no new packed-refs file was prepared") };
        publish::finish(&mut PackedPublication {
            store: self,
            transaction,
            tempfile: &mut tempfile,
            path: &packed_refs_path,
            err,
        })
    }

    fn transaction_abort(&self, refs: Refs, transaction: &mut RefTransaction, _err: &mut Vec<u8>) -> RefResult {
        packed_downcast(refs, REF_STORE_READ | REF_STORE_WRITE | REF_STORE_ODB, "ref_transaction_abort");
        self.cleanup(transaction);
        Ok(())
    }

    /// Loose references are packed by updating the packed ones in a
    /// transaction. So there is nothing to do.
    fn optimize(&self, _refs: Refs, _opts: &RefsOptimizeOpts<'_>) -> i32 {
        0
    }

    fn optimize_required(&self, _refs: Refs, _opts: &RefsOptimizeOpts<'_>) -> Result<bool, i32> {
        Ok(false)
    }

    fn iterator_begin(
        &self,
        refs: Refs,
        prefix: &[u8],
        exclude_patterns: &[Vec<u8>],
        flags: u32,
    ) -> Box<dyn RefIterator> {
        Box::new(packed_ref_iterator_begin(refs, prefix, exclude_patterns, flags))
    }

    fn read_raw_ref(
        &self,
        refs: Refs,
        refname: &[u8],
        oid: &mut ObjectId,
        _referent: &mut Vec<u8>,
        type_: &mut u32,
    ) -> Result<(), i32> {
        packed_downcast(refs, REF_STORE_READ, "read_raw_ref");
        *type_ = 0;
        let snapshot = self.get_snapshot(refs);
        let rec = snapshot.find_reference_location(refname).map_err(|_| libc::ENOENT)?;
        *oid = get_oid_hex(&snapshot.buf[rec..], refs.repo.hash_algo())
            .unwrap_or_else(|| die_invalid_line(&snapshot.path, &snapshot.buf[rec..]));
        *type_ = REF_ISPACKED;
        Ok(())
    }

    fn reflog_iterator_begin(&self, _refs: Refs) -> Box<dyn RefIterator> {
        empty_ref_iterator_begin()
    }

    fn fsck(&self, refs: Refs, o: &mut dyn FsckRefReporter, wt: &Worktree) -> i32 {
        packed_downcast(refs, REF_STORE_READ, "fsck");
        if !wt.is_main() {
            return 0;
        }
        let path = self.path.borrow().clone();
        if o.verbose() {
            eprintf!("Checking packed-refs file {}\n", b(&path));
        }
        let fd = open_nofollow(&path, libc::O_RDONLY);
        if fd < 0 {
            return match errno() {
                // There is nothing to check.
                libc::ENOENT => 0,
                libc::ELOOP => {
                    let message = b"not a regular file but a symlink";
                    o.report_ref(b"packed-refs", FsckRefMsg::BadRefFiletype, message)
                }
                _ => error_errno!("unable to open '{}'", b(&path)),
            };
        }
        let ret = match fstat(fd) {
            None => error_errno!("unable to stat '{}'", b(&path)),
            Some(st) if !s_isreg(st.st_mode) => {
                o.report_ref(b"packed-refs", FsckRefMsg::BadRefFiletype, b"not a regular file")
            }
            Some(st) => match allocate_snapshot_buffer(&path, fd, st.st_size as usize) {
                None => o.report_ref(b"packed-refs", FsckRefMsg::EmptyPackedRefsFile, b"file is empty"),
                Some(buf) => fsck_content(o, refs, &buf),
            },
        };
        close(fd);
        ret
    }
}

fn report_line(o: &mut dyn FsckRefReporter, line_number: usize, id: FsckRefMsg, message: &[u8]) -> i32 {
    o.report_ref(format!("packed-refs line {line_number}").as_bytes(), id, message)
}

/// The length of the first line of `buf`, which may lack its newline.
fn fsck_next_line(o: &mut dyn FsckRefReporter, line_number: usize, buf: &[u8], ret: &mut i32) -> usize {
    next_eol(buf).unwrap_or_else(|| {
        let message = xstrfmt!("'{}' is not terminated with a newline", b(until_nul(buf)));
        *ret |= report_line(o, line_number, FsckRefMsg::PackedRefEntryNotTerminated, &message);
        // We still want to parse it to the end of the buffer.
        buf.len()
    })
}

fn fsck_peeled_line(o: &mut dyn FsckRefReporter, refs: Refs, line_number: usize, line: &[u8]) -> i32 {
    // Skip the '^'.
    let line = &line[1..];
    let message = match parse_oid_hex(line, refs.repo.hash_algo()) {
        None => xstrfmt!("'{}' has invalid peeled oid", b(until_nul(line))),
        Some((_, rest)) if !rest.is_empty() => {
            xstrfmt!("has trailing garbage after peeled oid '{}'", b(until_nul(rest)))
        }
        Some(_) => return 0,
    };
    report_line(o, line_number, FsckRefMsg::BadPackedRefEntry, &message)
}

fn fsck_main_line(o: &mut dyn FsckRefReporter, refs: Refs, line_number: usize, line: &[u8]) -> i32 {
    let Some((oid, rest)) = parse_oid_hex(line, refs.repo.hash_algo()) else {
        let message = xstrfmt!("'{}' has invalid oid", b(until_nul(line)));
        return report_line(o, line_number, FsckRefMsg::BadPackedRefEntry, &message);
    };
    let Some((_, refname)) = rest.split_first().filter(|(c, _)| isspace(**c)) else {
        let message = xstrfmt!("has no space after oid '{}' but with '{}'", oid, b(until_nul(rest)));
        return report_line(o, line_number, FsckRefMsg::BadPackedRefEntry, &message);
    };
    let mut ret = 0;
    let name = until_nul(refname);
    if name.len() != refname.len() {
        let message = xstrfmt!("refname '{}' contains NULL binaries", b(name));
        ret = report_line(o, line_number, FsckRefMsg::BadPackedRefEntry, &message);
    }
    if !check_refname_format(name, 0) {
        let message = xstrfmt!("has bad refname '{}'", b(name));
        ret = report_line(o, line_number, FsckRefMsg::BadRefName, &message);
    }
    ret
}

fn fsck_sorted(o: &mut dyn FsckRefReporter, refs: Refs, buf: &[u8]) -> i32 {
    let mut former: Option<&[u8]> = None;
    for (i, line) in buf.split(|&c| c == b'\n').enumerate() {
        if line.is_empty() || line[0] == b'^' || (i == 0 && line[0] == b'#') {
            continue;
        }
        let current = line.get(refs.repo.hash_algo().hexsz() + 1..).unwrap_or_default();
        if let Some(former) = former.filter(|former| *former >= current) {
            let (current, former) = (b(until_nul(current)), b(until_nul(former)));
            let message = xstrfmt!("refname '{current}' is less than previous refname '{former}'");
            return report_line(o, i + 1, FsckRefMsg::PackedRefUnsorted, &message);
        }
        former = Some(current);
    }
    0
}

fn fsck_content(o: &mut dyn FsckRefReporter, refs: Refs, buf: &[u8]) -> i32 {
    let mut ret = 0;
    let mut sorted = false;
    let mut line_number = 1;
    let mut start = 0;
    // As upstream, an unterminated first line that is no header is reported
    // twice.
    let eol = fsck_next_line(o, line_number, buf, &mut ret);
    if buf[0] == b'#' {
        let line = until_nul(&buf[..eol]);
        match line.strip_prefix(b"# pack-refs with: ") {
            Some(traits) => sorted = traits.split(|&c| c == b' ').any(|t| t == b"sorted"),
            None => {
                let message = xstrfmt!("'{}' does not start with '# pack-refs with: '", b(line));
                ret |= o.report_ref(b"packed-refs.header", FsckRefMsg::BadPackedRefHeader, &message);
            }
        }
        start = eol + 1;
        line_number += 1;
    }
    while start < buf.len() {
        let line = &buf[start..];
        let eol = fsck_next_line(o, line_number, line, &mut ret);
        ret |= fsck_main_line(o, refs, line_number, &line[..eol]);
        start += eol + 1;
        line_number += 1;
        if buf.get(start) == Some(&b'^') {
            let line = &buf[start..];
            let eol = fsck_next_line(o, line_number, line, &mut ret);
            ret |= fsck_peeled_line(o, refs, line_number, &line[..eol]);
            start += eol + 1;
            line_number += 1;
        }
    }
    if ret == 0 && sorted {
        ret = fsck_sorted(o, refs, buf);
    }
    ret
}

/// Harnesses for functions that are private here, see ../proofs.rs.
#[cfg(kani)]
mod proofs {
    use super::records::find_end_of_record;
    use super::*;
    use crate::string_list::StringList;

    /// Short names of objects. The search only skips them.
    const HEXSZ: usize = 2;

    /// Any contents that end with a newline, as `verify_buffer_safe()` has seen to.
    fn any_snapshot() -> Snapshot {
        const ROOM: usize = 14;
        let bytes: [u8; ROOM] = kani::any();
        let len: usize = kani::any_where(|&len| len <= ROOM);
        kani::assume(len == 0 || bytes[len - 1] == b'\n');
        let start: usize = kani::any_where(|&start| start <= len);
        // After the header line
        kani::assume(start == 0 || bytes[start - 1] == b'\n');
        Snapshot {
            path: Vec::new(),
            buf: Buffer::Heap(bytes[..len].to_vec()),
            start,
            peeled: Peeled::None,
            hexsz: HEXSZ,
            validity: StatValidity::default(),
        }
    }

    crate::proofs::reporting! {
        #[kani::unwind(16)]
        fn e20_records_have_bounds() {
            let snapshot = any_snapshot();
            let (buf, end): (&[u8], usize) = (&snapshot.buf, snapshot.buf.len());
            let p: usize = kani::any_where(|&p| snapshot.start <= p && p < end);
            let first = find_start_of_record(buf, snapshot.start, p);
            let last = find_end_of_record(buf, p, end);
            assert!(snapshot.start <= first && first <= p && p < last && last <= end, "the record has the position");
            assert!(first == snapshot.start || buf[first - 1] == b'\n' && buf[first] != b'^', "start of a record");
            assert!(last == end || buf[last - 1] == b'\n' && buf[last] != b'^', "start of the next one");
            kani::cover!(last < end && first > snapshot.start, "in the middle");
            kani::cover!(true, "the end is reached");
        }

        /// Each size of the file has a run of its own, so that the solver knows the size of the buffer.
        #[kani::unwind(9)]
        fn e20_search_is_total() {
            for _ in [search::<0>(), search::<3>(), search::<5>()] {}
            let found = search::<7>();
            kani::cover!(found.is_ok(), "found");
            kani::cover!(matches!(found, Err(1..=6)), "between two records");
            kani::cover!(true, "the end is reached");
        }
    }

    /// A function of its own, since the compiler makes copies of a cover property for the ways that lead to it, of which some are dead.
    #[inline(never)]
    fn seen(accepted: bool, refused: bool, refused_otherwise: bool) {
        kani::cover!(accepted, "accepted");
        kani::cover!(refused, "refused");
        kani::cover!(refused_otherwise, "refused for another reason");
    }

    /// A line is within the file, up to and with its newline. `SIZE` leaves room for names of three bytes.
    fn ref_line<const SIZE: usize>(algo: HashAlgo) {
        let bytes: [u8; SIZE] = kani::any();
        let end: usize = kani::any_where(|&end| end <= SIZE);
        let got = parse_ref_line(&bytes[..end], algo);
        if let Ok((_, name)) = got {
            let used = algo.hexsz() + 1 + name.len() + 1;
            assert!(used <= end && bytes[used - 1] == b'\n', "the end of the line");
            let i: usize = kani::any();
            assert!(i >= name.len() || name[i] == bytes[algo.hexsz() + 1 + i] && name[i] != b'\n', "the name");
        }
        let accepted = matches!(got, Ok((_, name)) if name.len() == 3);
        seen(accepted, matches!(got, Err(BadLine::Invalid)), matches!(got, Err(BadLine::Unterminated)));
    }

    fn peeled_line<const SIZE: usize>(algo: HashAlgo) {
        let mut bytes: [u8; SIZE] = kani::any();
        bytes[0] = b'^';
        let end: usize = kani::any_where(|&end| 1 <= end && end <= SIZE);
        let got = parse_peeled_line(&bytes[..end], algo);
        let used = 1 + algo.hexsz() + 1;
        assert!(got.is_none() || used <= end && bytes[used - 1] == b'\n', "the end of the line");
        seen(got.is_some(), got.is_none(), got.is_none() && end == SIZE);
    }

    #[kani::proof]
    #[kani::unwind(34)]
    fn e20_ref_line_sha1_is_total() {
        ref_line::<45>(HashAlgo::Sha1);
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(34)]
    fn e20_ref_line_sha256_is_total() {
        ref_line::<69>(HashAlgo::Sha256);
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(34)]
    fn e20_peeled_line_is_total() {
        peeled_line::<43>(HashAlgo::Sha1);
        peeled_line::<67>(HashAlgo::Sha256);
        kani::cover!(true, "the end is reached");
    }

    /// A record is read at EOF or with one or two arbitrary bytes behind it. `SIZE` has two bytes more than the longest record of a name of `LEN` bytes.
    fn round_trip<const LEN: usize, const SIZE: usize>(algo: HashAlgo, has_peeled: bool) {
        let raw: [u8; 32] = kani::any();
        let oid = ObjectId::from_raw(&raw, algo);
        let peeled = ObjectId::from_raw(&kani::any::<[u8; 32]>(), algo);
        let name: [u8; LEN] = kani::any();
        kani::assume(!name.contains(&b'\n'));
        let mut out: [u8; SIZE] = kani::any();
        let mut at = 0;
        let written = write_packed_entry(&name, &oid, has_peeled.then_some(&peeled), |part| {
            out[at..at + part.len()].copy_from_slice(part);
            at += part.len();
            true
        });
        let used = algo.hexsz() + 1 + LEN + 1;
        assert!(written && at == used + if has_peeled { 1 + algo.hexsz() + 1 } else { 0 }, "length");
        let extra: usize = kani::any_where(|&n| n <= 2);
        let out = &out[..at + extra];
        kani::cover!(extra == 0, "at EOF");
        kani::cover!(extra == 2, "with a suffix");
        let Ok((got, got_name)) = parse_ref_line(out, algo) else { panic!("it is read") };
        let i: usize = kani::any_where(|&i| i < algo.rawsz());
        assert!(got.raw()[i] == oid.raw()[i] && got_name == name, "the reference");
        if has_peeled {
            let Some(got) = parse_peeled_line(&out[used..], algo) else { panic!("it is read") };
            assert!(out[used] == b'^' && got.raw()[i] == peeled.raw()[i], "the peeled value");
        }
    }

    #[kani::proof]
    #[kani::unwind(34)]
    #[kani::stub(std::str::from_utf8, crate::proofs::hex::from_utf8)]
    fn e19_record_sha1() {
        round_trip::<3, 47>(HashAlgo::Sha1, false);
        round_trip::<3, 89>(HashAlgo::Sha1, true);
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(34)]
    #[kani::stub(std::str::from_utf8, crate::proofs::hex::from_utf8)]
    fn e19_record_sha256() {
        round_trip::<3, 71>(HashAlgo::Sha256, false);
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(34)]
    #[kani::stub(std::str::from_utf8, crate::proofs::hex::from_utf8)]
    fn e19_record_with_peeled_value_sha256() {
        round_trip::<3, 137>(HashAlgo::Sha256, true);
        kani::cover!(true, "the end is reached");
    }

    /// The file that is written, for the functions that stand for those of `Stream`.
    const ROOM: usize = 96;
    thread_local! {
        static WRITTEN: RefCell<([u8; ROOM], usize)> = const { RefCell::new(([0; ROOM], 0)) };
    }

    fn write(_out: &mut Stream, data: &[u8]) {
        WRITTEN.with_borrow_mut(|(buf, len)| {
            buf[*len..*len + data.len()].copy_from_slice(data);
            *len += data.len();
        });
    }

    fn no_error(_out: &Stream) -> bool {
        false
    }

    fn written() -> ([u8; ROOM], usize) {
        WRITTEN.with_borrow(|written| *written)
    }

    const OLD: [u8; 128] = *b"1111111111111111111111111111111111111111 a\n^2222222222222222222222222222222222222222\n\
        3333333333333333333333333333333333333333 b\n";
    const FIRST: usize = 85;

    fn iterator(buf: &[u8]) -> PackedRefIterator {
        let snapshot = Snapshot {
            path: Vec::new(),
            buf: Buffer::Heap(buf.to_vec()),
            start: 0,
            peeled: Peeled::Fully,
            hexsz: 40,
            validity: StatValidity::default(),
        };
        let null = HashAlgo::Sha1.null_oid();
        PackedRefIterator {
            snapshot: Rc::new(snapshot),
            prefix: Vec::new(),
            pos: 0,
            record_start: 0,
            jump: Vec::new(),
            jump_cur: 0,
            oid: null,
            peeled: null,
            refname: Vec::with_capacity(4),
            ref_flags: 0,
            repo: crate::proofs::never_read(),
            flags: REFS_FOR_EACH_INCLUDE_BROKEN,
        }
    }

    fn transaction(updates: Vec<RefUpdate>, flags: u32) -> RefTransaction {
        let mut refnames = StringList::new();
        refnames.items = Vec::with_capacity(2);
        for (i, update) in updates.iter().enumerate() {
            refnames.append(update.refname.as_slice()).util = Some(i);
        }
        RefTransaction {
            ref_store: crate::proofs::never_read(),
            updates,
            refnames,
            state: RefTransactionState::Open,
            rejections: Vec::with_capacity(1),
            backend_data: None,
            flags,
            max_index: 0,
        }
    }

    fn update(name: u8, flags: u32, new_oid: ObjectId, old_oid: ObjectId, peeled: ObjectId) -> RefUpdate {
        RefUpdate {
            refname: vec![name],
            new_oid,
            old_oid,
            peeled,
            new_target: None,
            old_target: None,
            flags,
            lock: None,
            type_: 0,
            msg: Vec::new(),
            committer_info: None,
            index: 0,
            rejection: None,
            parent_update: None,
        }
    }

    fn any_oid() -> ObjectId {
        ObjectId::from_raw(&kani::any::<[u8; 20]>(), HashAlgo::Sha1)
    }

    fn resolves(_refname: &[u8], _repo: &'static Repository, _oid: &ObjectId, _flags: u32) -> bool {
        panic!("not asked with REFS_FOR_EACH_INCLUDE_BROKEN")
    }

    /// Any answer about the format of a name; a record whose name is a bad one is kept as well.
    fn any_format(_refname: &[u8], _flags: u32) -> bool {
        kani::any()
    }

    fn safe(_refname: &[u8]) -> bool {
        true
    }

    macro_rules! merging {
        ($($(#[$attr:meta])* fn $name:ident() $body:block)*) => {crate::proofs::reporting! {$(
            $(#[$attr])*
            #[kani::unwind(43)]
            #[kani::stub(crate::repository::Repository::hash_algo, crate::proofs::sha1_of_repository)]
            #[kani::stub(crate::refs::ref_resolves_to_object, resolves)]
            #[kani::stub(crate::refs::check_refname_format, any_format)]
            #[kani::stub(crate::refs::refname_is_safe, safe)]
            #[kani::stub(crate::strbuf::addf, crate::proofs::addf)]
            #[kani::stub(crate::stdio::Stream::write, write)]
            #[kani::stub(crate::stdio::Stream::error, no_error)]
            #[kani::stub(std::str::from_utf8, crate::proofs::hex::from_utf8)]
            fn $name() $body
        )*}};
    }

    // The complete-file sink includes the header and up to three records.
    thread_local! {
        static FILE_BYTES: RefCell<([u8; 256], usize)> = const { RefCell::new(([0; 256], 0)) };
    }

    fn write_file(_out: &mut Stream, data: &[u8]) {
        FILE_BYTES.with_borrow_mut(|(buf, len)| {
            buf[*len..*len + data.len()].copy_from_slice(data);
            *len += data.len();
        });
    }

    fn file_bytes() -> ([u8; 256], usize) {
        FILE_BYTES.with_borrow(|file| *file)
    }

    fn valid_format(_name: &[u8], _flags: u32) -> bool {
        true
    }

    // These inputs have valid names and complete records. Reaching a fatal
    // diagnostic is a failure; do not unwind the formatting of its text.
    fn unexpected_line(_path: &[u8], _p: &[u8]) -> ! {
        panic!("unexpected packed line diagnostic")
    }

    fn unexpected_nul(_p: &[u8]) -> &[u8] {
        panic!("unexpected embedded NUL")
    }

    macro_rules! sequence {
        ($($tokens:tt)*) => { crate::proofs::reporting! {
            #[kani::unwind(43)]
            #[kani::stub(crate::repository::Repository::hash_algo, crate::proofs::sha1_of_repository)]
            #[kani::stub(crate::refs::ref_resolves_to_object, resolves)]
            #[kani::stub(crate::refs::check_refname_format, valid_format)]
            #[kani::stub(crate::refs::refname_is_safe, safe)]
            #[kani::stub(crate::strbuf::addf, crate::proofs::addf)]
            #[kani::stub(crate::stdio::Stream::write, write_file)]
            #[kani::stub(crate::stdio::Stream::error, no_error)]
            #[kani::stub(std::str::from_utf8, crate::proofs::hex::from_utf8)]
            #[kani::stub(die_invalid_line, unexpected_line)]
            #[kani::stub(die_unterminated_line, unexpected_line)]
            #[kani::stub(until_nul, unexpected_nul)]
            $($tokens)*
        } };
    }

    sequence! {
        fn e19_sequence() {
            let null = HashAlgo::Sha1.null_oid();
            // The one-record proofs quantify the IDs. Here the first record gains
            // a peeled line, so retaining the second must move its start by 42.
            let new = ObjectId::from_raw(&[0x44; 20], HashAlgo::Sha1);
            let peeled = ObjectId::from_raw(&[0x22; 20], HashAlgo::Sha1);
            let mut tx = transaction(vec![update(b'a', REF_HAVE_NEW | REF_HAVE_PEELED, new, null, peeled)], 0);
            let mut old = [0; 86];
            old[..43].copy_from_slice(A);
            old[43..].copy_from_slice(B);
            assert!(merge_stream(&mut tx, &mut crate::stdio::stderr(), Vec::new(), &mut Vec::new(), || iterator(&old)).is_ok());
            let (bytes, len) = file_bytes();
            let start = PACKED_REFS_HEADER.len();
            let i: usize = kani::any_where(|&i| i < start);
            assert!(bytes[i] == PACKED_REFS_HEADER[i] && len == start + OLD.len());
            let mut read = iterator(&bytes[..start + OLD.len()]);
            read.pos = start;
            Rc::get_mut(&mut read.snapshot).unwrap().start = start;
            assert!(read.next_record() == IterStatus::Ok && read.record_start == start);
            assert!(read.ref_flags & REF_KNOWS_PEELED != 0);
            assert!(read.refname == b"a" && read.oid == new && read.peeled == peeled);
            assert!(read.pos == start + FIRST, "second start");
            assert!(read.next_record() == IterStatus::Ok && read.record_start == start + FIRST);
            assert!(read.ref_flags & REF_KNOWS_PEELED != 0);
            assert!(read.refname == b"b" && read.oid == ObjectId::from_raw(&[0x33; 20], HashAlgo::Sha1) && read.peeled == null);
            assert!(read.pos == len && read.next_record() == IterStatus::Done);
            kani::cover!(true, "the end is reached");
        }
    }

    thread_local! {
        static HELD: Cell<bool> = const { Cell::new(false) };
        static STAGED: Cell<bool> = const { Cell::new(false) };
    }

    fn checked_store(_refs: Refs, _flags: u32, _caller: &str) -> &'static PackedRefStore {
        crate::proofs::never_read()
    }

    fn held(_store: &PackedRefStore) -> bool {
        HELD.get()
    }

    fn acquire(_refs: Refs, _flags: u32, _err: &mut Vec<u8>) -> RefResult {
        assert!(!HELD.get());
        if kani::any() {
            HELD.set(true);
            Ok(())
        } else {
            Err(RefTransactionError::Generic)
        }
    }

    fn release(_store: &PackedRefStore) {
        assert!(HELD.replace(false));
    }

    fn stage(_store: &PackedRefStore, _refs: Refs, tx: &mut RefTransaction, _err: &mut Vec<u8>) -> RefResult {
        assert!(HELD.get() && matches!(tx.state, RefTransactionState::Open));
        STAGED.set(true);
        if kani::any() { Ok(()) } else { Err(RefTransactionError::Generic) }
    }

    crate::proofs::reporting! {
        #[kani::unwind(4)]
        #[kani::stub(packed_downcast, checked_store)]
        #[kani::stub(PackedRefStore::is_locked, held)]
        #[kani::stub(packed_refs_lock, acquire)]
        #[kani::stub(PackedRefStore::unlock, release)]
        #[kani::stub(PackedRefStore::delete_tempfile, no_tempfile)]
        #[kani::stub(PackedRefStore::write_with_updates, stage)]
        fn s05_packed_prepare_abort() {
            let foreign: bool = kani::any();
            HELD.set(foreign);
            let store = checked_store(crate::proofs::never_read(), 0, "");
            let mut tx = transaction(Vec::new(), 0);
            let refs = tx.ref_store;
            let mut err = Vec::new();
            let ok = store.transaction_prepare(refs, &mut tx, &mut err).is_ok();
            if ok {
                assert!(matches!(tx.state, RefTransactionState::Prepared), "prepared on success");
                assert!(HELD.get() && STAGED.get());
                assert!(store.transaction_abort(refs, &mut tx, &mut err).is_ok());
            }
            assert!(matches!(tx.state, RefTransactionState::Closed) && tx.backend_data.is_none(), "cleanup closes");
            assert!(HELD.get() == foreign, "release owned lock only");
            packed_outcomes(ok, foreign, STAGED.get());
            kani::cover!(true, "the end is reached");
        }
    }

    // Keep a single cover site for paths that return with and without staging.
    #[inline(never)]
    fn packed_outcomes(ok: bool, foreign: bool, staged: bool) {
        kani::cover!(ok & foreign, "abort with foreign lock");
        kani::cover!(ok & !foreign, "abort with owned lock");
        kani::cover!(!ok & staged, "staging failed");
        kani::cover!(!ok & !staged, "lock failed");
    }

    fn no_tempfile(_store: &PackedRefStore) {}

    // Reuse the transaction builder; this is the shared comparator, not a packed operation.
    crate::proofs::reporting! {
        #[kani::unwind(8)]
        #[kani::stub(crate::strbuf::addf, crate::proofs::addf)]
        fn s09_target() {
            let null = HashAlgo::Sha1.null_oid();
            let expected: [u8; 3] = kani::any();
            let actual: [u8; 3] = kani::any();
            let len: usize = kani::any_where(|&n| n <= actual.len());
            let mut u = update(b'a', REF_HAVE_OLD, null, null, null);
            u.old_target = Some(expected.to_vec());
            let tx = transaction(vec![u], 0);
            let result = tx.check_old_target(&actual[..len], 0, &mut Vec::new());
            let same = len == 3 && actual[0] == expected[0] && actual[1] == expected[1] && actual[2] == expected[2];
            assert!(result.is_ok() == same, "target equality");
            assert!(matches!(result, Err(RefTransactionError::NonexistentRef)) == (len == 0));
            assert!(matches!(result, Err(RefTransactionError::IncorrectOldValue)) == (!same && len != 0));
            kani::cover!(same, "matching target");
            kani::cover!(!same & (len == 3), "different target");
            kani::cover!(len == 0, "missing target");
            kani::cover!(true, "the end is reached");
        }
    }

    thread_local! {
        static REPLACED: Cell<bool> = const { Cell::new(false) };
        static UNLINKED: Cell<bool> = const { Cell::new(false) };
    }

    fn replace_file(temp: &mut Tempfile, _path: &[u8]) -> bool {
        crate::tempfile::publication::deactivate(temp);
        let success = kani::any();
        REPLACED.set(success);
        success
    }

    fn remove_shadow(path: &[u8]) -> i32 {
        assert!(path == b"a" && REPLACED.get(), "packed before loose");
        assert!(!UNLINKED.replace(true));
        let (bytes, len) = file_bytes();
        let start = PACKED_REFS_HEADER.len();
        assert!(len == start + C.len(), "no packed fallback");
        let i: usize = kani::any_where(|&i| i < C.len());
        assert!(bytes[start + i] == C[i], "survivor unchanged");
        0
    }

    fn no_message(_: i32) -> String {
        String::new()
    }

    fn commit_packed(tx: &mut RefTransaction, err: &mut Vec<u8>) -> RefResult {
        assert!(!UNLINKED.get());
        // Only publication is in scope, not teardown of the store or registry.
        let store = std::mem::ManuallyDrop::new(PackedRefStore {
            store_flags: 0,
            path: RefCell::default(),
            snapshot: RefCell::default(),
            lock: RefCell::default(),
            tempfile: RefCell::default(),
            notify: Cell::new(0),
        });
        let mut temp = std::mem::ManuallyDrop::new(crate::tempfile::publication::start(false, true, false));
        publish::finish(&mut PackedPublication {
            store: &store,
            transaction: tx,
            tempfile: &mut temp,
            path: b"packed-refs",
            err,
        })
    }

    // Only fatal diagnostics are reachable here. Expanding all the reporting
    // attributes as well as both backends exceeds the compiler recursion limit.
    #[kani::proof]
    #[kani::unwind(43)]
    #[kani::stub(crate::usage::die_fl, crate::proofs::reports::die_fl)]
    #[kani::stub(crate::usage::die_msg, crate::proofs::reports::die_msg)]
    #[kani::stub(crate::usage::bug_fl, crate::proofs::reports::bug_fl)]
    #[kani::stub(crate::gettext::tr_msg, crate::proofs::tr_msg)]
    #[kani::stub(crate::repository::Repository::hash_algo, crate::proofs::sha1_of_repository)]
    #[kani::stub(crate::refs::ref_resolves_to_object, resolves)]
    #[kani::stub(crate::refs::check_refname_format, valid_format)]
    #[kani::stub(crate::refs::refname_is_safe, safe)]
    #[kani::stub(crate::strbuf::addf, crate::proofs::addf)]
    #[kani::stub(crate::stdio::Stream::write, write_file)]
    #[kani::stub(crate::stdio::Stream::error, no_error)]
    #[kani::stub(std::str::from_utf8, crate::proofs::hex::from_utf8)]
    #[kani::stub(die_invalid_line, unexpected_line)]
    #[kani::stub(die_unterminated_line, unexpected_line)]
    #[kani::stub(until_nul, unexpected_nul)]
    #[kani::stub(RefTransaction::commit, commit_packed)]
    #[kani::stub(Tempfile::rename, replace_file)]
    #[kani::stub(crate::refs::files_backend::FilesRefStore::ref_path, crate::refs::files_backend::shadow_path)]
    #[kani::stub(crate::wrapper::unlink, remove_shadow)]
    #[kani::stub(crate::usage::errno, crate::tempfile::publication::errno)]
    #[kani::stub(crate::usage::strerror, no_message)]
    #[kani::stub(PackedRefStore::delete_tempfile, no_tempfile)]
    #[kani::stub(PackedRefStore::unlock, release)]
    fn s08_shadow() {
        let null = HashAlgo::Sha1.null_oid();
        let deletion = || transaction(vec![update(b'a', REF_HAVE_NEW, null, null, null)], 0);
        let mut packed = deletion();
        assert!(merge_stream(&mut packed, &mut crate::stdio::stderr(), Vec::new(), &mut Vec::new(), old_ac).is_ok());
        packed.state = RefTransactionState::Prepared;
        packed.backend_data = Some(Box::new(ForeignLock));
        let mut files = deletion();
        let result = super::super::files_backend::finish_shadowed(&mut files, packed);
        assert!(result.is_ok() == REPLACED.get() && REPLACED.get() == UNLINKED.get(), "loose retained on failure");
        kani::cover!(result.is_ok(), "replaced and unlinked");
        kani::cover!(result.is_err(), "replace failed");
        kani::cover!(true, "the end is reached");
    }

    fn count_jump(_counter: CounterId, _value: u64) {}

    sequence! {
        #[kani::stub(crate::trace2::counter_add, count_jump)]
        fn e20_jumps() {
            let mut it = iterator(&OLD);
            it.jump = vec![(0, FIRST)];
            let status = it.next_record();
            assert!(status == IterStatus::Ok && it.record_start == FIRST && it.refname == b"b", "read after jump");
            assert!(it.pos == OLD.len() && it.jump_cur == 1, "jump and advance");
            kani::cover!(status == IterStatus::Ok, "read after jump");

            // Two separated skips, with the first already behind the cursor.
            let mut file = [0; 171];
            file[..128].copy_from_slice(&OLD);
            file[128..].copy_from_slice(b"4444444444444444444444444444444444444444 c\n");
            let mut tail = iterator(&file);
            tail.pos = OLD.len();
            tail.jump = vec![(0, FIRST), (OLD.len(), file.len())];
            let status = tail.next_record();
            assert!(status == IterStatus::Done && tail.jump_cur == 2 && tail.pos == file.len(), "jump to EOF");
            kani::cover!(status == IterStatus::Done, "pass an expired region and jump to EOF");
            kani::cover!(true, "the end is reached");
        }
    }

    const A: &[u8] = b"1111111111111111111111111111111111111111 a\n";
    const B: &[u8] = b"3333333333333333333333333333333333333333 b\n";
    const C: &[u8] = b"4444444444444444444444444444444444444444 c\n^5555555555555555555555555555555555555555\n";

    fn old_ac() -> PackedRefIterator {
        let mut bytes = [0; 128];
        bytes[..43].copy_from_slice(A);
        bytes[43..].copy_from_slice(C);
        iterator(&bytes)
    }

    // Both the records and their order are fixed independently of the writer.
    fn check_output(parts: &[&[u8]]) {
        let (bytes, len) = file_bytes();
        let mut pos = 0;
        for part in parts {
            let i: usize = kani::any();
            assert!(i >= part.len() || bytes[pos + i] == part[i], "merged bytes");
            pos += part.len();
        }
        assert!(pos == len, "merged length");
    }

    // Keep cursor changes and output lengths concrete in each run. The checked
    // byte in each output part is arbitrary, including the retained peeled c.
    fn merge_pair<const REJECT: bool, const BATCH: bool, const DELETE: bool>() -> RefResult {
        let null = HashAlgo::Sha1.null_oid();
        let new = ObjectId::from_raw(&[0x33; 20], HashAlgo::Sha1);
        let flags = REF_HAVE_OLD | if DELETE { REF_HAVE_NEW } else { 0 };
        let old = if REJECT { null } else { ObjectId::from_raw(&[0x11; 20], HashAlgo::Sha1) };
        let mut tx = transaction(
            vec![update(b'a', flags, null, old, null), update(b'b', REF_HAVE_NEW, new, null, null)],
            if BATCH { super::super::REF_TRANSACTION_ALLOW_FAILURE } else { 0 },
        );
        let result = merge_stream(&mut tx, &mut crate::stdio::stderr(), Vec::new(), &mut Vec::new(), old_ac);
        if REJECT && !BATCH {
            assert!(matches!(result, Err(RefTransactionError::CreateExists)));
            check_output(&[PACKED_REFS_HEADER]);
        } else {
            assert!(result.is_ok());
            assert!(tx.rejections.len() == usize::from(REJECT));
            if DELETE {
                check_output(&[PACKED_REFS_HEADER, B, C]);
            } else {
                check_output(&[PACKED_REFS_HEADER, A, B, C]);
            }
        }
        result
    }

    sequence! {
        fn o09_sequence() {
            let r = merge_pair::<true, true, false>();
            kani::cover!(r.is_ok(), "rejected and continued");
            kani::cover!(true, "the end is reached");
        }
    }

    sequence! {
        fn o09_sequence_error() {
            let r = merge_pair::<true, false, false>();
            kani::cover!(r.is_err(), "stopped on error");
            kani::cover!(true, "the end is reached");
        }
    }

    sequence! {
        fn o09_sequence_check() {
            let r = merge_pair::<false, false, false>();
            kani::cover!(r.is_ok(), "check only");
            kani::cover!(true, "the end is reached");
        }
    }

    sequence! {
        fn o09_sequence_delete() {
            let r = merge_pair::<false, false, true>();
            kani::cover!(r.is_ok(), "deleted");
            kani::cover!(true, "the end is reached");
        }
    }

    /// The old value of update `I` of two is checked, and a rejected update leaves the list, but no other.
    fn check_of_the_old_value<const I: usize>() {
        let null = HashAlgo::Sha1.null_oid();
        let (current, expected) = (any_oid(), any_oid());
        let (a, b) = (b'a', b'b');
        let flags: u32 = kani::any();
        let batch: bool = kani::any();
        let updates = vec![update(a, flags, null, expected, null), update(b, flags, null, expected, null)];
        let mut transaction = transaction(updates, if batch { super::super::REF_TRANSACTION_ALLOW_FAILURE } else { 0 });
        let (mut iter, mut out, mut err) = (iterator(b""), crate::stdio::stderr(), Vec::new());
        iter.oid = current;
        let mut m = Merging {
            iter,
            ok: IterStatus::Ok,
            transaction: &mut transaction,
            out: &mut out,
            path: Vec::new(),
            err: &mut err,
        };
        assert!(
            m.update_name(0) == Some(&[a]) && m.update_name(1) == Some(&[b]) && m.update_name(2).is_none(),
            "the updates"
        );
        assert!(m.has_new_value(I) == (flags & REF_HAVE_NEW != 0), "a new value");
        let exists: bool = kani::any();
        let got = m.check_old_value(I, exists);
        let right = flags & REF_HAVE_OLD == 0
            || if exists { !expected.is_null() && expected == current } else { expected.is_null() };
        match got {
            Ok(true) => {
                assert!(right && m.update_name(0) == Some(&[a]) && m.update_name(1) == Some(&[b]), "nothing changed")
            }
            Ok(false) => {
                assert!(!right && batch, "rejected");
                assert!(
                    m.update_name(0) == Some(&[if I == 0 { b } else { a }]) && m.update_name(1).is_none(),
                    "the other one is left"
                );
            }
            Err(_) => assert!(!right && !batch, "refused"),
        }
        assert!(written().1 == 0, "nothing is written");
        seen(matches!(got, Ok(true)) && exists, got.is_err(), matches!(got, Ok(false)));
        std::mem::forget((m.iter, transaction));
    }

    /// The records of the file one after the other: the first one is kept or left out, and has a peeled value. The contents are fixed, since
    /// E19 and E20 show how any line is read; the format of the names is any.
    fn old_records<const KEEP: bool>() {
        let mut iter = iterator(&OLD);
        let ok = iter.advance();
        let (mut transaction, mut out, mut err) = (transaction(Vec::new(), 0), crate::stdio::stderr(), Vec::new());
        let mut m = Merging { iter, ok, transaction: &mut transaction, out: &mut out, path: Vec::new(), err: &mut err };
        assert!(m.old_name() == Some(b"a") && m.update_name(0).is_none(), "the first name");
        if KEEP {
            assert!(m.keep_old().is_ok(), "written");
        } else {
            m.skip_old();
        }
        let (new, len) = written();
        assert!(len == if KEEP { FIRST } else { 0 }, "length");
        let i: usize = kani::any();
        assert!(i >= len || new[i] == OLD[i], "the same record");
        assert!(m.old_name() == Some(b"b"), "the second name");
        m.skip_old();
        assert!(m.old_name().is_none() && m.ok == IterStatus::Done, "the end of the file");
        std::mem::forget((m.iter, transaction));
    }

    merging! {
        fn o09_old_record_is_kept() {
            old_records::<true>();
            kani::cover!(true, "the end is reached");
        }

        fn o09_old_record_is_left_out() {
            old_records::<false>();
            kani::cover!(true, "the end is reached");
        }

        fn o09_check_of_the_old_value_first() {
            check_of_the_old_value::<0>();
            kani::cover!(true, "the end is reached");
        }

        fn o09_check_of_the_old_value_second() {
            check_of_the_old_value::<1>();
            kani::cover!(true, "the end is reached");
        }

        /// The new value is written as a record, see E19, and nothing for a deleted reference.
        fn o09_new_record() {
            let (new_oid, peeled, name): (_, _, u8) = (any_oid(), any_oid(), kani::any());
            let null = HashAlgo::Sha1.null_oid();
            let flags: u32 = kani::any();
            let mut transaction = transaction(vec![update(name, flags, new_oid, null, peeled)], 0);
            let (mut out, mut err) = (crate::stdio::stderr(), Vec::new());
            let mut m = Merging {
                iter: iterator(b""),
                ok: IterStatus::Done,
                transaction: &mut transaction,
                out: &mut out,
                path: Vec::new(),
                err: &mut err,
            };
            assert!(m.write_update(0).is_ok(), "written");
            let mut expected = [0; 85];
            let hex = b"0123456789abcdef";
            for j in 0..20 {
                for (base, byte) in [(0, new_oid.raw()[j]), (44, peeled.raw()[j])] {
                    expected[base + 2 * j] = hex[(byte >> 4) as usize];
                    expected[base + 2 * j + 1] = hex[(byte & 15) as usize];
                }
            }
            expected[40..44].copy_from_slice(&[b' ', name, b'\n', b'^']);
            expected[84] = b'\n';
            let at = if new_oid.is_null() { 0 } else if flags & REF_HAVE_PEELED != 0 { 85 } else { 43 };
            let (new, len) = written();
            let i: usize = kani::any();
            assert!(len == at && (i >= len || new[i] == expected[i]), "the record");
            assert!(m.update_name(0) == Some(&[name]) && m.old_name().is_none(), "nothing else changed");
            kani::cover!(len == 0, "deleted");
            kani::cover!(len == 43, "a value");
            kani::cover!(len == 85, "a value and what it peels to");
            std::mem::forget((m.iter, transaction));
            kani::cover!(true, "the end is reached");
        }
    }

    fn search<const SIZE: usize>() -> Result<usize, usize> {
        let bytes: [u8; SIZE] = kani::any();
        kani::assume(SIZE == 0 || bytes[SIZE - 1] == b'\n');
        let start: usize = kani::any_where(|&s| s <= SIZE);
        kani::assume(start == 0 || bytes[start - 1] == b'\n');
        let snapshot = Snapshot {
            path: Vec::new(),
            buf: Buffer::Heap(bytes.to_vec()),
            start,
            peeled: Peeled::None,
            hexsz: HEXSZ,
            validity: StatValidity::default(),
        };
        let name: [u8; 2] = kani::any();
        let len: usize = kani::any_where(|&len| len <= 2);
        let found = snapshot.find_location(&name[..len], kani::any());
        let (Ok(at) | Err(at)) = found;
        assert!(start <= at && at <= SIZE, "position in the file");
        assert!(at == 0 || at == SIZE || bytes[at - 1] == b'\n', "start of a record");
        assert!(found.is_err() || at < SIZE, "a record that was found is there");
        found
    }
}
