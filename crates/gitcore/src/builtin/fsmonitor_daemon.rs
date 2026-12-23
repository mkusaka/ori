//! `git fsmonitor--daemon`. Ported from builtin/fsmonitor--daemon.c. What serves
//! the clients is in [`crate::fsmonitor_daemon`].

use crate::abspath::{absolute_path, is_directory};
use crate::config::{git_config_bool_or_int, git_config_int, repo_config};
use crate::environment::git_default_config;
use crate::fsm_listen::Listener;
use crate::fsmonitor::TRACE_FSMONITOR;
use crate::fsmonitor_daemon::DaemonState;
use crate::fsmonitor_ipc::{get_path, get_state, send_command};
use crate::fsmonitor_path_utils::get_alias;
use crate::fsmonitor_settings::FsmonitorReason;
use crate::parse_options::*;
use crate::repository::{Repository, the_repository};
use crate::run_command::{ChildProcess, StartBgResult, start_bg_command};
use crate::simple_ipc::{IpcActiveState, IpcServer, IpcServerOpts};
use crate::trace2;
use crate::usage::b;
use crate::wrapper::{chdir, getenv, mkdir, sleep_millisec};
use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

const USAGE: &[&str] = &[
    "git fsmonitor--daemon start [<options>]",
    "git fsmonitor--daemon run [<options>]",
    "git fsmonitor--daemon stop",
    "git fsmonitor--daemon status",
];

fn worktree() -> &'static [u8] {
    the_repository().work_tree().unwrap_or_default()
}

/// Acting as a CLIENT.
///
/// Send a "quit" command to the `git-fsmonitor--daemon` (if running) and wait for
/// it to shutdown.
fn do_as_client_send_stop() -> i32 {
    const MAX_WAIT_MS: i32 = 30000;
    // The quit command does not return any response data.
    send_command(b"quit");

    trace2::region_enter("fsm_client", "polling-for-daemon-exit", None);
    let mut elapsed_ms = 0;
    while get_state() == IpcActiveState::Listening && elapsed_ms < MAX_WAIT_MS {
        sleep_millisec(50);
        elapsed_ms += 50;
    }
    trace2::region_leave("fsm_client", "polling-for-daemon-exit", None);
    if elapsed_ms >= MAX_WAIT_MS {
        return error!("daemon did not stop within {} seconds", MAX_WAIT_MS / 1000);
    }
    0
}

fn do_as_client_status() -> i32 {
    if get_state() == IpcActiveState::Listening {
        printf!(_("fsmonitor-daemon is watching '{}'\n"), b(worktree()));
        0
    } else {
        printf!(_("fsmonitor-daemon is not watching '{}'\n"), b(worktree()));
        1
    }
}

/// `fsmonitor_run_daemon_1()`
fn serve(state: &Arc<DaemonState>, path_ipc: &[u8], mut listener: Listener, nr_threads: i32) -> i32 {
    // Start the IPC thread pool before the we've started the file system event
    // listener thread so that we have the IPC handle before we need it.
    //
    // We know that there are no other active threads yet, so we can let the IPC
    // layer temporarily chdir() if it needs to when creating the server side of the
    // Unix domain socket.
    let opts = IpcServerOpts { nr_threads, uds_disallow_chdir: false };
    let handler = state.clone();
    let handle_client = Box::new(move |command: &[u8], reply: &_| handler.handle_client(command, reply));
    let Ok(mut server) = IpcServer::init_async(path_ipc, &opts, handle_client) else {
        return error_errno!("could not start IPC thread pool on '{}'", b(path_ipc));
    };

    // Start the fsmonitor listener thread to collect filesystem events.
    let stopper = listener.stopper();
    let (watching, ipc_server) = (state.clone(), server.handle());
    let listen = move || {
        trace2::thread_start("fsm-listen");
        trace_printf_key!(&TRACE_FSMONITOR, "Watching: worktree '{}'", b(&watching.path_worktree_watch));
        if let Some(gitdir) = &watching.path_gitdir_watch {
            trace_printf_key!(&TRACE_FSMONITOR, "Watching: gitdir '{}'", b(gitdir));
        }
        let listen_error_code = listener.run(&ipc_server);
        drop(listener);
        trace2::thread_exit();
        listen_error_code
    };
    let listener_thread = std::thread::Builder::new().spawn(listen);

    // Start the health thread to watch over our process. There is nothing for it to
    // do on Unix, where the file system events tell about everything that requires
    // the daemon to shut down.
    let health = || {
        trace2::thread_start("fsm-health");
        trace2::thread_exit();
    };
    let health_thread = listener_thread.is_ok().then(|| std::thread::Builder::new().spawn(health));

    let mut err = 0;
    if listener_thread.is_err() {
        server.stop_async();
        err = error!("could not start fsmonitor listener thread");
    } else if let Some(Err(_)) = health_thread {
        server.stop_async();
        err = error!("could not start fsmonitor health thread");
    }

    // The daemon is now fully functional in background threads. Wait for the IPC
    // thread pool to shutdown (whether by client request, from filesystem activity,
    // or an error).
    server.wait();

    // The fsmonitor listener thread may have received a shutdown event from the IPC
    // thread pool, but it doesn't hurt to tell it again.  And wait for it to
    // shutdown.
    let mut listen_error_code = 0;
    if let Ok(thread) = listener_thread {
        stopper.stop_async();
        listen_error_code = thread.join().unwrap_or(-1);
    }
    if let Some(Ok(thread)) = health_thread {
        let _ = thread.join();
    }
    if err != 0 { err } else { listen_error_code }
}

fn fsmonitor_run_daemon(ipc_threads: i32) -> i32 {
    let repo = the_repository();
    // Prepare to (recursively) watch the <worktree-root> directory.
    let path_worktree_watch = absolute_path(worktree());
    let Some(alias) = get_alias(&path_worktree_watch) else { return -1 };

    // We create and delete cookie files somewhere inside the .git directory to help
    // us keep sync with the file system.  If ".git" is not a directory, then
    // <gitdir> is not inside the cone of <worktree-root>, so set up a second watch
    // to watch the <gitdir> so that we get events for the cookie files.
    let mut path_gitdir = [&path_worktree_watch[..], b"/.git"].concat();
    let watch_gitdir = !is_directory(&path_gitdir);
    if watch_gitdir {
        path_gitdir = absolute_path(repo.git_dir());
        if path_gitdir.ends_with(b"/.") {
            path_gitdir.truncate(path_gitdir.len() - 2);
        }
    }

    // We will write filesystem syncing cookie files into
    // <gitdir>/<fsmonitor-dir>/<cookie-dir>/<pid>-<seq>.
    //
    // The extra layers of subdirectories here keep us from changing the mtime on
    // ".git/" or ".git/foo/" when we create or delete cookie files.
    //
    // There have been problems with some IDEs that do a non-recursive watch of the
    // ".git/" directory and run a series of commands any time something happens. If
    // these made us create a cookie file there, the process would repeat and the
    // machine never go idle.
    for dir in [&b"/fsmonitor--daemon"[..], b"/fsmonitor--daemon/cookies"] {
        mkdir(&[&path_gitdir, dir].concat(), 0o777);
    }

    // We create a unix domain socket inside of the ".git" directory.
    let path_ipc = absolute_path(get_path(repo));

    // Confirm that we can create platform-specific resources for the filesystem
    // listener before we bother starting all the threads.
    let state = Arc::new(DaemonState::new(
        path_worktree_watch,
        &path_gitdir,
        watch_gitdir,
        alias,
        repo.ignore_case(),
        Some(repo.trace2_repo_id.load(Relaxed)),
    ));
    let Some(listener) = Listener::new(&state) else {
        return error!("could not initialize listener thread");
    };

    // CD out of the worktree root directory. We assume that our FS and IPC listener
    // threads have either opened all of the handles that they need or will do
    // everything using absolute paths.
    if let Some(home) = getenv("HOME").filter(|home| !home.is_empty())
        && chdir(&home) != 0
    {
        die_errno!("could not cd home '{}'", b(&home));
    }
    serve(&state, &path_ipc, listener, ipc_threads)
}

/// Technically, we don't need to probe for an existing daemon process, since we
/// could just run and fail if the socket is busy. However, this method gives us a
/// nicer error message for a common error case.
fn die_if_already_running() {
    if get_state() == IpcActiveState::Listening {
        die!("fsmonitor--daemon is already running '{}'", b(worktree()));
    }
}

fn try_to_run_foreground_daemon(detach_console: bool, ipc_threads: i32, announce_startup: bool) -> i32 {
    die_if_already_running();
    if announce_startup {
        eprintf!(_("running fsmonitor-daemon in '{}'\n"), b(worktree()));
    }
    // Create a new session so that the daemon is detached from the parent's process
    // group.  This prevents shells with job control (e.g. bash with "set -m") from
    // waiting on the daemon when they wait for a foreground command that implicitly
    // spawned it.
    //
    // SAFETY: no memory is involved.
    if detach_console && unsafe { libc::setsid() } == -1 {
        warning_errno!("setsid failed");
    }
    fsmonitor_run_daemon(ipc_threads)
}

fn bg_wait_cb(_: &ChildProcess) -> i32 {
    match get_state() {
        // child is "ready"
        IpcActiveState::Listening => 0,
        // give child more time
        IpcActiveState::NotListening | IpcActiveState::PathNotFound => 1,
        // all the time in world won't help
        _ => -1,
    }
}

fn try_to_start_background_daemon(ipc_threads: i32, start_timeout_sec: i32, announce_startup: bool) -> i32 {
    die_if_already_running();
    if announce_startup {
        eprintf!(_("starting fsmonitor-daemon in '{}'\n"), b(worktree()));
    }
    let mut cp = ChildProcess {
        git_cmd: true,
        no_stdin: true,
        no_stdout: true,
        no_stderr: true,
        close_fd_above_stderr: true,
        ..ChildProcess::default()
    };
    cp.args(["fsmonitor--daemon", "run", "--detach"]);
    cp.arg(format!("--ipc-threads={ipc_threads}"));
    match start_bg_command(&mut cp, &mut bg_wait_cb, start_timeout_sec as u32) {
        StartBgResult::Ready => 0,
        StartBgResult::Error | StartBgResult::CbError => error!("daemon failed to start"),
        StartBgResult::Timeout => error!("daemon not online yet"),
        StartBgResult::Died => error!("daemon terminated"),
    }
}

pub fn cmd_fsmonitor_daemon(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let repo = the_repository();
    let ipc_threads = Cell::new(8);
    let start_timeout_sec = Cell::new(60);
    let announce_startup = Cell::new(false);
    let detach_console = Cell::new(false);
    repo_config(Some(repo), &mut |var, value, kvi| {
        let out_of_range = |i: i32| error!("value of '{}' out of range: {}", b(var), i);
        match var {
            b"fsmonitor.ipcthreads" => match git_config_int(var, value, kvi) {
                i if i < 1 => return out_of_range(i),
                i => ipc_threads.set(i),
            },
            b"fsmonitor.starttimeout" => match git_config_int(var, value, kvi) {
                i if i < 0 => return out_of_range(i),
                i => start_timeout_sec.set(i),
            },
            b"fsmonitor.announcestartup" => match git_config_bool_or_int(var, value, kvi).as_int() {
                i if i < 0 => return error!("value of '{}' not bool or int: {}", b(var), i),
                i => announce_startup.set(i != 0),
            },
            _ => return git_default_config(var, value, kvi),
        }
        0
    });

    let options = [
        opt_bool(0, "detach", &detach_console, "detach from console"),
        opt_integer(0, "ipc-threads", &ipc_threads, "use <n> ipc worker threads"),
        opt_integer(0, "start-timeout", &start_timeout_sec, "max seconds to wait for background daemon startup"),
    ];
    parse_options(&mut args, prefix, &options, USAGE, 0);
    let [subcmd] = &args[..] else { usage_with_options(USAGE, &options) };
    let (ipc_threads, announce_startup) = (ipc_threads.get(), announce_startup.get());
    if ipc_threads < 1 {
        die!("invalid 'ipc-threads' value ({})", ipc_threads);
    }

    // If the repo is fsmonitor-compatible, explicitly set IPC-mode (without
    // bothering to load the `core.fsmonitor` config settings).
    //
    // If the repo is not compatible, the repo-settings will be set to incompatible
    // rather than IPC, so we can ask for the reason to detect the discrepancy.
    repo.set_fsmonitor_ipc();
    let reason = repo.fsmonitor_reason();
    if reason != FsmonitorReason::Ok {
        die!("{}", b(&repo.fsmonitor_incompatible_msg(reason)));
    }

    let result = match &subcmd[..] {
        b"start" => try_to_start_background_daemon(ipc_threads, start_timeout_sec.get(), announce_startup),
        b"run" => try_to_run_foreground_daemon(detach_console.get(), ipc_threads, announce_startup),
        b"stop" => do_as_client_send_stop(),
        b"status" => do_as_client_status(),
        _ => die!("Unhandled subcommand '{}'", b(subcmd)),
    };
    i32::from(result != 0)
}
