// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

use super::*;
use crate::reftable::constants::BLOCK_TYPE_REF;
use crate::reftable::pq::*;

fn check(pq: &MergedIterPqueue<Record>) {
    for i in 1..pq.heap.len() {
        assert!(pq_less(&pq.heap[(i - 1) / 2], &pq.heap[i]).unwrap());
    }
}

fn entry(name: &str, index: usize) -> PqEntry<Record> {
    PqEntry { index, rec: Box::new(Record::Ref(ref_rec(name, 0, RefValue::Deletion))) }
}

fn name(e: &PqEntry<Record>) -> Vec<u8> {
    assert_eq!(e.rec.typ(), BLOCK_TYPE_REF);
    let Record::Ref(r) = &*e.rec else { unreachable!() };
    r.refname.clone()
}

/// Adds the entries for 1..n in pseudo-random order.
fn fill(n: usize, make: impl Fn(usize) -> PqEntry<Record>) -> MergedIterPqueue<Record> {
    let mut pq = MergedIterPqueue::default();
    let mut i = 1;
    loop {
        pq.add(make(i));
        check(&pq);
        i = i * 7 % n;
        if i == 1 {
            return pq;
        }
    }
}

fn remove(pq: &mut MergedIterPqueue<Record>) -> PqEntry<Record> {
    let top = pq.top().map(|e| (name(e), e.index)).unwrap();
    let e = pq.remove().unwrap().unwrap();
    check(pq);
    assert_eq!((name(&e), e.index), top);
    e
}

#[test]
fn record() {
    let mut pq = fill(53, |i| entry(&format!("{i:02}"), 0));
    let mut last = None;
    let mut count = 0;
    while !pq.is_empty() {
        let cur = Some(name(&remove(&mut pq)));
        assert!(last < cur);
        last = cur;
        count += 1;
    }
    assert!(count > 1);
}

#[test]
fn index() {
    let n = 13;
    let mut pq = fill(n, |i| entry("refs/heads/master", i));
    for i in (1..n).rev() {
        let e = remove(&mut pq);
        assert_eq!(e.index, i);
        assert_eq!(name(&e), b"refs/heads/master");
    }
    assert!(pq.is_empty());
}

#[test]
fn merged_iter_pqueue_top() {
    let n = 13;
    let mut pq = fill(n, |i| entry("refs/heads/master", i));
    for i in (1..n).rev() {
        let top = remove(&mut pq);
        assert!(top.rec.equal(&entry("refs/heads/master", i).rec, SHA1));
        for e in &pq.heap {
            assert!(pq_less(&top, e).unwrap());
            assert!(top.index > e.index);
        }
    }
}
