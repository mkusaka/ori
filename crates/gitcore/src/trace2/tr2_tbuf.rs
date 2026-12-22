//! Time stamps. Ported from trace2/tr2_tbuf.c.

use crate::trace::{gettimeofday, local_tm};

fn utc() -> (libc::tm, u32) {
    let (secs, usec) = gettimeofday();
    let secs = secs as libc::time_t;
    // SAFETY: gmtime_r fills in the struct, which is valid when zeroed.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::gmtime_r(&secs, &mut tm);
        tm
    };
    (tm, usec)
}

pub fn local_time() -> String {
    let (secs, usec) = gettimeofday();
    let tm = local_tm(secs as libc::time_t);
    format!("{:02}:{:02}:{:02}.{:06}", tm.tm_hour, tm.tm_min, tm.tm_sec, usec)
}

pub fn utc_datetime_extended() -> String {
    let (tm, usec) = utc();
    let (year, month) = (tm.tm_year + 1900, tm.tm_mon + 1);
    format!("{year:4}-{month:02}-{:02}T{:02}:{:02}:{:02}.{usec:06}Z", tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)
}

pub fn utc_datetime() -> String {
    let (tm, usec) = utc();
    let (year, month) = (tm.tm_year + 1900, tm.tm_mon + 1);
    format!("{year:4}{month:02}{:02}T{:02}{:02}{:02}.{usec:06}Z", tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)
}
