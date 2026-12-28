//! The windows through which a pack is read. Ported from packfile.c. compat/verify/window.rs proves what the attributes for Verus say,
//! which other compilers do not see.

#[cfg(verus_only)]
use {
    crate::{aligned, covered, shows},
    vstd::prelude::*,
};

#[cfg(verus_only)]
verus! {

pub trait Window: Sized {
    /// Where in the pack it begins.
    spec fn start(&self) -> int;

    /// What is mapped.
    spec fn bytes(&self) -> Seq<u8>;

    fn offset(&self) -> (ret: i64)
        ensures
            ret == self.start(),
            ret >= 0,
    ;

    fn data(&self) -> (ret: &[u8])
        ensures
            ret@ == self.bytes(),
            ret.len() <= isize::MAX,
    ;
}

pub trait Windows: Sized {
    type Window: Window;

    spec fn pack_size(&self) -> int;

    spec fn hash_size(&self) -> int;

    fn size(&self) -> (ret: i64)
        ensures
            ret == self.pack_size(),
    ;

    fn rawsz(&self) -> (ret: i64)
        ensures
            ret == self.hash_size(),
            20 <= ret <= 32,
    ;

    fn window_size(&self) -> (ret: usize)
        ensures
            ret >= 2 * self.hash_size(),
    ;

    fn open(&mut self) -> (ret: bool)
        ensures
            final(self).hash_size() == old(self).hash_size(),
            old(self).pack_size() != 0 ==> final(self).pack_size() == old(self).pack_size(),
            ret ==> final(self).pack_size() >= final(self).hash_size(),
    ;

    fn find(&mut self, offset: i64) -> (ret: Option<Self::Window>)
        ensures
            final(self).hash_size() == old(self).hash_size(),
            final(self).pack_size() == old(self).pack_size(),
            ret matches Some(win) ==> covered(win, offset as int, old(self).hash_size()),
    ;

    fn map(&mut self, offset: i64, len: usize) -> (ret: Self::Window)
        ensures
            final(self).pack_size() == old(self).pack_size(),
            ret.start() == offset,
            ret.bytes().len() == len,
    ;

    fn was_used(win: &Self::Window);

    fn cannot_be_accessed(&self)
        ensures
            false,
    ;

    fn beyond_the_end()
        ensures
            false,
    ;

    fn before_the_start()
        ensures
            false,
    ;
}

}

/// `struct pack_window`
#[cfg(not(verus_only))]
pub trait Window: Sized {
    /// Where in the pack it begins.
    fn offset(&self) -> i64;
    /// What is mapped.
    fn data(&self) -> &[u8];
}

/// A pack with its windows.
#[cfg(not(verus_only))]
pub trait Windows: Sized {
    type Window: Window;
    /// The size of the pack, or 0 if it is not known yet.
    fn size(&self) -> i64;
    /// The size of a hash.
    fn rawsz(&self) -> i64;
    /// `core.packedGitWindowSize`: at least two pages.
    fn window_size(&self) -> usize;
    /// Opens the pack, if it is not open. One that is open has at least the size of a hash.
    fn open(&mut self) -> bool;
    /// The window for `offset`, if there is one: the last one that `covers()` it.
    fn find(&mut self, offset: i64) -> Option<Self::Window>;
    /// Maps a new window, or dies.
    fn map(&mut self, offset: i64, len: usize) -> Self::Window;
    fn was_used(win: &Self::Window);
    /// Dies.
    fn cannot_be_accessed(&self);
    /// Dies.
    fn beyond_the_end();
    /// Dies.
    fn before_the_start();
}

/// `in_window()`: we must promise at least one full hash after the
/// offset is available from this window, otherwise the offset
/// is not actually in this window and a different window (which
/// has that one hash excess) must be used.  This is to support
/// the object header and delta base parsing routines below.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        0 <= offset,
    ensures
        ret == covered(*win, offset as int, rawsz as int),
))]
pub fn covers<W: Window>(win: &W, offset: i64, rawsz: i64) -> bool {
    let start = win.offset();
    start <= offset && rawsz <= win.data().len() as i64 - (offset - start)
}

/// Where the window for `offset` begins, and its length. If it does not reach the end of the pack, half of it or more is behind `offset`.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        0 <= offset <= pack_size,
        window_size >= 2,
    ensures
        0 <= ret.0 <= offset,
        ret.0 + ret.1 <= pack_size,
        ret.1 <= window_size,
        ret.0 + ret.1 == pack_size || offset + window_size / 2 <= ret.0 + ret.1,
))]
pub fn window_at(offset: i64, pack_size: i64, window_size: usize) -> (i64, usize) {
    let window_align = (window_size / 2) as i64;
    #[cfg(verus_only)]
    proof! { aligned(offset as int, window_align as int); }
    let win_offset = (offset / window_align) * window_align;
    let mut len = (pack_size - win_offset) as usize;
    if len > window_size {
        len = window_size;
    }
    (win_offset, len)
}

/// `use_pack()`: the mapped data from `offset`, which has at least the size of
/// a hash. Dies if it cannot be accessed.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        old(pack).pack_size() >= 0,
    ensures
        final(cursor)@ matches Some(win) && covered(win, offset as int, old(pack).hash_size()) && shows(win, offset as int, ret@),
        ret.len() >= old(pack).hash_size(),
        final(pack).pack_size() >= old(pack).hash_size() ==> offset + old(pack).hash_size() <= final(pack).pack_size(),
))]
pub fn use_window<'c, P: Windows>(pack: &mut P, cursor: &'c mut Option<P::Window>, offset: i64) -> &'c [u8] {
    let rawsz = pack.rawsz();
    // Since packfiles end in a hash of their content and it's
    // pointless to ask for an offset into the middle of that
    // hash, and the covers function above wouldn't match
    // don't allow an offset too close to the end of the file.
    if pack.size() == 0 && !pack.open() {
        pack.cannot_be_accessed();
    }
    if offset as u64 > (pack.size() - rawsz) as u64 {
        P::beyond_the_end();
    }
    if offset < 0 {
        P::before_the_start();
    }

    let covered = match cursor {
        Some(win) => covers(win, offset, rawsz),
        None => false,
    };
    if !covered {
        *cursor = None;
        let win = match pack.find(offset) {
            Some(win) => win,
            None => {
                let window_size = pack.window_size();
                if !pack.open() {
                    pack.cannot_be_accessed();
                }
                let (win_offset, len) = window_at(offset, pack.size(), window_size);
                pack.map(win_offset, len)
            }
        };
        P::was_used(&win);
        *cursor = Some(win);
    }
    match cursor {
        Some(win) => &win.data()[(offset - win.offset()) as usize..],
        None => &[],
    }
}
