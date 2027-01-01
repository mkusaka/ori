//! Order the private files and decide who may guard the public pack.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        ages is Some ==> ages_path.requires(()),
        index_path.requires(()),
    ensures
        ret == (ages is Some),
        final(files)@.len() == old(files)@.len() + (ages is Some) as int + (reverse is Some) as int + 1,
        forall|i: int| 0 <= i < old(files)@.len() ==> #[trigger] final(files)@[i] == old(files)@[i],
        ages is Some ==> exists|p: P| #[trigger] ages_path.ensures((), p) &&
            final(files)@[old(files)@.len() as int] == (ages->Some_0, p),
        reverse is Some ==> final(files)@[final(files)@.len() - 2] == (reverse->Some_0, reverse_path),
        exists|p: P| #[trigger] index_path.ensures((), p) && final(files)@.last() == (index, p),
))]
#[inline]
pub(super) fn sidecars<T, P, A: FnOnce() -> P, I: FnOnce() -> P>(
    files: &mut Vec<(T, P)>,
    ages: Option<T>,
    ages_path: A,
    reverse: Option<T>,
    reverse_path: P,
    index: T,
    index_path: I,
) -> bool {
    let cruft = ages.is_some();
    if let Some(file) = ages {
        files.push((file, ages_path()));
    }
    if let Some(file) = reverse {
        files.push((file, reverse_path));
    }
    files.push((index, index_path()));
    cruft
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires !published ==> visible.requires(()),
    ensures
        published ==> ret == Ok(false),
        !published ==> exists|v: Result<bool, E>| #[trigger] visible.ensures((), v) &&
            ret == match v { Ok(found) => Ok(!found), Err(e) => Err(e) },
))]
#[inline]
pub(super) fn wait<E, V: FnOnce() -> Result<bool, E>>(published: bool, visible: V) -> Result<bool, E> {
    Ok(!published && !visible()?)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        !explicit && published ==> output.requires(()),
        !explicit && published && output.ensures((), Ok(false)) ==> canonical.requires(()),
    ensures
        explicit ==> ret == Ok(true),
        !explicit && !published ==> ret == Ok(false),
        !explicit && published ==> exists|o: Result<bool, E>| #[trigger] output.ensures((), o) &&
            match o {
                Err(e) => ret == Err(e),
                Ok(true) => ret == Ok(false),
                Ok(false) => exists|c: Result<bool, E>| #[trigger] canonical.ensures((), c) &&
                    ret == match c { Ok(found) => Ok(!found), Err(e) => Err(e) },
            },
))]
#[inline]
pub(super) fn keep<E, O, C>(explicit: bool, published: bool, output: O, canonical: C) -> Result<bool, E>
where
    O: FnOnce() -> Result<bool, E>,
    C: FnOnce() -> Result<bool, E>,
{
    Ok(explicit || published && !output()? && !canonical()?)
}

/// Installation cannot succeed unless the selected replacement passed its barrier.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        replacement.requires((&draft,)),
        forall|r: Result<R, E>| #[trigger] replacement.ensures((&draft,), r) && r is Ok ==> discard.requires((draft,)),
    ensures
        exists|r: Result<R, E>| #[trigger] replacement.ensures((&draft,), r) && match r {
            Err(e) => ret == Err(e),
            Ok(selected) => exists|d: Result<(), E>| #[trigger] discard.ensures((draft,), d) && match d {
                Err(e) => ret == Err(e),
                Ok(()) => ret == Ok(selected),
            },
        },
))]
#[inline]
pub(super) fn after_replacement<T, R, E>(
    draft: T,
    replacement: impl FnOnce(&T) -> Result<R, E>,
    discard: impl FnOnce(T) -> Result<(), E>,
) -> Result<R, E> {
    let selected = replacement(&draft)?;
    discard(draft)?;
    Ok(selected)
}

#[test]
fn consuming_pack_and_ages_leaves_the_index_last() {
    for installing in [false, true] {
        for ages in [None, Some(1)] {
            for reverse in [None, Some(2)] {
                let mut files = Vec::new();
                if installing {
                    files.push((0, "pack"));
                }
                let cruft = sidecars(&mut files, ages, || "mtimes", reverse, "rev", 3, || "idx");
                let mut entries = files.into_iter();
                if installing {
                    assert_eq!(entries.next(), Some((0, "pack")));
                }
                assert_eq!(cruft, ages.is_some());
                if cruft {
                    assert_eq!(entries.next(), Some((1, "mtimes")));
                }
                if reverse.is_some() {
                    assert_eq!(entries.next(), Some((2, "rev")));
                }
                assert_eq!(entries.next(), Some((3, "idx")));
                assert_eq!(entries.next(), None);
            }
        }
    }
}

#[test]
fn adoption_cannot_create_a_temporary_keep() {
    let unexpected = || -> Result<bool, &str> { panic!("unexpected index probe") };
    assert_eq!(wait(true, unexpected), Ok(false));
    assert_eq!(wait(false, || Ok::<_, &str>(false)), Ok(true));
    assert_eq!(wait(false, || Err("output")), Err("output"));
    assert_eq!(keep(false, false, unexpected, unexpected), Ok(false));
    assert_eq!(keep(true, false, unexpected, unexpected), Ok(true));
    assert_eq!(keep(false, true, || Err("output"), unexpected), Err("output"));
    assert_eq!(keep(false, true, || Ok(true), unexpected), Ok(false));
    assert_eq!(keep(false, true, || Ok(false), || Err("canonical")), Err("canonical"));
    assert_eq!(keep(false, true, || Ok(false), || Ok::<_, &str>(true)), Ok(false));
    assert_eq!(keep(false, true, || Ok(false), || Ok::<_, &str>(false)), Ok(true));
}
