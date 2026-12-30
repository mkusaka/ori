use super::{CountQueue, INLINE_COUNT};
use fori_core::{HashKind, Id, Result, Sha1, Sha256};
use std::collections::{HashSet, VecDeque};

// Include the null ID and distinguish names only in their last byte.
fn id<H: HashKind>(n: u8) -> Id<H> {
    let mut bytes = H::Bytes::default();
    bytes.as_mut()[H::LEN - 1] = n;
    Id::from_bytes(bytes.as_ref()).expect("complete ID")
}

#[test]
fn promotion_preserves_every_pending_suffix() -> Result<()> {
    fn check<H: HashKind>() -> Result<()> {
        for drained in 0..=INLINE_COUNT {
            let mut queue = CountQueue::<H>::default();
            assert_eq!(queue.pop(), None);
            for i in 0..INLINE_COUNT {
                queue.push(id(i as u8))?;
                assert_eq!(queue.len(), i + 1);
            }
            for i in 0..drained {
                assert_eq!(queue.pop(), Some(id(i as u8)));
            }
            // Repeating even a consumed name in a full queue must not promote.
            for i in (0..INLINE_COUNT).rev() {
                queue.push(id(i as u8))?;
            }
            assert!(matches!(queue, CountQueue::Short { .. }));
            assert_eq!(queue.len(), INLINE_COUNT);
            queue.push(id(100))?;
            assert!(matches!(queue, CountQueue::Long { .. }));
            assert_eq!(queue.len(), INLINE_COUNT + 1);
            for i in 0..INLINE_COUNT {
                queue.push(id(i as u8))?;
            }
            queue.push(id(100))?;
            for i in drained..INLINE_COUNT {
                assert_eq!(queue.pop(), Some(id(i as u8)));
            }
            assert_eq!(queue.pop(), Some(id(100)));
            assert_eq!(queue.pop(), None);
            assert_eq!(queue.len(), INLINE_COUNT + 1);
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn linear_count_defers_and_batches_seen_storage() -> Result<()> {
    let mut queue = CountQueue::<Sha256>::default();
    let mut baseline = HashSet::new();
    let mut previous = (0, 0);
    let mut growths = (0, 0);
    for i in 0..129 {
        let name = id(i);
        baseline.insert(name);
        queue.push(name)?;
        assert_eq!(queue.pop(), Some(name));
        let capacity = match &queue {
            CountQueue::Short { .. } => 0,
            CountQueue::Long { seen, .. } => seen.capacity(),
        };
        assert_eq!(capacity == 0, baseline.len() <= INLINE_COUNT);
        if (INLINE_COUNT + 2..=16).contains(&baseline.len()) {
            assert_eq!(capacity, previous.1);
        }
        growths.0 += usize::from(baseline.capacity() != previous.0);
        growths.1 += usize::from(capacity != previous.1);
        previous = (baseline.capacity(), capacity);
    }
    eprintln!("129 distinct names: seen capacity changes {} -> {}", growths.0, growths.1);
    assert_eq!(queue.len(), baseline.len());
    Ok(())
}

#[test]
fn count_queue_matches_a_set_and_fifo_across_exclusions() -> Result<()> {
    fn check<H: HashKind>() -> Result<()> {
        for negative in 0..=8 {
            for width in 1..=8 {
                let mut queue = CountQueue::<H>::default();
                let mut seen = HashSet::new();
                let mut pending = VecDeque::new();
                for roots in [0..negative, 0..width] {
                    let before = queue.len();
                    for i in roots.rev() {
                        queue.push(id(i))?;
                        if seen.insert(i) {
                            pending.push_back(i);
                        }
                    }
                    while let Some(i) = pending.pop_front() {
                        assert_eq!(queue.pop(), Some(id(i)));
                        // Repeated edges, cycles and a shared ancestor.
                        for parent in [i, i / 2, 0, i / 2] {
                            if seen.insert(parent) {
                                pending.push_back(parent);
                            }
                            queue.push(id(parent))?;
                        }
                    }
                    assert_eq!(queue.pop(), None);
                    assert_eq!(queue.len() - before, seen.len() - before);
                }
            }
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}
