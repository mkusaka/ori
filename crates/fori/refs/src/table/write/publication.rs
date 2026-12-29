//! Finish one reftable stack after attempting to install its immutable tables.
#[cfg(verus_only)]
use vstd::prelude::*;

// Until commit takes the list lock, the caller can undo successful installs.
// Once commit starts, only it knows whether rollback is still safe.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        installed is Ok ==> validate.requires(()),
        installed is Err ==> abort.requires((installed->Err_0,)),
        installed is Ok ==> forall|v: Result<(), E>| #[trigger] validate.ensures((), v) ==>
            if v is Ok { commit.requires(()) } else { abort.requires((v->Err_0,)) },
    ensures
        installed is Err ==> ret is Err && abort.ensures((installed->Err_0,), ret->Err_0),
        installed is Ok ==> exists|v: Result<(), E>| #[trigger] validate.ensures((), v) &&
            if v is Ok { commit.ensures((), ret) }
            else { ret is Err && abort.ensures((v->Err_0,), ret->Err_0) },
))]
#[inline]
pub(super) fn finish<E, F, V, A, C>(installed: Result<(), E>, validate: V, abort: A, commit: C) -> Result<(), F>
where
    V: FnOnce() -> Result<(), E>,
    A: FnOnce(E) -> F,
    C: FnOnce() -> Result<(), F>,
{
    let ready = match installed {
        Ok(()) => validate(),
        Err(error) => Err(error),
    };
    match ready {
        Ok(()) => commit(),
        Err(error) => Err(abort(error)),
    }
}

#[test]
fn rollback_responsibility_passes_to_commit_only_after_validation() {
    use std::cell::RefCell;
    struct ListLock<'a>(&'a RefCell<Vec<&'static str>>);
    impl Drop for ListLock<'_> {
        fn drop(&mut self) {
            self.0.borrow_mut().push("release");
        }
    }
    for (installed, validation, committed, expected, events) in [
        (Err(1), Ok(()), Ok(()), Err(1), "abort release"),
        (Ok(()), Err(2), Ok(()), Err(2), "validate abort release"),
        (Ok(()), Ok(()), Err(3), Err(3), "validate commit release"),
        (Ok(()), Ok(()), Ok(()), Ok(()), "validate commit release"),
    ] {
        let trace = RefCell::new(Vec::new());
        let lock = ListLock(&trace);
        let result = finish(
            installed,
            || {
                trace.borrow_mut().push("validate");
                validation
            },
            |error| {
                trace.borrow_mut().push("abort");
                error
            },
            || {
                trace.borrow_mut().push("commit");
                drop(lock);
                committed
            },
        );
        assert_eq!(result, expected);
        assert_eq!(trace.into_inner().join(" "), events);
    }
}
