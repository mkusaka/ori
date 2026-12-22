//! Stopwatch timers, summed up per thread and in total. Ported from
//! trace2/tr2_tmr.c.

use super::tr2_tgt::Meta;
use super::tr2_tls::with_self;
use crate::trace::getnanotime;
use std::sync::Mutex;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TimerId {
    /// Emits only the summary.
    Test1,
    /// Emits the summary and an event per thread.
    Test2,
}

pub const NUMBER_OF_TIMERS: usize = 2;

const METADATA: [Meta; NUMBER_OF_TIMERS] = [
    Meta { category: "test", name: "test1", want_per_thread_events: false },
    Meta { category: "test", name: "test2", want_per_thread_events: true },
];

#[derive(Clone, Copy, Default)]
pub struct Timer {
    pub total_ns: u64,
    pub min_ns: u64,
    pub max_ns: u64,
    start_ns: u64,
    pub interval_count: u64,
    /// Nested starts, which are ignored.
    recursion_count: u32,
}

impl Timer {
    const ZERO: Timer = Timer { total_ns: 0, min_ns: 0, max_ns: 0, start_ns: 0, interval_count: 0, recursion_count: 0 };

    fn add(&mut self, total_ns: u64, min_ns: u64, max_ns: u64, count: u64) {
        self.total_ns += total_ns;
        if self.interval_count == 0 {
            (self.min_ns, self.max_ns) = (min_ns, max_ns);
        } else {
            self.min_ns = self.min_ns.min(min_ns);
            self.max_ns = self.max_ns.max(max_ns);
        }
        self.interval_count += count;
    }
}

static FINAL: Mutex<[Timer; NUMBER_OF_TIMERS]> = Mutex::new([Timer::ZERO; NUMBER_OF_TIMERS]);

pub fn start(tid: TimerId) {
    with_self(|ctx| {
        let t = &mut ctx.timers[tid as usize];
        t.recursion_count += 1;
        if t.recursion_count == 1 {
            t.start_ns = getnanotime();
        }
    });
}

pub fn stop(tid: TimerId) {
    with_self(|ctx| {
        let t = &mut ctx.timers[tid as usize];
        assert!(t.recursion_count > 0);
        t.recursion_count -= 1;
        if t.recursion_count == 0 {
            let ns = getnanotime().wrapping_sub(t.start_ns);
            t.add(ns, ns, ns, 1);
        }
    });
}

pub fn update_final() {
    let timers = with_self(|ctx| ctx.timers);
    let mut total = FINAL.lock().unwrap_or_else(|e| e.into_inner());
    for (sum, t) in total.iter_mut().zip(&timers).filter(|(_, t)| t.interval_count != 0) {
        sum.add(t.total_ns, t.min_ns, t.max_ns, t.interval_count);
    }
}

pub fn emit_per_thread(f: &dyn Fn(&Meta, &Timer)) {
    let timers = with_self(|ctx| ctx.timers);
    for (meta, t) in METADATA.iter().zip(&timers) {
        if meta.want_per_thread_events && t.interval_count != 0 {
            f(meta, t);
        }
    }
}

pub fn emit_final(f: &dyn Fn(&Meta, &Timer)) {
    let timers = *FINAL.lock().unwrap_or_else(|e| e.into_inner());
    for (meta, t) in METADATA.iter().zip(&timers).filter(|(_, t)| t.interval_count != 0) {
        f(meta, t);
    }
}
