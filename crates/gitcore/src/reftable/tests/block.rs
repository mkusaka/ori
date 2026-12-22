// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

use super::*;
use crate::reftable::Error;
use crate::reftable::basics::*;
use crate::reftable::block::*;
use crate::reftable::blocksource::BlockData;
use crate::reftable::constants::*;

fn write_block(typ: u8, recs: &[Record], block_size: usize, header_off: usize) -> (Vec<u8>, usize) {
    let mut bw = BlockWriter::default();
    bw.init(typ, block_size, header_off, SHA1).unwrap();
    if typ == BLOCK_TYPE_REF {
        let empty = Record::Ref(ref_rec("", 0, RefValue::Deletion));
        assert_eq!(bw.add(&empty), Err(Error::Api));
    }
    for r in recs {
        bw.add(r).unwrap();
    }
    let end = bw.finish().unwrap();
    assert!(end > 0);
    (std::mem::take(&mut bw.block), end)
}

/// `cl_reftable_write_block()`.
fn write_block_exact(typ: u8, recs: &[Record]) -> Vec<u8> {
    let (mut data, end) = write_block(typ, recs, 1024, 0);
    data.truncate(end);
    data
}

fn init_block(data: Vec<u8>, header_off: usize, typ: u8) -> Result<Block, Error> {
    let mut block = Block::default();
    let size = data.len() as u32;
    assert!(block.init(&BlockSource::from_buf(data), 0, header_off, size, SHA1, typ)?);
    Ok(block)
}

/// Writes records, then iterates and seeks through them. `prefixes` tells
/// whether to also seek to the keys without their last byte.
fn read_write(typ: u8, block_size: usize, recs: &[Record], key: impl Fn(&Record) -> Vec<u8>, prefixes: bool) {
    let header_off = 21; // random
    let (data, _) = write_block(typ, recs, block_size, header_off);
    let block = init_block(data, header_off, typ).unwrap();

    let mut it = BlockIter::default();
    it.seek_start(&block);
    let mut rec = Record::new(typ).unwrap();
    let mut i = 0;
    while it.next(&block, &mut rec).unwrap() {
        assert!(recs[i].equal(&rec, SHA1));
        i += 1;
    }
    assert_eq!(i, recs.len());

    for (i, want_rec) in recs.iter().enumerate() {
        let mut want = key(want_rec);
        it.seek_key(&block, &want).unwrap();
        assert!(it.next(&block, &mut rec).unwrap());
        assert!(want_rec.equal(&rec, SHA1));

        if prefixes {
            want.pop();
            it.seek_key(&block, &want).unwrap();
            assert!(it.next(&block, &mut rec).unwrap());
            assert!(recs[10 * (i / 10)].equal(&rec, SHA1));
        }
    }
}

fn record_key(r: &Record) -> Vec<u8> {
    let mut key = Vec::new();
    r.key(&mut key);
    key
}

#[test]
fn ref_block_read_write() {
    let recs: Vec<_> =
        (0..30).map(|i| Record::Ref(ref_rec(&format!("branch{i:02}"), 0, RefValue::Val1(set_hash(i))))).collect();
    read_write(BLOCK_TYPE_REF, 1024, &recs, record_key, true);
}

#[test]
fn log_read_write() {
    let recs: Vec<_> =
        (0..30).map(|i| Record::Log(log_rec(&format!("branch{i:02}"), i, LogUpdate::default()))).collect();
    let key = |r: &Record| {
        let Record::Log(l) = r else { unreachable!() };
        l.refname.clone()
    };
    read_write(BLOCK_TYPE_LOG, 2048, &recs, key, true);
}

#[test]
fn obj_read_write() {
    let recs: Vec<_> = (0..30)
        .map(|i| Record::Obj(ObjRecord { hash_prefix: vec![i, i + 1, i + 2, i + 3, i + 5], offsets: vec![] }))
        .collect();
    read_write(BLOCK_TYPE_OBJ, 1024, &recs, record_key, false);
}

#[test]
fn index_read_write() {
    let recs: Vec<_> = (0..30)
        .map(|i| Record::Index(IndexRecord { offset: i, last_key: format!("branch{i:02}").into_bytes() }))
        .collect();
    read_write(BLOCK_TYPE_INDEX, 1024, &recs, record_key, true);
}

#[test]
fn iterator() {
    let refs: Vec<_> =
        (0..20).map(|i| ref_rec(&format!("refs/heads/branch-{i:02}"), 0, RefValue::Val1(set_hash(i)))).collect();
    let recs: Vec<_> = refs.iter().cloned().map(Record::Ref).collect();
    let block = init_block(write_block_exact(BLOCK_TYPE_REF, &recs), 0, BLOCK_TYPE_REF).unwrap();

    let mut it = block.iterator();
    let mut r = RefRecord::default();
    let mut i = 0;
    while it.next_ref(&mut r).unwrap() {
        assert!(r.equal(&refs[i], SHA1));
        i += 1;
    }
    assert_eq!(i, refs.len());

    assert_eq!(it.seek_ref(b"refs/heads/does-not-exist"), Ok(true));
    assert_eq!(it.next_ref(&mut r), Ok(false));

    assert_eq!(it.seek_ref(b"refs/heads/branch-13"), Ok(true));
    assert_eq!(it.next_ref(&mut r), Ok(true));
    assert!(r.equal(&refs[13], SHA1));
}

fn single_ref_block() -> Vec<u8> {
    write_block_exact(BLOCK_TYPE_REF, &[Record::Ref(ref_rec("refs/heads/main", 0, RefValue::Val1([0; 32])))])
}

#[test]
fn corrupt_log_block_size() {
    let rec = Record::Log(log_rec("refs/heads/main", 1, LogUpdate::default()));
    let mut data = write_block_exact(BLOCK_TYPE_LOG, &[rec]);
    // Claim an inflated size that is smaller than the block header.
    put_be24(&mut data[1..], 1);
    assert_eq!(init_block(data, 0, BLOCK_TYPE_LOG).err(), Some(Error::Format));
}

#[test]
fn corrupt_block_size() {
    let mut data = single_ref_block();
    // Claim a size that is larger than the data we actually have.
    assert_eq!(get_be24(&data[1..]), Ok(47));
    put_be24(&mut data[1..], 48);
    assert_eq!(init_block(data, 0, BLOCK_TYPE_REF).err(), Some(Error::Format));
}

#[test]
fn corrupt_restart_count() {
    let mut data = single_ref_block();
    let len = data.len();
    put_be16(&mut data[len - 2..], 0xffff);
    assert_eq!(init_block(data, 0, BLOCK_TYPE_REF).err(), Some(Error::Format));
}

#[test]
fn corrupt_restart_offset() {
    let mut block = init_block(single_ref_block(), 0, BLOCK_TYPE_REF).unwrap();
    // Point the first restart offset past the end of the records section.
    let mut data = block.block_data.as_slice().to_vec();
    put_be24(&mut data[block.restart_off..], 0xffffff);
    block.block_data = BlockData::Owned(data);
    assert_eq!(BlockIter::default().seek_key(&block, b"refs/heads/main"), Err(Error::Format));
}
