// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

use super::*;
use crate::reftable::constants::*;
use crate::reftable::{Error, MergedTable};

fn val1(b: u8) -> RefValue {
    RefValue::Val1(hash(&[b]))
}

fn from_records<const N: usize>(refs: [&[RefRecord]; N]) -> MergedTable {
    let opts = WriteOptions { block_size: 256, ..Default::default() };
    let tables = refs.map(|r| open_table(&write_to_buf(&mut r.to_vec(), &mut [], Hash::Sha1, &opts)));
    MergedTable::new(tables.to_vec(), Hash::Sha1).unwrap()
}

#[test]
fn single_record() {
    let r1 = [ref_rec("b", 1, RefValue::Val1(hash(&[1, 2, 3, 0])))];
    let r2 = [ref_rec("a", 2, RefValue::Deletion)];
    let r3 = [ref_rec("c", 3, RefValue::Deletion)];
    let mt = from_records([&r1, &r2, &r3]);

    let mut it = mt.init_iter(BLOCK_TYPE_REF).unwrap();
    assert_eq!(it.seek_ref(b"a"), Ok(true));
    let mut r = RefRecord::default();
    assert_eq!(it.next_ref(&mut r), Ok(true));
    assert!(r2[0].equal(&r, SHA1));
}

#[test]
fn refs() {
    let r1 = [ref_rec("a", 1, val1(1)), ref_rec("b", 1, val1(1)), ref_rec("c", 1, val1(1))];
    let r2 = [ref_rec("a", 2, RefValue::Deletion)];
    let r3 = [ref_rec("c", 3, val1(2)), ref_rec("d", 3, val1(1))];
    let want = [&r2[0], &r1[1], &r3[0], &r3[1]];
    let mt = from_records([&r1, &r2, &r3]);

    let mut it = mt.init_iter(BLOCK_TYPE_REF).unwrap();
    assert_eq!(it.seek_ref(b"a"), Ok(true));
    assert_eq!(mt.hash_id(), Hash::Sha1);
    assert_eq!(mt.min_update_index(), 1);
    assert_eq!(mt.max_update_index(), 3);

    let mut r = RefRecord::default();
    for want in want {
        assert_eq!(it.next_ref(&mut r), Ok(true));
        assert!(want.equal(&r, SHA1));
    }
    assert_eq!(it.next_ref(&mut r), Ok(false));
}

#[test]
fn seek_multiple_times() {
    let r1 = [ref_rec("a", 1, val1(1)), ref_rec("c", 1, val1(2))];
    let r2 = [ref_rec("b", 2, val1(3)), ref_rec("d", 2, val1(4))];
    let mut it = from_records([&r1, &r2]).init_iter(BLOCK_TYPE_REF).unwrap();
    let mut r = RefRecord::default();
    for _ in 0..5 {
        assert_eq!(it.seek_ref(b"c"), Ok(true));
        assert_eq!(it.next_ref(&mut r), Ok(true));
        assert!(r.equal(&r1[1], SHA1));
        assert_eq!(it.next_ref(&mut r), Ok(true));
        assert!(r.equal(&r2[1], SHA1));
        assert_eq!(it.next_ref(&mut r), Ok(false));
    }
}

#[test]
fn seek_multiple_times_no_drain() {
    let r1 = [ref_rec("a", 1, val1(1)), ref_rec("c", 1, val1(2))];
    let r2 = [ref_rec("b", 2, val1(3)), ref_rec("d", 2, val1(4))];
    let mut it = from_records([&r1, &r2]).init_iter(BLOCK_TYPE_REF).unwrap();
    let mut r = RefRecord::default();
    for (name, want) in [(b"b", &r2[0]), (b"a", &r1[0])] {
        assert_eq!(it.seek_ref(name), Ok(true));
        assert_eq!(it.next_ref(&mut r), Ok(true));
        assert!(r.equal(want, SHA1));
    }
}

#[test]
fn logs() {
    let update = |old: u8, new: u8, message: &str| LogUpdate {
        old_hash: hash(&[old]),
        new_hash: hash(&[new]),
        name: "jane doe".into(),
        email: "jane@invalid".into(),
        message: Some(message.into()),
        ..Default::default()
    };
    let r1 = [log_rec("a", 2, update(2, 0, "message2")), log_rec("a", 1, update(1, 2, "message1"))];
    let r2 = [log_rec("a", 3, update(0, 3, "message3"))];
    let r3 = [log_deletion("a", 2)];
    let want = [&r2[0], &r3[0], &r1[1]];

    let opts = WriteOptions { block_size: 256, exact_log_message: true, ..Default::default() };
    let tables = [&r1[..], &r2, &r3].map(|l| open_table(&write_to_buf(&mut [], &mut l.to_vec(), Hash::Sha1, &opts)));
    let mt = MergedTable::new(tables.to_vec(), Hash::Sha1).unwrap();

    let mut it = mt.init_iter(BLOCK_TYPE_LOG).unwrap();
    assert_eq!(it.seek_log(b"a"), Ok(true));
    assert_eq!(mt.hash_id(), Hash::Sha1);
    assert_eq!(mt.min_update_index(), 1);
    assert_eq!(mt.max_update_index(), 3);

    let mut l = LogRecord::default();
    for want in want {
        assert_eq!(it.next_log(&mut l), Ok(true));
        assert!(want.equal(&l, SHA1));
    }
    assert_eq!(it.next_log(&mut l), Ok(false));

    let mut it = mt.init_iter(BLOCK_TYPE_LOG).unwrap();
    assert_eq!(it.seek_log_at(b"a", 2), Ok(true));
    assert_eq!(it.next_log(&mut l), Ok(true));
    assert!(l.equal(&r3[0], SHA1));
}

#[test]
fn default_write_opts() {
    let mut buf = Vec::new();
    let mut w = Writer::new(&mut buf, Hash::Sha1, &WriteOptions::default()).unwrap();
    w.set_limits(1, 1).unwrap();
    w.add_ref(&ref_rec("master", 1, RefValue::Deletion)).unwrap();
    w.close().unwrap();
    drop(w);

    let table = open_table(&buf);
    assert_eq!(table.hash_id(), Hash::Sha1);
    assert_eq!(MergedTable::new(vec![table.clone()], Hash::Sha256).err(), Some(Error::Format));
    assert!(MergedTable::new(vec![table], Hash::Sha1).is_ok());
}
