//! Publication of an already closed index. A refresh can ignore a failed commit,
//! but that must never turn failure into permission to retire the old base.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        edited is Ok ==> commit.requires(()),
        edited is Ok ==> forall|c: Result<(), E>| #[trigger] commit.ensures((), c) ==>
            if c is Ok && old_base is Some {
                retire.requires((old_base->Some_0,)) &&
                (retire.ensures((old_base->Some_0,), ()) ==> notify.requires(()))
            } else {
                notify.requires(())
            },
    ensures
        edited is Err ==> ret == edited,
        edited is Ok ==> exists|c: Result<(), E>, n: Result<(), E>|
            #[trigger] commit.ensures((), c) && #[trigger] notify.ensures((), n) &&
            (c is Ok && old_base is Some ==> retire.ensures((old_base->Some_0,), ())) &&
            ret == if n is Err || optional { n } else { c },
))]
#[inline]
pub(super) fn finish<T, E, C, R, N>(
    edited: Result<(), E>,
    commit: C,
    old_base: Option<T>,
    retire: R,
    notify: N,
    optional: bool,
) -> Result<(), E>
where
    C: FnOnce() -> Result<(), E>,
    R: FnOnce(T),
    N: FnOnce() -> Result<(), E>,
{
    edited?;
    let result = commit();
    match old_base {
        Some(old) if result.is_ok() => retire(old),
        _ => (),
    }
    notify()?;
    if optional { Ok(()) } else { result }
}

#[test]
fn an_edit_failure_releases_the_lock_without_publishing() {
    use std::cell::Cell;
    struct Lock<'a>(&'a Cell<bool>);
    impl Drop for Lock<'_> {
        fn drop(&mut self) {
            self.0.set(false);
        }
    }
    let held = Cell::new(true);
    let lock = Lock(&held);
    let result = finish(
        Err("edit failed"),
        || {
            drop(lock);
            panic!("unexpected commit")
        },
        Some(String::from("previous")),
        |_| panic!("unexpected retirement"),
        || panic!("unexpected notification"),
        true,
    );
    assert_eq!(result, Err("edit failed"));
    assert!(!held.get());
}

#[test]
fn only_a_successful_commit_can_retire_the_previous_base() {
    use std::cell::RefCell;
    for (edit, commit, base, notice, optional, expected, order) in [
        (Err(1), Ok(()), Some(9), Ok(()), true, Err(1), ""),
        (Ok(()), Err(2), Some(9), Ok(()), false, Err(2), "commit notify"),
        (Ok(()), Err(2), Some(9), Ok(()), true, Ok(()), "commit notify"),
        (Ok(()), Ok(()), None, Ok(()), false, Ok(()), "commit notify"),
        (Ok(()), Ok(()), Some(9), Ok(()), false, Ok(()), "commit retire notify"),
        (Ok(()), Ok(()), Some(9), Err(3), true, Err(3), "commit retire notify"),
        (Ok(()), Err(2), Some(9), Err(3), false, Err(3), "commit notify"),
    ] {
        let calls = RefCell::new(Vec::new());
        let result = finish(
            edit,
            || {
                calls.borrow_mut().push("commit");
                commit
            },
            base,
            |id| {
                assert_eq!(id, 9);
                calls.borrow_mut().push("retire");
            },
            || {
                calls.borrow_mut().push("notify");
                notice
            },
            optional,
        );
        assert_eq!(result, expected);
        assert_eq!(calls.into_inner().join(" "), order);
    }
}
