// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

use super::*;
use crate::reftable::Error;
use crate::reftable::basics::*;
use crate::reftable::block::footer_size;
use crate::reftable::constants::*;
use crate::reftable::system::crc32;

fn main_ref() -> RefRecord {
    ref_rec("refs/heads/main", 0, RefValue::Val1(hash(&[42])))
}

fn seek_and_read(times: usize) {
    let table = open_table(&write_to_buf(&mut [main_ref()], &mut [], Hash::Sha1, &WriteOptions::default()));
    let mut it = table.init_ref_iterator().unwrap();
    let mut r = RefRecord::default();
    for _ in 0..times {
        assert_eq!(it.seek_ref(b""), Ok(true));
        assert_eq!(it.next_ref(&mut r), Ok(true));
        assert!(r.equal(&main_ref(), SHA1));
        assert_eq!(it.next_ref(&mut r), Ok(false));
    }
}

#[test]
fn seek_once() {
    seek_and_read(1);
}

#[test]
fn reseek() {
    seek_and_read(5);
}

#[test]
fn block_iterator() {
    let mut refs: Vec<_> =
        (0..500).map(|i| ref_rec(&format!("refs/heads/branch-{i:03}"), 0, RefValue::Val1([0; 32]))).collect();
    let table = open_table(&write_to_buf(&mut refs, &mut [], Hash::Sha1, &WriteOptions::default()));

    let mut it = table.block_iterator();
    for (typ, header_off, restarts, records) in [
        (BLOCK_TYPE_REF, 24, 10, 158),
        (BLOCK_TYPE_REF, 0, 10, 159),
        (BLOCK_TYPE_REF, 0, 10, 159),
        (BLOCK_TYPE_REF, 0, 2, 24),
        (BLOCK_TYPE_INDEX, 0, 1, 4),
        (BLOCK_TYPE_OBJ, 0, 1, 1),
    ] {
        let block = it.next_block().unwrap().unwrap();
        assert_eq!((block.block_type, block.header_off, block.restart_count), (typ, header_off, restarts));
        let mut record_it = block.iterator();
        let mut rec = Record::new(typ).unwrap();
        let mut n = 0;
        while record_it.next(&mut rec).unwrap() {
            n += 1;
        }
        assert_eq!(n, records);
    }
    assert!(it.next_block().unwrap().is_none());
}

#[test]
fn seek_invalid_log_offset() {
    let update = LogUpdate {
        name: "user".into(),
        email: "user@example.com".into(),
        message: Some("message\n".into()),
        ..Default::default()
    };
    let mut logs = [log_rec("refs/heads/main", 1, update)];
    let mut buf = write_to_buf(&mut [main_ref()], &mut logs, Hash::Sha1, &WriteOptions::default());

    // Point the log section offset past the end of the table.
    let fsize = footer_size(1);
    let start = buf.len() - fsize;
    let footer = &mut buf[start..];
    put_be64(&mut footer[header_size(1) + 24..], u64::MAX);
    let crc = crc32(&footer[..fsize - 4]);
    put_be32(&mut footer[fsize - 4..], crc);

    let mut it = open_table(&buf).init_log_iterator().unwrap();
    assert_eq!(it.seek_log(b""), Err(Error::Format));
}

#[test]
fn new_with_truncated_table() {
    let mut buf = write_to_buf(&mut [main_ref()], &mut [], Hash::Sha1, &WriteOptions::default());
    // Large enough to read the header, but too small to also contain the footer.
    buf.truncate(footer_size(1) - 1);
    assert_eq!(Table::new(BlockSource::from_buf(buf), b"name").err(), Some(Error::Format));
}
