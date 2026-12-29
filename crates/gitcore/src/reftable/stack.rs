// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

//! Mutable stacks of reftables. Ported from stack.c, stack.h and
//! reftable-stack.h.
//!
//! The stack presents an interface to a mutable sequence of reftables. It can be
//! mutated by pushing a table to the top of the stack. The stack automatically
//! compacts files on disk to ensure good amortized performance.

use super::basics::{Hash, parse_names};
use super::block::header_size;
use super::blocksource::BlockSource;
use super::error::{Error, Result};
use super::iter::RecordIterator;
use super::merged::MergedTable;
use super::record::{LogRecord, LogValue, RefRecord};
use super::segment::{Segment, suggest_compaction_segment};
use super::system::{self, Fd, Flock, TmpFile, file_id};
use super::table::Table;
use super::writer::{Output, WriteOptions, Writer};
use crate::dir::DirEntry;
use crate::usage::errno;
use crate::wrapper;
use std::cell::Cell;
use std::rc::Rc;

fn stack_filename(dir: &[u8], name: &[u8]) -> Vec<u8> {
    [dir, b"/", name].concat()
}

struct FdWriter(i32);

impl Output for FdWriter {
    fn write(&mut self, data: &[u8]) -> Result<()> {
        system::write_data(self.0, data)
    }
    fn flush(&mut self) -> Result<()> {
        system::fsync(self.0)
    }
}

/// Reads a file with names. A missing file has none.
pub(super) fn read_lines(filename: &[u8]) -> Result<Vec<Vec<u8>>> {
    match Fd::open(filename) {
        Some(fd) => parse_names(&fd.read_all()?),
        None if errno() == libc::ENOENT => Ok(Vec::new()),
        None => Err(Error::Io),
    }
}

pub(super) fn write_list(lock: &mut Flock, list: &[u8], after_commit: impl FnOnce()) -> Result<()> {
    publish_list(
        lock,
        |l| system::write_data(l.fd(), list),
        |l| system::fsync(l.fd()),
        |l| {
            let result = l.commit();
            after_commit();
            result
        },
    )
}

fn publish_list<L>(
    lock: &mut L,
    write: impl FnOnce(&mut L) -> Result<()>,
    sync: impl FnOnce(&mut L) -> Result<()>,
    commit: impl FnOnce(&mut L) -> Result<()>,
) -> Result<()> {
    write(lock)?;
    sync(lock)?;
    commit(lock)
}

mod publication;

fn replacement_names<'a, N>(
    names: &'a [N],
    first: usize,
    last: usize,
    new_table: &'a Option<N>,
) -> impl Iterator<Item = &'a N> {
    let (before, replacement, after) = publication::splice(names, first, last, new_table);
    before.iter().chain(replacement).chain(after)
}

#[cfg(kani)]
#[kani::proof]
#[kani::unwind(5)]
fn s10_range() {
    let first: usize = kani::any_where(|i| *i < 2);
    let last: usize = kani::any_where(|i| first <= *i && *i < 2);
    let empty: bool = kani::any();
    let names = *b"ab";
    let result = publish_compaction(
        || Ok((!empty).then_some(b'c')),
        |table| {
            let mut list = replacement_names(&names, first, last, table);
            let expected: &[u8] = match (first, last, empty) {
                (0, 0, false) => b"cb",
                (0, 0, true) => b"b",
                (0, 1, false) => b"c",
                (0, 1, true) => b"",
                (1, 1, false) => b"ac",
                (1, 1, true) => b"a",
                _ => unreachable!(),
            };
            for name in expected {
                assert!(list.next() == Some(name), "replace only compacted range");
            }
            assert!(list.next().is_none(), "replace only compacted range");
            Ok(())
        },
        |_| panic!("published table removed"),
    );
    assert!(result.is_ok());
    kani::cover!(true, "the end is reached");
}

fn publish_compaction<N>(
    table: impl FnOnce() -> Result<Option<N>>,
    list: impl FnOnce(&Option<N>) -> Result<()>,
    remove: impl FnOnce(&N),
) -> Result<()> {
    let name = table()?;
    if list(&name).is_err() {
        if let Some(name) = &name {
            remove(name);
        }
        return Err(Error::Io);
    }
    Ok(())
}

fn retry_snapshot<S, F, N: PartialEq>(
    stack: &mut S,
    mut clock: impl FnMut() -> u64,
    loaded: impl Fn(&S) -> bool,
    mut read: impl FnMut(&S) -> Result<(Option<F>, Vec<N>)>,
    mut load: impl FnMut(&mut S, &[N]) -> Result<()>,
    mut reread: impl FnMut(&S) -> Result<Vec<N>>,
    mut pause: impl FnMut(),
) -> Result<Option<F>> {
    let mut tries = 0;
    let deadline = clock() + 3000;
    loop {
        let now = clock();
        // Only look at deadlines after the first few times, to simplify debugging in GDB.
        tries += 1;
        if tries > 3 && now >= deadline {
            // Keeping the old tables is only possible after a successful load.
            return if loaded(stack) { Ok(None) } else { Err(Error::NotExist) };
        }
        let (fd, names) = read(stack)?;
        match load(stack, &names) {
            Ok(()) => return Ok(fd),
            Err(Error::NotExist) => {}
            Err(e) => return Err(e),
        }
        // Retry a missing table only if a concurrent writer changed the list.
        if reread(stack)? == names {
            return Err(Error::NotExist);
        }
        drop(fd);
        pause();
    }
}

#[cfg(kani)]
#[kani::proof]
#[kani::unwind(6)]
fn s11_retry() {
    let (reuse, changed, merge_error): (bool, bool, bool) = kani::any();
    let old = if reuse { [b'a', b'c'] } else { [b'x', b'y'] };
    let next = if reuse { *b"bc" } else { *b"cd" };
    let mut installed = old;
    let mut attempts = 0;
    let mut retired = Vec::with_capacity(2);
    let mut pauses = 0;
    let result = retry_snapshot(
        &mut installed,
        || 0,
        |_| true,
        |stack| {
            assert!(*stack == old && attempts < 2);
            attempts += 1;
            Ok((Some(attempts), if attempts == 1 { b"ab".to_vec() } else { next.to_vec() }))
        },
        |stack, names| {
            assert!(retired.is_empty());
            let tables = load_snapshot(
                names,
                vec![Some(stack[0]), Some(stack[1])],
                reuse,
                |t, n| t == n,
                |n| {
                    assert!(!reuse || !old.contains(n));
                    if names.len() == 2 && names[0] == b'a' && *n == b'b' { Err(Error::NotExist) } else { Ok(*n) }
                },
                |tables| {
                    assert!(tables == next, "merge only second generation");
                    if merge_error { Err(Error::Format) } else { Ok(tables) }
                },
                |t| retired.push(t),
            )?;
            *stack = [tables[0], tables[1]];
            Ok(())
        },
        |stack| {
            assert!(*stack == old);
            Ok(if changed { next.to_vec() } else { b"ab".to_vec() })
        },
        || pauses += 1,
    );
    assert!(attempts == 1 + i32::from(changed) && pauses == i32::from(changed));
    if !changed || merge_error {
        assert!(result == Err(if changed { Error::Format } else { Error::NotExist }));
        assert!(installed == old && retired.is_empty());
    } else {
        assert!(result == Ok(Some(2)) && installed == next, "install exact second generation");
        assert!(retired == old[..if reuse { 1 } else { 2 }]);
    }
    kani::cover!(!changed, "list unchanged");
    kani::cover!(changed && merge_error, "merge rejected");
    kani::cover!(reuse && result.is_ok(), "reused");
    kani::cover!(!reuse && result.is_ok(), "fresh");
    kani::cover!(true, "the end is reached");
}

#[cfg(kani)]
#[kani::proof]
#[kani::unwind(6)]
fn s11_deadline() {
    let mut loaded: bool = kani::any();
    let mut ticks = 0;
    let mut attempts = 0;
    let mut pauses = 0;
    let result = retry_snapshot(
        &mut loaded,
        || {
            ticks += 1;
            if ticks == 1 { 0 } else { 3000 }
        },
        |s| *s,
        |_| Ok((Some(7), vec![1u8])),
        |_, _| {
            attempts += 1;
            Err(Error::NotExist)
        },
        |_| Ok(vec![2]),
        || pauses += 1,
    );
    assert!(attempts == 3 && pauses == 3 && ticks == 5, "deadline before fourth attempt");
    assert!(result == if loaded { Ok(None) } else { Err(Error::NotExist) });
    kani::cover!(result.is_ok(), "retain old");
    kani::cover!(result.is_err(), "no old state");
    kani::cover!(true, "the end is reached");
}

fn load_snapshot<N, T, M>(
    names: &[N],
    mut cur: Vec<Option<T>>,
    reuse_open: bool,
    same: impl Fn(&T, &N) -> bool,
    mut open: impl FnMut(&N) -> Result<T>,
    merge: impl FnOnce(Vec<T>) -> Result<M>,
    mut retire: impl FnMut(T),
) -> Result<M> {
    let new_tables = open_snapshot(names, |name| {
        // This is linear; we assume compaction keeps the number of tables
        // under control so this is not quadratic.
        let reused = if reuse_open {
            cur.iter_mut().find(|t| t.as_ref().is_some_and(|t| same(t, name))).and_then(Option::take)
        } else {
            None
        };
        match reused {
            Some(table) => Ok(table),
            None => open(name),
        }
    })?;
    let merged = merge(new_tables)?;
    for table in cur.into_iter().flatten() {
        retire(table);
    }
    Ok(merged)
}

#[cfg(kani)]
#[kani::proof]
#[kani::unwind(6)]
fn s11_retire() {
    let old: [u8; 2] = kani::any();
    let new: [u8; 2] = kani::any();
    let reuse: bool = kani::any();
    let missing: Option<u8> = kani::any();
    let merge_ok: bool = kani::any();
    kani::assume(old[0] != old[1] && new[0] != new[1]);
    kani::assume(reuse || (!new.contains(&old[0]) && !new.contains(&old[1])));
    let merged = Cell::new(false);
    let mut retired = [false; 2];
    let result = load_snapshot(
        &new,
        vec![Some(old[0]), Some(old[1])],
        reuse,
        |table, name| table == name,
        |name| {
            assert!(new.contains(name) && (!reuse || !old.contains(name)), "open only new listed table");
            if Some(*name) == missing { Err(Error::Io) } else { Ok(*name) }
        },
        |tables| {
            assert!(tables == new, "merge exactly the snapshot");
            merged.set(merge_ok);
            if merge_ok { Ok(tables) } else { Err(Error::Io) }
        },
        |table| {
            assert!(merged.get() && old.contains(&table) && !new.contains(&table), "never unlink listed table");
            let index = usize::from(table != old[0]);
            assert!(!retired[index]);
            retired[index] = true;
        },
    );
    let unavailable = missing.is_some_and(|n| new.contains(&n) && !old.contains(&n));
    assert!(result.is_ok() == (merge_ok && !unavailable));
    for i in 0..2 {
        assert!(retired[i] == (result.is_ok() && !new.contains(&old[i])));
    }
    kani::cover!(true, "the end is reached");
}

#[cfg(kani)]
#[kani::proof]
#[kani::unwind(4)]
fn s11_read() {
    let Ok(names) = parse_names(b"a\nb\n") else { panic!("valid list refused") };
    let result = open_snapshot(&names, |name| {
        assert!(name.len() == 1, "one whole name per open");
        Ok(name[0])
    });
    assert!(result.as_deref() == Ok(b"ab".as_slice()), "open the parsed list exactly");
    kani::cover!(true, "the end is reached");
}

fn open_snapshot<N, T>(names: &[N], mut open: impl FnMut(&N) -> Result<T>) -> Result<Vec<T>> {
    let mut tables = Vec::with_capacity(names.len());
    for name in names {
        tables.push(open(name)?);
    }
    Ok(tables)
}

#[cfg(kani)]
#[kani::proof]
fn s10_list() {
    let fail: u8 = kani::any();
    let mut trace = 0;
    let result = publish_list(
        &mut trace,
        |t| {
            *t = 1;
            if fail == 1 { Err(Error::Io) } else { Ok(()) }
        },
        |t| {
            assert!(*t == 1 && fail != 1, "write before sync");
            *t = 2;
            if fail == 2 { Err(Error::Io) } else { Ok(()) }
        },
        |t| {
            assert!(*t == 2 && fail != 2, "sync before commit");
            *t = 3;
            if fail == 3 { Err(Error::Io) } else { Ok(()) }
        },
    );
    assert!(trace == if fail == 1 || fail == 2 { fail } else { 3 });
    assert!(result.is_ok() == !(1..=3).contains(&fail));
    kani::cover!(true, "the end is reached");
}

#[cfg(kani)]
#[kani::proof]
fn s10_compact() {
    let (ready, empty, committed): (bool, bool, bool) = kani::any();
    let token: u8 = kani::any();
    let trace = Cell::new(0);
    let result = publish_compaction(
        || {
            trace.set(1);
            if ready { Ok((!empty).then_some(token)) } else { Err(Error::Io) }
        },
        |name| {
            assert!(trace.get() == 1 && ready && *name == (!empty).then_some(token), "table before list");
            trace.set(2);
            if committed { Ok(()) } else { Err(Error::Io) }
        },
        |name| {
            assert!(trace.get() == 2 && !committed && !empty && *name == token, "remove unpublished only");
            trace.set(3);
        },
    );
    assert!(result.is_ok() == (ready && committed));
    assert!(
        trace.get()
            == if !ready {
                1
            } else if committed || empty {
                2
            } else {
                3
            }
    );
    kani::cover!(true, "the end is reached");
}

#[cfg(kani)]
#[kani::proof]
#[kani::unwind(6)]
fn s11_snapshot() {
    let names: [u8; 3] = kani::any();
    let len: usize = kani::any_where(|n| *n <= 3);
    let missing: usize = kani::any();
    let mut count = 0;
    let result = open_snapshot(&names[..len], |name| {
        assert!(count < len && *name == names[count], "open in list order");
        count += 1;
        if count - 1 == missing { Err(Error::Io) } else { Ok(*name) }
    });
    match result {
        Err(_) => assert!(missing < len && count == missing + 1),
        Ok(tables) => assert!(missing >= len && count == len && tables == names[..len], "complete snapshot"),
    }
    kani::cover!(true, "the end is reached");
}

fn record_table(pending: &mut Vec<Vec<u8>>, name: Vec<u8>, rename: impl FnOnce(&[u8]) -> Result<()>) -> Result<()> {
    rename(&name)?;
    pending.push(name);
    Ok(())
}

fn commit_tables<T>(
    old: &[T],
    name: impl Fn(&T) -> &[u8],
    pending: &mut Vec<Vec<u8>>,
    publish: impl FnOnce(&[u8]) -> Result<()>,
) -> Result<()> {
    let mut list = join_lines(old.iter().map(name));
    publication::commit(&mut list, pending, publish)
}

#[cfg(kani)]
#[kani::proof]
#[kani::unwind(8)]
fn s10_add() {
    let (rename_ok, list_ok): (bool, bool) = kani::any();
    let mut pending = Vec::new();
    let mut moved = false;
    let mut attempted = false;
    let result = record_table(&mut pending, b"b".to_vec(), |name| {
        assert!(name == b"b", "rename new table only");
        moved = rename_ok;
        if moved { Ok(()) } else { Err(Error::Io) }
    })
    .and_then(|()| {
        commit_tables(
            &[b"a"],
            |n| *n,
            &mut pending,
            |list| {
                assert!(moved && list == b"a\nb\n", "append renamed table only");
                attempted = true;
                if list_ok { Ok(()) } else { Err(Error::Io) }
            },
        )
    });
    assert!(attempted == rename_ok && result.is_ok() == (rename_ok && list_ok));
    if rename_ok && !list_ok {
        assert!(pending.len() == 1 && pending[0] == b"b");
    } else {
        assert!(pending.is_empty(), "no published table left for drop");
    }
    kani::cover!(true, "the end is reached");
}

#[cfg(kani)]
#[kani::proof]
#[kani::unwind(8)]
fn s10_pair() {
    let (rename, publish): (bool, bool) = kani::any();
    let mut pending = Vec::with_capacity(2);
    record_table(&mut pending, b"b".to_vec(), |n| {
        assert!(n == b"b");
        Ok(())
    })
    .unwrap();
    let mut attempted = false;
    let result = record_table(&mut pending, b"c".to_vec(), |n| {
        assert!(n == b"c");
        if rename { Ok(()) } else { Err(Error::Io) }
    })
    .and_then(|()| {
        commit_tables(
            &[b"a"],
            |n| *n,
            &mut pending,
            |bytes| {
                attempted = true;
                assert!(bytes == b"a\nb\nc\n");
                if publish { Ok(()) } else { Err(Error::Io) }
            },
        )
    });
    assert!(attempted == rename && result.is_ok() == (rename && publish));
    if result.is_ok() {
        assert!(pending.is_empty(), "published pair disjoint from cleanup");
    } else {
        assert!(pending.len() == 1 + usize::from(rename) && pending[0] == b"b");
        assert!(!rename || pending[1] == b"c");
    }
    kani::cover!(!rename, "second rename failed");
    kani::cover!(rename && !publish, "list failed");
    kani::cover!(result.is_ok(), "published both");
    kani::cover!(true, "the end is reached");
}

/// The contents of a "tables.list" file.
fn join_lines<'a>(names: impl IntoIterator<Item = &'a [u8]>) -> Vec<u8> {
    let mut buf = Vec::new();
    for name in names {
        buf.extend_from_slice(name);
        buf.push(b'\n');
    }
    buf
}

/// Options related to opening a stack.
#[derive(Clone, Default)]
pub struct StackOptions {
    pub hash_id: Hash,

    /// Callback function to execute whenever the stack is being reloaded. This
    /// can be used e.g. to discard cached information that relies on the old
    /// stack's data. It runs while the stack is mutably borrowed.
    pub on_reload: Option<Rc<dyn Fn()>>,

    /// Do not yield tombstones.
    pub suppress_deletions: bool,
}

/// Policy for expiring reflog entries.
#[derive(Clone, Copy, Debug, Default)]
pub struct LogExpiryConfig {
    /// Drop entries older than this timestamp.
    pub time: u64,

    /// Drop older entries.
    pub min_update_index: u64,
}

/// Statistics on past compactions.
#[derive(Clone, Copy, Debug, Default)]
pub struct CompactionStats {
    /// Total number of bytes written.
    pub bytes: u64,
    /// Total number of entries written, including failures.
    pub entries_written: u64,
    /// How often we tried to compact.
    pub attempts: i32,
    /// Failures happen on concurrent updates.
    pub failures: i32,
}

pub struct Stack {
    pub(super) list_file: Vec<u8>,
    /// Kept open together with the identity of the file; see `reload()`.
    list_fd: Option<(Fd, (u64, u64))>,

    /// Set while an [`Addition`] holds the stack locked. Used by `uptodate()`
    /// to skip reload checks while locked.
    list_locked: Rc<Cell<bool>>,

    reftable_dir: Vec<u8>,

    opts: StackOptions,

    /// Also holds the list of tables, which upstream stores separately.
    pub(super) merged: MergedTable,
    /// Whether the tables have ever been loaded.
    loaded: bool,
    pub(super) stats: CompactionStats,
}

impl Stack {
    /// `reftable_new_stack()`: opens a reftable stack. The tables along with
    /// the table list will be stored in `dir`. Typically, this should be
    /// .git/reftable.
    pub fn new(dir: &[u8], opts: &StackOptions) -> Result<Stack> {
        let mut st = Stack {
            list_file: stack_filename(dir, b"tables.list"),
            list_fd: None,
            list_locked: Rc::default(),
            reftable_dir: dir.to_vec(),
            opts: opts.clone(),
            merged: MergedTable::default(),
            loaded: false,
            stats: CompactionStats::default(),
        };
        st.reload_maybe_reuse(true)?;
        Ok(st)
    }

    pub fn tables(&self) -> &[Rc<Table>] {
        &self.merged.tables
    }

    fn filename(&self, name: &[u8]) -> Vec<u8> {
        stack_filename(&self.reftable_dir, name)
    }

    /// Initializes an iterator over the refs in the merged tables of the stack.
    pub fn init_ref_iterator(&self) -> Result<RecordIterator<'static>> {
        self.merged.init_ref_iterator()
    }

    /// Initializes an iterator over the logs in the merged tables of the stack.
    pub fn init_log_iterator(&self) -> Result<RecordIterator<'static>> {
        self.merged.init_log_iterator()
    }

    /// Returns the merged table for seeking.
    pub fn merged_table(&self) -> &MergedTable {
        &self.merged
    }

    /// Returns the hash of the stack.
    pub fn hash_id(&self) -> Hash {
        self.merged.hash_id()
    }

    /// Returns statistics for compaction up till now.
    pub fn compaction_stats(&self) -> &CompactionStats {
        &self.stats
    }

    fn reload_once(&mut self, names: &[Vec<u8>], reuse_open: bool) -> Result<()> {
        // Dropping these on failure leaves the old stack as it is.
        let cur: Vec<Option<Rc<Table>>> = self.merged.tables.iter().cloned().map(Some).collect();
        let new_merged = load_snapshot(
            names,
            cur,
            reuse_open,
            |t, name| t.name() == name,
            |name| {
                let source = BlockSource::from_file(&self.filename(name))?;
                Ok(Rc::new(Table::new(source, name)?))
            },
            |tables| {
                let mut merged = MergedTable::new(tables, self.opts.hash_id)?;
                merged.suppress_deletions = self.opts.suppress_deletions;
                Ok(merged)
            },
            |table| {
                // Close the old, non-reused tables and proactively try to unlink them.
                // On Windows the compacting process may not have been able to unlink an open table.
                let path = self.filename(table.name());
                drop(table);
                wrapper::unlink(&path);
            },
        )?;

        // Update the stack to point to the new tables.
        self.merged = new_merged;
        self.loaded = true;
        Ok(())
    }

    /// Loads the tables, retrying while they change concurrently. On success
    /// returns the open "tables.list", if it exists.
    fn reload_retrying(&mut self, reuse_open: bool) -> Result<Option<Fd>> {
        let mut delay: i64 = 0;
        retry_snapshot(
            self,
            system::time_ms,
            |stack| stack.loaded,
            |stack| {
                let fd = Fd::open(&stack.list_file);
                let names = match &fd {
                    Some(fd) => parse_names(&fd.read_all()?)?,
                    None if errno() == libc::ENOENT => Vec::new(),
                    None => return Err(Error::Io),
                };
                Ok((fd, names))
            },
            |stack, names| stack.reload_once(names, reuse_open),
            |stack| read_lines(&stack.list_file),
            || {
                delay = delay + (delay * i64::from(system::rand())) / i64::from(u32::MAX) + 1;
                wrapper::sleep_millisec(delay as i32);
            },
        )
    }

    fn reload_maybe_reuse(&mut self, reuse_open: bool) -> Result<()> {
        let ret = self.reload_retrying(reuse_open);

        // Invalidate the stat cache.
        self.list_fd = None;

        // Cache stat information in case it provides a useful signal to us.
        // According to POSIX, "The st_ino and st_dev fields taken together
        // uniquely identify the file within the system."
        //
        // We must keep the file descriptor open. This is to avoid a race
        // condition where two processes access the reftable stack at the same
        // point in time:
        //
        //   1. A reads the reftable stack and caches its stat info.
        //
        //   2. B updates the stack, appending a new table to "tables.list".
        //      This will both use a new inode and result in a different file
        //      size, thus invalidating A's cache in theory.
        //
        //   3. B decides to auto-compact the stack and merges two tables. The
        //      file size now matches what A has cached again. Furthermore, the
        //      filesystem may decide to recycle the inode number of the file we
        //      have replaced in (2) because it is not in use anymore.
        //
        //   4. A reloads the reftable stack. Neither the inode number nor the
        //      file size changed. If the timestamps did not change either then
        //      we think the cached copy of our stack is up-to-date.
        //
        // By keeping the file descriptor open the inode number cannot be
        // recycled, mitigating the race.
        let ret = ret.map(|fd| {
            self.list_fd = fd.and_then(|fd| fd.file_id().map(|id| (fd, id)));
        });

        if let Some(on_reload) = &self.opts.on_reload {
            on_reload();
        }

        ret
    }

    /// Checks whether the given stack is up-to-date with what we have in
    /// memory. If `skip_if_locked` is set, skips stack reloading if the stack is
    /// currently locked. Stack reloading must _not_ be skipped right after
    /// obtaining the lock, to check for concurrent updates which may have
    /// happened.
    fn uptodate(&self, skip_if_locked: bool) -> Result<bool> {
        if skip_if_locked && self.list_locked.get() {
            return Ok(true);
        }

        // When we have cached stat information available then we use it to
        // verify whether the file has been rewritten.
        if let Some((_, id)) = &self.list_fd {
            let Some(st) = wrapper::stat(&self.list_file) else {
                // It's fine for "tables.list" to not exist. In that case, we
                // have to refresh when the loaded stack has any tables.
                if errno() == libc::ENOENT {
                    return Ok(self.tables().is_empty());
                }
                return Err(Error::Io);
            };

            // When "tables.list" refers to the same file we can assume that it
            // didn't change. This is because we always use rename(3P) to update
            // the file and never write to it directly.
            if *id == file_id(&st) {
                return Ok(true);
            }
        }

        let names = read_lines(&self.list_file)?;
        Ok(self.tables().iter().map(|t| t.name()).eq(names.iter().map(|n| &n[..])))
    }

    /// Reloads the stack if necessary. This is very cheap to run if the stack
    /// was up to date.
    pub fn reload(&mut self) -> Result<()> {
        if self.uptodate(true)? { Ok(()) } else { self.reload_maybe_reuse(true) }
    }

    /// Adds a new table to the stack. The `write_table` function must call
    /// `Writer::set_limits`, and add records.
    pub fn add(&mut self, write_table: impl FnOnce(&mut Writer<'_>) -> Result<()>, opts: &WriteOptions) -> Result<()> {
        let mut add = self.new_addition(opts)?;
        add.add(write_table)?;
        add.commit(self)
    }

    /// `reftable_stack_addition_new()`: returns a new transaction to add
    /// reftables to the stack. As a side effect, the ref database is locked,
    /// and the stack reloaded if it was out of date.
    pub fn new_addition(&mut self, opts: &WriteOptions) -> Result<Addition> {
        let list_lock = Flock::acquire(&self.list_file, opts.lock_timeout_ms)?;
        self.list_locked.set(true);
        // From here on, errors release the lock by dropping this.
        let mut add = Addition {
            list_lock,
            list_locked: self.list_locked.clone(),
            reftable_dir: self.reftable_dir.clone(),
            hash_id: self.opts.hash_id,
            opts: opts.clone(),
            new_tables: Vec::new(),
            next_update_index: 0,
        };

        if opts.default_permissions != 0 {
            system::chmod(add.list_lock.path(), opts.default_permissions)?;
        }

        if !self.uptodate(false)? {
            self.reload_maybe_reuse(true)?;
        }

        add.next_update_index = self.next_update_index();
        Ok(add)
    }

    /// Returns the update index at which a next table should be written.
    pub fn next_update_index(&self) -> u64 {
        self.tables().last().map_or(1, |t| t.max_update_index().wrapping_add(1))
    }

    fn write_compact(
        &mut self,
        wr: &mut Writer<'_>,
        first: usize,
        last: usize,
        config: Option<&LogExpiryConfig>,
    ) -> Result<()> {
        let subtabs = self.tables()[first..=last].to_vec();
        self.stats.bytes += subtabs.iter().map(|t| t.size).sum::<u64>();
        wr.set_limits(subtabs[0].min_update_index(), subtabs[last - first].max_update_index())?;

        let mt = MergedTable::new(subtabs, self.opts.hash_id)?;

        let mut it = mt.init_ref_iterator()?;
        it.seek_ref(b"")?;
        let mut rec = RefRecord::default();
        while it.next_ref(&mut rec)? {
            if first == 0 && rec.is_deletion() {
                continue;
            }
            wr.add_ref(&rec)?;
            self.stats.entries_written += 1;
        }

        let mut it = mt.init_log_iterator()?;
        it.seek_log(b"")?;
        let mut log = LogRecord::default();
        while it.next_log(&mut log)? {
            if first == 0 && log.is_deletion() {
                continue;
            }

            if let Some(config) = config {
                if config.min_update_index > 0 && log.update_index < config.min_update_index {
                    continue;
                }
                let time = if let LogValue::Update(u) = &log.value { u.time } else { 0 };
                if config.time > 0 && time < config.time {
                    continue;
                }
            }

            wr.add_log(&log)?;
            self.stats.entries_written += 1;
        }

        Ok(())
    }

    fn compact_locked(
        &mut self,
        first: usize,
        last: usize,
        config: Option<&LogExpiryConfig>,
        opts: &WriteOptions,
    ) -> Result<TmpFile> {
        let tables = self.tables();
        let mut tab_file = new_table_file(
            &self.reftable_dir,
            tables[first].min_update_index(),
            tables[last].max_update_index(),
            opts,
        )?;

        let mut out = FdWriter(tab_file.fd());
        let mut wr = Writer::new(&mut out, self.opts.hash_id, opts)?;
        self.write_compact(&mut wr, first, last, config)?;
        wr.close()?;

        tab_file.close()?;
        Ok(tab_file)
    }

    /// Compacts all tables in the range `[first, last]` into a single new table.
    ///
    /// When the stack or any of the tables in the specified range are already
    /// locked then this function returns `Error::Lock`. This is a benign error
    /// that callers can either ignore, or they may choose to retry compaction
    /// after some amount of time.
    ///
    /// If `best_effort` is set and we cannot lock all tables in the specified
    /// range, we will try to compact the remaining slice.
    fn compact_range(
        &mut self,
        first: usize,
        last: usize,
        expiry: Option<&LogExpiryConfig>,
        opts: &WriteOptions,
        best_effort: bool,
    ) -> Result<()> {
        // Upstream does not check for an empty stack.
        if first > last || (expiry.is_none() && first == last) || last >= self.tables().len() {
            return Ok(());
        }

        self.stats.attempts += 1;

        // On return, the locks are released in this order.
        let mut tables_list_lock = Flock::default();
        let mut table_locks = Vec::new();
        let ret = self.compact_range_1(first, last, expiry, opts, best_effort, &mut tables_list_lock, &mut table_locks);
        let _ = tables_list_lock.release();
        for lock in &mut table_locks {
            let _ = lock.release();
        }

        if ret == Err(Error::Lock) {
            self.stats.failures += 1;
        }
        ret
    }

    fn compact_range_1(
        &mut self,
        mut first: usize,
        last: usize,
        expiry: Option<&LogExpiryConfig>,
        opts: &WriteOptions,
        best_effort: bool,
        tables_list_lock: &mut Flock,
        table_locks: &mut Vec<Flock>,
    ) -> Result<()> {
        // Hold the lock so that we can read "tables.list" and lock all tables
        // which are part of the user-specified range.
        *tables_list_lock = Flock::acquire(&self.list_file, opts.lock_timeout_ms)?;

        // Check whether the stack is up-to-date. We unfortunately cannot handle
        // the situation gracefully in case it's _not_ up-to-date because the
        // range of tables that the user has requested us to compact may have
        // been changed. So instead we abort.
        //
        // We could in theory improve the situation by having the caller not
        // pass in a range, but instead the list of tables to compact. If so, we
        // could check that relevant tables still exist. But for now it's good
        // enough to just abort.
        if !self.uptodate(false)? {
            return Err(Error::Outdated);
        }

        // Lock all tables in the user-provided range. This is the slice of our
        // stack which we'll compact.
        //
        // Note that we lock tables in reverse order from last to first. The
        // intent behind this is to allow a newer process to perform best effort
        // compaction of tables that it has added in the case where an older
        // process is still busy compacting tables which are preexisting from
        // the point of view of the newer process.
        for i in (first..=last).rev() {
            let table_name = self.filename(self.tables()[i].name());
            match Flock::acquire(&table_name, 0) {
                Ok(lock) => table_locks.push(lock),
                // When the table is locked already we may do a best-effort
                // compaction and compact only the tables that we have managed
                // to lock so far. This of course requires that we have been
                // able to lock at least two tables, otherwise there would be
                // nothing to compact. In that case, we return a lock error to
                // our caller.
                Err(Error::Lock) if last - i >= 2 && best_effort => {
                    // Only compact up to the table of the preceding iteration.
                    first = i + 1;
                    break;
                }
                Err(e) => return Err(e),
            }

            // We need to close the lockfiles as we might otherwise easily run
            // into file descriptor exhaustion when we compress a lot of tables.
            if let Some(lock) = table_locks.last_mut() {
                lock.close()?;
            }
        }

        // We have locked all tables in our range and can thus release the
        // "tables.list" lock while compacting the locked tables. This allows
        // concurrent updates to the stack to proceed.
        tables_list_lock.release()?;

        // Compact the now-locked tables into a new table. Note that compacting
        // these tables may end up with an empty new table in case tombstones
        // end up cancelling out all refs in that range.
        let mut new_table = match self.compact_locked(first, last, expiry, opts) {
            Ok(t) => Some(t),
            Err(Error::EmptyTable) => None,
            Err(e) => return Err(e),
        };

        // Now that we have written the new, compacted table we need to re-lock
        // "tables.list". We'll then replace the compacted range of tables with
        // the new table.
        *tables_list_lock = Flock::acquire(&self.list_file, opts.lock_timeout_ms)?;

        if opts.default_permissions != 0 {
            system::chmod(tables_list_lock.path(), opts.default_permissions)?;
        }

        // As we have unlocked the stack while compacting our slice of tables it
        // may have happened that a concurrently running process has updated the
        // stack while we were compacting. In that case, we need to check
        // whether the tables that we have just compacted still exist in the
        // stack in the exact same order as we have compacted them.
        //
        // If they do exist, then it is fine to continue and replace those
        // tables with our compacted version. If they don't, then we need to
        // abort.
        let (names, first_to_replace, last_to_replace) = if !self.uptodate(false)? {
            let fd = Fd::open(&self.list_file).ok_or(Error::Io)?;
            let names = parse_names(&fd.read_all()?)?;
            drop(fd);

            // Search for the offset of the first table that we have compacted
            // in the updated "tables.list" file. Then verify that all the
            // subsequent tables we have compacted still exist in the modified
            // stack in the exact same order as we have compacted them.
            //
            // In theory, neither should ever fail because we have locked the
            // tables we are compacting.
            let compacted = &self.tables()[first..=last];
            let new_offset = names.iter().position(|n| n == compacted[0].name()).ok_or(Error::Outdated)?;
            let found = &names[new_offset..];
            if found.len() < compacted.len() || !compacted.iter().zip(found).all(|(t, n)| t.name() == n) {
                return Err(Error::Outdated);
            }

            // We have found the new range that we want to replace, so let's
            // update the range of tables that we want to replace.
            (names, new_offset, new_offset + (last - first))
        } else {
            (self.tables().iter().map(|t| t.name().to_vec()).collect(), first, last)
        };

        // If the resulting compacted table is not empty, then we need to move it
        // into place now.
        publish_compaction(
            || {
                let mut new_table_name = None;
                if let Some(new_table) = &mut new_table {
                    let tables = self.tables();
                    let mut name = format_name(tables[first].min_update_index(), tables[last].max_update_index());
                    name.extend_from_slice(b".ref");
                    new_table.rename(&self.filename(&name))?;
                    new_table_name = Some(name);
                }
                Ok(new_table_name)
            },
            |new_table_name| {
                // Write the new "tables.list" contents with the compacted table we have
                // just written. In case the compacted table became empty we simply skip
                // writing it.
                let tables_list = join_lines(
                    replacement_names(&names, first_to_replace, last_to_replace, new_table_name).map(|n| &n[..]),
                );

                write_list(tables_list_lock, &tables_list, || {})
            },
            |name| {
                wrapper::unlink(&self.filename(name));
            },
        )?;

        // Reload the stack before deleting the compacted tables. We can only
        // delete the files after we closed them on Windows, so this needs to
        // happen first.
        self.reload_maybe_reuse(first < last)?;

        // Delete the old tables. They may still be in use by concurrent readers,
        // so it is expected that unlinking tables may fail.
        for lock in table_locks {
            wrapper::unlink(lock.target());
        }

        Ok(())
    }

    /// Compacts all reftables into a giant table. Expires reflog entries if
    /// `config` is given.
    pub fn compact_all(&mut self, opts: &WriteOptions, config: Option<&LogExpiryConfig>) -> Result<()> {
        let last = self.tables().len().saturating_sub(1);
        self.compact_range(0, last, config, opts, false)
    }

    fn segments_for_compaction(&self, opts: &WriteOptions) -> Segment {
        let version = if self.opts.hash_id == Hash::Sha1 { 1 } else { 2 };
        let overhead = header_size(version) as u64 - 1;
        let sizes: Vec<u64> = self.tables().iter().map(|t| t.size - overhead).collect();
        suggest_compaction_segment(&sizes, opts.auto_compaction_factor)
    }

    /// Checks if compaction is required.
    ///
    /// When `use_heuristics` is false, checks if all tables can be compacted to
    /// a single table. If true, uses heuristics to determine if the tables need
    /// to be compacted to maintain geometric progression.
    pub fn compaction_required(&self, opts: &WriteOptions, use_heuristics: bool) -> bool {
        if self.tables().len() < 2 {
            return false;
        }
        !use_heuristics || !self.segments_for_compaction(opts).is_empty()
    }

    /// Heuristically compacts an unbalanced table stack.
    pub fn auto_compact(&mut self, opts: &WriteOptions) -> Result<()> {
        if self.tables().len() < 2 {
            return Ok(());
        }
        let seg = self.segments_for_compaction(opts);
        if seg.is_empty() {
            return Ok(());
        }
        self.compact_range(seg.start, seg.end - 1, None, opts, true)
    }

    /// Convenience function to read a single ref. Returns false if not found.
    pub fn read_ref(&self, refname: &[u8], rec: &mut RefRecord) -> Result<bool> {
        let mut it = self.init_ref_iterator()?;
        if !it.seek_ref(refname)? || !it.next_ref(rec)? {
            return Ok(false);
        }
        if rec.refname != refname || rec.is_deletion() {
            *rec = RefRecord::default();
            return Ok(false);
        }
        Ok(true)
    }

    /// Convenience function to read the newest log record of a ref. Returns
    /// false if not found.
    pub fn read_log(&self, refname: &[u8], log: &mut LogRecord) -> Result<bool> {
        let mut it = self.init_log_iterator()?;
        let ret = match it.seek_log(refname) {
            Ok(true) => it.next_log(log),
            ret => ret,
        };
        let found = ret == Ok(true) && log.refname == refname && !log.is_deletion();
        if !found {
            *log = LogRecord::default();
        }
        ret.map(|_| found)
    }

    fn remove_maybe_stale_table(&self, max: u64, name: &[u8]) {
        let path = self.filename(name);
        let Ok(source) = BlockSource::from_file(&path) else { return };
        let Ok(table) = Table::new(source, name) else { return };
        let update_idx = table.max_update_index();
        drop(table);

        if update_idx <= max {
            wrapper::unlink(&path);
        }
    }

    fn clean_locked(&self) -> Result<()> {
        let max = self.merged.max_update_index();
        let dir = crate::dir::read_dir(&self.reftable_dir).ok_or(Error::Io)?;
        for DirEntry { name, .. } in dir {
            if !name.ends_with(b".ref") || self.tables().iter().any(|t| t.name() == name) {
                continue;
            }
            self.remove_maybe_stale_table(max, &name);
        }
        Ok(())
    }

    /// Deletes stale .ref tables.
    pub fn clean(&mut self) -> Result<()> {
        let _add = self.new_addition(&WriteOptions::default())?;
        self.clean_locked()
    }
}

/// `reftable_stack_destroy()`.
impl Drop for Stack {
    fn drop(&mut self) {
        // Remove tables that somebody else has compacted away while we were
        // using them. If the list cannot be read, keep everything.
        let Ok(names) = read_lines(&self.list_file) else { return };
        for table in std::mem::take(&mut self.merged).tables {
            if names.iter().any(|n| n == table.name()) {
                continue;
            }
            let path = self.filename(table.name());
            drop(table);
            wrapper::unlink(&path);
        }
    }
}

fn format_name(min: u64, max: u64) -> Vec<u8> {
    format!("0x{min:012x}-0x{max:012x}-{:08x}", system::rand()).into_bytes()
}

/// Creates the temporary file for a new table.
fn new_table_file(dir: &[u8], min: u64, max: u64, opts: &WriteOptions) -> Result<TmpFile> {
    let mut pattern = stack_filename(dir, &format_name(min, max));
    pattern.extend_from_slice(b".temp.XXXXXX");
    let tab_file = TmpFile::from_pattern(&pattern)?;
    if opts.default_permissions != 0 {
        system::chmod(tab_file.path(), opts.default_permissions)?;
    }
    Ok(tab_file)
}

/// A transaction to add tables at the top of a stack. Dropping it releases all
/// non-committed data and the lock.
pub struct Addition {
    list_lock: Flock,
    /// The flag of the stack that is locked.
    list_locked: Rc<Cell<bool>>,
    reftable_dir: Vec<u8>,
    hash_id: Hash,
    opts: WriteOptions,

    new_tables: Vec<Vec<u8>>,
    next_update_index: u64,
}

impl Addition {
    /// Adds a reftable to the transaction. It is not added if `write_table`
    /// writes no records.
    pub fn add(&mut self, write_table: impl FnOnce(&mut Writer<'_>) -> Result<()>) -> Result<()> {
        let mut tab_file =
            new_table_file(&self.reftable_dir, self.next_update_index, self.next_update_index, &self.opts)?;

        let mut out = FdWriter(tab_file.fd());
        let mut wr = Writer::new(&mut out, self.hash_id, &self.opts)?;
        write_table(&mut wr)?;

        match wr.close() {
            Err(Error::EmptyTable) => return Ok(()),
            ret => ret?,
        }

        tab_file.close()?;

        if wr.min_update_index < self.next_update_index {
            return Err(Error::Api);
        }

        let mut next_name = format_name(wr.min_update_index, wr.max_update_index);
        next_name.extend_from_slice(b".ref");

        // On Windows, this relies on rand() picking a unique destination name.
        // Maybe we should do retry loop as well?
        record_table(&mut self.new_tables, next_name, |name| tab_file.rename(&stack_filename(&self.reftable_dir, name)))
    }

    /// Commits the transaction to the stack it was created from, releasing the
    /// lock.
    pub fn commit(mut self, stack: &mut Stack) -> Result<()> {
        if !Rc::ptr_eq(&self.list_locked, &stack.list_locked) {
            return Err(Error::Api);
        }
        if self.new_tables.is_empty() {
            return Ok(());
        }

        commit_tables(
            stack.tables(),
            |t| t.name(),
            &mut self.new_tables,
            |list| write_list(&mut self.list_lock, list, || self.list_locked.set(false)),
        )?;

        stack.reload_maybe_reuse(true)?;

        if !self.opts.disable_auto_compact {
            // Auto-compact the stack to keep the number of tables in control. It
            // is possible that a concurrent writer is already trying to compact
            // parts of the stack, which would lead to an `Error::Lock` because
            // parts of the stack are locked already. Similarly, the stack may
            // have been rewritten by a concurrent writer, which causes
            // `Error::Outdated`. Both of these errors are benign, so we simply
            // ignore them.
            match stack.auto_compact(&self.opts) {
                Err(Error::Lock | Error::Outdated) => {}
                ret => ret?,
            }
        }

        Ok(())
    }
}

/// `reftable_addition_close()`.
impl Drop for Addition {
    fn drop(&mut self) {
        for name in &self.new_tables {
            wrapper::unlink(&stack_filename(&self.reftable_dir, name));
        }
        if self.list_lock.fd() >= 0 {
            let _ = self.list_lock.release();
            self.list_locked.set(false);
        }
    }
}
