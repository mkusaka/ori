//! Reuse storage, not observations, across successive index publications.
use std::cell::RefCell;

#[derive(Default)]
struct Pool {
    bytes: [Vec<u8>; 2],
    rows: Vec<super::layout::Span>,
}

thread_local! {
    static POOL: RefCell<Option<Pool>> = const { RefCell::new(None) };
}

/// Keep a bounded amount of scratch for a command that reads and writes many indexes.
pub fn reuse<T>(run: impl FnOnce() -> T) -> T {
    let outer = POOL.with(|pool| {
        let mut pool = pool.borrow_mut();
        if pool.is_some() {
            false
        } else {
            *pool = Some(Pool::default());
            true
        }
    });
    struct Scope(bool);
    impl Drop for Scope {
        fn drop(&mut self) {
            if self.0 {
                POOL.with(|pool| *pool.borrow_mut() = None);
            }
        }
    }
    let _scope = Scope(outer);
    run()
}

pub fn take_bytes() -> Vec<u8> {
    POOL.with(|pool| {
        pool.borrow_mut().as_mut().map_or_else(Vec::new, |pool| {
            let [a, b] = &mut pool.bytes;
            std::mem::take(if a.capacity() >= b.capacity() { a } else { b })
        })
    })
}

pub fn give_bytes(mut bytes: Vec<u8>) {
    if !(256 * 1024..=16 * 1024 * 1024).contains(&bytes.capacity()) {
        return;
    }
    bytes.clear();
    let _ = POOL.try_with(|pool| {
        if let Some(pool) = pool.borrow_mut().as_mut() {
            let [a, b] = &mut pool.bytes;
            let slot = if a.capacity() <= b.capacity() { a } else { b };
            if bytes.capacity() > slot.capacity() {
                *slot = bytes;
            }
        }
    });
}

pub(super) fn take_rows() -> Vec<super::layout::Span> {
    POOL.with(|pool| pool.borrow_mut().as_mut().map_or_else(Vec::new, |pool| std::mem::take(&mut pool.rows)))
}

pub(super) fn give_rows(mut rows: Vec<super::layout::Span>) {
    if !(4096..=500_000).contains(&rows.capacity()) {
        return;
    }
    rows.clear();
    let _ = POOL.try_with(|pool| {
        if let Some(pool) = pool.borrow_mut().as_mut()
            && rows.capacity() > pool.rows.capacity()
        {
            pool.rows = rows;
        }
    });
}

#[cfg(test)]
#[test]
fn returned_storage_is_empty_and_scoped() -> fori_core::Result<()> {
    reuse(|| -> fori_core::Result<()> {
        let mut bytes = Vec::with_capacity(256 * 1024);
        bytes.extend_from_slice(crate::Index::<fori_core::Sha1>::empty().as_bytes());
        let ptr = bytes.as_ptr();
        drop(crate::Index::<fori_core::Sha1>::parse(bytes)?);
        reuse(|| {
            let bytes = take_bytes();
            assert!(bytes.is_empty());
            assert_eq!(bytes.as_ptr(), ptr);
            give_bytes(bytes);
        });
        let bytes = take_bytes();
        assert_eq!(bytes.as_ptr(), ptr);
        Ok(())
    })?;
    assert_eq!(take_bytes().capacity(), 0);
    Ok(())
}
