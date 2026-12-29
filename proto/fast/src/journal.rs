//! What a watcher has seen in one worktree. proofs/journal.rs proves what the attributes for Verus say.
#[cfg(verus_only)]
use {crate::{agrees, told}, vstd::prelude::*};

/// A moment in the life of one journal.
#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Token {
    pub life: u64,
    pub at: u64,
}

/// `log` holds the path of every change after the moment `from`.
#[cfg_attr(verus_only, verus_verify)]
pub struct Journal {
    pub life: u64,
    pub from: u64,
    pub log: Vec<Vec<u8>>,
}

#[cfg_attr(verus_only, verus_verify)]
impl Journal {
    #[cfg_attr(verus_only, verus_spec(ret => ensures ret.life == life, agrees(ret, Seq::empty())))]
    pub fn new(life: u64) -> Journal {
        Journal { life, from: 0, log: Vec::new() }
    }

    #[cfg_attr(verus_only, verus_spec(ret =>
        requires self.from + self.log@.len() <= u64::MAX,
        ensures ret.life == self.life, ret.at == self.from + self.log@.len()))]
    pub fn now(&self) -> Token {
        Token { life: self.life, at: self.from + self.log.len() as u64 }
    }

    /// Something happened at `path`.
    #[cfg_attr(verus_only, verus_spec(
        ensures
            final(self).life == old(self).life,
            forall|h: Seq<Option<Seq<u8>>>| agrees(*old(self), h) ==> #[trigger] agrees(*final(self), h.push(Some(path@)))))]
    pub fn change(&mut self, path: Vec<u8>) {
        self.log.push(path);
    }

    /// Something happened, but nobody knows where.
    #[cfg_attr(verus_only, verus_spec(
        requires old(self).from + old(self).log@.len() < u64::MAX,
        ensures
            final(self).life == old(self).life,
            forall|h: Seq<Option<Seq<u8>>>| agrees(*old(self), h) ==> #[trigger] agrees(*final(self), h.push(None))))]
    pub fn lost(&mut self) {
        self.from = self.from + self.log.len() as u64 + 1;
        self.log = Vec::new();
    }

    /// The position in `log` of the first change after `token`, or None if everything has to be looked at.
    #[cfg_attr(verus_only, verus_spec(ret =>
        ensures match ret {
            Some(first) => token.life == self.life
                && forall|h: Seq<Option<Seq<u8>>>| #[trigger] agrees(*self, h) ==> told(self.log@.skip(first as int), h, token.at as int),
            None => true,
        }))]
    pub fn since(&self, token: Token) -> Option<usize> {
        if token.life != self.life || token.at < self.from || token.at - self.from > self.log.len() as u64 {
            return None;
        }
        let first = (token.at - self.from) as usize;
        #[cfg(verus_only)]
        proof! {
            let answer = self.log@.skip(first as int);
            assert forall|h: Seq<Option<Seq<u8>>>| #[trigger] agrees(*self, h) implies told(answer, h, token.at as int) by {
                assert forall|k: int| token.at <= k < h.len() implies #[trigger] h[k] is Some
                    && exists|i: int| 0 <= i < answer.len() && #[trigger] answer[i]@ == h[k]->0 by {
                    let i = k - self.from;
                    assert(h[self.from + i] == Some(self.log@[i]@));
                    assert(answer[i - first]@ == h[k]->0);
                }
            }
        }
        Some(first)
    }
}
