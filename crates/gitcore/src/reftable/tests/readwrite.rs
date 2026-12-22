// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

use super::*;
use crate::reftable::Error;
use crate::reftable::block::footer_size;
use crate::reftable::error::Result;
use crate::reftable::writer::Output;
use crate::wrapper::git_rand;

const UPDATE_INDEX: u64 = 5;

fn block_size(block_size: u32) -> WriteOptions {
    WriteOptions { block_size, ..Default::default() }
}

fn log_update(message: Option<&str>) -> LogUpdate {
    LogUpdate {
        old_hash: hash(&[1]),
        new_hash: hash(&[2]),
        name: "Han-Wen Nienhuys".into(),
        email: "hanwen@google.com".into(),
        tz_offset: 100,
        time: 0x5e430672,
        message: message.map(Into::into),
    }
}

#[test]
fn buffer() {
    let source = BlockSource::from_buf(b"hello\0".to_vec());
    assert_eq!(source.size(), 6);
    assert_eq!(source.read_data(0, 6).unwrap().as_slice(), b"hello\0");
    assert_eq!(source.read_data(1, 2).unwrap().as_slice(), b"el");
}

fn write_table(n: usize, size: u32, hash_id: Hash) -> (Vec<String>, Vec<u8>) {
    let names: Vec<_> = (0..n).map(|i| format!("refs/heads/branch{i:02}")).collect();
    let mut refs: Vec<_> =
        names.iter().enumerate().map(|(i, n)| ref_rec(n, UPDATE_INDEX, RefValue::Val1(set_hash(i)))).collect();
    let mut logs: Vec<_> = names
        .iter()
        .enumerate()
        .map(|(i, n)| {
            let update = LogUpdate { new_hash: set_hash(i), message: Some("message".into()), ..Default::default() };
            log_rec(n, UPDATE_INDEX, update)
        })
        .collect();
    let buf = write_to_buf(&mut refs, &mut logs, hash_id, &block_size(size));
    (names, buf)
}

#[test]
fn log_buffer_size() {
    // This tests buffer extension for log compression. Must use a random hash,
    // to ensure that the compressed part is larger than the original.
    let mut update = log_update(Some("commit: 9\n"));
    for b in update.old_hash.iter_mut().chain(&mut update.new_hash) {
        *b = git_rand() as u8;
    }
    let mut buf = Vec::new();
    let mut w = Writer::new(&mut buf, Hash::Sha1, &block_size(4096)).unwrap();
    w.set_limits(UPDATE_INDEX, UPDATE_INDEX).unwrap();
    w.add_log(&log_rec("refs/heads/master", UPDATE_INDEX, update)).unwrap();
    w.close().unwrap();
}

#[test]
fn log_overflow() {
    let log = log_rec("refs/heads/master", UPDATE_INDEX, log_update(Some(&"x".repeat(255))));
    let mut buf = Vec::new();
    let mut w = Writer::new(&mut buf, Hash::Sha1, &block_size(256)).unwrap();
    w.set_limits(UPDATE_INDEX, UPDATE_INDEX).unwrap();
    assert_eq!(w.add_log(&log), Err(Error::EntryTooBig));
}

#[test]
fn log_write_limits() {
    let mut buf = Vec::new();
    let mut w = Writer::new(&mut buf, Hash::Sha1, &WriteOptions::default()).unwrap();
    w.set_limits(1, 1).unwrap();
    // Below, in and above the set limits.
    for (index, want) in [(0, Ok(())), (1, Ok(())), (3, Err(Error::Api))] {
        assert_eq!(w.add_log(&log_rec("refs/head/master", index, log_update(None))), want);
    }
}

#[test]
fn log_write_read() {
    let n = 2;
    let names: Vec<_> = (0..n).map(|i| format!("b{i:02}{:0130}", 7)).collect();
    let mut buf = Vec::new();
    let mut w = Writer::new(&mut buf, Hash::Sha1, &block_size(256)).unwrap();
    w.set_limits(0, n).unwrap();
    for (i, name) in names.iter().enumerate() {
        w.add_ref(&ref_rec(name, i as u64, RefValue::Deletion)).unwrap();
    }
    for (i, name) in names.iter().enumerate() {
        let update = LogUpdate { old_hash: set_hash(i), new_hash: set_hash(i + 1), ..Default::default() };
        w.add_log(&log_rec(name, i as u64, update)).unwrap();
    }
    w.close().unwrap();
    assert!(w.stats().log_stats.blocks > 0);
    drop(w);

    let table = open_table(&buf);
    let mut it = table.init_ref_iterator().unwrap();
    assert_eq!(it.seek_ref(names.last().unwrap().as_bytes()), Ok(true));
    let mut r = RefRecord::default();
    assert_eq!(it.next_ref(&mut r), Ok(true));
    assert_eq!(it.next_ref(&mut r), Ok(false));

    let mut it = table.init_log_iterator().unwrap();
    assert_eq!(it.seek_log(b""), Ok(true));
    let mut l = LogRecord::default();
    let mut i = 0;
    while it.next_log(&mut l).unwrap() {
        assert_eq!(l.refname, names[i].as_bytes());
        assert_eq!(l.update_index, i as u64);
        i += 1;
    }
    assert_eq!(i as u64, n);
}

#[test]
fn log_zlib_corruption() {
    let message: String = (0..99).map(|_| char::from((git_rand() % 64) as u8 + b' ')).collect();
    let mut buf = Vec::new();
    let mut w = Writer::new(&mut buf, Hash::Sha1, &block_size(256)).unwrap();
    w.set_limits(1, 1).unwrap();
    let update = LogUpdate {
        new_hash: hash(&[1]),
        old_hash: hash(&[2]),
        name: "My Name".into(),
        email: "myname@invalid".into(),
        message: Some(message.into()),
        ..Default::default()
    };
    w.add_log(&log_rec("refname", 0, update)).unwrap();
    w.close().unwrap();
    assert!(w.stats().log_stats.blocks > 0);
    drop(w);

    // Corrupt the data.
    buf[50] ^= 0x99;
    let mut it = open_table(&buf).init_log_iterator().unwrap();
    assert_eq!(it.seek_log(b"refname"), Err(Error::Zlib));
}

#[test]
fn table_read_write_sequential() {
    let (names, buf) = write_table(50, 256, Hash::Sha1);
    let mut it = open_table(&buf).init_ref_iterator().unwrap();
    assert_eq!(it.seek_ref(b""), Ok(true));
    let mut r = RefRecord::default();
    for name in &names {
        assert_eq!(it.next_ref(&mut r), Ok(true));
        assert_eq!(r.refname, name.as_bytes());
        assert_eq!(r.update_index, UPDATE_INDEX);
    }
    assert_eq!(it.next_ref(&mut r), Ok(false));
}

#[test]
fn table_write_small_table() {
    assert!(write_table(1, 4096, Hash::Sha1).1.len() < 200);
}

#[test]
fn table_read_api() {
    let (names, buf) = write_table(50, 256, Hash::Sha1);
    let mut it = open_table(&buf).init_ref_iterator().unwrap();
    assert_eq!(it.seek_ref(names[0].as_bytes()), Ok(true));
    assert_eq!(it.next_log(&mut LogRecord::default()), Err(Error::Api));
}

fn table_read_write_seek(index: bool, hash_id: Hash) {
    let (names, buf) = write_table(50, 256, hash_id);
    let mut table = Table::new(BlockSource::from_buf(buf), b"file.ref").unwrap();
    assert_eq!(table.hash_id(), hash_id);
    assert!(table.ref_offsets.index_offset > 0);
    if !index {
        table.ref_offsets.index_offset = 0;
    }
    let table = Rc::new(table);

    let mut r = RefRecord::default();
    for (i, name) in names.iter().enumerate().skip(1) {
        let mut it = table.init_ref_iterator().unwrap();
        assert_eq!(it.seek_ref(name.as_bytes()), Ok(true));
        assert_eq!(it.next_ref(&mut r), Ok(true));
        assert_eq!(r.refname, name.as_bytes());
        assert_eq!(r.val1().unwrap()[0], i as u8);
    }

    let mut it = table.init_ref_iterator().unwrap();
    let past_last = format!("{}/", names[49]);
    if it.seek_ref(past_last.as_bytes()).unwrap() {
        assert_eq!(it.next_ref(&mut r), Ok(false));
    }
}

#[test]
fn table_read_write_seek_linear() {
    table_read_write_seek(false, Hash::Sha1);
}

#[test]
fn table_read_write_seek_linear_sha256() {
    table_read_write_seek(false, Hash::Sha256);
}

#[test]
fn table_read_write_seek_index() {
    table_read_write_seek(true, Hash::Sha1);
}

fn table_refs_for(indexed: bool) {
    let want_hash = set_hash(4);
    let mut want_names = Vec::new();
    let mut buf = Vec::new();
    let mut w = Writer::new(&mut buf, Hash::Sha1, &block_size(256)).unwrap();
    for i in 0..50 {
        // Put the variable part in the start.
        let mut name = format!("br{i:02}{}", "x".repeat(50));
        name.truncate(40);
        let (value, target_value) = (set_hash(i / 4), set_hash(3 + i / 4));
        // 80 bytes / entry, so 3 entries per block. Yields 17 blocks.
        w.add_ref(&ref_rec(&name, 0, RefValue::Val2 { value, target_value })).unwrap();
        if value == want_hash || target_value == want_hash {
            want_names.push(name.into_bytes());
        }
    }
    w.close().unwrap();
    drop(w);

    let mut table = Table::new(BlockSource::from_buf(buf), b"file.ref").unwrap();
    assert!(table.obj_offsets.is_present);
    if !indexed {
        table.obj_offsets.is_present = false;
    }
    let mut it = Rc::new(table).refs_for(&want_hash).unwrap();
    let mut names = Vec::new();
    let mut r = RefRecord::default();
    while it.next_ref(&mut r).unwrap() {
        names.push(r.refname.clone());
    }
    assert_eq!(names, want_names);
}

#[test]
fn table_refs_for_no_index() {
    table_refs_for(false);
}

#[test]
fn table_refs_for_obj_index() {
    table_refs_for(true);
}

#[test]
fn write_empty_table() {
    let mut buf = Vec::new();
    let mut w = Writer::new(&mut buf, Hash::Sha1, &WriteOptions::default()).unwrap();
    w.set_limits(1, 1).unwrap();
    assert_eq!(w.close(), Err(Error::EmptyTable));
    drop(w);
    assert_eq!(buf.len(), header_size(1) + footer_size(1));

    let mut it = open_table(&buf).init_ref_iterator().unwrap();
    assert_eq!(it.seek_ref(b""), Ok(true));
    assert_eq!(it.next_ref(&mut RefRecord::default()), Ok(false));
}

#[derive(Default)]
struct FlushCheck {
    buf: Vec<u8>,
    len_at_flush: usize,
}

impl Output for FlushCheck {
    fn write(&mut self, data: &[u8]) -> Result<()> {
        self.buf.extend_from_slice(data);
        Ok(())
    }
    fn flush(&mut self) -> Result<()> {
        self.len_at_flush = self.buf.len();
        Ok(())
    }
}

#[test]
fn write_flush_after_footer() {
    let mut check = FlushCheck::default();
    let mut w = Writer::new(&mut check, Hash::Sha1, &WriteOptions::default()).unwrap();
    w.set_limits(1, 1).unwrap();
    w.add_ref(&ref_rec("refs/heads/main", 1, RefValue::Val1([0; 32]))).unwrap();
    w.close().unwrap();
    drop(w);
    assert!(check.len_at_flush > 0);
    assert_eq!(check.len_at_flush, check.buf.len());
}

fn object_id_len(hash: impl Fn(u8) -> [u8; 32]) -> usize {
    let mut buf = Vec::new();
    let mut w = Writer::new(&mut buf, Hash::Sha1, &block_size(75)).unwrap();
    w.set_limits(1, 1).unwrap();
    for i in 0..=255 {
        w.add_ref(&ref_rec(&format!("ref{i:05}"), 1, RefValue::Val1(hash(i)))).unwrap();
    }
    w.close().unwrap();
    w.stats().object_id_len
}

#[test]
fn write_object_id_min_length() {
    // Write the same hash in many refs. If there is only 1 hash, the
    // disambiguating prefix is length 0.
    assert_eq!(object_id_len(|_| hash(&[42])), 2);
}

#[test]
fn write_object_id_length() {
    let id = |i| {
        let mut h = hash(&[42]);
        h[15] = i;
        h
    };
    assert_eq!(object_id_len(id), 16);
}

#[test]
fn write_empty_key() {
    let mut buf = Vec::new();
    let mut w = Writer::new(&mut buf, Hash::Sha1, &WriteOptions::default()).unwrap();
    w.set_limits(1, 1).unwrap();
    assert_eq!(w.add_ref(&ref_rec("", 1, RefValue::Deletion)), Err(Error::Api));
    assert_eq!(w.close(), Err(Error::EmptyTable));
}

#[test]
fn write_key_order() {
    let mut buf = Vec::new();
    let mut w = Writer::new(&mut buf, Hash::Sha1, &WriteOptions::default()).unwrap();
    w.set_limits(1, 1).unwrap();
    assert_eq!(w.add_ref(&ref_rec("b", 1, symref("target"))), Ok(()));
    assert_eq!(w.add_ref(&ref_rec("a", 1, symref("target"))), Err(Error::Api));
    assert_eq!(w.add_ref(&ref_rec("b", 2, symref("target"))), Err(Error::Api));
    w.close().unwrap();
}

#[test]
fn write_multiple_indices() {
    let mut buf = Vec::new();
    let mut w = Writer::new(&mut buf, Hash::Sha1, &block_size(100)).unwrap();
    w.set_limits(1, 1).unwrap();
    for i in 0..100 {
        w.add_ref(&ref_rec(&format!("refs/heads/{i:04}"), 1, RefValue::Val1(hash(&[i])))).unwrap();
    }
    for i in 0..100 {
        let update = LogUpdate { old_hash: hash(&[i]), new_hash: hash(&[i]), ..Default::default() };
        w.add_log(&log_rec(&format!("refs/heads/{i:04}"), 1, update)).unwrap();
    }
    w.close().unwrap();

    // The written data should be sufficiently large to result in indices for
    // each of the block types.
    let stats = *w.stats();
    assert!(stats.ref_stats.index_offset > 0);
    assert!(stats.obj_stats.index_offset > 0);
    assert!(stats.log_stats.index_offset > 0);
    drop(w);

    // Seeking the log uses the log index now. In case there is any confusion
    // regarding indices we would notice here.
    let mut it = open_table(&buf).init_log_iterator().unwrap();
    assert_eq!(it.seek_log(b""), Ok(true));
}

#[test]
fn write_multi_level_index() {
    let mut buf = Vec::new();
    let mut w = Writer::new(&mut buf, Hash::Sha1, &block_size(100)).unwrap();
    w.set_limits(1, 1).unwrap();
    for i in 0..200 {
        w.add_ref(&ref_rec(&format!("refs/heads/{i:03}"), 1, RefValue::Val1(hash(&[i])))).unwrap();
    }
    w.close().unwrap();
    assert_eq!(w.stats().ref_stats.max_index_level, 2);
    drop(w);

    // Seeking the last ref should work as expected.
    let mut it = open_table(&buf).init_ref_iterator().unwrap();
    assert_eq!(it.seek_ref(b"refs/heads/199"), Ok(true));
}

#[test]
fn corrupt_table_empty() {
    assert_eq!(Table::new(BlockSource::from_buf(vec![]), b"file.log").err(), Some(Error::Format));
}

#[test]
fn corrupt_table() {
    assert_eq!(Table::new(BlockSource::from_buf(vec![0; 1024]), b"file.log").err(), Some(Error::Format));
}
