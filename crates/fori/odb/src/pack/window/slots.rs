use super::*;
use fori_core::{Sha1, Sha256};

#[test]
fn only_touched_slots_own_window_storage() -> fori_core::Result<()> {
    fn check<H: HashKind>() -> fori_core::Result<()> {
        for first in [0, 1, PINNED - 1, PINNED] {
            let mut windows = Windows::<H>::default();
            assert_eq!(windows.active.capacity(), 0);
            assert!(windows.slot(usize::MAX).is_err());
            assert!(windows.slot(PINNED + 1).is_err());
            assert_eq!(windows.active.capacity(), 0);
            windows.slot(first)?.bytes.extend_from_slice(&[1]);
            assert_eq!(&*windows.slot(first)?.bytes, &[1]);
            assert_eq!(windows.active.capacity(), 1);
            let mut old = Vec::<Window<H>>::new();
            old.resize_with(first + 1, Default::default);
            let before = size_of_val(&old) + old.capacity() * size_of::<Window<H>>();
            let after = size_of_val(&windows) + windows.active.capacity() * size_of::<Window<H>>();
            eprintln!("{} first slot {first}: {before} -> {after} bytes", H::FORMAT.name());
            assert!(after < before);
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn out_of_order_hits_keep_both_spans_through_growth() -> fori_core::Result<()> {
    fn check<H: HashKind>() -> fori_core::Result<()> {
        for step in [1, 7, 32, 64] {
            let mut windows = Windows::<H>::default();
            for n in 0..=PINNED {
                let slot = (PINNED + step * n) % (PINNED + 1);
                let window = windows.slot(slot)?;
                assert!(window.pack.is_none());
                assert!(window.bytes.is_empty());
                assert!(window.previous.is_none());
                window.pack = Some(Id::null());
                window.start = 12 + n as u64;
                window.bytes.extend_from_slice(&[slot as u8]);
                window.previous = Some((200 + n as u64, vec![n as u8].into()));
                assert_eq!(windows.len(), n + 1);
                for i in (0..=n).rev() {
                    let key = (PINNED + step * i) % (PINNED + 1);
                    let retained = windows.slot(key)?;
                    assert_eq!(retained.start, 12 + i as u64);
                    assert_eq!(&*retained.bytes, &[key as u8]);
                    assert_eq!(
                        retained.previous.as_ref().map(|(at, b)| (*at, &**b)),
                        Some((200 + i as u64, &[i as u8][..]))
                    );
                }
            }
            assert_eq!(windows.active.capacity(), PINNED + 1);
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}
