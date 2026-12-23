//! Sending output through a pager. Ported from pager.c.

use crate::alias::split_cmdline;
use crate::color::is_terminal_dumb;
use crate::config::{git_config_string, read_early_config};
use crate::cstdlib::atoi;
use crate::parse::{git_env_bool, git_parse_maybe_bool};
use crate::repository::Repository;
use crate::run_command::{ChildProcess, finish_command, finish_command_in_signal, start_command};
use crate::usage::b;
use crate::wrapper::{close, getenv, setenv, unsetenv};
use crate::{sigchain, stdio};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering::SeqCst};
use std::sync::{Once, OnceLock};

const DEFAULT_PAGER: &[u8] = b"less";
const PAGER_ENV: &[u8] = b"LESS=FRX LV=-c";

thread_local! {
    static PAGER_PROCESS: Cell<Option<ChildProcess>> = const { Cell::new(None) };
}
static PAGER_PID: AtomicI32 = AtomicI32::new(0);
static PAGER_TRACE2_ID: AtomicI32 = AtomicI32::new(-1);
static PAGER_US_START: AtomicU64 = AtomicU64::new(0);
static OLD_FD1: AtomicI32 = AtomicI32::new(-1);
static OLD_FD2: AtomicI32 = AtomicI32::new(-1);

/// Is the value coming back from term_columns() just a guess?
static TERM_COLUMNS_GUESSED: AtomicBool = AtomicBool::new(false);

pub fn isatty(fd: i32) -> bool {
    // SAFETY: isatty only inspects the descriptor.
    unsafe { libc::isatty(fd) != 0 }
}

fn dup(fd: i32) -> i32 {
    // SAFETY: plain system call.
    unsafe { libc::dup(fd) }
}

fn dup2(from: i32, to: i32) {
    // SAFETY: the callers replace standard streams on purpose.
    unsafe { libc::dup2(from, to) };
}

/// Async-signal-safe.
fn close_pager_fds() {
    // signal EOF to pager
    close(1);
    if OLD_FD2.load(SeqCst) != -1 {
        close(2);
    }
}

fn finish_pager_in_signal() {
    let us_start = PAGER_US_START.load(SeqCst);
    finish_command_in_signal(PAGER_PID.load(SeqCst), PAGER_TRACE2_ID.load(SeqCst), us_start);
}

fn finish_pager() {
    stdio::flush_stdout();
    close_pager_fds();
    match PAGER_PROCESS.take() {
        Some(mut process) => _ = finish_command(&mut process),
        // The process exits in another thread than the one that started it.
        None => finish_pager_in_signal(),
    }
}

fn wait_for_pager_atexit() {
    if OLD_FD1.load(SeqCst) != -1 {
        finish_pager();
    }
}

pub fn wait_for_pager() {
    if OLD_FD1.load(SeqCst) == -1 {
        return;
    }
    finish_pager();
    sigchain::pop_common();
    unsetenv("GIT_PAGER_IN_USE");
    for (old_fd, fd) in [(&OLD_FD1, 1), (&OLD_FD2, 2)] {
        let old = old_fd.swap(-1, SeqCst);
        if old != -1 {
            dup2(old, fd);
            close(old);
        }
    }
}

extern "C" fn wait_for_pager_signal(signo: i32) {
    if OLD_FD1.load(SeqCst) == -1 {
        return;
    }
    close_pager_fds();
    finish_pager_in_signal();
    sigchain::pop_and_raise(signo);
}

pub fn git_pager(r: &'static Repository, stdout_is_tty: bool) -> Option<Vec<u8>> {
    if !stdout_is_tty {
        return None;
    }
    let pager = getenv("GIT_PAGER")
        .or_else(|| {
            let configured = &r.cfg().pager_program;
            if configured.borrow().is_none() {
                let mut program = None;
                read_early_config(Some(r), &mut |var, value, _| {
                    if var == b"core.pager" { git_config_string(&mut program, var, value) } else { 0 }
                });
                *configured.borrow_mut() = program;
            }
            configured.borrow().clone()
        })
        .or_else(|| getenv("PAGER"))
        .unwrap_or_else(|| DEFAULT_PAGER.to_vec());
    (!pager.is_empty() && pager != b"cat").then_some(pager)
}

pub fn prepare_pager_args(pager_process: &mut ChildProcess, pager: &[u8]) {
    pager_process.arg(pager);
    pager_process.use_shell = true;
    let settings = split_cmdline(PAGER_ENV).unwrap_or_else(|e| die!("malformed build-time PAGER_ENV: {}", e));
    for setting in settings {
        let name = setting.split(|&c| c == b'=').next().and_then(|name| std::str::from_utf8(name).ok());
        if name.is_some_and(|name| getenv(name).is_none()) {
            pager_process.env.push(setting);
        }
    }
    pager_process.trace2_child_class = Some("pager");
}

pub fn setup_pager(r: &'static Repository) {
    static ONCE: Once = Once::new();
    let Some(pager) = git_pager(r, isatty(1)) else { return };

    // After we redirect standard output, we won't be able to use an ioctl
    // to get the terminal size. Let's grab it now, and then set $COLUMNS
    // to communicate it to any sub-processes.
    let columns = term_columns();
    if !TERM_COLUMNS_GUESSED.load(SeqCst) && getenv("COLUMNS").is_none() {
        setenv("COLUMNS", columns.to_string().as_bytes());
    }
    setenv("GIT_PAGER_IN_USE", b"true");

    // spawn the pager
    let mut process = ChildProcess::new();
    prepare_pager_args(&mut process, &pager);
    process.in_ = -1;
    process.env.push(b"GIT_PAGER_IN_USE".to_vec());
    if start_command(&mut process) != 0 {
        die!("unable to execute pager '{}'", b(&pager));
    }

    // original process continues, but writes to the pipe
    PAGER_PID.store(process.pid, SeqCst);
    PAGER_TRACE2_ID.store(process.trace2_child_id, SeqCst);
    PAGER_US_START.store(process.trace2_child_us_start, SeqCst);
    OLD_FD1.store(dup(1), SeqCst);
    dup2(process.in_, 1);
    if isatty(2) {
        OLD_FD2.store(dup(2), SeqCst);
        dup2(process.in_, 2);
    }
    close(process.in_);
    PAGER_PROCESS.set(Some(process));

    sigchain::push_common(wait_for_pager_signal);
    ONCE.call_once(|| stdio::atexit(wait_for_pager_atexit));
}

pub fn pager_in_use() -> bool {
    git_env_bool("GIT_PAGER_IN_USE", false)
}

/// Return cached value (if set) or $COLUMNS environment variable (if
/// set and positive) or ioctl(1, TIOCGWINSZ).ws_col (if positive),
/// and default to 80 if all else fails.
pub fn term_columns() -> i32 {
    static AT_STARTUP: OnceLock<i32> = OnceLock::new();
    *AT_STARTUP.get_or_init(|| {
        if let Some(columns) = getenv("COLUMNS").map(|c| atoi(&c)).filter(|&c| c > 0) {
            return columns;
        }
        // SAFETY: an all-zero winsize is valid, and the ioctl fills it in.
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        // SAFETY: `ws` is valid for writes.
        if unsafe { libc::ioctl(1, libc::TIOCGWINSZ, &raw mut ws) } == 0 && ws.ws_col != 0 {
            return i32::from(ws.ws_col);
        }
        TERM_COLUMNS_GUESSED.store(true, SeqCst);
        80
    })
}

/// Clear the entire line, leave cursor in first column.
pub fn term_clear_line() {
    if !isatty(2) {
        return;
    }
    if is_terminal_dumb() {
        // Fall back to print a terminal width worth of space
        // characters (hoping that the terminal is still as wide
        // as it was upon the first call to term_columns()).
        eprintf!("\r{:1$}\r", "", term_columns() as usize);
    } else {
        // On non-dumb terminals use an escape sequence to clear
        // the whole line, no matter how wide the terminal.
        eprintf!("\r\x1b[K");
    }
}

/// How many columns do we need to show this number in decimal?
pub fn decimal_width(number: u64) -> usize {
    number.checked_ilog10().unwrap_or(0) as usize + 1
}

/// Whether the configuration wants a pager for `cmd`; `None` if it does not say.
pub fn check_pager_config(r: &'static Repository, cmd: &[u8]) -> Option<bool> {
    let mut want = None;
    let mut program = None;
    read_early_config(Some(r), &mut |var, value, _| {
        if var.strip_prefix(b"pager.") == Some(cmd) {
            let flag = git_parse_maybe_bool(value);
            want = Some(flag.unwrap_or(true));
            if flag.is_none() {
                program = value.map(<[u8]>::to_vec);
            }
        }
        0
    });
    if program.is_some() {
        *r.cfg().pager_program.borrow_mut() = program;
    }
    want
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths() {
        for (n, width) in [(0, 1), (9, 1), (10, 2), (99, 2), (100, 3), (u64::MAX, 20)] {
            assert_eq!(decimal_width(n), width, "{n}");
        }
    }
}
