//! Per-thread state (not transport layer security). Ported from
//! trace2/tr2_tls.c.

use super::{tr2_ctr, tr2_tmr};
use crate::trace::getnanotime;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering::Relaxed};

/// Limits thread names so that columns line up.
pub const MAX_THREAD_NAME: usize = 24;

pub struct ThreadCtx {
    pub thread_name: Vec<u8>,
    /// Start times of the open regions. The first is that of the thread.
    us_start: Vec<u64>,
    is_main: bool,
    pub timers: [tr2_tmr::Timer; tr2_tmr::NUMBER_OF_TIMERS],
    pub counters: [u64; tr2_ctr::NUMBER_OF_COUNTERS],
}

impl ThreadCtx {
    pub fn nr_open_regions(&self) -> usize {
        self.us_start.len()
    }
}

thread_local! {
    static SELF: RefCell<Option<Box<ThreadCtx>>> = const { RefCell::new(None) };
}
static HAVE_MAIN: AtomicBool = AtomicBool::new(false);
static US_START_PROCESS: AtomicU64 = AtomicU64::new(0);
static NEXT_THREAD_ID: AtomicI32 = AtomicI32::new(0);

pub fn start_process_clock() {
    if US_START_PROCESS.load(Relaxed) == 0 {
        US_START_PROCESS.store(getnanotime() / 1000, Relaxed);
    }
}

pub fn create_self(thread_base_name: &str, us_thread_start: u64, is_main: bool) {
    let id = NEXT_THREAD_ID.fetch_add(1, Relaxed);
    let mut thread_name = Vec::new();
    if id != 0 {
        addf!(thread_name, "th{:02}:", id);
    }
    thread_name.extend_from_slice(thread_base_name.as_bytes());
    thread_name.truncate(MAX_THREAD_NAME);
    let ctx = ThreadCtx {
        thread_name,
        us_start: vec![us_thread_start],
        is_main,
        timers: Default::default(),
        counters: Default::default(),
    };
    SELF.set(Some(Box::new(ctx)));
}

/// `tr2tls_get_self()`. A thread that did not announce itself is "unknown".
pub fn with_self<R>(f: impl FnOnce(&mut ThreadCtx) -> R) -> R {
    if SELF.with_borrow(Option::is_none) {
        create_self("unknown", getnanotime() / 1000, false);
    }
    SELF.with_borrow_mut(|ctx| match ctx {
        Some(ctx) => f(ctx),
        None => BUG!("no thread-local trace2 data"),
    })
}

pub fn is_main_thread() -> bool {
    SELF.with_borrow(|ctx| ctx.as_ref().is_some_and(|c| c.is_main))
}

pub fn unset_self() {
    SELF.set(None);
}

pub fn push_self(us_now: u64) {
    with_self(|ctx| ctx.us_start.push(us_now));
}

pub fn pop_self() {
    if let Some(name) = with_self(|ctx| ctx.us_start.pop().is_none().then(|| ctx.thread_name.clone())) {
        BUG!("no open regions in thread '{}'", crate::usage::b(&name));
    }
}

/// Leaves only the region of the thread itself.
pub fn pop_unwind_self() {
    with_self(|ctx| ctx.us_start.truncate(1));
}

pub fn region_elapsed_self(us: u64) -> u64 {
    with_self(|ctx| ctx.us_start.last().map_or(0, |start| us.wrapping_sub(*start)))
}

pub fn absolute_elapsed(us: u64) -> u64 {
    if HAVE_MAIN.load(Relaxed) { us.wrapping_sub(US_START_PROCESS.load(Relaxed)) } else { 0 }
}

pub fn init() {
    start_process_clock();
    create_self("main", US_START_PROCESS.load(Relaxed), true);
    HAVE_MAIN.store(true, Relaxed);
}

pub fn release() {
    unset_self();
    HAVE_MAIN.store(false, Relaxed);
}
