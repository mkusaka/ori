//! Simple text-based progress display. Ported from progress.c.
//
// Copyright (c) 2007 by Nicolas Pitre <nico@fluxnic.net>
// Distributed under the GNU General Public License, version 2.

use crate::parse::git_env_ulong;
use crate::repository::Repository;
use crate::strbuf::add_humanised_bytes;
use crate::trace::getnanotime;
use crate::trace2;
use crate::usage::b;
use crate::utf8::utf8_strwidth;
use crate::wrapper::getenv;
use std::ptr::null_mut;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering::Relaxed};

const TP_IDX_MAX: usize = 8;

struct Throughput {
    curr_total: u64,
    prev_total: u64,
    prev_ns: u64,
    avg_bytes: u32,
    avg_misecs: u32,
    last_bytes: [u32; TP_IDX_MAX],
    last_misecs: [u32; TP_IDX_MAX],
    idx: usize,
    display: Vec<u8>,
}

/// `struct progress`. Where C passes a null pointer to turn the display off,
/// callers keep an `Option<Progress>`.
pub struct Progress {
    /// Identifies the repository to trace2; unlike the repository itself it
    /// can be sent to the threads that report the progress.
    repo_id: &'static AtomicI32,
    title: String,
    last_value: Option<u64>,
    total: u64,
    last_percent: Option<u32>,
    delay: u64,
    sparse: bool,
    throughput: Option<Box<Throughput>>,
    start_ns: u64,
    counters_sb: Vec<u8>,
    title_len: usize,
    split: bool,
}

static PROGRESS_UPDATE: AtomicBool = AtomicBool::new(false);

// Only for `test-tool progress`.
static PROGRESS_TESTING: AtomicBool = AtomicBool::new(false);
static PROGRESS_TEST_NS: AtomicU64 = AtomicU64::new(0);

/// `progress_testing = 1`: no timer, and time only advances through
/// [`set_progress_test_ns`].
pub fn set_progress_testing() {
    PROGRESS_TESTING.store(true, Relaxed);
}

pub fn set_progress_test_ns(ns: u64) {
    PROGRESS_TEST_NS.store(ns, Relaxed);
}

pub fn progress_test_force_update() {
    PROGRESS_UPDATE.store(true, Relaxed);
}

extern "C" fn progress_interval(_: i32) {
    PROGRESS_UPDATE.store(true, Relaxed);
}

fn set_timer(seconds: libc::time_t) {
    let tv = libc::timeval { tv_sec: seconds, tv_usec: 0 };
    let v = libc::itimerval { it_interval: tv, it_value: tv };
    // SAFETY: `v` is a valid timer value and the old one is not wanted.
    unsafe { libc::setitimer(libc::ITIMER_REAL, &v, null_mut()) };
}

fn set_progress_signal() {
    if PROGRESS_TESTING.load(Relaxed) {
        return;
    }
    PROGRESS_UPDATE.store(false, Relaxed);
    // SAFETY: the zeroed sigaction is completed before use, and the handler
    // only stores to an atomic.
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = progress_interval as *const () as libc::sighandler_t;
        libc::sigemptyset(&mut sa.sa_mask);
        sa.sa_flags = libc::SA_RESTART;
        libc::sigaction(libc::SIGALRM, &sa, null_mut());
    }
    set_timer(1);
}

fn clear_progress_signal() {
    if PROGRESS_TESTING.load(Relaxed) {
        return;
    }
    set_timer(0);
    // SAFETY: ignoring a signal needs no handler.
    unsafe { libc::signal(libc::SIGALRM, libc::SIG_IGN) };
    PROGRESS_UPDATE.store(false, Relaxed);
}

fn is_foreground_fd(fd: i32) -> bool {
    // SAFETY: plain queries.
    unsafe {
        let tpgrp = libc::tcgetpgrp(fd);
        tpgrp < 0 || tpgrp == libc::getpgid(0)
    }
}

/// `term_columns()` belongs to pager.c, which is not ported yet; use that
/// function once it exists. `setup_pager()` exports its value as `COLUMNS`, so
/// both agree.
fn term_columns() -> usize {
    static COLUMNS: OnceLock<usize> = OnceLock::new();
    *COLUMNS.get_or_init(|| {
        if let Some(n) = getenv("COLUMNS").map(|v| crate::cstdlib::atoi(&v)).filter(|&n| n > 0) {
            return n as usize;
        }
        // SAFETY: TIOCGWINSZ fills in the winsize, which is valid when zeroed.
        unsafe {
            let mut ws: libc::winsize = std::mem::zeroed();
            if libc::ioctl(1, libc::TIOCGWINSZ, &mut ws) == 0 && ws.ws_col != 0 {
                return usize::from(ws.ws_col);
            }
        }
        80
    })
}

/// 1024ths of a second: `x * 1024 / 10^9` as `(x * 4398) >> 32`.
fn misecs(ns: u64) -> u32 {
    (ns.wrapping_mul(4398) >> 32) as u32
}

fn throughput_string(buf: &mut Vec<u8>, total: u64, rate: u32) {
    buf.clear();
    buf.extend_from_slice(b", ");
    add_humanised_bytes(buf, total as i64, false);
    buf.extend_from_slice(b" | ");
    add_humanised_bytes(buf, i64::from(rate.wrapping_mul(1024)), true);
}

impl Progress {
    fn show(&mut self, n: u64, done: Option<&str>) {
        let last_count_len = self.counters_sb.len();
        let update = PROGRESS_UPDATE.swap(false, Relaxed);
        if self.delay != 0 {
            if !update {
                return;
            }
            self.delay -= 1;
            if self.delay != 0 {
                return;
            }
        }
        self.last_value = Some(n);
        let tp = self.throughput.as_ref().map_or(&b""[..], |t| &t.display);
        if let Some(percent) = n.wrapping_mul(100).checked_div(self.total) {
            let percent = percent as u32;
            if Some(percent) == self.last_percent && !update {
                return;
            }
            self.last_percent = Some(percent);
            self.counters_sb.clear();
            addf!(self.counters_sb, "{:3}% ({}/{}){}", percent, n, self.total, b(tp));
        } else if update {
            self.counters_sb.clear();
            addf!(self.counters_sb, "{}{}", n, b(tp));
        } else {
            return;
        }
        if !is_foreground_fd(2) && done.is_none() {
            return;
        }
        let counters = b(&self.counters_sb);
        let eol = done.unwrap_or("\r");
        let len = self.counters_sb.len();
        let clear_len = if len < last_count_len { last_count_len - len + 1 } else { 0 };
        // The "+ 2" accounts for the ": ".
        let progress_line_len = self.title_len + len + 2;
        let cols = term_columns();
        if self.split {
            eprintf!("  {}{:>clear_len$}", counters, b(eol));
        } else if done.is_none() && cols < progress_line_len {
            let clear_len = if self.title_len + 1 < cols { cols - self.title_len - 1 } else { 0 };
            eprintf!("{}:{:clear_len$}\n  {}{}", self.title, "", counters, eol);
            self.split = true;
        } else {
            eprintf!("{}: {}{:>clear_len$}", self.title, counters, b(eol));
        }
    }

    fn getnanotime(&self) -> u64 {
        if PROGRESS_TESTING.load(Relaxed) {
            self.start_ns.wrapping_add(PROGRESS_TEST_NS.load(Relaxed))
        } else {
            getnanotime()
        }
    }

    /// `display_throughput()`
    pub fn throughput(&mut self, total: u64) {
        let now_ns = self.getnanotime();
        let Some(tp) = &mut self.throughput else {
            self.throughput = Some(Box::new(Throughput {
                curr_total: total,
                prev_total: total,
                prev_ns: now_ns,
                avg_bytes: 0,
                avg_misecs: 0,
                last_bytes: [0; TP_IDX_MAX],
                last_misecs: [0; TP_IDX_MAX],
                idx: 0,
                display: Vec::new(),
            }));
            return;
        };
        tp.curr_total = total;
        // Only update the throughput every 0.5 s.
        let elapsed = now_ns.wrapping_sub(tp.prev_ns);
        if elapsed <= 500_000_000 {
            return;
        }
        // bytes / 1024ths of a second gives KiB/s.
        let misecs = misecs(elapsed);
        let count = total.wrapping_sub(tp.prev_total) as u32;
        tp.prev_total = total;
        tp.prev_ns = now_ns;
        tp.avg_bytes = tp.avg_bytes.wrapping_add(count);
        tp.avg_misecs = tp.avg_misecs.wrapping_add(misecs);
        let rate = tp.avg_bytes / tp.avg_misecs;
        tp.avg_bytes = tp.avg_bytes.wrapping_sub(tp.last_bytes[tp.idx]);
        tp.avg_misecs = tp.avg_misecs.wrapping_sub(tp.last_misecs[tp.idx]);
        tp.last_bytes[tp.idx] = count;
        tp.last_misecs[tp.idx] = misecs;
        tp.idx = (tp.idx + 1) % TP_IDX_MAX;
        throughput_string(&mut tp.display, total, rate);
        if let Some(last) = self.last_value
            && PROGRESS_UPDATE.load(Relaxed)
        {
            self.show(last, None);
        }
    }

    /// `display_progress()`
    pub fn display(&mut self, n: u64) {
        self.show(n, None);
    }

    fn force_last_update(&mut self, last_value: u64, msg: &str) {
        let now_ns = self.getnanotime();
        if let Some(tp) = &mut self.throughput {
            let misecs = misecs(now_ns.wrapping_sub(self.start_ns));
            let rate = (tp.curr_total / u64::from(misecs.max(1))) as u32;
            throughput_string(&mut tp.display, tp.curr_total, rate);
        }
        PROGRESS_UPDATE.store(true, Relaxed);
        self.show(last_value, Some(&format!(", {msg}.\n")));
    }

    /// `stop_progress_msg()`
    pub fn stop_msg(mut self, msg: &str) {
        if self.sparse && self.last_value != Some(self.total) {
            self.display(self.total);
        }
        if let Some(last) = self.last_value {
            self.force_last_update(last, msg);
        }
        let id = Some(self.repo_id.load(Relaxed));
        trace2::data_intmax_id("progress", id, "total_objects", self.total as i64);
        if let Some(tp) = &self.throughput {
            trace2::data_intmax_id("progress", id, "total_bytes", tp.curr_total as i64);
        }
        trace2::region_leave_id("progress", &self.title, id);
        clear_progress_signal();
    }

    /// `stop_progress()`
    pub fn stop(self) {
        self.stop_msg("done");
    }
}

fn start_progress_delay(r: &'static Repository, title: &str, total: u64, delay: u64, sparse: bool) -> Progress {
    let progress = Progress {
        repo_id: &r.trace2_repo_id,
        title: title.to_owned(),
        last_value: None,
        total,
        last_percent: None,
        delay,
        sparse,
        throughput: None,
        start_ns: getnanotime(),
        counters_sb: Vec::new(),
        title_len: utf8_strwidth(title.as_bytes()) as usize,
        split: false,
    };
    set_progress_signal();
    trace2::region_enter("progress", title, Some(r));
    progress
}

fn get_default_delay() -> u64 {
    static DELAY: OnceLock<u64> = OnceLock::new();
    *DELAY.get_or_init(|| git_env_ulong("GIT_PROGRESS_DELAY", 1))
}

/// Shows nothing until `GIT_PROGRESS_DELAY` seconds have passed.
pub fn start_delayed_progress(r: &'static Repository, title: &str, total: u64) -> Progress {
    start_progress_delay(r, title, total, get_default_delay(), false)
}

pub fn start_progress(r: &'static Repository, title: &str, total: u64) -> Progress {
    start_progress_delay(r, title, total, 0, false)
}

/// "Sparse" means that the caller samples when to call
/// [`Progress::display`] and might not call it for the last value; stopping
/// then forces the done message to show 100%.
pub fn start_sparse_progress(r: &'static Repository, title: &str, total: u64) -> Progress {
    start_progress_delay(r, title, total, 0, true)
}

pub fn start_delayed_sparse_progress(r: &'static Repository, title: &str, total: u64) -> Progress {
    start_progress_delay(r, title, total, get_default_delay(), true)
}
