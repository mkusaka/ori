// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

//! The priority queue behind merged iterators. Ported from pq.c.

use super::error::Result;
use super::record::Record;
use std::cmp::Ordering;

/// An entry owns its record while queued; it goes back to the subiterator with
/// number `index` afterwards.
pub struct PqEntry {
    pub index: usize,
    pub rec: Box<Record>,
}

#[derive(Default)]
pub struct MergedIterPqueue {
    pub(super) heap: Vec<PqEntry>,
}

pub fn pq_less(a: &PqEntry, b: &PqEntry) -> Result<bool> {
    Ok(match a.rec.compare(&b.rec)? {
        Ordering::Equal => a.index > b.index,
        c => c == Ordering::Less,
    })
}

impl MergedIterPqueue {
    pub fn is_empty(&self) -> bool {
        self.heap.is_empty()
    }

    pub fn top(&self) -> Option<&PqEntry> {
        self.heap.first()
    }

    /// Removes the top entry, if there is one.
    pub fn remove(&mut self) -> Result<Option<PqEntry>> {
        if self.heap.is_empty() {
            return Ok(None);
        }
        let e = self.heap.swap_remove(0);
        let len = self.heap.len();
        let mut i = 0;

        while i < len {
            let mut min = i;
            let j = 2 * i + 1;
            let k = 2 * i + 2;

            if j < len && pq_less(&self.heap[j], &self.heap[i])? {
                min = j;
            }
            if k < len && pq_less(&self.heap[k], &self.heap[min])? {
                min = k;
            }
            if min == i {
                break;
            }
            self.heap.swap(i, min);
            i = min;
        }

        Ok(Some(e))
    }

    pub fn add(&mut self, e: PqEntry) {
        self.heap.push(e);

        let mut i = self.heap.len() - 1;
        while i > 0 {
            let j = (i - 1) / 2;
            if pq_less(&self.heap[j], &self.heap[i]).unwrap_or(true) {
                break;
            }
            self.heap.swap(j, i);
            i = j;
        }
    }
}
