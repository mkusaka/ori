//! Error reporting. Ported from usage.c.
//!
//! C's `%s` copies arbitrary bytes, while Rust formatting only carries UTF-8.
//! [`b`] therefore maps every byte that is not part of valid UTF-8 to a
//! character in a reserved range, and [`crate::strbuf::addf`] maps it back, so
//! formatting through these helpers is lossless.

use crate::ctype::iscntrl;
use crate::gettext::{Msg, Translated, gettext, plural, recorded_format};
use crate::wrapper::write_in_full;
use crate::{stdio, trace2};
use std::borrow::Cow;
use std::cell::RefCell;
use std::fmt;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};

const RAW_BASE: u32 = 0x10_FF00;

/// Displays bytes losslessly when the sink is `strbuf::addf`.
#[derive(Clone, Copy)]
pub struct B<'a>(&'a [u8]);

pub fn b<T: AsRef<[u8]> + ?Sized>(bytes: &T) -> B<'_> {
    B(bytes.as_ref())
}

fn raw_char(byte: u8) -> char {
    char::from_u32(RAW_BASE + u32::from(byte)).expect("reserved range is valid")
}

impl fmt::Display for B<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use fmt::Write;
        if f.width().is_some() || f.precision().is_some() {
            // C pads and truncates by bytes.
            let max = f.precision().unwrap_or(usize::MAX).min(self.0.len());
            let body = &self.0[..max];
            let pad = f.width().unwrap_or(0).saturating_sub(body.len());
            let right = matches!(f.align(), Some(fmt::Alignment::Right));
            for _ in 0..if right { pad } else { 0 } {
                f.write_char(' ')?;
            }
            write!(f, "{}", B(body))?;
            for _ in 0..if right { 0 } else { pad } {
                f.write_char(' ')?;
            }
            return Ok(());
        }
        for chunk in self.0.utf8_chunks() {
            let mut rest = chunk.valid();
            while let Some(pos) = rest.find(|c| c as u32 >= RAW_BASE) {
                let (head, tail) = rest.split_at(pos);
                f.write_str(head)?;
                let len = tail.chars().next().map_or(0, char::len_utf8);
                for &byte in &tail.as_bytes()[..len] {
                    f.write_char(raw_char(byte))?;
                }
                rest = &tail[len..];
            }
            f.write_str(rest)?;
            for &byte in chunk.invalid() {
                f.write_char(raw_char(byte))?;
            }
        }
        Ok(())
    }
}

/// Appends formatted text, restoring raw bytes produced by [`B`].
pub(crate) fn push_decoded(out: &mut Vec<u8>, s: &str) {
    if s.is_ascii() {
        out.extend_from_slice(s.as_bytes());
        return;
    }
    let mut rest = s;
    while let Some(pos) = rest.find(|c| c as u32 >= RAW_BASE) {
        let (head, tail) = rest.split_at(pos);
        out.extend_from_slice(head.as_bytes());
        let c = tail.chars().next().expect("find() returned a character");
        out.push((c as u32 - RAW_BASE) as u8);
        rest = &tail[c.len_utf8()..];
    }
    out.extend_from_slice(rest.as_bytes());
}

pub fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

pub fn set_errno(e: i32) {
    // SAFETY: the errno location is always valid for the calling thread.
    unsafe {
        #[cfg(target_os = "macos")]
        {
            *libc::__error() = e;
        }
        #[cfg(target_os = "linux")]
        {
            *libc::__errno_location() = e;
        }
    }
}

pub fn strerror(e: i32) -> String {
    // SAFETY: strerror returns a valid NUL-terminated string.
    // The system may translate it, so that it is in the charset of the locale.
    b(unsafe { std::ffi::CStr::from_ptr(libc::strerror(e)) }.to_bytes()).to_string()
}

/// `strerror()` for an error of the standard library.
pub fn io_strerror(e: &std::io::Error) -> String {
    strerror(e.raw_os_error().unwrap_or(libc::EAGAIN))
}

fn render(args: fmt::Arguments<'_>) -> Vec<u8> {
    let mut v = Vec::new();
    crate::strbuf::addf(&mut v, args);
    v
}

/// `vfreportf()`: one sanitized, truncated line written with a single write.
fn freport(fd: i32, prefix: &str, msg: &[u8]) {
    const MAX: usize = 4096;
    let mut line = gettext(prefix.as_bytes()).into_owned();
    let start = line.len();
    let msg = &msg[..msg.iter().position(|&c| c == 0).unwrap_or(msg.len())];
    line.extend_from_slice(&msg[..msg.len().min((MAX - 1).saturating_sub(start))]);
    for c in &mut line[start..] {
        if iscntrl(*c) && *c != b'\t' && *c != b'\n' {
            *c = b'?';
        }
    }
    line.push(b'\n');
    if fd == 2 {
        stdio::flush_stderr();
    }
    let _ = write_in_full(fd, &line);
}

pub type ReportFn = fn(&[u8]);

static DIE_ROUTINE: Mutex<Option<fn(&[u8]) -> !>> = Mutex::new(None);
static ERROR_ROUTINE: Mutex<Option<ReportFn>> = Mutex::new(None);
static WARN_ROUTINE: Mutex<Option<ReportFn>> = Mutex::new(None);
static DIE_IS_RECURSING: Mutex<Option<fn() -> bool>> = Mutex::new(None);
static DYING: AtomicUsize = AtomicUsize::new(0);
static BUG_CALLED: AtomicBool = AtomicBool::new(false);
static BUG_EXIT_CODE: AtomicI32 = AtomicI32::new(0);

fn get<T: Copy>(slot: &Mutex<Option<T>>) -> Option<T> {
    *slot.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn set_die_routine(f: Option<fn(&[u8]) -> !>) {
    *DIE_ROUTINE.lock().unwrap_or_else(|e| e.into_inner()) = f;
}

pub fn set_die_is_recursing_routine(f: fn() -> bool) {
    *DIE_IS_RECURSING.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
}

pub fn set_error_routine(f: Option<ReportFn>) -> Option<ReportFn> {
    std::mem::replace(&mut *ERROR_ROUTINE.lock().unwrap_or_else(|e| e.into_inner()), f)
}

pub fn set_warn_routine(f: Option<ReportFn>) -> Option<ReportFn> {
    std::mem::replace(&mut *WARN_ROUTINE.lock().unwrap_or_else(|e| e.into_inner()), f)
}

fn die_is_recursing() -> bool {
    if let Some(f) = get(&DIE_IS_RECURSING) {
        return f();
    }
    const RECURSION_LIMIT: usize = 1024;
    let n = DYING.fetch_add(1, Ordering::Relaxed) + 1;
    if n > RECURSION_LIMIT {
        return true;
    }
    if n == 2 {
        warning_fmt(format_args!("die() called many times. Recursion error or racy threaded death!"));
    }
    false
}

fn fmt_of(args: &fmt::Arguments<'_>) -> Cow<'static, str> {
    args.as_str().map_or(Cow::Borrowed("%s"), |s| Cow::Owned(s.replace('%', "%%")))
}

thread_local! {
    /// The C format of the message that is being passed to a routine.
    static CURRENT_FMT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    /// That of the next report, see [`set_c_format`].
    static NEXT_FMT: RefCell<Option<Vec<u8>>> = const { RefCell::new(None) };
}

/// Sets the C format for the report that comes next, for trace2, where the
/// format there cannot tell. It has to be untranslated.
pub fn set_c_format(fmt: impl fmt::Display) {
    if trace2::is_enabled() {
        NEXT_FMT.set(Some(recorded_format(&fmt.to_string(), false)));
    }
}

fn trace_error(msg: &[u8]) {
    if trace2::is_enabled() {
        let fmt = CURRENT_FMT.with_borrow(Vec::clone);
        trace2::cmd_error(&fmt, msg);
    }
}

/// Records the format of a report. With an error number, it is that of
/// `fmt_with_err()`.
fn set_fmt(fmt: &str, translated: bool, e: Option<i32>) {
    if !trace2::is_enabled() {
        return;
    }
    let mut fmt = NEXT_FMT.take().unwrap_or_else(|| recorded_format(fmt, translated));
    if let Some(e) = e {
        crate::strbuf::addf(&mut fmt, format_args!(": {}", strerror(e).replace('%', "%%")));
    }
    CURRENT_FMT.set(fmt);
}

/// Translates a message, and records its format for trace2.
fn translate(msg: &Msg<'_>) -> Vec<u8> {
    set_fmt(msg.format, true, None);
    msg.translate()
}

fn record(fmt: Vec<u8>) {
    if trace2::is_enabled() {
        CURRENT_FMT.set(fmt);
    }
}

/// `fmt_with_err()` for a translated message.
fn translate_errno(e: i32, msg: &Msg<'_>) -> Vec<u8> {
    set_fmt(msg.format, true, Some(e));
    let mut text = msg.translate();
    crate::strbuf::addf(&mut text, format_args!(": {}", strerror(e)));
    text
}

/// `die_message_builtin()`, for the routines that replace others.
pub fn die_message_builtin(msg: &[u8]) {
    trace_error(msg);
    freport(2, "fatal: ", msg);
}

/// Records that the process ends for a reason upstream does not have, in the
/// file named by `ORI_UNPORTED_LOG`. The test harness needs this: a test which
/// expects any failure would otherwise pass without the feature.
fn note_unported(msg: &[u8]) {
    let Some(path) = std::env::var_os("ORI_UNPORTED_LOG") else { return };
    let line = [b"\n##unported ".as_slice(), msg, b"\n"].concat();
    if let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(path) {
        let _ = std::io::Write::write_all(&mut file, &line);
    }
}

/// Makes a panic end the process as `BUG()` does. The exit code of a panic
/// would look like an ordinary failure to a script.
pub fn abort_on_panic() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        default(info);
        note_unported(format!("panic: {}", info.to_string().replace('\n', " ")).as_bytes());
        stdio::abort();
    }));
}

// The functions ending in `_fl` take the format of C. The ones ending in
// `_fmt` are for callers without one.

#[track_caller]
pub fn die_fl(fmt: &str, args: fmt::Arguments<'_>) -> ! {
    let msg = render(args);
    if fmt.starts_with("not ported") {
        note_unported(&msg);
    }
    check_recursion();
    set_fmt(fmt, false, None);
    die_text(&msg)
}

/// `die()`, like [`error_c`].
pub fn die_c(fmt: &[u8], msg: &[u8]) -> ! {
    check_recursion();
    record(fmt.to_vec());
    die_text(msg)
}

/// `die(Q_("...", "...", n), ...)`
#[track_caller]
pub fn die_plural(n: u64, one: &Msg<'_>, many: &Msg<'_>) -> ! {
    let (msg, fmt) = plural(n, one, many);
    die_c(&fmt, &msg)
}

pub fn error_plural(n: u64, one: &Msg<'_>, many: &Msg<'_>) -> i32 {
    let (msg, fmt) = plural(n, one, many);
    error_c(&fmt, &msg)
}

pub fn warning_plural(n: u64, one: &Msg<'_>, many: &Msg<'_>) {
    let (msg, fmt) = plural(n, one, many);
    warning_c(&fmt, &msg);
}

/// A message that is reported later, where the caller decides how.
#[derive(Debug)]
pub struct Report {
    text: Vec<u8>,
    /// Its C format, only with trace2.
    fmt: Vec<u8>,
}

impl Report {
    /// The report of the proofs, which make no texts.
    #[cfg(kani)]
    pub(crate) fn without_text() -> Report {
        Report { text: Vec::new(), fmt: Vec::new() }
    }

    pub fn die(&self) -> ! {
        die_c(&self.fmt, &self.text)
    }

    pub fn error(&self) -> i32 {
        error_c(&self.fmt, &self.text)
    }

    pub fn warning(&self) {
        warning_c(&self.fmt, &self.text);
    }
}

pub fn report_fl(fmt: &str, args: fmt::Arguments<'_>) -> Report {
    let fmt = if trace2::is_enabled() { recorded_format(fmt, false) } else { Vec::new() };
    Report { text: render(args), fmt }
}

pub fn report_msg(msg: &Msg<'_>) -> Report {
    let fmt = if trace2::is_enabled() { recorded_format(msg.format, true) } else { Vec::new() };
    Report { text: msg.translate(), fmt }
}

pub fn report_plural(n: u64, one: &Msg<'_>, many: &Msg<'_>) -> Report {
    let (text, fmt) = plural(n, one, many);
    Report { text, fmt }
}

#[track_caller]
fn die_text(msg: &[u8]) -> ! {
    if let Some(f) = get(&DIE_ROUTINE) {
        f(msg);
    }
    die_message_builtin(msg);
    stdio::exit(128)
}

fn check_recursion() {
    if die_is_recursing() {
        let _ = write_in_full(2, b"fatal: recursion detected in die handler\n");
        stdio::exit(128);
    }
}

/// `die(_("..."), ...)`
#[track_caller]
pub fn die_msg(msg: &Msg<'_>) -> ! {
    if msg.text.starts_with("not ported") {
        note_unported(&msg.untranslated());
    }
    check_recursion();
    die_text(&translate(msg))
}

#[track_caller]
pub fn die_errno_msg(e: i32, msg: &Msg<'_>) -> ! {
    check_recursion();
    die_text(&translate_errno(e, msg))
}

#[track_caller]
pub fn die_fmt(args: fmt::Arguments<'_>) -> ! {
    die_fl(&fmt_of(&args), args)
}

/// `error()` for a format that is chosen when the program runs: `fmt` is that
/// of C, and `msg` the result.
pub fn error_c(fmt: &[u8], msg: &[u8]) -> i32 {
    record(fmt.to_vec());
    error_text(msg)
}

/// `warning()`, like [`error_c`].
pub fn warning_c(fmt: &[u8], msg: &[u8]) {
    record(fmt.to_vec());
    warning_text(msg)
}

pub fn die_message_msg(msg: &Msg<'_>) -> i32 {
    die_message_builtin(&translate(msg));
    128
}

pub fn die_message_errno_msg(e: i32, msg: &Msg<'_>) -> i32 {
    die_message_builtin(&translate_errno(e, msg));
    128
}

pub fn error_msg(msg: &Msg<'_>) -> i32 {
    error_text(&translate(msg))
}

pub fn error_errno_msg(e: i32, msg: &Msg<'_>) -> i32 {
    error_text(&translate_errno(e, msg))
}

pub fn error_fl(fmt: &str, args: fmt::Arguments<'_>) -> i32 {
    let msg = render(args);
    set_fmt(fmt, false, None);
    error_text(&msg)
}

fn error_text(msg: &[u8]) -> i32 {
    match get(&ERROR_ROUTINE) {
        Some(f) => f(msg),
        None => {
            trace_error(msg);
            freport(2, "error: ", msg);
        }
    }
    -1
}

pub fn error_fmt(args: fmt::Arguments<'_>) -> i32 {
    error_fl(&fmt_of(&args), args)
}

pub fn warning_msg(msg: &Msg<'_>) {
    warning_text(&translate(msg))
}

pub fn warning_errno_msg(e: i32, msg: &Msg<'_>) {
    warning_text(&translate_errno(e, msg))
}

pub fn warning_fl(fmt: &str, args: fmt::Arguments<'_>) {
    let msg = render(args);
    set_fmt(fmt, false, None);
    warning_text(&msg)
}

fn warning_text(msg: &[u8]) {
    match get(&WARN_ROUTINE) {
        Some(f) => f(msg),
        None => {
            trace_error(msg);
            freport(2, "warning: ", msg);
        }
    }
}

pub fn warning_fmt(args: fmt::Arguments<'_>) {
    warning_fl(&fmt_of(&args), args);
}

#[track_caller]
pub fn die_errno_fl(e: i32, fmt: &str, args: fmt::Arguments<'_>) -> ! {
    let msg = render(format_args!("{args}: {}", strerror(e)));
    check_recursion();
    set_fmt(fmt, false, Some(e));
    die_text(&msg)
}

pub fn error_errno_fl(e: i32, fmt: &str, args: fmt::Arguments<'_>) -> i32 {
    let msg = render(format_args!("{args}: {}", strerror(e)));
    set_fmt(fmt, false, Some(e));
    error_text(&msg)
}

pub fn warning_errno_fl(e: i32, fmt: &str, args: fmt::Arguments<'_>) {
    let msg = render(format_args!("{args}: {}", strerror(e)));
    set_fmt(fmt, false, Some(e));
    warning_text(&msg);
}

#[track_caller]
pub fn usage_msg(msg: &Msg<'_>) -> ! {
    usage_text(&msg.translate())
}

#[track_caller]
pub fn usage_fmt(args: fmt::Arguments<'_>) -> ! {
    usage_text(&render(args))
}

#[track_caller]
fn usage_text(msg: &[u8]) -> ! {
    freport(2, "usage: ", msg);
    // An error before the command dispatch leaves us without a verb to report.
    trace2::cmd_name("_usage_");
    stdio::exit(129)
}

pub fn show_usage_if_asked(args: &[Vec<u8>], usage: &str) {
    if args.len() == 2 && (args[1] == b"-h" || args[1] == b"--help-all") {
        stdio::flush_stdout();
        freport(1, "usage: ", usage.as_bytes());
        stdio::exit(0);
    }
}

/// `bug()`: unlike `BUG()` it returns, but the process cannot succeed.
pub fn bug_report_fmt(file: &str, line: u32, args: fmt::Arguments<'_>) {
    bug_report_fl(file, line, &fmt_of(&args), args);
}

pub fn bug_report_fl(file: &str, line: u32, fmt: &str, args: fmt::Arguments<'_>) {
    BUG_CALLED.store(true, Ordering::Relaxed);
    let msg = render(args);
    freport(2, &format!("BUG: {file}:{line}: "), &msg);
    set_fmt(fmt, false, None);
    trace_error(&msg);
}

/// `BUG_exit_code`: makes `BUG()` exit instead of aborting (test helpers).
pub fn set_bug_exit_code(code: i32) {
    BUG_EXIT_CODE.store(code, Ordering::Relaxed);
}

#[track_caller]
pub fn bug_fmt(file: &str, line: u32, args: fmt::Arguments<'_>) -> ! {
    bug_fl(file, line, &fmt_of(&args), args)
}

#[track_caller]
pub fn bug_fl(file: &str, line: u32, fmt: &str, args: fmt::Arguments<'_>) -> ! {
    static IN_BUG: AtomicBool = AtomicBool::new(false);
    BUG_CALLED.store(false, Ordering::Relaxed);
    let msg = render(args);
    freport(2, &format!("BUG: {file}:{line}: "), &msg);
    if IN_BUG.swap(true, Ordering::Relaxed) {
        stdio::abort();
    }
    set_fmt(fmt, false, None);
    trace_error(&msg);
    match BUG_EXIT_CODE.load(Ordering::Relaxed) {
        0 => {}
        code => stdio::exit(code),
    }
    stdio::abort()
}

/// `BUG_if_bug()`: abort if [`bug!`] was called since the last check.
pub fn bug_if_bug(file: &str, line: u32, args: fmt::Arguments<'_>) {
    if BUG_CALLED.load(Ordering::Relaxed) {
        bug_fmt(file, line, args);
    }
}

/// `check_bug_if_BUG()` of common-exit.c.
pub(crate) fn check_bug_on_exit() {
    bug_if_bug(
        "common-exit.c",
        8,
        format_args!("on exit(): had bug() call(s) in this process without explicit BUG_if_bug()"),
    );
}

pub fn you_still_use_that(command: &str, hint: Option<Translated>) -> ! {
    let mut enc = Vec::new();
    crate::strbuf::add_percentencode(&mut enc, command.as_bytes(), crate::strbuf::ENCODE_SLASH);
    let mut msg = tr!("'{}' will be removed soon.\n", command).0;
    msg.extend(hint.map(|hint| hint.0).unwrap_or_default());
    msg.extend(
        tr!(
            "If you need a replacement:\n\n\
         - Read https://git-scm.com/docs/BreakingChanges.html.\n\n\
         - Check what others on the mailing list suggest as a replacement:\n  \
         https://lore.kernel.org/git/?q={}\n\n\
         - Send an email to <git@vger.kernel.org> asking for help, only if\n  \
         suggestions by others do not work for you.\n\n",
            b(&enc)
        )
        .0,
    );
    let _ = write_in_full(2, &msg);
    crate::die!("refusing to run without --i-still-use-this")
}

/// Calls a function with a message, which is translated.
#[doc(hidden)]
#[macro_export]
macro_rules! __message {
    ($f:path, ($($first:expr),*), $fmt:literal $(, $a:expr)* $(,)?) => {
        $crate::gettext::message!(($f) ($($first,)*) ($crate::gettext::Msg) $fmt $(, $a)*)
    };
}

/// The same with a message for one and for more.
#[doc(hidden)]
#[macro_export]
macro_rules! __plural {
    ($f:path, $n:expr, $one:literal, $many:literal $(, $a:expr)*) => {
        $crate::gettext::message!(($f) ($n,) ($crate::gettext::Msg) $one $many $(, $a)*)
    };
}

/// `die(_("..."), ...)`. With `raw` before the format, or without a literal,
/// the message is not translated.
/// `die!(Q_(n, "...", "..."), ...)` is for `Q_()`, `die!(_(TEXT))` for a constant.
#[macro_export]
macro_rules! die {
    (Q_($n:expr, $one:literal, $many:literal) $(, $a:expr)* $(,)?) => {
        $crate::__plural!($crate::usage::die_plural, $n, $one, $many $(, $a)*)
    };
    (_($text:expr)) => {{
        let text = $crate::gettext::gettext($text.as_ref());
        $crate::usage::die_c(&text, &text)
    }};
    (raw $fmt:literal $($a:tt)*) => { $crate::usage::die_fl($crate::gettext::c_format!($fmt), format_args!($fmt $($a)*)) };
    ($fmt:literal $($a:tt)*) => { $crate::__message!($crate::usage::die_msg, (), $fmt $($a)*) };
    ($($a:tt)*) => { $crate::usage::die_fmt(format_args!($($a)*)) };
}
#[macro_export]
macro_rules! die_errno {
    (raw $fmt:literal $($a:tt)*) => {{
        let e = $crate::usage::errno();
        $crate::usage::die_errno_fl(e, $crate::gettext::c_format!($fmt), format_args!($fmt $($a)*))
    }};
    ($fmt:literal $($a:tt)*) => {{
        let e = $crate::usage::errno();
        $crate::__message!($crate::usage::die_errno_msg, (e), $fmt $($a)*)
    }};
    ($($a:tt)*) => {{
        let e = $crate::usage::errno();
        $crate::usage::die_errno_fl(e, "%s", format_args!($($a)*))
    }};
}
/// Reports what `die!()` would, and evaluates to the exit code, like C's
/// `die_message()`.
#[macro_export]
macro_rules! die_message {
    ($fmt:literal $($a:tt)*) => { $crate::__message!($crate::usage::die_message_msg, (), $fmt $($a)*) };
}
#[macro_export]
macro_rules! die_message_errno {
    ($fmt:literal $($a:tt)*) => {{
        let e = $crate::usage::errno();
        $crate::__message!($crate::usage::die_message_errno_msg, (e), $fmt $($a)*)
    }};
}
/// Reports an error and evaluates to -1, like C's `error()`.
#[macro_export]
macro_rules! error {
    (Q_($n:expr, $one:literal, $many:literal) $(, $a:expr)* $(,)?) => {
        $crate::__plural!($crate::usage::error_plural, $n, $one, $many $(, $a)*)
    };
    (_($text:expr)) => {{
        let text = $crate::gettext::gettext($text.as_ref());
        $crate::usage::error_c(&text, &text)
    }};
    (raw $fmt:literal $($a:tt)*) => { $crate::usage::error_fl($crate::gettext::c_format!($fmt), format_args!($fmt $($a)*)) };
    ($fmt:literal $($a:tt)*) => { $crate::__message!($crate::usage::error_msg, (), $fmt $($a)*) };
    ($($a:tt)*) => { $crate::usage::error_fmt(format_args!($($a)*)) };
}
#[macro_export]
macro_rules! error_errno {
    (raw $fmt:literal $($a:tt)*) => {{
        let e = $crate::usage::errno();
        $crate::usage::error_errno_fl(e, $crate::gettext::c_format!($fmt), format_args!($fmt $($a)*))
    }};
    ($fmt:literal $($a:tt)*) => {{
        let e = $crate::usage::errno();
        $crate::__message!($crate::usage::error_errno_msg, (e), $fmt $($a)*)
    }};
    ($($a:tt)*) => {{
        let e = $crate::usage::errno();
        $crate::usage::error_errno_fl(e, "%s", format_args!($($a)*))
    }};
}
/// A [`Report`](crate::usage::Report) of the message.
#[macro_export]
macro_rules! report {
    (Q_($n:expr, $one:literal, $many:literal) $(, $a:expr)* $(,)?) => {
        $crate::__plural!($crate::usage::report_plural, $n, $one, $many $(, $a)*)
    };
    (raw $fmt:literal $($a:tt)*) => { $crate::usage::report_fl($crate::gettext::c_format!($fmt), format_args!($fmt $($a)*)) };
    ($fmt:literal $($a:tt)*) => { $crate::__message!($crate::usage::report_msg, (), $fmt $($a)*) };
}
#[macro_export]
macro_rules! warning {
    (Q_($n:expr, $one:literal, $many:literal) $(, $a:expr)* $(,)?) => {
        $crate::__plural!($crate::usage::warning_plural, $n, $one, $many $(, $a)*)
    };
    (raw $fmt:literal $($a:tt)*) => { $crate::usage::warning_fl($crate::gettext::c_format!($fmt), format_args!($fmt $($a)*)) };
    ($fmt:literal $($a:tt)*) => { $crate::__message!($crate::usage::warning_msg, (), $fmt $($a)*) };
    ($($a:tt)*) => { $crate::usage::warning_fmt(format_args!($($a)*)) };
}
#[macro_export]
macro_rules! warning_errno {
    (raw $fmt:literal $($a:tt)*) => {{
        let e = $crate::usage::errno();
        $crate::usage::warning_errno_fl(e, $crate::gettext::c_format!($fmt), format_args!($fmt $($a)*))
    }};
    ($fmt:literal $($a:tt)*) => {{
        let e = $crate::usage::errno();
        $crate::__message!($crate::usage::warning_errno_msg, (e), $fmt $($a)*)
    }};
    ($($a:tt)*) => {{
        let e = $crate::usage::errno();
        $crate::usage::warning_errno_fl(e, "%s", format_args!($($a)*))
    }};
}
#[macro_export]
macro_rules! usagef {
    (raw $fmt:literal $($a:tt)*) => { $crate::usage::usage_fmt(format_args!($fmt $($a)*)) };
    ($fmt:literal $($a:tt)*) => { $crate::__message!($crate::usage::usage_msg, (), $fmt $($a)*) };
    ($($a:tt)*) => { $crate::usage::usage_fmt(format_args!($($a)*)) };
}
/// Reports an internal error and aborts, like C's `BUG()`.
#[macro_export]
macro_rules! BUG {
    ($fmt:literal $($a:tt)*) => { $crate::usage::bug_fl(file!(), line!(), $crate::gettext::c_format!($fmt), format_args!($fmt $($a)*)) };
    ($($a:tt)*) => { $crate::usage::bug_fmt(file!(), line!(), format_args!($($a)*)) };
}
/// Reports an internal error like C's `bug()`. The process ends with `BUG()` at
/// the latest when it exits.
#[macro_export]
macro_rules! bug {
    ($fmt:literal $($a:tt)*) => {
        $crate::usage::bug_report_fl(file!(), line!(), $crate::gettext::c_format!($fmt), format_args!($fmt $($a)*))
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_bytes_survive_formatting() {
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(render(format_args!("{}", b(&all))), all);
        let reserved = raw_char(0x41).to_string();
        assert_eq!(render(format_args!("<{}>", b(&reserved))), [b"<", reserved.as_bytes(), b">"].concat());
    }

    #[test]
    fn formats_for_trace2() {}

    #[test]
    fn padding_counts_bytes() {
        assert_eq!(
            render(format_args!("{:4}|{:>4}|{:.1}", b("\u{e9}"), b("a"), b("xyz"))),
            "\u{e9}  |   a|x".as_bytes()
        );
    }
}
