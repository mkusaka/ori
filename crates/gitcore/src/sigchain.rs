//! Stacked signal handlers. Ported from sigchain.c.
//!
//! The stack is made of atomics so that a handler may pop its own entry and
//! re-raise, which is how upstream chains to older handlers.

use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

#[cfg(kani)]
mod proofs;
#[cfg(kani)]
use proofs::libc;

const MAX_SIGNALS: usize = 32;
/// Upstream grows without bound; exceeding this depth is reported as a bug.
const MAX_DEPTH: usize = 64;

struct Stack {
    n: AtomicUsize,
    old: [AtomicUsize; MAX_DEPTH],
}

static SIGNALS: [Stack; MAX_SIGNALS] =
    [const { Stack { n: AtomicUsize::new(0), old: [const { AtomicUsize::new(0) }; MAX_DEPTH] } }; MAX_SIGNALS];
const COMMON: [i32; 5] = [libc::SIGINT, libc::SIGHUP, libc::SIGTERM, libc::SIGQUIT, libc::SIGPIPE];

pub type SigchainFn = extern "C" fn(i32);

fn check_signum(sig: i32) {
    if sig < 1 || sig as usize >= MAX_SIGNALS {
        BUG!("signal out of range: {}", sig);
    }
}

fn push_raw(sig: i32, handler: libc::sighandler_t) -> i32 {
    check_signum(sig);
    let stack = &SIGNALS[sig as usize];
    let n = stack.n.load(SeqCst);
    if n == MAX_DEPTH {
        BUG!("too many handlers for signal {}", sig);
    }
    // SAFETY: the handler is SIG_IGN/SIG_DFL or an `extern "C" fn(i32)`.
    let old = unsafe { libc::signal(sig, handler) };
    if old == libc::SIG_ERR {
        return -1;
    }
    stack.old[n].store(old, SeqCst);
    stack.n.store(n + 1, SeqCst);
    0
}

/// The handler must be async-signal-safe.
pub fn push(sig: i32, f: SigchainFn) -> i32 {
    push_raw(sig, f as *const () as libc::sighandler_t)
}

pub fn push_ignore(sig: i32) -> i32 {
    push_raw(sig, libc::SIG_IGN)
}

/// Async-signal-safe.
pub fn pop(sig: i32) -> i32 {
    if sig < 1 || sig as usize >= MAX_SIGNALS {
        return -1;
    }
    let stack = &SIGNALS[sig as usize];
    let n = stack.n.load(SeqCst);
    if n < 1 {
        return 0;
    }
    // SAFETY: restores a disposition previously returned by signal().
    if unsafe { libc::signal(sig, stack.old[n - 1].load(SeqCst)) } == libc::SIG_ERR {
        return -1;
    }
    stack.n.store(n - 1, SeqCst);
    0
}

/// The usual end of a handler: `sigchain_pop(signo); raise(signo);`.
/// Async-signal-safe.
pub fn pop_and_raise(sig: i32) {
    pop(sig);
    // SAFETY: raise() is async-signal-safe.
    unsafe { libc::raise(sig) };
}

pub fn push_common(f: SigchainFn) {
    for sig in COMMON {
        push(sig, f);
    }
}

pub fn pop_common() {
    for sig in COMMON.into_iter().rev() {
        pop(sig);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static SEEN: AtomicUsize = AtomicUsize::new(0);
    extern "C" fn older(_: i32) {
        SEEN.fetch_add(1, SeqCst);
    }
    extern "C" fn newer(sig: i32) {
        SEEN.fetch_add(10, SeqCst);
        pop_and_raise(sig);
    }

    #[test]
    fn handlers_chain_to_the_previous_one() {
        push(libc::SIGUSR1, older);
        push(libc::SIGUSR1, newer);
        // SAFETY: both handlers only touch atomics.
        unsafe { libc::raise(libc::SIGUSR1) };
        assert_eq!(SEEN.load(SeqCst), 11);
        pop(libc::SIGUSR1);
        assert_eq!(SIGNALS[libc::SIGUSR1 as usize].n.load(SeqCst), 0);
    }
}
