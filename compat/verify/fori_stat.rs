//! F48: stat cache policy and racy timestamp guards.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/stat.rs"]
mod stat;
use stat::{Comparison, StatData, StatOptions, Timestamp};
use vstd::prelude::*;

verus! {
// Enabling a metadata check cannot turn a mismatch into agreement.
fn stricter(saved: StatData, actual: StatData, weak: StatOptions, strong: StatOptions)
    requires weak.check_stat ==> strong.check_stat,
        weak.trust_ctime ==> strong.trust_ctime,
        weak.nanoseconds ==> strong.nanoseconds,
        weak.check_device ==> strong.check_device,
{
    let full = saved.matches(&actual, strong);
    let reduced = saved.matches(&actual, weak);
    assert(full ==> reduced);
}

fn granularity(saved: StatData, mode: u32, index: Timestamp) {
    let fine = saved.is_racy(mode, index, true);
    let coarse = saved.is_racy(mode, index, false);
    assert(fine ==> coarse);
    assert(coarse && !fine ==> saved.mtime.sec == index.sec && saved.mtime.nsec < index.nsec);
    if index.sec == 0 || mode & 0o170000 == 0o160000 {
        assert(!coarse && !fine);
    }
}

fn gitlink(saved: StatData, actual: StatData, opts: StatOptions, empty: bool, changed: bool) {
    let result = saved.compare(0o160000, &actual, 0o040755, opts, empty, changed);
    proof {
        assert(0o160000u32 & 0o170000 == 0o160000) by (bit_vector);
        assert(0o040755u32 & 0o170000 == 0o040000) by (bit_vector);
    }
    assert(result == if changed { Comparison::DataChanged } else { Comparison::Clean });
}

fn regular(saved: StatData, actual: StatData, mode: u32, disk: u32, opts: StatOptions,
    index: Timestamp, empty: bool)
    requires mode & 0o170000 == 0o100000,
{
    let result = saved.compare(mode, &actual, disk, opts, empty, false);
    let racy = saved.is_racy(mode, index, opts.nanoseconds);
    assert(saved.size == 0 && !empty ==> result != Comparison::Clean);
    if let Comparison::Clean = result {
        assert(disk & 0o170000 == 0o100000);
        assert(opts.file_mode ==> (mode & 0o100) == (disk & 0o100));
        assert(saved.size == actual.size && (empty || saved.size > 0));
        assert(saved.mtime.sec == actual.mtime.sec);
        if !racy && index.sec != 0 {
            assert(saved.mtime.sec < index.sec || opts.nanoseconds &&
                saved.mtime.sec == index.sec && saved.mtime.nsec < index.nsec);
        }
    }
}
}
