//! `QSORT()` and `QSORT_S()`: sorts with `qsort()` of the C library, and with the
//! merge sort of Git. Ported from compat/posix.h and compat/qsort_s.c.
//!
//! C leaves the order of elements that compare equal to the library: glibc
//! keeps it, macOS does not. Use these functions where C uses `QSORT()` and the
//! comparison does not tell all elements apart, with the elements in the same
//! initial order as in C. `QSORT_S()`, `string_list_sort()` and
//! `STABLE_QSORT()` are merge sorts of Git itself: use `slice::sort_by()` for
//! them, and for `QSORT()` if no two elements compare equal.
//!
//! `slice::sort_by()` may panic if the comparison is no order, such as one that
//! finds a < b < c < a, and its result is then another one than that of C. Use
//! [`merge_sort_by()`] there.

use std::any::Any;
use std::cell::OnceCell;
use std::cmp::Ordering;
use std::ffi::{c_int, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

struct Sort<'a, T, F> {
    items: &'a [T],
    compare: F,
    panic: OnceCell<Box<dyn Any + Send>>,
}

/// What `qsort()` moves: the position of an item. The result of `qsort()`
/// depends on the number of elements and on what the comparison returns, but not
/// on the size of an element.
struct Entry<'a, T, F> {
    index: usize,
    sort: &'a Sort<'a, T, F>,
}

extern "C" fn compare_entries<T, F: Fn(&T, &T) -> Ordering>(a: *const c_void, b: *const c_void) -> c_int {
    // SAFETY: qsort() calls this with pointers to two elements of its array, or to
    // copies of them, and changes neither meanwhile.
    let (a, b) = unsafe { (&*a.cast::<Entry<'_, T, F>>(), &*b.cast::<Entry<'_, T, F>>()) };
    let sort = a.sort;
    if sort.panic.get().is_some() {
        return 0;
    }
    match catch_unwind(AssertUnwindSafe(|| (sort.compare)(&sort.items[a.index], &sort.items[b.index]))) {
        Ok(order) => order as c_int,
        Err(panic) => {
            _ = sort.panic.set(panic);
            0
        }
    }
}

/// The positions that the items had, in their new order.
fn order_by<T, F: Fn(&T, &T) -> Ordering>(items: &[T], compare: F) -> Vec<usize> {
    let sort = Sort { items, compare, panic: OnceCell::new() };
    let mut entries: Vec<_> = (0..items.len()).map(|index| Entry { index, sort: &sort }).collect();
    // SAFETY: the pointer, the number and the size are those of the elements of the
    // vector, which can be moved as bytes. compare_entries() takes pointers to
    // such elements and does not unwind. qsort() of macOS and glibc stays within the
    // array for any results of the comparison.
    unsafe {
        libc::qsort(
            entries.as_mut_ptr().cast(),
            entries.len(),
            size_of::<Entry<'_, T, F>>(),
            Some(compare_entries::<T, F>),
        );
    }
    let order = entries.iter().map(|entry| entry.index).collect();
    if let Some(panic) = sort.panic.into_inner() {
        resume_unwind(panic);
    }
    order
}

/// `QSORT()`. If the comparison panics, the items stay as they are.
pub fn qsort_by<T>(items: &mut [T], compare: impl Fn(&T, &T) -> Ordering) {
    if items.len() < 2 {
        return;
    }
    let order = order_by(items, compare);
    reorder(items, order);
}

/// Moves the item at `order[i]` to `i`, for all of them.
fn reorder<T>(items: &mut [T], mut order: Vec<usize>) {
    for start in 0..order.len() {
        let mut at = start;
        while order[at] != start {
            let from = std::mem::replace(&mut order[at], at);
            items.swap(at, from);
            at = from;
        }
        order[at] = at;
    }
}

/// [`qsort_by()`] with the order of a key.
pub fn qsort_by_key<T, K: Ord>(items: &mut [T], key: impl Fn(&T) -> K) {
    qsort_by(items, |a, b| key(a).cmp(&key(b)));
}

/// `git_qsort_s()` and `git_stable_qsort()`, with the same comparisons in the same
/// sequence: any comparison gives the result of C.
pub fn merge_sort_by<T>(items: &mut [T], compare: impl Fn(&T, &T) -> Ordering) {
    let mut order: Vec<usize> = (0..items.len()).collect();
    let mut tmp = Vec::with_capacity(items.len());
    msort_with_tmp(&mut order, &mut tmp, &|a, b| compare(&items[a], &items[b]));
    reorder(items, order);
}

fn msort_with_tmp(order: &mut [usize], tmp: &mut Vec<usize>, compare: &impl Fn(usize, usize) -> Ordering) {
    if order.len() <= 1 {
        return;
    }
    let (b1, b2) = order.split_at_mut(order.len() / 2);
    msort_with_tmp(b1, tmp, compare);
    msort_with_tmp(b2, tmp, compare);

    tmp.clear();
    let (mut b1, mut b2) = (&*b1, &*b2);
    while let ([first, rest1 @ ..], [second, rest2 @ ..]) = (b1, b2) {
        if compare(*first, *second).is_le() {
            tmp.push(*first);
            b1 = rest1;
        } else {
            tmp.push(*second);
            b2 = rest2;
        }
    }
    // What is left of the second half is in its place.
    tmp.extend_from_slice(b1);
    order[..tmp.len()].copy_from_slice(tmp);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const NUMBERS: [usize; 12] = [0, 1, 2, 7, 8, 9, 41, 100, 1001, 1024, 5000, 20000];

    /// An element of `4 * N` bytes as C would sort it.
    #[derive(Clone, Copy)]
    #[repr(C)]
    struct Item<const N: usize>([u32; N]);

    thread_local! {
        static COMPARE: Cell<fn(u32, u32) -> Ordering> = const { Cell::new(|_, _| Ordering::Equal) };
    }

    extern "C" fn compare_items(a: *const c_void, b: *const c_void) -> c_int {
        // SAFETY: each item starts with a number.
        let (a, b) = unsafe { (*a.cast::<u32>(), *b.cast::<u32>()) };
        COMPARE.get()(a, b) as c_int
    }

    /// The result of `qsort()` for elements of that size.
    fn direct<const N: usize>(numbers: &[u32], compare: fn(u32, u32) -> Ordering) -> Vec<u32> {
        let mut items: Vec<Item<N>> = numbers.iter().map(|&n| Item([n; N])).collect();
        COMPARE.set(compare);
        // SAFETY: the pointer, the number and the size are those of the items.
        unsafe { libc::qsort(items.as_mut_ptr().cast(), items.len(), size_of::<Item<N>>(), Some(compare_items)) };
        assert!(items.iter().all(|item| item.0.iter().all(|&n| n == item.0[0])));
        items.iter().map(|item| item.0[0]).collect()
    }

    fn mix(n: u32) -> u32 {
        let n = (n ^ (n >> 15)).wrapping_mul(0x2c1b_3c6d);
        (n ^ (n >> 12)).wrapping_mul(0x297a_2d39) >> 7
    }

    /// Comparisons with equal elements, and some that are no order at all.
    const COMPARISONS: [fn(u32, u32) -> Ordering; 12] = [
        |_, _| Ordering::Equal,
        |a, b| (a / 2).cmp(&(b / 2)),
        |a, b| (a / 100).cmp(&(b / 100)),
        |a, b| (b / 10).cmp(&(a / 10)),
        |a, b| (a % 3).cmp(&(b % 3)),
        |a, b| (mix(a) % 10).cmp(&(mix(b) % 10)),
        |a, b| (mix(a) % 1000).cmp(&(mix(b) % 1000)),
        |a, b| a.abs_diff(700).cmp(&b.abs_diff(700)),
        |a, b| mix(a).cmp(&mix(b)),
        |_, _| Ordering::Less,
        |_, _| Ordering::Greater,
        |a, b| (mix(a ^ mix(b)) % 3).cmp(&1),
    ];

    #[test]
    fn same_order_as_qsort_for_elements_of_any_size() {
        for len in NUMBERS {
            let numbers: Vec<u32> = (0..len as u32).collect();
            for (i, compare) in COMPARISONS.into_iter().enumerate() {
                if len > 5000 && i >= 9 {
                    continue; // quadratic
                }
                let mut ours = numbers.clone();
                qsort_by(&mut ours, |&a, &b| compare(a, b));
                for (size, theirs) in [
                    (4, direct::<1>(&numbers, compare)),
                    (8, direct::<2>(&numbers, compare)),
                    (12, direct::<3>(&numbers, compare)),
                    (16, direct::<4>(&numbers, compare)),
                    (40, direct::<10>(&numbers, compare)),
                    (100, direct::<25>(&numbers, compare)),
                ] {
                    assert!(ours == theirs, "{len} elements of {size} bytes, comparison {i}");
                }
                ours.sort_unstable();
                assert_eq!(ours, numbers);
            }
        }
    }

    /// Up to 7 elements every library keeps the order, and glibc always does.
    #[test]
    fn equal_elements() {
        for len in NUMBERS {
            let numbers: Vec<usize> = (0..len).collect();
            let mut sorted = numbers.clone();
            qsort_by_key(&mut sorted, |_| 0);
            if len <= 7 || cfg!(target_env = "gnu") {
                assert_eq!(sorted, numbers);
            }
            sorted.sort_unstable();
            assert_eq!(sorted, numbers);
        }
    }

    #[test]
    fn merge_sort() {
        for len in NUMBERS {
            let numbers: Vec<u32> = (0..len as u32).collect();
            for (i, compare) in COMPARISONS.into_iter().enumerate() {
                let mut ours = numbers.clone();
                merge_sort_by(&mut ours, |&a, &b| compare(a, b));
                if i < 9 {
                    let mut stable = numbers.clone();
                    stable.sort_by(|&a, &b| compare(a, b));
                    assert!(ours == stable, "{len} elements, comparison {i}");
                }
                ours.sort_unstable();
                assert_eq!(ours, numbers);
            }
        }
    }

    /// Each number is less than the next one, and 2 is less than 0. The results are
    /// those of git_stable_qsort().
    #[test]
    fn merge_sort_without_an_order() {
        for (mut numbers, sorted, compared) in [
            ([0, 1, 2], [0, 1, 2], vec![(1, 2), (0, 1)]),
            ([2, 1, 0], [2, 0, 1], vec![(1, 0), (2, 0)]),
            ([1, 0, 2], [1, 2, 0], vec![(0, 2), (1, 2)]),
        ] {
            let calls = std::cell::RefCell::new(Vec::new());
            merge_sort_by(&mut numbers, |&a, &b| {
                calls.borrow_mut().push((a, b));
                if (a + 1) % 3 == b { Ordering::Less } else { Ordering::Greater }
            });
            assert_eq!((numbers, calls.into_inner()), (sorted, compared));
        }
    }

    #[test]
    fn a_panic_leaves_the_items() {
        for len in [2, 8, 50, 1001] {
            let numbers: Vec<String> = (0..len).map(|n| n.to_string()).collect();
            let mut sorted = numbers.clone();
            let calls = Cell::new(0);
            let result = catch_unwind(AssertUnwindSafe(|| {
                qsort_by(&mut sorted, |a, b| {
                    calls.set(calls.get() + 1);
                    if calls.get() == len / 2 {
                        resume_unwind(Box::new("reason"));
                    }
                    b.cmp(a)
                });
            }));
            assert_eq!(result.unwrap_err().downcast_ref(), Some(&"reason"));
            assert_eq!((sorted, calls.get()), (numbers, len / 2));
        }
    }

    /// The comparison may sort as well.
    #[test]
    fn nested() {
        let mut items: Vec<Vec<u32>> = (0..100).map(|n| vec![n % 7, 3, 9 - n % 9]).collect();
        let least = |item: &Vec<u32>| {
            let mut item = item.clone();
            qsort_by_key(&mut item, |&n| n);
            item[0]
        };
        qsort_by_key(&mut items, least);
        assert!(items.is_sorted_by_key(least));
    }
}
