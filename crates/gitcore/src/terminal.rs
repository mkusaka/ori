//! Reading from the terminal without echo. Ported from compat/terminal.c, for
//! systems with /dev/tty.

use crate::gettext::Translated;
use crate::run_command::{ChildProcess, pipe_command};
use crate::stdio::Stream;
use crate::usage::{errno, set_errno};
use crate::wrapper::{close, write_in_full};
use crate::{sigchain, stdio, strbuf};
use std::cell::UnsafeCell;
use std::collections::HashSet;
use std::mem::{MaybeUninit, zeroed};
use std::ptr::{null, null_mut};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering::SeqCst};

/// Save input and output settings
pub const SAVE_TERM_DUPLEX: u32 = 1 << 0;
/// Save stdin rather than /dev/tty (fails if stdin is not a terminal)
pub const SAVE_TERM_STDIN: u32 = 1 << 1;

/// The messages of the signal handlers, translated before those are installed.
static BACKGROUND_RESUME_MSG: OnceLock<Translated> = OnceLock::new();
static RESTORE_ERROR_MSG: OnceLock<Translated> = OnceLock::new();

struct SavedTerm(UnsafeCell<MaybeUninit<libc::termios>>);
// SAFETY: only `save_term` writes it, on the thread that uses the terminal and
// before any handler that reads it is installed.
unsafe impl Sync for SavedTerm {}

static OLD_TERM: SavedTerm = SavedTerm(UnsafeCell::new(MaybeUninit::uninit()));
/// -1 unless `OLD_TERM` is initialised.
static TERM_FD: AtomicI32 = AtomicI32::new(-1);
static TERM_FD_NEEDS_CLOSING: AtomicBool = AtomicBool::new(false);
static JOB_SIGNALS: AtomicBool = AtomicBool::new(false);
static TTOU_RECEIVED: AtomicBool = AtomicBool::new(false);

/// Async-signal-safe.
fn write_err(msg: &OnceLock<Translated>) {
    let Some(msg) = msg.get() else { return };
    _ = write_in_full(2, b"error: ");
    _ = write_in_full(2, &msg.0);
    _ = write_in_full(2, b"\n");
}

/// Async-signal-safe.
fn set_term(t: *const libc::termios) -> bool {
    // SAFETY: the callers pass initialised settings.
    unsafe { libc::tcsetattr(TERM_FD.load(SeqCst), libc::TCSAFLUSH, t) == 0 }
}

fn sigset(signals: &[i32]) -> libc::sigset_t {
    // SAFETY: sigemptyset initialises the set, sigaddset changes it.
    unsafe {
        let mut mask = zeroed();
        libc::sigemptyset(&mut mask);
        signals.iter().for_each(|&s| _ = libc::sigaddset(&mut mask, s));
        mask
    }
}

fn action(handler: libc::sighandler_t, mask: libc::sigset_t, flags: i32) -> libc::sigaction {
    // SAFETY: all-zero is a valid sigaction.
    let mut sa: libc::sigaction = unsafe { zeroed() };
    sa.sa_sigaction = handler;
    sa.sa_mask = mask;
    sa.sa_flags = flags;
    sa
}

/// Installs `sa` and returns the previous action. Async-signal-safe.
fn sigaction(signo: i32, sa: Option<&libc::sigaction>) -> libc::sigaction {
    // SAFETY: both pointers are valid or null; handlers come from this module
    // or from an earlier sigaction().
    unsafe {
        let mut old = zeroed();
        libc::sigaction(signo, sa.map_or(null(), |sa| sa), &mut old);
        old
    }
}

fn sigprocmask(how: i32, mask: &libc::sigset_t) {
    // SAFETY: the set is initialised.
    unsafe { libc::sigprocmask(how, mask, null_mut()) };
}

/// Stops the process with the default action of `signo`, from its handler.
fn stop_here(signo: i32) {
    let old = sigaction(signo, Some(&action(libc::SIG_DFL, sigset(&[]), 0)));
    // SAFETY: raise is async-signal-safe.
    unsafe { libc::raise(signo) };
    let mask = sigset(&[signo]);
    sigprocmask(libc::SIG_UNBLOCK, &mask);
    // Stopped here
    sigprocmask(libc::SIG_BLOCK, &mask);
    sigaction(signo, Some(&old));
}

extern "C" fn restore_term_on_signal(sig: i32) {
    restore_term();
    // restore_term() pops the handlers.
    // SAFETY: raise is async-signal-safe.
    unsafe { libc::raise(sig) };
}

extern "C" fn print_background_resume_msg(signo: i32) {
    let saved_errno = errno();
    TTOU_RECEIVED.store(true, SeqCst);
    write_err(&BACKGROUND_RESUME_MSG);
    stop_here(signo);
    set_errno(saved_errno);
}

extern "C" fn restore_terminal_on_suspend(signo: i32) {
    let saved_errno = errno();
    let mut t = MaybeUninit::<libc::termios>::uninit();
    // SAFETY: tcgetattr only writes to `t`.
    let can_restore = unsafe { libc::tcgetattr(TERM_FD.load(SeqCst), t.as_mut_ptr()) } >= 0;
    if !set_term(OLD_TERM.0.get().cast()) {
        write_err(&RESTORE_ERROR_MSG);
    }
    stop_here(signo);
    if !can_restore {
        write_err(&RESTORE_ERROR_MSG);
        set_errno(saved_errno);
        return;
    }
    // If we resume in the background then we receive SIGTTOU when calling
    // tcsetattr() below. Set up a handler to print an error message in that
    // case.
    let mask = sigset(&[libc::SIGTTOU]);
    let handler = print_background_resume_msg as *const () as libc::sighandler_t;
    let old_mask = sigaction(signo, None).sa_mask;
    let old = sigaction(libc::SIGTTOU, Some(&action(handler, old_mask, libc::SA_RESTART)));
    loop {
        TTOU_RECEIVED.store(false, SeqCst);
        sigprocmask(libc::SIG_UNBLOCK, &mask);
        let ok = set_term(t.as_ptr());
        sigprocmask(libc::SIG_BLOCK, &mask);
        if TTOU_RECEIVED.load(SeqCst) {
            continue;
        }
        if !ok {
            write_err(&RESTORE_ERROR_MSG);
        }
        break;
    }
    sigaction(libc::SIGTTOU, Some(&old));
    set_errno(saved_errno);
}

fn reset_job_signals() {
    if JOB_SIGNALS.swap(false, SeqCst) {
        for sig in [libc::SIGTTIN, libc::SIGTTOU, libc::SIGTSTP] {
            // SAFETY: restores the default disposition.
            unsafe { libc::signal(sig, libc::SIG_DFL) };
        }
    }
}

fn close_term_fd() {
    let fd = TERM_FD.load(SeqCst);
    if TERM_FD_NEEDS_CLOSING.swap(false, SeqCst) {
        close(fd);
    }
    TERM_FD.store(-1, SeqCst);
}

/// Restores what [`save_term`] saved, if anything. Async-signal-safe.
pub fn restore_term() {
    if TERM_FD.load(SeqCst) < 0 {
        return;
    }
    set_term(OLD_TERM.0.get().cast());
    close_term_fd();
    sigchain::pop_common();
    reset_job_signals();
}

/// Saves the terminal attributes for [`restore_term`], which has to follow
/// every success. Also restores them when the process is killed or stopped.
pub fn save_term(flags: u32) -> bool {
    let stdin = flags & SAVE_TERM_STDIN != 0;
    let mut fd = TERM_FD.load(SeqCst);
    if fd < 0 {
        // SAFETY: plain open() of a literal path.
        fd = if stdin { 0 } else { unsafe { libc::open(c"/dev/tty".as_ptr(), libc::O_RDWR) } };
    }
    if fd < 0 {
        return false;
    }
    TERM_FD_NEEDS_CLOSING.store(!stdin, SeqCst);
    // SAFETY: tcgetattr writes to memory that nobody else accesses now.
    if unsafe { libc::tcgetattr(fd, OLD_TERM.0.get().cast()) } < 0 {
        let e = errno();
        TERM_FD.store(fd, SeqCst);
        close_term_fd();
        set_errno(e);
        return false;
    }
    TERM_FD.store(fd, SeqCst);
    sigchain::push_common(restore_term_on_signal);
    // If job control is disabled then the shell will have set the disposition
    // of SIGTSTP to SIG_IGN.
    if sigaction(libc::SIGTSTP, None).sa_sigaction == libc::SIG_IGN {
        return true;
    }
    BACKGROUND_RESUME_MSG.get_or_init(|| tr!("cannot resume in the background, please use 'fg' to resume"));
    RESTORE_ERROR_MSG.get_or_init(|| tr!("cannot restore terminal settings"));
    JOB_SIGNALS.store(true, SeqCst);
    let jobs = [libc::SIGTSTP, libc::SIGTTIN, libc::SIGTTOU];
    let handler = restore_terminal_on_suspend as *const () as libc::sighandler_t;
    let sa = action(handler, sigset(&jobs), libc::SA_RESTART);
    for sig in jobs {
        sigaction(sig, Some(&sa));
    }
    true
}

fn disable_bits(flags: u32, bits: libc::tcflag_t) -> bool {
    if !save_term(flags) {
        return false;
    }
    // SAFETY: save_term() initialised it.
    let mut t = unsafe { *OLD_TERM.0.get().cast::<libc::termios>() };
    t.c_lflag &= !bits;
    if bits & libc::ICANON != 0 {
        t.c_cc[libc::VMIN] = 1;
        t.c_cc[libc::VTIME] = 0;
    }
    if set_term(&t) {
        return true;
    }
    let e = errno();
    sigchain::pop_common();
    reset_job_signals();
    close_term_fd();
    set_errno(e);
    false
}

/// On macos it is not possible to use poll() with a terminal so use select
/// instead.
fn getchar_with_timeout(timeout_ms: i32) -> Option<u8> {
    loop {
        // SAFETY: the sets and the time are local and initialised.
        let res = unsafe {
            let mut tv = libc::timeval {
                tv_sec: (timeout_ms / 1000).into(),
                tv_usec: ((timeout_ms % 1000) * 1000) as libc::suseconds_t,
            };
            let mut readfds = zeroed();
            libc::FD_ZERO(&mut readfds);
            libc::FD_SET(0, &mut readfds);
            libc::select(1, &mut readfds, null_mut(), null_mut(), if timeout_ms >= 0 { &mut tv } else { null_mut() })
        };
        match res {
            0 => return None,
            n if n > 0 => return stdio::stdin().getc(),
            _ if errno() == libc::EINTR => (),
            _ => return None,
        }
    }
}

fn open_tty(flags: i32) -> Option<Stream> {
    // SAFETY: plain open() of a literal path.
    let fd = unsafe { libc::open(c"/dev/tty".as_ptr(), flags) };
    (fd >= 0).then(|| Stream::from_fd(fd))
}

/// Asks on the terminal itself. Returns `None` with `errno` on failure.
pub fn git_terminal_prompt(prompt: &[u8], echo: bool) -> Option<Vec<u8>> {
    let mut input = open_tty(libc::O_RDONLY)?;
    let mut output = open_tty(libc::O_WRONLY)?;
    if !echo && !disable_bits(0, libc::ECHO) {
        return None;
    }
    output.write(prompt);
    output.flush();
    let mut buf = Vec::new();
    let read = strbuf::getdelim(&mut buf, &mut input, b'\n');
    if !echo {
        output.putc(b'\n');
        output.flush();
    }
    restore_term();
    read.then_some(buf)
}

/// Whether the terminal capabilities contain this escape sequence.
///
/// To avoid depending on ncurses or other platform-specific libraries, we rely
/// on the presence of the `infocmp` executable to do the job for us (failing
/// silently if the program is not available or refused to run).
fn is_known_escape_sequence(sequence: &[u8]) -> bool {
    static SEQUENCES: OnceLock<HashSet<Vec<u8>>> = OnceLock::new();
    let sequences = SEQUENCES.get_or_init(|| {
        let mut cp = ChildProcess::new();
        cp.args(["infocmp", "-L", "-1"]);
        let mut buf = Vec::new();
        if pipe_command(&mut cp, None, Some((&mut buf, 0)), None) != 0 {
            buf.clear();
        }
        let sequence = |line: &[u8]| {
            let value = &line[line.iter().position(|&c| c == b'=')? + 1..];
            let rest = value.strip_prefix(b"\\E")?;
            let end = rest.iter().position(|&c| c == b',').unwrap_or(rest.len());
            Some([b"^[", &rest[..end]].concat())
        };
        buf.split(|&c| c == b'\n').filter_map(sequence).collect()
    });
    sequences.contains(sequence)
}

/// Reads a single keystroke from standard input, without echoing it. Escape
/// sequences start with `^[`. Returns false at the end of the input.
///
/// The caller should make standard input unbuffered, as this waits on the
/// descriptor.
pub fn read_key_without_echo(buf: &mut Vec<u8>) -> bool {
    static WARNING_DISPLAYED: AtomicBool = AtomicBool::new(false);
    if WARNING_DISPLAYED.load(SeqCst) || !disable_bits(SAVE_TERM_STDIN, libc::ICANON | libc::ECHO) {
        if !WARNING_DISPLAYED.swap(true, SeqCst) {
            warning!("reading single keystrokes not supported on this platform; reading line instead");
        }
        return strbuf::getline(buf, &mut stdio::stdin());
    }
    buf.clear();
    let ch = stdio::stdin().getc();
    match ch {
        // We are most likely looking at an Escape sequence. Let's try to read
        // more bytes, waiting at most half a second, assuming that the
        // sequence is complete if we did not receive any byte within that
        // time. Known sequences end without waiting.
        Some(b'\x1b') => {
            buf.extend_from_slice(b"^[");
            while !is_known_escape_sequence(buf) {
                match getchar_with_timeout(500) {
                    Some(ch) => buf.push(ch),
                    None => break,
                }
            }
        }
        Some(ch) => buf.push(ch),
        None => (),
    }
    restore_term();
    ch.is_some()
}
