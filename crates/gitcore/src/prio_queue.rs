//! Priority queue. Ported from prio-queue.c.
//!
//! Primarily for keeping track of commits in the 'date-order' so that we
//! process them from new to old as they are discovered. Elements that compare
//! equal are returned in insertion order. Without a comparison function the
//! queue acts as a LIFO stack.
//!
//! The heap layout is observable through [`PrioQueue::iter`], so the sifting
//! steps follow the C code exactly instead of using `BinaryHeap`.

use std::cmp::Ordering;

struct Entry<T> {
    ctr: usize,
    /// `None` only for the root while a removal is pending.
    data: Option<T>,
}

type Compare<'a, T> = Box<dyn FnMut(&T, &T) -> Ordering + 'a>;

pub struct PrioQueue<'a, T> {
    compare: Option<Compare<'a, T>>,
    insertion_ctr: usize,
    array: Vec<Entry<T>>,
    /// The root was returned by [`Self::get`] but not removed yet, so that a
    /// following [`Self::put`] can replace it with a single sift.
    get_pending: bool,
}

impl<'a, T> PrioQueue<'a, T> {
    /// A queue returning the element that sorts first according to `compare`.
    pub fn new(compare: impl FnMut(&T, &T) -> Ordering + 'a) -> Self {
        PrioQueue { compare: Some(Box::new(compare)), ..Self::new_lifo() }
    }

    /// A LIFO stack, i.e. a queue with a NULL comparison function.
    pub fn new_lifo() -> Self {
        PrioQueue { compare: None, insertion_ctr: 0, array: Vec::new(), get_pending: false }
    }

    pub fn is_lifo(&self) -> bool {
        self.compare.is_none()
    }

    pub fn len(&self) -> usize {
        self.array.len() - usize::from(self.get_pending)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// `prio_queue_for_each()`: visits the elements in heap order.
    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.array.iter().filter_map(|e| e.data.as_ref())
    }

    fn cmp(&mut self, i: usize, j: usize) -> Ordering {
        let (a, b) = (&self.array[i], &self.array[j]);
        match (&mut self.compare, &a.data, &b.data) {
            (Some(compare), Some(x), Some(y)) => compare(x, y).then(a.ctr.cmp(&b.ctr)),
            _ => BUG!("comparing missing queue elements"),
        }
    }

    /// Reverses the LIFO elements.
    pub fn reverse(&mut self) {
        if self.compare.is_some() {
            BUG!("prio_queue_reverse() on non-LIFO queue");
        }
        self.array.reverse();
    }

    pub fn clear(&mut self) {
        self.array = Vec::new();
        self.insertion_ctr = 0;
        self.get_pending = false;
    }

    /// Pushes down the element at the root.
    fn sift_down_root(&mut self) {
        let mut ix = 0;
        while ix * 2 + 1 < self.array.len() {
            let mut child = ix * 2 + 1; // left
            if child + 1 < self.array.len() && self.cmp(child, child + 1).is_ge() {
                child += 1; // use right child
            }
            if self.cmp(ix, child).is_le() {
                break;
            }
            self.array.swap(child, ix);
            ix = child;
        }
    }

    fn flush_get(&mut self) {
        if self.get_pending {
            self.get_pending = false;
            self.array.swap_remove(0);
            self.sift_down_root();
        }
    }

    pub fn put(&mut self, thing: T) {
        let entry = Entry { ctr: self.insertion_ctr, data: Some(thing) };
        self.insertion_ctr += 1;
        if self.get_pending {
            self.get_pending = false;
            self.array[0] = entry;
            self.sift_down_root();
            return;
        }

        // Append at the end
        self.array.push(entry);
        if self.compare.is_none() {
            return; // LIFO
        }

        // Bubble up the new one
        let mut ix = self.array.len() - 1;
        while ix > 0 {
            let parent = (ix - 1) / 2;
            if self.cmp(parent, ix).is_le() {
                break;
            }
            self.array.swap(parent, ix);
            ix = parent;
        }
    }

    fn drop_if_empty(&mut self) -> bool {
        let empty = self.is_empty();
        if empty {
            self.array.clear();
            self.get_pending = false;
        }
        empty
    }

    /// Extracts the element that compares the smallest, or the most recently
    /// added one for a LIFO stack.
    pub fn get(&mut self) -> Option<T> {
        if self.drop_if_empty() {
            return None;
        }
        if self.compare.is_none() {
            return self.array.pop()?.data; // LIFO
        }
        self.flush_get();
        self.get_pending = true;
        self.array[0].data.take()
    }

    /// Gives access to the element that [`Self::get`] would return.
    pub fn peek(&mut self) -> Option<&T> {
        if self.drop_if_empty() {
            return None;
        }
        if self.compare.is_none() {
            return self.array.last()?.data.as_ref();
        }
        self.flush_get();
        self.array[0].data.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MISSING: i32 = -1;
    const DUMP: i32 = -2;
    const STACK: i32 = -3;
    const GET: i32 = -4;
    const REVERSE: i32 = -5;
    const REPLACE: i32 = -6;

    fn check(input: &[i32], expect: &[i32]) {
        let mut pq = PrioQueue::new(|a: &i32, b: &i32| a.cmp(b));
        let mut result = Vec::new();
        let mut it = input.iter().copied();
        while let Some(op) = it.next() {
            match op {
                GET => {
                    let peek = pq.peek().copied();
                    assert_eq!(peek, pq.get());
                    result.push(peek.unwrap_or(MISSING));
                }
                DUMP => {
                    while let Some(peek) = pq.peek().copied() {
                        assert_eq!(pq.get(), Some(peek));
                        result.push(peek);
                    }
                }
                STACK => pq = PrioQueue::new_lifo(),
                REVERSE => pq.reverse(),
                REPLACE => {
                    result.push(pq.get().unwrap_or(MISSING));
                    pq.put(it.next().unwrap());
                }
                v => pq.put(v),
            }
        }
        assert_eq!(result, expect);
    }

    // Ported from t/unit-tests/u-prio-queue.c.
    #[test]
    fn upstream_cases() {
        check(&[2, 6, 3, 10, 9, 5, 7, 4, 5, 8, 1, DUMP], &[1, 2, 3, 4, 5, 5, 6, 7, 8, 9, 10]);
        check(&[6, 2, 4, GET, 5, 3, GET, GET, 1, DUMP], &[2, 3, 4, 1, 5, 6]);
        check(&[1, 2, GET, GET, GET, 1, 2, GET, GET, GET], &[1, 2, MISSING, 1, 2, MISSING]);
        check(&[REPLACE, 6, 2, 4, REPLACE, 5, 7, GET, REPLACE, 1, DUMP], &[MISSING, 2, 4, 5, 1, 6, 7]);
        check(&[STACK, 8, 1, 5, 4, 6, 2, 3, DUMP], &[3, 2, 6, 4, 5, 1, 8]);
        check(&[STACK, 1, 2, 3, 4, 5, 6, REVERSE, DUMP], &[1, 2, 3, 4, 5, 6]);
        check(&[STACK, 8, 1, 5, REPLACE, 4, 6, 2, 3, DUMP], &[5, 3, 2, 6, 4, 1, 8]);
    }

    #[test]
    fn equal_elements_keep_insertion_order() {
        let mut pq = PrioQueue::new(|a: &(i32, i32), b: &(i32, i32)| a.0.cmp(&b.0));
        for i in 0..20 {
            pq.put((i % 3, i));
        }
        assert_eq!(pq.get(), Some((0, 0)));
        assert_eq!(pq.len(), 19);
        assert_eq!(pq.iter().count(), 19);
        let rest: Vec<_> = std::iter::from_fn(|| pq.get()).collect();
        assert!(rest.is_sorted());
    }
}
