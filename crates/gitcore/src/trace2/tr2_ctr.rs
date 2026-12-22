//! Global counters, summed up per thread and in total. Ported from
//! trace2/tr2_ctr.c.

use super::tr2_tgt::Meta;
use super::tr2_tls::with_self;
use std::sync::Mutex;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CounterId {
    /// Emits only the summary.
    Test1,
    /// Emits the summary and an event per thread.
    Test2,
    PackedRefsJumps,
    ReftableReseeks,
    FsyncWriteoutOnly,
    FsyncHardwareFlush,
}

pub const NUMBER_OF_COUNTERS: usize = 6;

const fn meta(category: &'static str, name: &'static str) -> Meta {
    Meta { category, name, want_per_thread_events: false }
}

const METADATA: [Meta; NUMBER_OF_COUNTERS] = [
    meta("test", "test1"),
    Meta { category: "test", name: "test2", want_per_thread_events: true },
    meta("packed-refs", "jumps_made"),
    meta("reftable", "reseeks_made"),
    meta("fsync", "writeout-only"),
    meta("fsync", "hardware-flush"),
];

static FINAL: Mutex<[u64; NUMBER_OF_COUNTERS]> = Mutex::new([0; NUMBER_OF_COUNTERS]);

pub fn increment(cid: CounterId, value: u64) {
    with_self(|ctx| {
        let c = &mut ctx.counters[cid as usize];
        *c = c.wrapping_add(value);
    });
}

pub fn update_final() {
    let counters = with_self(|ctx| ctx.counters);
    let mut total = FINAL.lock().unwrap_or_else(|e| e.into_inner());
    for (sum, value) in total.iter_mut().zip(counters) {
        *sum = sum.wrapping_add(value);
    }
}

pub fn emit_per_thread(f: &dyn Fn(&Meta, u64)) {
    let counters = with_self(|ctx| ctx.counters);
    for (meta, value) in METADATA.iter().zip(counters) {
        if meta.want_per_thread_events && value != 0 {
            f(meta, value);
        }
    }
}

pub fn emit_final(f: &dyn Fn(&Meta, u64)) {
    let counters = *FINAL.lock().unwrap_or_else(|e| e.into_inner());
    for (meta, value) in METADATA.iter().zip(counters).filter(|(_, v)| *v != 0) {
        f(meta, value);
    }
}
