//! Child processes and async procedures. Ported from run-command.c.

use crate::exec_cmd::prepare_git_cmd;
use crate::parse::git_env_bool;
use crate::quote::{sq_quote_argv_pretty, sq_quote_buf_pretty};
use crate::repository::Repository;
use crate::trace::TRACE_DEFAULT;
use crate::usage::{b, die_message_builtin, errno, io_strerror, set_errno, strerror};
use crate::wrapper::*;
use crate::{sigchain, stdio, strbuf, trace, trace2, usage};
use std::collections::BTreeMap;
use std::ffi::CString;
use std::ptr::null_mut;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, AtomicUsize, Ordering::SeqCst};

pub const SHELL_PATH: &[u8] = b"/bin/sh";

/// Descriptors and pid of a child that is being cleaned up at exit.
pub struct CleanChild {
    pub pid: i32,
    pub in_: i32,
    pub out: i32,
}

#[derive(Default, Debug)]
pub struct ChildProcess {
    pub args: Vec<Vec<u8>>,
    /// `KEY=value` sets and `KEY` unsets a variable.
    pub env: Vec<Vec<u8>>,
    pub pid: i32,
    pub trace2_child_id: i32,
    pub trace2_child_us_start: u64,
    pub trace2_child_class: Option<&'static str>,
    pub trace2_hook_name: Option<Vec<u8>>,
    /// 0 inherits, -1 asks for a pipe, other values are descriptors that the
    /// child takes over. After starting, holds our end of the pipe.
    pub in_: i32,
    pub out: i32,
    pub err: i32,
    pub dir: Option<Vec<u8>>,
    pub no_stdin: bool,
    pub no_stdout: bool,
    pub no_stderr: bool,
    pub git_cmd: bool,
    /// Do not complain if the program does not exist.
    pub silent_exec_failure: bool,
    pub use_shell: bool,
    /// Releases object database files before the child starts.
    pub close_odb: Option<&'static Repository>,
    pub stdout_to_stderr: bool,
    pub clean_on_exit: bool,
    pub wait_after_clean: bool,
    pub close_fd_above_stderr: bool,
    pub clean_on_exit_handler: Option<fn(&CleanChild)>,
}

impl std::fmt::Debug for Repository {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Repository").field("gitdir", &self.gitdir.get()).finish_non_exhaustive()
    }
}

impl ChildProcess {
    pub fn new() -> ChildProcess {
        ChildProcess::default()
    }

    pub fn arg(&mut self, a: impl AsRef<[u8]>) -> &mut ChildProcess {
        self.args.push(a.as_ref().to_vec());
        self
    }

    pub fn args<S: AsRef<[u8]>>(&mut self, a: impl IntoIterator<Item = S>) -> &mut ChildProcess {
        self.args.extend(a.into_iter().map(|a| a.as_ref().to_vec()));
        self
    }

    pub fn env(&mut self, e: impl AsRef<[u8]>) -> &mut ChildProcess {
        self.env.push(e.as_ref().to_vec());
        self
    }

    /// `child_process_clear()`.
    pub fn clear(&mut self) {
        self.args.clear();
        self.env.clear();
    }
}

/// Entry of the clean-up list. Never freed, so that the signal handler can
/// walk the list at any time; `pid == 0` marks a free entry.
struct Node {
    next: AtomicPtr<Node>,
    pid: AtomicI32,
    waiting_for: AtomicI32,
    in_: AtomicI32,
    out: AtomicI32,
    wait_after_clean: AtomicBool,
    handler: AtomicUsize,
}

static CHILDREN: AtomicPtr<Node> = AtomicPtr::new(null_mut());

fn children() -> impl Iterator<Item = &'static Node> {
    let mut cur = CHILDREN.load(SeqCst);
    std::iter::from_fn(move || {
        // SAFETY: list nodes are leaked boxes and therefore always valid.
        let node: &'static Node = unsafe { cur.as_ref()? };
        cur = node.next.load(SeqCst);
        Some(node)
    })
}

/// Async-signal-safe if `in_signal`.
fn cleanup_children(sig: i32, in_signal: bool) {
    for p in children() {
        let pid = p.pid.load(SeqCst);
        if pid == 0 {
            continue;
        }
        let handler = p.handler.load(SeqCst);
        if handler != 0 && !in_signal {
            trace_printf!("trace: run_command: running exit handler for pid {}", pid);
            // SAFETY: only `fn(&CleanChild)` pointers are stored here.
            let handler: fn(&CleanChild) = unsafe { std::mem::transmute(handler) };
            handler(&CleanChild { pid, in_: p.in_.load(SeqCst), out: p.out.load(SeqCst) });
        }
        // SAFETY: plain system call.
        unsafe { libc::kill(pid, sig) };
        if p.wait_after_clean.load(SeqCst) {
            p.waiting_for.store(pid, SeqCst);
        }
        p.pid.store(0, SeqCst);
    }
    for p in children() {
        let pid = p.waiting_for.swap(0, SeqCst);
        if pid != 0 {
            // SAFETY: a null status pointer is allowed.
            while unsafe { libc::waitpid(pid, null_mut(), 0) } < 0 && errno() == libc::EINTR {}
        }
    }
}

extern "C" fn cleanup_children_on_signal(sig: i32) {
    cleanup_children(sig, true);
    sigchain::pop_and_raise(sig);
}

fn cleanup_children_on_exit() {
    cleanup_children(libc::SIGTERM, false);
}

fn mark_child_for_cleanup(cmd: &ChildProcess) {
    static INSTALLED: Once = Once::new();
    let fill = |n: &Node| {
        n.in_.store(cmd.in_, SeqCst);
        n.out.store(cmd.out, SeqCst);
        n.wait_after_clean.store(cmd.wait_after_clean, SeqCst);
        n.handler.store(cmd.clean_on_exit_handler.map_or(0, |h| h as usize), SeqCst);
        n.pid.store(cmd.pid, SeqCst);
    };
    if let Some(n) = children().find(|n| n.pid.load(SeqCst) == 0) {
        fill(n);
    } else {
        let node: &'static Node = Box::leak(Box::new(Node {
            next: AtomicPtr::new(CHILDREN.load(SeqCst)),
            pid: AtomicI32::new(0),
            waiting_for: AtomicI32::new(0),
            in_: AtomicI32::new(0),
            out: AtomicI32::new(0),
            wait_after_clean: AtomicBool::new(false),
            handler: AtomicUsize::new(0),
        }));
        fill(node);
        let raw = std::ptr::from_ref(node).cast_mut();
        while let Err(head) = CHILDREN.compare_exchange(node.next.load(SeqCst), raw, SeqCst, SeqCst) {
            node.next.store(head, SeqCst);
        }
    }
    INSTALLED.call_once(|| {
        stdio::atexit(cleanup_children_on_exit);
        sigchain::push_common(cleanup_children_on_signal);
    });
}

fn clear_child_for_cleanup(pid: i32) {
    for n in children() {
        if n.pid.compare_exchange(pid, 0, SeqCst, SeqCst).is_ok() {
            return;
        }
    }
}

pub fn is_executable(name: &[u8]) -> bool {
    stat(name).is_some_and(|st| s_isreg(st.st_mode) && st.st_mode & libc::S_IXUSR != 0)
}

fn locate_in_path(file: &[u8]) -> Option<Vec<u8>> {
    let path = getenv("PATH").filter(|p| !p.is_empty())?;
    path.split(|&c| c == b':').find_map(|dir| {
        // An empty entry means the current directory.
        let candidate = if dir.is_empty() { file.to_vec() } else { [dir, b"/", file].concat() };
        is_executable(&candidate).then_some(candidate)
    })
}

pub fn exists_in_path(command: &[u8]) -> bool {
    locate_in_path(command).is_some()
}

struct CArray {
    _strings: Vec<CString>,
    ptrs: Vec<*const libc::c_char>,
}

fn c_array<S: AsRef<[u8]>>(v: &[S]) -> CArray {
    let strings: Vec<CString> = v.iter().map(|s| cstr(s.as_ref())).collect();
    let mut ptrs: Vec<_> = strings.iter().map(|s| s.as_ptr()).collect();
    ptrs.push(std::ptr::null());
    CArray { _strings: strings, ptrs }
}

/// `execvp()` with a more useful `errno`. Only returns on failure.
pub fn sane_execvp(file: &[u8], argv: &[Vec<u8>]) -> i32 {
    let exec_id = trace2::exec(file, argv);
    let c_file = cstr(file);
    let c_argv = c_array(argv);
    // SAFETY: NUL-terminated strings in a null-terminated array.
    unsafe { libc::execvp(c_file.as_ptr(), c_argv.ptrs.as_ptr()) };
    let ec = errno();
    trace2::exec_result(exec_id, ec);
    set_errno(ec);
    // An unsearchable PATH entry gives EACCES; "not found" is clearer.
    if !file.contains(&b'/') {
        if ec == libc::EACCES {
            set_errno(if exists_in_path(file) { libc::EACCES } else { libc::ENOENT });
        } else if ec == libc::ENOTDIR {
            set_errno(libc::ENOENT);
        }
    }
    -1
}

pub fn git_shell_path() -> Vec<u8> {
    SHELL_PATH.to_vec()
}

fn prepare_shell_cmd(out: &mut Vec<Vec<u8>>, argv: &[Vec<u8>]) {
    let Some(first) = argv.first() else { BUG!("shell command is empty") };
    if first.iter().any(|c| b"|&;<>()$`\\\"' \t\n*?[#~=%".contains(c)) {
        out.push(git_shell_path());
        out.push(b"-c".to_vec());
        out.push(if argv.len() == 1 { first.clone() } else { [first, &b" \"$@\""[..]].concat() });
    }
    out.extend_from_slice(argv);
}

#[repr(i32)]
#[derive(Clone, Copy)]
enum ChildErr {
    Chdir,
    Dup2,
    Close,
    Sigprocmask,
    Silent,
    Errno,
}

/// Reports an error to the parent. Async-signal-safe.
fn child_die(notifier: i32, err: ChildErr) -> ! {
    let mut buf = [0u8; 8];
    buf[..4].copy_from_slice(&(err as i32).to_ne_bytes());
    buf[4..].copy_from_slice(&errno().to_ne_bytes());
    xwrite(notifier, &buf);
    // SAFETY: always allowed in a forked child.
    unsafe { libc::_exit(1) }
}

fn child_err_spew(cmd: &ChildProcess, code: i32, syserr: i32) {
    let old = usage::set_error_routine(Some(die_message_builtin));
    set_errno(syserr);
    match code {
        c if c == ChildErr::Chdir as i32 => {
            error_errno!("exec '{}': cd to '{}' failed", b(&cmd.args[0]), b(cmd.dir.as_deref().unwrap_or_default()));
        }
        c if c == ChildErr::Dup2 as i32 => {
            error_errno!("dup2() in child failed");
        }
        c if c == ChildErr::Close as i32 => {
            error_errno!("close() in child failed");
        }
        c if c == ChildErr::Sigprocmask as i32 => {
            error_errno!("sigprocmask failed restoring signals");
        }
        c if c == ChildErr::Errno as i32 => {
            error_errno!("cannot exec '{}'", b(&cmd.args[0]));
        }
        _ => {}
    }
    usage::set_error_routine(old);
    set_errno(syserr);
}

/// The argument vector preceded by the shell, for scripts without `#!`.
fn prepare_cmd(cmd: &ChildProcess) -> Option<Vec<Vec<u8>>> {
    if cmd.args.is_empty() {
        BUG!("command is empty");
    }
    let mut out = vec![SHELL_PATH.to_vec()];
    if cmd.git_cmd {
        out.extend(prepare_git_cmd(&cmd.args));
    } else if cmd.use_shell {
        prepare_shell_cmd(&mut out, &cmd.args);
    } else {
        out.extend_from_slice(&cmd.args);
    }
    if !out[1].contains(&b'/') {
        match locate_in_path(&out[1]) {
            Some(program) => out[1] = program,
            None => {
                set_errno(libc::ENOENT);
                return None;
            }
        }
    }
    Some(out)
}

fn split_env(e: &[u8]) -> (&[u8], Option<&[u8]>) {
    match e.iter().position(|&c| c == b'=') {
        Some(i) => (&e[..i], Some(&e[i + 1..])),
        None => (e, None),
    }
}

fn environ() -> Vec<Vec<u8>> {
    unsafe extern "C" {
        static environ: *const *const libc::c_char;
    }
    let mut lines = Vec::new();
    // SAFETY: as in C, nothing changes the environment while a command starts;
    // the array of strings ends with a null pointer.
    unsafe {
        let mut p = environ;
        while !p.is_null() && !(*p).is_null() {
            lines.push(std::ffi::CStr::from_ptr(*p).to_bytes().to_vec());
            p = p.add(1);
        }
    }
    lines
}

/// The current environment with `delta` applied, sorted by name. What it has
/// more than once, or without a value, is passed on as it is.
fn prep_childenv(delta: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let mut env = environ();
    env.sort_by_cached_key(|line| split_env(line).0.to_vec());
    for e in delta {
        let (name, value) = split_env(e);
        match (env.binary_search_by(|line| split_env(line).0.cmp(name)), value) {
            (Ok(i), Some(_)) => env[i].clone_from(e),
            (Err(i), Some(_)) => env.insert(i, e.clone()),
            (Ok(i), None) => {
                env.remove(i);
            }
            (Err(_), None) => {}
        }
    }
    env
}

pub fn set_cloexec(fd: i32) {
    // SAFETY: plain descriptor flag manipulation.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags >= 0 {
            libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
        }
    }
}

#[cfg(kani)]
mod proofs;
#[cfg(kani)]
use proofs::libc;

pub fn pipe() -> Option<[i32; 2]> {
    let mut fds = [0; 2];
    // SAFETY: `fds` has room for two descriptors.
    (unsafe { libc::pipe(fds.as_mut_ptr()) } == 0).then_some(fds)
}

fn close_pair(fd: [i32; 2]) {
    close(fd[0]);
    close(fd[1]);
}

fn wait_or_whine(pid: i32, argv0: &[u8], in_signal: bool) -> i32 {
    let mut status = 0;
    let mut code = -1;
    let mut failed_errno = 0;
    let waiting = loop {
        // SAFETY: `status` is valid for writes.
        let r = unsafe { libc::waitpid(pid, &mut status, 0) };
        if r >= 0 || errno() != libc::EINTR {
            break r;
        }
    };
    if waiting < 0 {
        failed_errno = errno();
        if !in_signal {
            error_errno!("waitpid for {} failed", b(argv0));
        }
    } else if waiting == pid && libc::WIFSIGNALED(status) {
        code = libc::WTERMSIG(status);
        if !in_signal && code != libc::SIGINT && code != libc::SIGQUIT && code != libc::SIGPIPE {
            error!("{} died of signal {}", b(argv0), code);
        }
        // Mimics the exit code a POSIX shell reports for this signal.
        code += 128;
    } else if waiting == pid && libc::WIFEXITED(status) {
        code = libc::WEXITSTATUS(status);
    } else if !in_signal {
        error!("waitpid is confused ({})", b(argv0));
    }
    if !in_signal {
        clear_child_for_cleanup(pid);
    }
    set_errno(failed_errno);
    code
}

fn trace_add_env(dst: &mut Vec<u8>, delta: &[Vec<u8>]) {
    // The last assignment wins, as in prep_childenv().
    let envs: BTreeMap<&[u8], Option<&[u8]>> = delta.iter().map(|e| split_env(e)).collect();
    let mut printed_unset = false;
    for (k, _) in envs.iter().filter(|(k, v)| v.is_none() && getenv(k).is_some()) {
        if !printed_unset {
            dst.extend_from_slice(b" unset");
            printed_unset = true;
        }
        addf!(*dst, " {}", b(k));
    }
    if printed_unset {
        dst.push(b';');
    }
    for (k, v) in &envs {
        let Some(v) = v else { continue };
        if getenv(k).as_deref() == Some(v) {
            continue;
        }
        addf!(*dst, " {}=", b(k));
        sq_quote_buf_pretty(dst, v);
    }
}

fn trace_run_command(cp: &ChildProcess) {
    if !TRACE_DEFAULT.want() {
        return;
    }
    let mut buf = b"trace: run_command:".to_vec();
    if let Some(dir) = &cp.dir {
        buf.extend_from_slice(b" cd ");
        sq_quote_buf_pretty(&mut buf, dir);
        buf.push(b';');
    }
    trace_add_env(&mut buf, &cp.env);
    if cp.git_cmd {
        buf.extend_from_slice(b" git");
    }
    sq_quote_argv_pretty(&mut buf, &cp.args);
    trace_printf!("{}", b(&buf));
}

/// Everything the child needs between fork() and exec(), prepared up front
/// because the child may only call async-signal-safe functions.
struct ChildSetup {
    argv: CArray,
    env: CArray,
    dir: Option<CString>,
    null_fd: i32,
    fdin: Option<[i32; 2]>,
    fdout: Option<[i32; 2]>,
    fderr: Option<[i32; 2]>,
    notify: [i32; 2],
    max_fd: i32,
    old_mask: libc::sigset_t,
}

#[cfg(target_os = "macos")]
const NSIG: i32 = 32;
#[cfg(not(target_os = "macos"))]
const NSIG: i32 = 65;

fn run_child(cmd: &ChildProcess, s: &ChildSetup) -> ! {
    let notifier = s.notify[1];
    let dup = |fd: i32, to: i32| {
        // SAFETY: plain system call.
        if unsafe { libc::dup2(fd, to) } < 0 {
            child_die(notifier, ChildErr::Dup2);
        }
    };
    let shut = |fd: i32| {
        if close(fd) != 0 {
            child_die(notifier, ChildErr::Close);
        }
    };
    close(s.notify[0]);
    set_cloexec(notifier);

    if cmd.no_stdin {
        dup(s.null_fd, 0);
    } else if let Some(p) = s.fdin {
        dup(p[0], 0);
        shut(p[0]);
        shut(p[1]);
    } else if cmd.in_ != 0 {
        dup(cmd.in_, 0);
        shut(cmd.in_);
    }
    if cmd.no_stderr {
        dup(s.null_fd, 2);
    } else if let Some(p) = s.fderr {
        dup(p[1], 2);
        shut(p[0]);
        shut(p[1]);
    } else if cmd.err > 1 {
        dup(cmd.err, 2);
        shut(cmd.err);
    }
    if cmd.no_stdout {
        dup(s.null_fd, 1);
    } else if cmd.stdout_to_stderr {
        dup(2, 1);
    } else if let Some(p) = s.fdout {
        dup(p[1], 1);
        shut(p[0]);
        shut(p[1]);
    } else if cmd.out > 1 {
        dup(cmd.out, 1);
        shut(cmd.out);
    }
    if cmd.close_fd_above_stderr {
        for fd in (3..s.max_fd).filter(|&fd| fd != notifier) {
            close(fd);
        }
    }
    // SAFETY: only async-signal-safe calls on memory prepared before fork().
    unsafe {
        if let Some(dir) = &s.dir
            && libc::chdir(dir.as_ptr()) != 0
        {
            child_die(notifier, ChildErr::Chdir);
        }
        // Handlers must not run in the child; ignored signals stay ignored.
        for sig in 1..NSIG {
            if libc::signal(sig, libc::SIG_DFL) == libc::SIG_IGN {
                libc::signal(sig, libc::SIG_IGN);
            }
        }
        if libc::sigprocmask(libc::SIG_SETMASK, &s.old_mask, null_mut()) != 0 {
            child_die(notifier, ChildErr::Sigprocmask);
        }
        let argv = s.argv.ptrs.as_ptr();
        libc::execve(s.argv.ptrs[1], argv.add(1), s.env.ptrs.as_ptr());
        if errno() == libc::ENOEXEC {
            libc::execve(s.argv.ptrs[0], argv, s.env.ptrs.as_ptr());
        }
    }
    if cmd.silent_exec_failure && errno() == libc::ENOENT {
        child_die(notifier, ChildErr::Silent);
    }
    child_die(notifier, ChildErr::Errno)
}

fn check_bug(err: i32, msg: &str) {
    if err != 0 {
        BUG!("{}: {}", msg, strerror(err));
    }
}

/// Forks and execs; returns the errno to report if `cmd.pid` ends up < 0.
fn spawn(cmd: &mut ChildProcess, pipes: [Option<[i32; 2]>; 3]) -> i32 {
    let Some(argv) = prepare_cmd(cmd) else {
        let failed = errno();
        cmd.pid = -1;
        if !cmd.silent_exec_failure {
            error_errno!("cannot run {}", b(&cmd.args[0]));
        }
        return failed;
    };
    trace_argv_printf!(&argv[1..], "trace: start_command:");
    let notify = pipe().unwrap_or([-1, -1]);
    let null_fd = if cmd.no_stdin || cmd.no_stdout || cmd.no_stderr {
        xopen(b"/dev/null", libc::O_RDWR | libc::O_CLOEXEC, 0)
    } else {
        -1
    };
    // SAFETY: a plain query.
    let max_fd = match unsafe { libc::sysconf(libc::_SC_OPEN_MAX) } {
        n @ 0..=4096 => n as i32,
        _ => 4096,
    };
    // SAFETY: an all-zero sigset_t is valid and is overwritten below.
    let old_mask = unsafe { std::mem::zeroed() };
    let mut setup = ChildSetup {
        argv: c_array(&argv),
        env: c_array(&prep_childenv(&cmd.env)),
        dir: cmd.dir.as_deref().map(cstr),
        null_fd,
        fdin: pipes[0],
        fdout: pipes[1],
        fderr: pipes[2],
        notify,
        max_fd,
        old_mask,
    };
    // SAFETY: signals are blocked around fork(), and the child only runs
    // async-signal-safe code before exec() or _exit().
    let failed = unsafe {
        let mut all: libc::sigset_t = std::mem::zeroed();
        libc::sigfillset(&mut all);
        check_bug(libc::pthread_sigmask(libc::SIG_SETMASK, &all, &mut setup.old_mask), "blocking all signals");
        cmd.pid = libc::fork();
        let failed = errno();
        if cmd.pid == 0 {
            run_child(cmd, &setup);
        }
        check_bug(libc::pthread_sigmask(libc::SIG_SETMASK, &setup.old_mask, null_mut()), "restoring signal mask");
        failed
    };
    let mut failed = failed;
    if cmd.pid < 0 {
        set_errno(failed);
        error_errno!("cannot fork() for {}", b(&cmd.args[0]));
    } else if cmd.clean_on_exit {
        mark_child_for_cleanup(cmd);
    }
    // EOF means that exec() worked; otherwise the child sends its error.
    close(notify[1]);
    let mut cerr = [0u8; 8];
    if xread(notify[0], &mut cerr) == 8 {
        let part = |i: usize| i32::from_ne_bytes([cerr[i], cerr[i + 1], cerr[i + 2], cerr[i + 3]]);
        wait_or_whine(cmd.pid, &cmd.args[0], false);
        child_err_spew(cmd, part(0), part(4));
        failed = part(4);
        cmd.pid = -1;
    }
    close(notify[0]);
    if null_fd >= 0 {
        close(null_fd);
    }
    failed
}

/// Starts the child. On failure returns -1 with `errno` set; descriptors
/// passed in `in_`, `out` and `err` are closed in either case.
pub fn start_command(cmd: &mut ChildProcess) -> i32 {
    let mut fdin = None;
    let mut fdout = None;
    let mut fderr = None;
    let fail_pipe = |cmd: &mut ChildProcess, failed: i32, what: &str| {
        error!("cannot create {} pipe for {}: {}", what, b(&cmd.args[0]), strerror(failed));
        cmd.clear();
        set_errno(failed);
        -1
    };
    let drop_in = |cmd: &ChildProcess, fdin: Option<[i32; 2]>| match fdin {
        Some(p) => close_pair(p),
        None if cmd.in_ > 0 => {
            close(cmd.in_);
        }
        None => {}
    };
    if !cmd.no_stdin && cmd.in_ < 0 {
        fdin = pipe();
        let Some(p) = fdin else {
            let failed = errno();
            if cmd.out > 0 {
                close(cmd.out);
            }
            return fail_pipe(cmd, failed, "standard input");
        };
        cmd.in_ = p[1];
    }
    if !cmd.no_stdout && !cmd.stdout_to_stderr && cmd.out < 0 {
        fdout = pipe();
        let Some(p) = fdout else {
            let failed = errno();
            drop_in(cmd, fdin);
            return fail_pipe(cmd, failed, "standard output");
        };
        cmd.out = p[0];
    }
    if !cmd.no_stderr && cmd.err < 0 {
        fderr = pipe();
        let Some(p) = fderr else {
            let failed = errno();
            drop_in(cmd, fdin);
            match fdout {
                Some(p) => close_pair(p),
                None if cmd.out > 0 => {
                    close(cmd.out);
                }
                None => {}
            }
            return fail_pipe(cmd, failed, "standard error");
        };
        cmd.err = p[0];
    }

    trace2::child_start(cmd);
    trace_run_command(cmd);
    stdio::flush_all();
    if let Some(r) = cmd.close_odb {
        r.close_object_files();
    }

    let failed = spawn(cmd, [fdin, fdout, fderr]);
    if cmd.pid < 0 {
        trace2::child_exit(cmd, -1);
        for (pair, fd) in [(fdin, cmd.in_), (fdout, cmd.out), (fderr, cmd.err)] {
            match pair {
                Some(p) => close_pair(p),
                None if fd > 0 => {
                    close(fd);
                }
                None => {}
            }
        }
        cmd.clear();
        set_errno(failed);
        return -1;
    }
    for (child_end, fd) in
        [(fdin.map(|p| p[0]), cmd.in_), (fdout.map(|p| p[1]), cmd.out), (fderr.map(|p| p[1]), cmd.err)]
    {
        match child_end {
            Some(e) => {
                close(e);
            }
            None if fd > 0 => {
                close(fd);
            }
            None => {}
        }
    }
    0
}

pub fn finish_command(cmd: &mut ChildProcess) -> i32 {
    let argv0 = cmd.args.first().cloned().unwrap_or_default();
    let ret = wait_or_whine(cmd.pid, &argv0, false);
    trace2::child_exit(cmd, ret);
    cmd.clear();
    crate::symlinks::invalidate_lstat_cache();
    ret
}

/// `finish_command_in_signal()`, for a child known by its numbers.
pub fn finish_command_in_signal(pid: i32, trace2_child_id: i32, us_start: u64) -> i32 {
    let ret = wait_or_whine(pid, b"", true);
    if ret != -1 {
        trace2::child_exit_in_signal(pid, trace2_child_id, us_start, ret);
    }
    ret
}

pub fn run_command(cmd: &mut ChildProcess) -> i32 {
    if cmd.out < 0 || cmd.err < 0 {
        BUG!("run_command with a pipe can cause deadlock");
    }
    match start_command(cmd) {
        0 => finish_command(cmd),
        code => code,
    }
}

// Async procedures run in threads; dying in one only ends that thread.

struct AsyncExit(i32);

thread_local! {
    static ASYNC_FDS: std::cell::Cell<Option<(i32, i32)>> = const { std::cell::Cell::new(None) };
    static DYING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn in_async() -> bool {
    ASYNC_FDS.get().is_some()
}

fn async_exit(code: i32) -> ! {
    std::panic::resume_unwind(Box::new(AsyncExit(code)))
}

fn die_async(msg: &[u8]) -> ! {
    die_message_builtin(msg);
    if let Some((proc_in, proc_out)) = ASYNC_FDS.get() {
        for fd in [proc_in, proc_out] {
            if fd >= 0 {
                close(fd);
            }
        }
        async_exit(128);
    }
    stdio::exit(128)
}

/// Threads die on their own: only a second time in the same one is a recursion.
fn async_die_is_recursing() -> bool {
    DYING.replace(true)
}

/// Dies like a process that got SIGPIPE if `err` is EPIPE.
pub fn check_pipe(err: i32) {
    if err == libc::EPIPE {
        if in_async() {
            async_exit(141);
        }
        // SAFETY: restores the default action and delivers the signal.
        unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_DFL);
            libc::raise(libc::SIGPIPE);
        }
        stdio::exit(141);
    }
}

#[derive(Default)]
pub struct Async {
    /// As for [`ChildProcess`]: -1 asks for a pipe, 0 means none.
    pub in_: i32,
    pub out: i32,
    /// Block SIGPIPE in the thread.
    pub isolate_sigpipe: bool,
    thread: Option<std::thread::JoinHandle<i32>>,
}

/// Runs `proc_(in, out)` in a thread; it owns both descriptors.
pub fn start_async(a: &mut Async, proc_: impl FnOnce(i32, i32) -> i32 + Send + 'static) -> i32 {
    let mut fdin = None;
    let mut fdout = None;
    if a.in_ < 0 {
        fdin = pipe();
        let Some(p) = fdin else {
            let e = errno();
            if a.out > 0 {
                close(a.out);
            }
            set_errno(e);
            return error_errno!("cannot create pipe");
        };
        a.in_ = p[1];
    }
    if a.out < 0 {
        fdout = pipe();
        let Some(p) = fdout else {
            let e = errno();
            match fdin {
                Some(p) => close_pair(p),
                None if a.in_ > 0 => {
                    close(a.in_);
                }
                None => {}
            }
            set_errno(e);
            return error_errno!("cannot create pipe");
        };
        a.out = p[0];
    }
    let pick = |pair: Option<i32>, fd: i32| pair.unwrap_or(if fd != 0 { fd } else { -1 });
    let proc_in = pick(fdin.map(|p| p[0]), a.in_);
    let proc_out = pick(fdout.map(|p| p[1]), a.out);
    for fd in [proc_in, proc_out] {
        if fd >= 0 {
            set_cloexec(fd);
        }
    }
    static MAIN_THREAD_SET: std::sync::Once = std::sync::Once::new();
    MAIN_THREAD_SET.call_once(|| {
        usage::set_die_routine(Some(die_async));
        usage::set_die_is_recursing_routine(async_die_is_recursing);
    });
    let isolate = a.isolate_sigpipe;
    let body = move || {
        if isolate {
            // SAFETY: changes only this thread's signal mask.
            let failed = unsafe {
                let mut mask: libc::sigset_t = std::mem::zeroed();
                libc::sigemptyset(&mut mask);
                libc::sigaddset(&mut mask, libc::SIGPIPE);
                libc::pthread_sigmask(libc::SIG_BLOCK, &mask, null_mut()) != 0
            };
            if failed {
                return error!("unable to block SIGPIPE in async thread");
            }
        }
        ASYNC_FDS.set(Some((proc_in, proc_out)));
        let run = std::panic::AssertUnwindSafe(move || proc_(proc_in, proc_out));
        match std::panic::catch_unwind(run) {
            Ok(ret) => ret,
            Err(payload) => match payload.downcast::<AsyncExit>() {
                Ok(e) => e.0,
                // A real panic is a bug; do not continue with partial work.
                Err(_) => std::process::abort(),
            },
        }
    };
    match std::thread::Builder::new().spawn(body) {
        Ok(t) => {
            a.thread = Some(t);
            0
        }
        Err(e) => {
            error!("cannot create async thread: {}", io_strerror(&e));
            for (pair, fd) in [(fdin, a.in_), (fdout, a.out)] {
                match pair {
                    Some(p) => close_pair(p),
                    None if fd > 0 => {
                        close(fd);
                    }
                    None => {}
                }
            }
            -1
        }
    }
}

pub fn finish_async(a: &mut Async) -> i32 {
    let ret = match a.thread.take().map(std::thread::JoinHandle::join) {
        Some(Ok(ret)) => ret,
        _ => {
            error!("pthread_join failed");
            -1
        }
    };
    crate::symlinks::invalidate_lstat_cache();
    ret
}

enum Pump<'a> {
    Out(&'a [u8]),
    In(&'a mut Vec<u8>, usize),
}

struct IoPump<'a> {
    fd: i32,
    kind: Pump<'a>,
    error: i32,
}

fn pump_io_round(slots: &mut [IoPump<'_>]) -> bool {
    let mut pfd: Vec<libc::pollfd> = slots
        .iter()
        .filter(|io| io.fd >= 0)
        .map(|io| libc::pollfd {
            fd: io.fd,
            events: if matches!(io.kind, Pump::Out(_)) { libc::POLLOUT } else { libc::POLLIN },
            revents: 0,
        })
        .collect();
    if pfd.is_empty() {
        return false;
    }
    // SAFETY: `pfd` is valid for its own length.
    if unsafe { libc::poll(pfd.as_mut_ptr(), pfd.len() as libc::nfds_t, -1) } < 0 {
        if errno() == libc::EINTR {
            return true;
        }
        die_errno!("poll failed");
    }
    for (io, p) in slots.iter_mut().filter(|io| io.fd >= 0).zip(&pfd) {
        if p.revents & (libc::POLLOUT | libc::POLLIN | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) == 0 {
            continue;
        }
        match &mut io.kind {
            Pump::Out(buf) => {
                let n = buf.len().min(MAX_IO_SIZE);
                // Not xwrite(): that would spin on EAGAIN.
                // SAFETY: `buf` is valid for `n` bytes.
                let len = unsafe { libc::write(io.fd, buf.as_ptr().cast(), n) };
                if len < 0 {
                    if ![libc::EINTR, libc::EAGAIN, libc::ENOSPC].contains(&errno()) {
                        io.error = errno();
                        close(io.fd);
                        io.fd = -1;
                    }
                } else {
                    *buf = &buf[len as usize..];
                    if buf.is_empty() {
                        close(io.fd);
                        io.fd = -1;
                    }
                }
            }
            Pump::In(buf, hint) => {
                let len = strbuf::read_once(buf, io.fd, *hint);
                if len < 0 {
                    io.error = errno();
                }
                if len <= 0 {
                    close(io.fd);
                    io.fd = -1;
                }
            }
        }
    }
    true
}

pub fn enable_pipe_nonblock(fd: i32) -> i32 {
    // SAFETY: plain descriptor flag manipulation.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 { -1 } else { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) }
    }
}

/// Feeds `input` to the child while collecting its output, without deadlock.
pub fn pipe_command(
    cmd: &mut ChildProcess,
    input: Option<&[u8]>,
    out: Option<(&mut Vec<u8>, usize)>,
    err: Option<(&mut Vec<u8>, usize)>,
) -> i32 {
    if input.is_some() {
        cmd.in_ = -1;
    }
    if out.is_some() {
        cmd.out = -1;
    }
    if err.is_some() {
        cmd.err = -1;
    }
    if start_command(cmd) < 0 {
        return -1;
    }
    let mut io = Vec::new();
    if let Some(input) = input {
        if enable_pipe_nonblock(cmd.in_) < 0 {
            error_errno!("unable to make pipe non-blocking");
            close(cmd.in_);
            if out.is_some() {
                close(cmd.out);
            }
            if err.is_some() {
                close(cmd.err);
            }
            return -1;
        }
        io.push(IoPump { fd: cmd.in_, kind: Pump::Out(input), error: 0 });
    }
    if let Some((buf, hint)) = out {
        io.push(IoPump { fd: cmd.out, kind: Pump::In(buf, hint), error: 0 });
    }
    if let Some((buf, hint)) = err {
        io.push(IoPump { fd: cmd.err, kind: Pump::In(buf, hint), error: 0 });
    }
    while pump_io_round(&mut io) {}
    if let Some(e) = io.iter().map(|io| io.error).find(|&e| e != 0) {
        finish_command(cmd);
        set_errno(e);
        return -1;
    }
    finish_command(cmd)
}

/// `capture_command()`.
pub fn capture_command(cmd: &mut ChildProcess, out: &mut Vec<u8>, hint: usize) -> i32 {
    pipe_command(cmd, None, Some((out, hint)), None)
}

/// The callbacks of `struct run_process_parallel_opts`, which share `self`
/// instead of a data pointer. `out` is absent if the output is ungrouped.
pub trait ParallelTasks {
    /// State of one child (`pp_task_cb`).
    type Task;

    /// Fills in the next child to run, or returns `None` when there is none.
    /// `no_stdin` is preset. Messages must go to `out`, not to stderr.
    fn get_next_task(&mut self, cp: &mut ChildProcess, out: Option<&mut Vec<u8>>) -> Option<Self::Task>;

    /// Returns 0 to continue; anything else stops starting children, and a
    /// negative signal number also kills the running ones.
    fn start_failure(&mut self, _out: Option<&mut Vec<u8>>, _task: &mut Self::Task) -> i32 {
        0
    }

    /// Writes to the standard input of a child that asked for a pipe:
    /// negative on error, 0 if there is more, positive when done. SIGPIPE is
    /// ignored in the meantime.
    fn feed_pipe(&mut self, _fd: i32, _task: &mut Self::Task) -> i32 {
        1
    }

    /// The result is treated as that of [`Self::start_failure`].
    fn task_finished(&mut self, _result: i32, _out: Option<&mut Vec<u8>>, _task: &mut Self::Task) -> i32 {
        0
    }
}

pub struct RunProcessParallelOpts<'a> {
    pub tr2_category: Option<&'a str>,
    pub tr2_label: Option<&'a [u8]>,
    pub processes: usize,
    /// Let the children write to stdout and stderr as they please.
    pub ungroup: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChildState {
    Free,
    Working,
    WaitCleanup,
}

struct ParallelChild<T> {
    state: ChildState,
    process: ChildProcess,
    err: Vec<u8>,
    data: Option<T>,
}

impl<T> ParallelChild<T> {
    fn is_working(&self) -> bool {
        self.state == ChildState::Working
    }

    fn is_receiving_input(&self) -> bool {
        self.is_working() && self.process.in_ > 0
    }

    /// Grouped children have their stdout redirected to stderr.
    fn is_sending_output(&self) -> bool {
        self.is_working() && self.process.err > 0
    }
}

/// Pids of working children for the signal handler, or 0. Leaked, because a
/// handler on another thread may still look at it.
static PP_FOR_SIGNAL: AtomicPtr<Vec<AtomicI32>> = AtomicPtr::new(null_mut());

extern "C" fn handle_children_on_signal(sig: i32) {
    // SAFETY: the pointer is null or a leaked box.
    if let Some(pids) = unsafe { PP_FOR_SIGNAL.load(SeqCst).as_ref() } {
        kill_children(pids, sig);
    }
    sigchain::pop_and_raise(sig);
}

fn kill_children(pids: &[AtomicI32], sig: i32) {
    for pid in pids.iter().map(|p| p.load(SeqCst)).filter(|&p| p != 0) {
        // SAFETY: plain system call.
        unsafe { libc::kill(pid, sig) };
    }
}

struct ParallelProcesses<'a, P: ParallelTasks> {
    opts: &'a RunProcessParallelOpts<'a>,
    tasks: &'a mut P,
    nr_processes: usize,
    children: Vec<ParallelChild<P::Task>>,
    pids: &'static Vec<AtomicI32>,
    shutdown: bool,
    output_owner: usize,
    /// Of finished children.
    buffered_output: Vec<u8>,
}

fn write_stderr(buf: &mut Vec<u8>) {
    let _ = write_in_full(2, buf);
    buf.clear();
}

impl<'a, P: ParallelTasks> ParallelProcesses<'a, P> {
    fn init(opts: &'a RunProcessParallelOpts<'a>, tasks: &'a mut P) -> Self {
        let n = opts.processes;
        if n == 0 {
            BUG!("you must provide a non-zero number of processes!");
        }
        trace_printf!("run_processes_parallel: preparing to run up to {} tasks", n);
        let pids: &'static Vec<AtomicI32> = Box::leak(Box::new((0..n).map(|_| AtomicI32::new(0)).collect()));
        PP_FOR_SIGNAL.store(std::ptr::from_ref(pids).cast_mut(), SeqCst);
        sigchain::push_common(handle_children_on_signal);
        let child =
            |_| ParallelChild { state: ChildState::Free, process: ChildProcess::new(), err: Vec::new(), data: None };
        ParallelProcesses {
            opts,
            tasks,
            nr_processes: 0,
            children: (0..n).map(child).collect(),
            pids,
            shutdown: false,
            output_owner: 0,
            buffered_output: Vec::new(),
        }
    }

    fn cleanup(&mut self) {
        trace_printf!("run_processes_parallel: done");
        // Not empty if get_next_task added messages in its last iteration.
        write_stderr(&mut self.buffered_output);
        sigchain::pop_common();
    }

    fn set_state(&mut self, i: usize, state: ChildState) {
        self.children[i].state = state;
        let pid = if state == ChildState::Working { self.children[i].process.pid } else { 0 };
        self.pids[i].store(pid, SeqCst);
    }

    /// 0 if a task was started, 1 if not (out of work, or an uncritical
    /// failure), negative to shut down and signal the children.
    fn start_one(&mut self) -> i32 {
        let ungroup = self.opts.ungroup;
        let Some(i) = self.children.iter().position(|c| c.state == ChildState::Free) else {
            BUG!("bookkeeping is hard");
        };
        let child = &mut self.children[i];
        // Otherwise all children would share our stdin.
        child.process.no_stdin = true;
        let Some(mut data) = self.tasks.get_next_task(&mut child.process, (!ungroup).then_some(&mut child.err)) else {
            self.buffered_output.append(&mut child.err);
            return 1;
        };
        if !ungroup {
            child.process.err = -1;
            child.process.stdout_to_stderr = true;
        }
        if start_command(&mut child.process) != 0 {
            let code = self.tasks.start_failure((!ungroup).then_some(&mut child.err), &mut data);
            self.buffered_output.append(&mut child.err);
            // C keeps the closed descriptors in the slot, where a later task
            // could mistake them for its own.
            child.process = ChildProcess::new();
            if code != 0 {
                self.shutdown = true;
            }
            return code;
        }
        child.data = Some(data);
        self.nr_processes += 1;
        self.set_state(i, ChildState::Working);
        0
    }

    fn feed(&mut self, i: usize) {
        let child = &mut self.children[i];
        let Some(data) = &mut child.data else { return };
        let ret = self.tasks.feed_pipe(child.process.in_, data);
        if ret < 0 {
            die_errno!("feed_pipe");
        }
        if ret > 0 {
            close(child.process.in_);
            child.process.in_ = 0;
        }
    }

    fn buffer_io(&mut self, timeout: i32) {
        let entry =
            |wanted: bool, fd: i32, events: i16| libc::pollfd { fd: if wanted { fd } else { -1 }, events, revents: 0 };
        let mut pfd: Vec<libc::pollfd> = self
            .children
            .iter()
            .flat_map(|c| {
                [
                    entry(c.is_sending_output(), c.process.err, libc::POLLIN | libc::POLLHUP),
                    entry(c.is_receiving_input(), c.process.in_, libc::POLLOUT),
                ]
            })
            .collect();
        // SAFETY: `pfd` is valid for its own length.
        while unsafe { libc::poll(pfd.as_mut_ptr(), pfd.len() as libc::nfds_t, timeout) } < 0 {
            if errno() == libc::EINTR {
                continue;
            }
            let e = errno();
            self.cleanup();
            set_errno(e);
            die_errno!("poll");
        }
        for (i, p) in pfd.as_chunks::<2>().0.iter().enumerate() {
            if p[1].revents & (libc::POLLOUT | libc::POLLHUP | libc::POLLERR) != 0 {
                self.feed(i);
            }
            let child = &mut self.children[i];
            if child.is_working() && p[0].revents & (libc::POLLIN | libc::POLLHUP) != 0 {
                let n = strbuf::read_once(&mut child.err, child.process.err, 0);
                if n == 0 {
                    close(child.process.err);
                    self.set_state(i, ChildState::WaitCleanup);
                } else if n < 0 && errno() != libc::EAGAIN {
                    die_errno!("read");
                }
            }
        }
    }

    fn handle_child_io(&mut self, timeout: i32) {
        if self.opts.ungroup {
            for i in 0..self.children.len() {
                if self.children[i].is_receiving_input() {
                    self.feed(i);
                }
            }
            for i in 0..self.children.len() {
                if self.children[i].is_working() && self.children[i].process.in_ == 0 {
                    self.set_state(i, ChildState::WaitCleanup);
                }
            }
        } else {
            self.buffer_io(timeout);
            let owner = &mut self.children[self.output_owner];
            if owner.is_working() {
                write_stderr(&mut owner.err);
            }
        }
    }

    fn collect_finished(&mut self) -> i32 {
        let ungroup = self.opts.ungroup;
        let n = self.children.len();
        let mut result = 0;
        while self.nr_processes > 0 {
            let Some(i) = self.children.iter().position(|c| c.state == ChildState::WaitCleanup) else { break };
            let child = &mut self.children[i];
            let code = finish_command(&mut child.process);
            let code = match &mut child.data {
                Some(data) => self.tasks.task_finished(code, (!ungroup).then_some(&mut child.err), data),
                None => BUG!("bookkeeping is hard"),
            };
            if code != 0 {
                result = code;
            }
            if code < 0 {
                break;
            }
            self.nr_processes -= 1;
            child.data = None;
            child.process = ChildProcess::new();
            child.state = ChildState::Free;
            if ungroup {
                continue;
            }
            if i != self.output_owner {
                self.buffered_output.append(&mut child.err);
                continue;
            }
            write_stderr(&mut child.err);
            write_stderr(&mut self.buffered_output);
            // Pick the next process to output live, round robin.
            let owner = self.output_owner;
            let next = (0..n).find(|k| self.children[(owner + k) % n].is_working()).unwrap_or(n);
            self.output_owner = (owner + next) % n;
        }
        result
    }
}

/// Runs up to `opts.processes` children at the same time. Unless ungrouped,
/// their stdout and stderr go to stderr without interleaving.
pub fn run_processes_parallel<P: ParallelTasks>(opts: &RunProcessParallelOpts<'_>, tasks: &mut P) {
    const TIMEOUT: i32 = 100;
    const SPAWN_CAP: usize = 4;
    let tr2 = opts.tr2_category.zip(opts.tr2_label);
    if let Some((category, label)) = tr2 {
        trace2::region_enter_printf(category, label, None, format_args!("max:{}", opts.processes));
    }
    let mut pp = ParallelProcesses::init(opts, tasks);
    // Children may stop reading early, which their feeders deal with. This
    // supersedes the handler that init() installed.
    sigchain::push_ignore(libc::SIGPIPE);
    loop {
        for _ in 0..SPAWN_CAP {
            if pp.shutdown || pp.nr_processes >= opts.processes {
                break;
            }
            let code = pp.start_one();
            if code == 0 {
                continue;
            }
            if code < 0 {
                pp.shutdown = true;
                kill_children(pp.pids, -code);
            }
            break;
        }
        if pp.nr_processes == 0 {
            break;
        }
        pp.handle_child_io(TIMEOUT);
        let code = pp.collect_finished();
        if code != 0 {
            pp.shutdown = true;
            if code < 0 {
                kill_children(pp.pids, -code);
            }
        }
    }
    sigchain::pop(libc::SIGPIPE);
    pp.cleanup();
    if let Some((category, label)) = tr2 {
        trace2::region_leave(category, label, None);
    }
}

/// Prepares `git maintenance run --auto`; false if it is disabled.
pub fn prepare_auto_maintenance(r: &'static Repository, quiet: bool, maint: &mut ChildProcess) -> bool {
    let enabled = r
        .config_get_bool("maintenance.auto")
        .unwrap_or_else(|| r.config_get_int("gc.auto").is_none_or(|threshold| threshold > 0));
    if !enabled {
        return false;
    }
    let auto_detach = r
        .config_get_bool("maintenance.autodetach")
        // From when this used to run git-gc(1).
        .or_else(|| r.config_get_bool("gc.autodetach"))
        .unwrap_or_else(|| git_env_bool("GIT_TEST_MAINT_AUTO_DETACH", true));
    maint.git_cmd = true;
    maint.close_odb = Some(r);
    maint.args(["maintenance", "run", "--auto"]);
    maint.arg(if quiet { "--quiet" } else { "--no-quiet" });
    maint.arg(if auto_detach { "--detach" } else { "--no-detach" });
    true
}

pub fn run_auto_maintenance(r: &'static Repository, quiet: bool) -> i32 {
    let mut maint = ChildProcess::new();
    if prepare_auto_maintenance(r, quiet, &mut maint) { run_command(&mut maint) } else { 0 }
}

/// `enum start_bg_result`
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StartBgResult {
    Ready,
    /// The child could not be started.
    Error,
    /// The callback failed.
    CbError,
    Timeout,
    /// The child ended before it was ready.
    Died,
}

/// Starts a child that outlives this process, and waits until `wait_cb` says
/// that it is ready: 0 for ready, positive for "not yet", negative on error.
/// Do not call [`finish_command`].
pub fn start_bg_command(
    cmd: &mut ChildProcess,
    wait_cb: &mut dyn FnMut(&ChildProcess) -> i32,
    timeout_sec: u32,
) -> StartBgResult {
    if cmd.clean_on_exit {
        BUG!("start_bg_command() does not allow non-zero clean_on_exit");
    }
    cmd.trace2_child_class.get_or_insert("background");
    let result =
        if start_command(cmd) != 0 { StartBgResult::Error } else { wait_until_ready(cmd, wait_cb, timeout_sec) };
    cmd.clear();
    crate::symlinks::invalidate_lstat_cache();
    result
}

fn wait_until_ready(
    cmd: &ChildProcess,
    wait_cb: &mut dyn FnMut(&ChildProcess) -> i32,
    timeout_sec: u32,
) -> StartBgResult {
    let time_limit = trace::gettimeofday().0 + i64::from(timeout_sec);
    loop {
        let mut status = 0;
        // SAFETY: `status` is valid for writes.
        let pid_seen = unsafe { libc::waitpid(cmd.pid, &mut status, libc::WNOHANG) };
        if pid_seen == 0 {
            let (what, result) = match wait_cb(cmd) {
                0 => ("ready", StartBgResult::Ready),
                1.. if trace::gettimeofday().0 < time_limit => continue,
                // It may still get ready later, so leave it alone.
                1.. => ("timeout", StartBgResult::Timeout),
                _ => ("error", StartBgResult::CbError),
            };
            trace2::child_ready(cmd, what);
            return result;
        }
        if pid_seen == cmd.pid {
            let code = if libc::WIFEXITED(status) {
                libc::WEXITSTATUS(status)
            } else if libc::WIFSIGNALED(status) {
                libc::WTERMSIG(status) + 128
            } else {
                -1
            };
            trace2::child_exit(cmd, code);
            return StartBgResult::Died;
        }
        if errno() != libc::EINTR {
            trace2::child_exit(cmd, -1);
            return StartBgResult::Error;
        }
    }
}

/// Unsets the variables that tie a process to the current repository.
pub fn sanitize_repo_env(env: &mut Vec<Vec<u8>>) {
    for var in crate::environment::LOCAL_REPO_ENV {
        if var != "GIT_CONFIG_PARAMETERS" && var != "GIT_CONFIG_COUNT" {
            env.push(var.as_bytes().to_vec());
        }
    }
}

pub fn prepare_other_repo_env(env: &mut Vec<Vec<u8>>, new_git_dir: &[u8]) {
    sanitize_repo_env(env);
    env.push([b"GIT_DIR=", new_git_dir].concat());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_and_missing_programs() {
        // As main() of git does; the Rust runtime ignores the signal, and an
        // ignored signal is inherited by children.
        // SAFETY: the default action needs no handler.
        unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
        let mut c = ChildProcess { use_shell: true, ..ChildProcess::default() };
        c.arg("exit 7");
        assert_eq!(run_command(&mut c), 7);
        let mut c = ChildProcess { silent_exec_failure: true, ..ChildProcess::default() };
        c.arg("does-not-exist-anywhere");
        assert_eq!(start_command(&mut c), -1);
        assert_eq!(errno(), libc::ENOENT);
        let mut c = ChildProcess { use_shell: true, ..ChildProcess::default() };
        c.arg("kill -PIPE $$");
        assert_eq!(run_command(&mut c), 141);
    }

    #[test]
    fn pipes_do_not_deadlock() {
        let input = vec![b'x'; 1 << 20];
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut c = ChildProcess { use_shell: true, ..ChildProcess::default() };
        c.arg("tee /dev/stderr").env("ORI_TEST=1");
        assert_eq!(pipe_command(&mut c, Some(&input), Some((&mut out, 0)), Some((&mut err, 0))), 0);
        assert_eq!((out.len(), err.len()), (input.len(), input.len()));
        let mut c = ChildProcess { use_shell: true, ..ChildProcess::default() };
        c.args(["printf %s \"$ORI_TEST:$1\"", "sh", "a b"]).env("ORI_TEST=v");
        let mut out = Vec::new();
        assert_eq!(capture_command(&mut c, &mut out, 0), 0);
        // As upstream, `"$@"` is appended to a command with arguments.
        assert_eq!(out, b"v:shsha b");
    }

    #[test]
    fn dying_in_an_async_proc_only_ends_its_thread() {
        let mut a = Async { in_: 0, out: -1, ..Async::default() };
        assert_eq!(start_async(&mut a, |_, _| die!("expected by the test")), 0);
        let mut buf = [0; 8];
        assert_eq!(xread(a.out, &mut buf), 0);
        assert_eq!(finish_async(&mut a), 128);
        close(a.out);
        let mut a = Async { in_: 0, out: -1, ..Async::default() };
        let r = start_async(&mut a, |_, out| {
            assert!(write_in_full(out, b"hi"));
            close(out);
            3
        });
        assert_eq!(r, 0);
        assert_eq!(xread(a.out, &mut buf), 2);
        close(a.out);
        assert_eq!(finish_async(&mut a), 3);
    }
}
