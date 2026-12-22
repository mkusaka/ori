//! Stacked signal handlers. Ported from sigchain.c.

use crate::usage::errno;
use std::sync::Mutex;

const MAX_SIGNALS: usize = 32;
static SIGNALS: Mutex<[Vec<libc::sighandler_t>; MAX_SIGNALS]> = Mutex::new([const { Vec::new() }; MAX_SIGNALS]);
const COMMON: [i32; 5] = [libc::SIGINT, libc::SIGHUP, libc::SIGTERM, libc::SIGQUIT, libc::SIGPIPE];

pub type SigchainFn = extern "C" fn(i32);

fn push_raw(sig: i32, handler: libc::sighandler_t) -> i32 {
    if sig < 1 || sig as usize >= MAX_SIGNALS {
        BUG!("signal out of range: {}", sig);
    }
    // SAFETY: the handler is SIG_IGN/SIG_DFL or an `extern "C" fn(i32)`.
    let old = unsafe { libc::signal(sig, handler) };
    if old == libc::SIG_ERR {
        return -1;
    }
    SIGNALS.lock().unwrap_or_else(|e| e.into_inner())[sig as usize].push(old);
    0
}

/// The handler must be async-signal-safe.
pub fn push(sig: i32, f: SigchainFn) -> i32 {
    push_raw(sig, f as *const () as libc::sighandler_t)
}

pub fn push_ignore(sig: i32) -> i32 {
    push_raw(sig, libc::SIG_IGN)
}

pub fn pop(sig: i32) -> i32 {
    let mut all = SIGNALS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(&old) = all[sig as usize].last() else { return 0 };
    // SAFETY: restores a disposition previously returned by signal().
    if unsafe { libc::signal(sig, old) } == libc::SIG_ERR {
        return -1;
    }
    all[sig as usize].pop();
    0
}

/// For handlers: restores the default disposition and re-raises, without
/// taking the lock, which would not be async-signal-safe.
pub fn reraise_default(sig: i32) {
    let _ = errno();
    // SAFETY: signal() and raise() are async-signal-safe.
    unsafe {
        libc::signal(sig, libc::SIG_DFL);
        libc::raise(sig);
    }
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
