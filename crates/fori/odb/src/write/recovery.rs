//! Recover a loose name without reusing a moved private draft.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    requires !present ==> moved.requires(()), moved.ensures((), true) ==> !moved.ensures((), false),
        !present && moved.ensures((), true) ==> rebuild.requires(()),
        !present && moved.ensures((), false) ==> relink.requires(()),
    ensures present ==> ret == Ok(()),
        !present && moved.ensures((), true) ==> rebuild.ensures((), ret),
        !present && moved.ensures((), false) ==> relink.ensures((), ret),
        !present && ret == Ok(()) ==> (moved.ensures((), true) && rebuild.ensures((), Ok(()))) ||
            (moved.ensures((), false) && relink.ensures((), Ok(()))),
))]
#[inline]
pub(super) fn recover<E>(
    present: bool,
    moved: impl FnOnce() -> bool,
    rebuild: impl FnOnce() -> Result<(), E>,
    relink: impl FnOnce() -> Result<(), E>,
) -> Result<(), E> {
    if present {
        Ok(())
    } else if moved() {
        rebuild()
    } else {
        relink()
    }
}
