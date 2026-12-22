// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

//! Ports of upstream's t/unit-tests/u-reftable-*.c, one module per file, with
//! the helpers from lib-reftable.c here.

mod basics;
mod block;
mod corruption;
mod merged;
mod pq;
mod readwrite;
mod record;
mod stack;
mod table;
mod tree;

use super::basics::Hash;
use super::block::header_size;
use super::blocksource::BlockSource;
use super::constants::DEFAULT_BLOCK_SIZE;
use super::record::*;
use super::table::Table;
use super::writer::{Stats, WriteOptions, Writer};
use std::rc::Rc;

pub(super) const SHA1: usize = Hash::Sha1.size();

/// A hash of `n` repeated bytes. Bytes after the hash size do not matter.
fn set_hash(i: usize) -> [u8; 32] {
    let mut h = [0; 32];
    h[..SHA1].fill(i as u8);
    h
}

/// A hash that starts with `prefix`.
fn hash(prefix: &[u8]) -> [u8; 32] {
    let mut h = [0; 32];
    h[..prefix.len()].copy_from_slice(prefix);
    h
}

fn ref_rec(name: &str, update_index: u64, value: RefValue) -> RefRecord {
    RefRecord { refname: name.into(), update_index, value }
}

fn symref(target: &str) -> RefValue {
    RefValue::Symref(target.into())
}

fn log_rec(name: &str, update_index: u64, update: LogUpdate) -> LogRecord {
    LogRecord { refname: name.into(), update_index, value: LogValue::Update(update) }
}

fn log_deletion(name: &str, update_index: u64) -> LogRecord {
    LogRecord { refname: name.into(), update_index, value: LogValue::Deletion }
}

fn open_table(buf: &[u8]) -> Rc<Table> {
    Rc::new(Table::new(BlockSource::from_buf(buf.to_vec()), b"name").unwrap())
}

fn write_to_buf_stats(
    refs: &mut [RefRecord],
    logs: &mut [LogRecord],
    hash_id: Hash,
    opts: &WriteOptions,
) -> (Vec<u8>, Stats) {
    let indices = || refs.iter().map(|r| r.update_index).chain(logs.iter().map(|l| l.update_index));
    let min = indices().min().unwrap_or(0xffffffff);
    let max = indices().max().unwrap_or(0);

    let mut buf = Vec::new();
    let mut w = Writer::new(&mut buf, hash_id, opts).unwrap();
    w.set_limits(min, max).unwrap();
    w.add_refs(refs).unwrap();
    w.add_logs(logs).unwrap();
    w.close().unwrap();
    let stats = *w.stats();

    let block_size = if opts.block_size == 0 { DEFAULT_BLOCK_SIZE } else { opts.block_size } as usize;
    for i in 0..stats.ref_stats.blocks {
        let off = if i == 0 { header_size(if hash_id == Hash::Sha256 { 2 } else { 1 }) } else { i * block_size };
        assert_eq!(buf[off], b'r');
    }
    assert!(refs.is_empty() || stats.ref_stats.blocks > 0);
    assert!(logs.is_empty() || stats.log_stats.blocks > 0);
    (buf, stats)
}

fn write_to_buf(refs: &mut [RefRecord], logs: &mut [LogRecord], hash_id: Hash, opts: &WriteOptions) -> Vec<u8> {
    write_to_buf_stats(refs, logs, hash_id, opts).0
}
