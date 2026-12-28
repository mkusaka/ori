// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

use super::*;
use crate::reftable::error::{Error, Result};
use crate::reftable::segment::suggest_compaction_segment;
use crate::reftable::stack::*;
use crate::reftable::system::FSYNCS;
use std::cell::Cell;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> TempDir {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("reftable-stack-test-{}-{n}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        TempDir(path)
    }

    fn open(&self) -> Stack {
        self.open_with(&StackOptions::default()).unwrap()
    }

    fn open_with(&self, opts: &StackOptions) -> Result<Stack> {
        Stack::new(self.0.as_os_str().as_bytes(), opts)
    }

    fn path(&self, name: &[u8]) -> PathBuf {
        self.0.join(std::ffi::OsStr::from_bytes(name))
    }

    /// Creates a lock for the given table of the stack.
    fn lock_table(&self, st: &Stack, i: usize) {
        std::fs::write(self.path(&[st.tables()[i].name(), b".lock"].concat()), "").unwrap();
    }

    /// Skips files with leading dots, which NFS uses for deleted files.
    fn entries(&self) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(&self.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| !n.starts_with('.'))
            .collect();
        names.sort();
        names
    }

    fn mode(&self, name: &[u8]) -> u32 {
        self.path(name).metadata().unwrap().permissions().mode() & 0o777
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn write_ref(r: &RefRecord) -> impl FnOnce(&mut Writer<'_>) -> Result<()> {
    |w| {
        w.set_limits(r.update_index, r.update_index)?;
        w.add_ref(r)
    }
}

fn write_log(l: &LogRecord, update_index: u64) -> impl FnOnce(&mut Writer<'_>) -> Result<()> {
    move |w| {
        w.set_limits(update_index, update_index)?;
        w.add_log(l)
    }
}

fn add_ref(st: &mut Stack, r: &RefRecord, opts: &WriteOptions) -> Result<()> {
    st.add(write_ref(r), opts)
}

fn add_log(st: &mut Stack, l: &LogRecord, opts: &WriteOptions) -> Result<()> {
    let index = st.next_update_index();
    st.add(write_log(l, index), opts)
}

fn defaults() -> WriteOptions {
    WriteOptions::default()
}

fn no_auto_compact() -> WriteOptions {
    WriteOptions { disable_auto_compact: true, ..defaults() }
}

fn write_n_ref_tables(st: &mut Stack, n: usize) {
    for i in 0..n {
        let r = ref_rec(&format!("refs/heads/branch-{i:04}"), st.next_update_index(), RefValue::Val1(set_hash(i)));
        add_ref(st, &r, &no_auto_compact()).unwrap();
    }
}

fn assert_ref(st: &Stack, want: &RefRecord) {
    let mut dest = RefRecord::default();
    assert_eq!(st.read_ref(&want.refname, &mut dest), Ok(true));
    assert!(want.equal(&dest, SHA1));
}

fn head() -> RefRecord {
    ref_rec("HEAD", 1, symref("master"))
}

fn identity(i: usize) -> LogUpdate {
    LogUpdate { new_hash: set_hash(i), email: "identity@invalid".into(), ..Default::default() }
}

#[test]
fn read_file() {
    let dir = TempDir::new();
    let path = dir.path(b"file");
    let read = || read_lines(path.as_os_str().as_bytes());
    assert_eq!(read(), Ok(vec![]));
    std::fs::write(&path, "line1\n\nline2\nline3\n").unwrap();
    assert_eq!(read().unwrap(), [b"line1", b"line2", b"line3"]);
    // Upstream's test lacks the final newline and ignores the result.
    std::fs::write(&path, "line1\n\nline2\nline3").unwrap();
    assert_eq!(read(), Err(Error::Format));
}

// Upstream sets the umask here. That would affect all threads, and chmod()
// ignores it.
#[test]
fn add_one() {
    let dir = TempDir::new();
    let opts = WriteOptions { default_permissions: 0o660, ..defaults() };
    let mut st = dir.open();
    add_ref(&mut st, &head(), &opts).unwrap();
    assert_ref(&st, &head());
    assert_eq!(st.tables().len(), 1);
    assert_eq!(dir.mode(b"tables.list"), 0o660);
    assert_eq!(dir.mode(st.tables()[0].name()), 0o660);
}

#[test]
fn uptodate() {
    // Simulate multi-process access to the same stack by creating two stacks
    // for the same directory.
    let dir = TempDir::new();
    let mut st1 = dir.open();
    let mut st2 = dir.open();
    add_ref(&mut st1, &head(), &defaults()).unwrap();
    add_ref(&mut st2, &ref_rec("branch2", 2, symref("master")), &defaults()).unwrap();
}

#[test]
fn transaction_api() {
    let dir = TempDir::new();
    let mut st = dir.open();
    let mut add = st.new_addition(&defaults()).unwrap();
    add.add(write_ref(&head())).unwrap();
    add.commit(&mut st).unwrap();
    assert_ref(&st, &head());
}

#[test]
fn transaction_with_reload() {
    let dir = TempDir::new();
    let refs = [("a", 1), ("b", 2)].map(|(n, i)| ref_rec(&format!("refs/heads/{n}"), i, RefValue::Val1(hash(b"1"))));
    let mut st1 = dir.open();
    let mut st2 = dir.open();

    let mut add = st1.new_addition(&defaults()).unwrap();
    add.add(write_ref(&refs[0])).unwrap();
    add.commit(&mut st1).unwrap();

    // The second stack is now outdated, but it should automatically reload it
    // with the newer updates.
    let mut add = st2.new_addition(&defaults()).unwrap();
    add.add(write_ref(&refs[1])).unwrap();
    add.commit(&mut st2).unwrap();

    for r in &refs {
        assert_ref(&st2, r);
    }
}

#[test]
fn transaction_api_performs_auto_compaction() {
    let dir = TempDir::new();
    let mut st = dir.open();
    let n = 20;
    for i in 0..=n {
        // Disable auto-compaction for all but the last runs. Like this we can
        // ensure that we indeed honor this setting and have better control over
        // when exactly auto compaction runs.
        let opts = WriteOptions { disable_auto_compact: i != n, ..defaults() };
        let r = ref_rec(&format!("branch{i:04}"), st.next_update_index(), symref("master"));
        let mut add = st.new_addition(&opts).unwrap();
        add.add(write_ref(&r)).unwrap();
        add.commit(&mut st).unwrap();
        assert_eq!(st.tables().len(), if i != n { i + 1 } else { 1 });
    }
}

#[test]
fn auto_compaction_fails_gracefully() {
    let dir = TempDir::new();
    let mut st = dir.open();
    let mut r = ref_rec("refs/heads/master", 1, RefValue::Val1(hash(&[1])));
    add_ref(&mut st, &r, &defaults()).unwrap();
    assert_eq!(st.tables().len(), 1);
    assert_eq!((st.stats.attempts, st.stats.failures), (0, 0));

    // Lock the newly written table such that it cannot be compacted. Adding a
    // new table to the stack should not be impacted by this, even though
    // auto-compaction will now fail.
    dir.lock_table(&st, 0);
    r.update_index = 2;
    add_ref(&mut st, &r, &defaults()).unwrap();
    assert_eq!(st.tables().len(), 2);
    assert_eq!((st.stats.attempts, st.stats.failures), (1, 1));
}

#[test]
fn update_index_check() {
    let dir = TempDir::new();
    let mut st = dir.open();
    assert_eq!(add_ref(&mut st, &ref_rec("name1", 1, symref("master")), &defaults()), Ok(()));
    assert_eq!(add_ref(&mut st, &ref_rec("name2", 1, symref("master")), &defaults()), Err(Error::Api));
}

#[test]
fn lock_failure() {
    let dir = TempDir::new();
    let mut st = dir.open();
    let mut i = -1;
    while i != Error::EmptyTable.code() {
        let e = Error::from_code(i);
        assert_eq!(st.add(|_| Err(e), &defaults()), Err(e));
        i -= 1;
    }
}

#[test]
fn add() {
    let dir = TempDir::new();
    let opts = WriteOptions { exact_log_message: true, default_permissions: 0o660, ..no_auto_compact() };
    let mut st = dir.open();
    let n = 2;
    let refs: Vec<_> =
        (0..n).map(|i| ref_rec(&format!("branch{i:02}"), i as u64 + 1, RefValue::Val1(set_hash(i)))).collect();
    let logs: Vec<_> = (0..n).map(|i| log_rec(&format!("branch{i:02}"), (n + i) as u64 + 1, identity(i))).collect();
    for r in &refs {
        add_ref(&mut st, r, &opts).unwrap();
    }
    for l in &logs {
        add_log(&mut st, l, &opts).unwrap();
    }
    st.compact_all(&opts, None).unwrap();

    for (r, l) in refs.iter().zip(&logs) {
        assert_ref(&st, r);
        let mut dest = LogRecord::default();
        assert_eq!(st.read_log(&l.refname, &mut dest), Ok(true));
        assert!(dest.equal(l, SHA1));
    }
    assert_eq!(dir.mode(b"tables.list"), 0o660);
    assert_eq!(dir.mode(st.tables()[0].name()), 0o660);
}

#[test]
fn iterator() {
    let dir = TempDir::new();
    let mut st = dir.open();
    let refs: Vec<_> =
        (0..10).map(|i| ref_rec(&format!("branch{i:02}"), i as u64 + 1, RefValue::Val1(set_hash(i)))).collect();
    let logs: Vec<_> = (0..10)
        .map(|i| {
            let update = LogUpdate { message: Some("commit\n".into()), ..identity(i) };
            log_rec(&format!("branch{i:02}"), i as u64 + 1, update)
        })
        .collect();
    for r in &refs {
        add_ref(&mut st, r, &defaults()).unwrap();
    }
    for l in &logs {
        add_log(&mut st, l, &defaults()).unwrap();
    }

    let mut it = st.init_ref_iterator().unwrap();
    it.seek_ref(&refs[0].refname).unwrap();
    let mut r = RefRecord::default();
    for want in &refs {
        assert_eq!(it.next_ref(&mut r), Ok(true));
        assert!(r.equal(want, SHA1));
    }
    assert_eq!(it.next_ref(&mut r), Ok(false));

    let mut it = st.init_log_iterator().unwrap();
    it.seek_log(&logs[0].refname).unwrap();
    let mut l = LogRecord::default();
    for want in &logs {
        assert_eq!(it.next_log(&mut l), Ok(true));
        assert!(l.equal(want, SHA1));
    }
    assert_eq!(it.next_log(&mut l), Ok(false));
}

#[test]
fn log_normalize() {
    let dir = TempDir::new();
    let mut st = dir.open();
    let log = |message: &str| {
        let update = LogUpdate {
            new_hash: hash(&[1]),
            old_hash: hash(&[2]),
            message: Some(message.into()),
            ..Default::default()
        };
        log_rec("branch", 1, update)
    };
    assert_eq!(add_log(&mut st, &log("one\ntwo"), &defaults()), Err(Error::Api));
    let mut dest = LogRecord::default();
    for (message, want) in [("one", "one\n"), ("two\n", "two\n")] {
        add_log(&mut st, &log(message), &defaults()).unwrap();
        assert_eq!(st.read_log(b"branch", &mut dest), Ok(true));
        assert_eq!(dest.update().unwrap().message.as_deref(), Some(want.as_bytes()));
    }
}

#[test]
fn tombstone() {
    let dir = TempDir::new();
    let mut st = dir.open();
    for (i, value) in [RefValue::Val1(set_hash(0)), RefValue::Deletion].into_iter().enumerate() {
        add_ref(&mut st, &ref_rec("branch", i as u64 + 1, value), &defaults()).unwrap();
    }
    // The update_index is part of the key so should be constant. The value
    // itself should be less than the writer's upper limit.
    for l in [log_rec("branch", 1, identity(0)), log_deletion("branch", 1)] {
        add_log(&mut st, &l, &defaults()).unwrap();
    }

    for _ in 0..2 {
        assert_eq!(st.read_ref(b"branch", &mut RefRecord::default()), Ok(false));
        assert_eq!(st.read_log(b"branch", &mut LogRecord::default()), Ok(false));
        st.compact_all(&defaults(), None).unwrap();
    }
}

#[test]
fn hash_id() {
    let dir = TempDir::new();
    let mut st = dir.open();
    let r = ref_rec("master", 1, symref("target"));
    add_ref(&mut st, &r, &defaults()).unwrap();

    // Can't read it with the wrong hash ID.
    let opts32 = StackOptions { hash_id: Hash::Sha256, ..Default::default() };
    assert_eq!(dir.open_with(&opts32).err(), Some(Error::Format));

    // Check that we can read it back with default opts too.
    assert_ref(&dir.open(), &r);
}

#[test]
fn suggest_compaction_segment_basic() {
    let min = suggest_compaction_segment(&[512, 64, 17, 16, 9, 9, 9, 16, 2, 16], 2);
    assert_eq!((min.start, min.end), (1, 10));
}

#[test]
fn suggest_compaction_segment_nothing() {
    assert!(suggest_compaction_segment(&[64, 32, 16, 8, 4, 2], 2).is_empty());
}

#[test]
fn reflog_expire() {
    let dir = TempDir::new();
    let mut st = dir.open();
    let name = |i: usize| format!("branch{i:02}");
    for i in 1..20 {
        let l = log_rec(&name(i), i as u64, LogUpdate { time: i as u64, ..identity(i) });
        add_log(&mut st, &l, &defaults()).unwrap();
    }
    st.compact_all(&defaults(), None).unwrap();

    let mut expiry = LogExpiryConfig { time: 10, min_update_index: 0 };
    let mut l = LogRecord::default();
    for (gone, kept) in [(9, 11), (14, 16)] {
        st.compact_all(&defaults(), Some(&expiry)).unwrap();
        assert_eq!(st.read_log(name(gone).as_bytes(), &mut l), Ok(false));
        assert_eq!(st.read_log(name(kept).as_bytes(), &mut l), Ok(true));
        expiry.min_update_index = 15;
    }
}

#[test]
fn empty_add() {
    let dir = TempDir::new();
    let mut st = dir.open();
    st.add(|w| w.set_limits(1, 1), &defaults()).unwrap();
    let _st2 = dir.open();
    assert!(dir.entries().is_empty());
}

#[test]
fn auto_compaction() {
    let dir = TempDir::new();
    let mut st = dir.open();
    let n = 100_usize;
    for i in 0..n {
        let r = ref_rec(&format!("branch{i:04}"), st.next_update_index(), symref("master"));
        add_ref(&mut st, &r, &no_auto_compact()).unwrap();
        st.auto_compact(&no_auto_compact()).unwrap();
        assert!(i < 2 || st.tables().len() < 2 * i.ilog2() as usize);
    }
    assert!(st.compaction_stats().entries_written < u64::from(n as u32 * n.ilog2()));
}

#[test]
fn auto_compaction_factor() {
    let dir = TempDir::new();
    let opts = WriteOptions { auto_compaction_factor: 5, ..defaults() };
    let mut st = dir.open();
    for i in 0..100_usize {
        let r = ref_rec(&format!("branch{i:04}"), st.next_update_index(), RefValue::Val1([0; 32]));
        add_ref(&mut st, &r, &opts).unwrap();
        assert!(i < 5 || st.tables().len() < 5 * i.ilog(5) as usize);
    }
}

#[test]
fn auto_compaction_with_locked_tables() {
    let dir = TempDir::new();
    let mut st = dir.open();
    write_n_ref_tables(&mut st, 5);
    assert_eq!(st.tables().len(), 5);

    // Given that all tables we have written should be roughly the same size, we
    // expect that auto-compaction will want to compact all of the tables.
    // Locking any of the tables will keep it from doing so.
    dir.lock_table(&st, 2);

    // When parts of the stack are locked, then auto-compaction does a best
    // effort compaction of those tables which aren't locked. So while this
    // would in theory compact all tables, due to the preexisting lock we only
    // compact the newest two tables.
    st.auto_compact(&no_auto_compact()).unwrap();
    assert_eq!(st.stats.failures, 0);
    assert_eq!(st.tables().len(), 4);
}

#[test]
fn add_performs_auto_compaction() {
    let dir = TempDir::new();
    let mut st = dir.open();
    let n = 20;
    for i in 0..=n {
        let opts = WriteOptions { disable_auto_compact: i != n, ..defaults() };
        let r = ref_rec(&format!("branch-{i:04}"), st.next_update_index(), symref("master"));
        add_ref(&mut st, &r, &opts).unwrap();

        // The stack length should grow continuously for all runs where auto
        // compaction is disabled. When enabled, we should merge all tables in
        // the stack.
        let required = st.compaction_required(&defaults(), true);
        if i != n {
            assert_eq!(st.tables().len(), i + 1);
            assert_eq!(required, i >= 1);
        } else {
            assert_eq!(st.tables().len(), 1);
            assert!(!required);
        }
    }
}

#[test]
fn compaction_with_locked_tables() {
    let dir = TempDir::new();
    let mut st = dir.open();
    write_n_ref_tables(&mut st, 3);
    assert_eq!(st.tables().len(), 3);

    // Compaction is expected to fail given that we were not able to compact all
    // tables.
    dir.lock_table(&st, 1);
    assert_eq!(st.compact_all(&no_auto_compact(), None), Err(Error::Lock));
    assert_eq!(st.stats.failures, 1);
    assert_eq!(st.tables().len(), 3);
}

#[test]
fn compaction_concurrent() {
    let dir = TempDir::new();
    let mut st1 = dir.open();
    write_n_ref_tables(&mut st1, 3);
    let st2 = dir.open();
    st1.compact_all(&defaults(), None).unwrap();
    drop(st1);
    drop(st2);
    assert_eq!(dir.entries().len(), 2);
}

/// Breaks the abstraction boundary to simulate an unclean shutdown.
fn unclean_stack_close(st: &mut Stack) {
    st.merged.tables.clear();
}

#[test]
fn compaction_concurrent_clean() {
    let dir = TempDir::new();
    let mut st1 = dir.open();
    write_n_ref_tables(&mut st1, 3);
    let mut st2 = dir.open();
    st1.compact_all(&defaults(), None).unwrap();
    unclean_stack_close(&mut st1);
    unclean_stack_close(&mut st2);

    dir.open().clean().unwrap();
    assert_eq!(dir.entries().len(), 2);
}

/// Checks that the iterator yields what `write_n_ref_tables(2)` wrote.
fn assert_two_refs(it: &mut crate::reftable::RecordIterator<'_>) {
    let mut r = RefRecord::default();
    for want in [b"refs/heads/branch-0000", b"refs/heads/branch-0001"] {
        assert_eq!(it.next_ref(&mut r), Ok(true));
        assert_eq!(r.refname, want);
    }
    assert_eq!(it.next_ref(&mut r), Ok(false));
}

#[test]
fn read_across_reload() {
    let dir = TempDir::new();
    let mut st1 = dir.open();
    write_n_ref_tables(&mut st1, 2);
    let mut it = st1.init_ref_iterator().unwrap();
    assert_eq!(it.seek_ref(b""), Ok(true));

    // Set up a second stack for the same directory and compact it.
    let mut st2 = dir.open();
    assert_eq!(st2.tables().len(), 2);
    st2.compact_all(&defaults(), None).unwrap();
    assert_eq!(st2.tables().len(), 1);

    // Verify that we can continue to use the old iterator even after we have
    // reloaded its stack.
    st1.reload().unwrap();
    assert_eq!(st1.tables().len(), 1);
    assert_two_refs(&mut it);
}

#[test]
fn reload_with_missing_table() {
    let dir = TempDir::new();
    let mut st = dir.open();
    write_n_ref_tables(&mut st, 2);
    let mut it = st.init_ref_iterator().unwrap();
    assert_eq!(it.seek_ref(b""), Ok(true));

    // Update the tables.list file with some garbage data, while reusing our old
    // tables. This should trigger a partial reload of the stack, where we try
    // to reuse our old tables.
    let list = dir.path(b"tables.list");
    let content = std::fs::read_to_string(&list).unwrap() + "garbage\n";
    std::fs::write(dir.path(b"tables.list.lock"), content).unwrap();
    std::fs::rename(dir.path(b"tables.list.lock"), list).unwrap();

    assert_eq!(st.reload(), Err(Error::NotExist));
    assert_eq!(st.tables().len(), 2);

    // Even though the reload has failed, we should be able to continue using
    // the iterator.
    assert_two_refs(&mut it);
}

#[test]
fn invalid_limit_updates() {
    let dir = TempDir::new();
    let mut st = dir.open();
    let opts = WriteOptions { default_permissions: 0o660, ..defaults() };
    let mut add = st.new_addition(&opts).unwrap();
    // The limits must be set at the start.
    let ret = add.add(|w| {
        w.set_limits(1, 1)?;
        w.add_ref(&head()).unwrap();
        w.set_limits(1, 1)
    });
    assert_eq!(ret, Err(Error::Api));
}

#[test]
fn two_additions() {
    let dir = TempDir::new();
    let mut st = dir.open();
    let mut add1 = st.new_addition(&defaults()).unwrap();
    assert_eq!(st.new_addition(&defaults()).err(), Some(Error::Lock));
    add1.add(write_ref(&head())).unwrap();
    add1.commit(&mut st).unwrap();
}

// The following tests are not from upstream.

#[test]
fn dropped_addition_leaves_nothing_behind() {
    let dir = TempDir::new();
    let mut st = dir.open();
    let mut add = st.new_addition(&defaults()).unwrap();
    add.add(write_ref(&head())).unwrap();
    assert_eq!(dir.entries().len(), 2);
    assert!(dir.entries().contains(&"tables.list.lock".to_string()));
    drop(add);
    assert!(dir.entries().is_empty());
    // The lock has been released.
    add_ref(&mut st, &head(), &defaults()).unwrap();
}

#[test]
fn table_names() {
    let dir = TempDir::new();
    let mut st = dir.open();
    write_n_ref_tables(&mut st, 2);
    st.compact_all(&defaults(), None).unwrap();
    let name = st.tables()[0].name().to_vec();
    assert!(name.starts_with(b"0x000000000001-0x000000000002-"));
    assert!(name.ends_with(b".ref"));
    assert_eq!(name.len(), 42);
    assert_eq!(std::fs::read(dir.path(b"tables.list")).unwrap(), [&name[..], b"\n"].concat());
}

#[test]
fn syncs_table_and_list() {
    let dir = TempDir::new();
    let mut st = dir.open();
    let count = |f: &mut dyn FnMut()| {
        let before = FSYNCS.get();
        f();
        FSYNCS.get() - before
    };
    assert_eq!(count(&mut || write_n_ref_tables(&mut st, 2)), 4);
    assert_eq!(count(&mut || st.compact_all(&defaults(), None).unwrap()), 2);
}

#[test]
fn compacting_everything_away_empties_the_list() {
    let dir = TempDir::new();
    let mut st = dir.open();
    add_ref(&mut st, &head(), &no_auto_compact()).unwrap();
    add_ref(&mut st, &ref_rec("HEAD", 2, RefValue::Deletion), &no_auto_compact()).unwrap();
    st.compact_all(&defaults(), None).unwrap();
    assert!(st.tables().is_empty());
    assert_eq!(dir.entries(), ["tables.list"]);
    assert_eq!(std::fs::read(dir.path(b"tables.list")).unwrap(), b"");
}

#[test]
fn stale_range_is_not_compacted() {
    let dir = TempDir::new();
    let mut st1 = dir.open();
    write_n_ref_tables(&mut st1, 2);
    let mut st2 = dir.open();
    write_n_ref_tables(&mut st1, 1);
    assert_eq!(st2.compact_all(&defaults(), None), Err(Error::Outdated));
}

#[test]
fn reload_callback() {
    let dir = TempDir::new();
    let calls = Rc::new(Cell::new(0));
    let counter = calls.clone();
    let opts = StackOptions { on_reload: Some(Rc::new(move || counter.set(counter.get() + 1))), ..Default::default() };
    let mut st = dir.open_with(&opts).unwrap();
    assert_eq!(calls.get(), 1);
    st.reload().unwrap();
    assert_eq!(calls.get(), 1);
    add_ref(&mut st, &head(), &defaults()).unwrap();
    assert_eq!(calls.get(), 2);
}

#[test]
fn fsck_reports_bad_table_names() {
    use crate::reftable::fsck::{FsckError, fsck_check};

    let dir = TempDir::new();
    write_n_ref_tables(&mut dir.open(), 1);
    let check = || {
        let mut reports = Vec::new();
        let ret = fsck_check(
            &dir.open(),
            &mut |info| {
                assert!(matches!(info.error, FsckError::TableName));
                reports.push(info.path.to_vec());
                -1
            },
            &mut |_| {},
        );
        (ret, reports)
    };
    assert_eq!(check(), (0, vec![]));

    let old = dir.open().tables()[0].name().to_vec();
    std::fs::rename(dir.path(&old), dir.path(b"bad.ref")).unwrap();
    std::fs::write(dir.path(b"tables.list"), "bad.ref\n").unwrap();
    let (ret, reports) = check();
    assert!(ret < 0);
    assert_eq!(reports, [b"bad.ref"]);
}

/// Writers with auto-compaction and readers race on one directory. No update
/// may be lost, and no stale file may remain.
#[test]
fn concurrent_writers_and_readers() {
    const WRITERS: usize = 4;
    const UPDATES: usize = 40;
    let dir = TempDir::new();
    let done = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for t in 0..WRITERS {
            let (dir, done) = (&dir, &done);
            s.spawn(move || {
                let mut st = dir.open();
                let opts = WriteOptions { lock_timeout_ms: 60_000, ..defaults() };
                for i in 0..UPDATES {
                    let mut add = st.new_addition(&opts).unwrap();
                    let r = ref_rec(&format!("w{t}/{i:03}"), st.next_update_index(), RefValue::Val1(set_hash(i)));
                    add.add(write_ref(&r)).unwrap();
                    add.commit(&mut st).unwrap();
                }
                done.fetch_add(1, Ordering::SeqCst);
            });
        }
        for _ in 0..2 {
            s.spawn(|| {
                let mut st = dir.open();
                let mut seen = 0;
                while done.load(Ordering::SeqCst) < WRITERS {
                    st.reload().unwrap();
                    let mut it = st.init_ref_iterator().unwrap();
                    it.seek_ref(b"").unwrap();
                    let mut r = RefRecord::default();
                    let mut n = 0;
                    while it.next_ref(&mut r).unwrap() {
                        n += 1;
                    }
                    assert!(n >= seen);
                    seen = n;
                }
            });
        }
    });

    let st = dir.open();
    for t in 0..WRITERS {
        for i in 0..UPDATES {
            let mut r = RefRecord::default();
            assert_eq!(st.read_ref(format!("w{t}/{i:03}").as_bytes(), &mut r), Ok(true));
        }
    }
    assert_eq!(dir.entries().len(), st.tables().len() + 1);
}
