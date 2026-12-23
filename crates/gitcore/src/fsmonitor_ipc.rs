//! The client of the file system monitor daemon. Ported from fsmonitor-ipc.c and
//! compat/fsmonitor/fsm-ipc-unix.c.

use crate::fsmonitor_path_utils::is_fs_remote;
use crate::hash::{HashAlgo, HashCtx};
use crate::path::{interpolate_path, repo_git_path};
use crate::repository::{Repository, leak, the_repository};
use crate::run_command::{ChildProcess, run_command};
use crate::simple_ipc::{IpcActiveState, IpcClientConnectOptions, ipc_client_try_connect, ipc_get_active_state};
use crate::trace2;
use crate::usage::b;
use std::cell::Cell;

/// `fsmonitor_ipc__get_path()`: where a `git-fsmonitor--daemon` process will
/// listen.  This is a per-worktree value.
pub fn get_path(r: &'static Repository) -> &'static [u8] {
    thread_local! {
        static IPC_PATH: Cell<Option<&'static [u8]>> = const { Cell::new(None) };
    }
    if let Some(path) = IPC_PATH.get() {
        return path;
    }
    let path = if is_fs_remote(r.git_dir()) != Some(true) {
        // By default the socket file is created in the .git directory of the
        // running command's repository; `scalar reconfigure --all` has only `r`.
        let r = if the_repository().has_git_dir() { the_repository() } else { r };
        repo_git_path(r, "fsmonitor--daemon.ipc")
    } else {
        let mut c = HashCtx::new(HashAlgo::Sha1);
        c.update(r.work_tree().unwrap_or_default());
        // Create the socket file in either socketDir or $HOME
        let dir = r.config_get_string("fsmonitor.socketdir").filter(|dir| !dir.is_empty());
        let ipc_file = xstrfmt!("{}/.git-fsmonitor-{}", b(dir.as_deref().unwrap_or(b"~")), c.finish());
        interpolate_path(&ipc_file, true).unwrap_or_else(|| die!("Invalid path: {}", b(&ipc_file)))
    };
    let path = leak(path);
    IPC_PATH.set(Some(path));
    path
}

/// `fsmonitor_ipc__get_state()`
pub fn get_state() -> IpcActiveState {
    ipc_get_active_state(get_path(the_repository()))
}

fn spawn_daemon() -> i32 {
    let mut cmd = ChildProcess {
        git_cmd: true,
        no_stdin: true,
        no_stdout: true,
        no_stderr: true,
        close_fd_above_stderr: true,
        trace2_child_class: Some("fsmonitor"),
        ..ChildProcess::default()
    };
    cmd.args.extend([b"fsmonitor--daemon".to_vec(), b"start".to_vec()]);
    run_command(&mut cmd)
}

/// `fsmonitor_ipc__send_query()`: asks for the set of changed files since the
/// given token, starting the daemon if it is not running; `None` on error.
pub fn send_query(since_token: &[u8]) -> Option<Vec<u8>> {
    let mut options = IpcClientConnectOptions { wait_if_busy: true, ..IpcClientConnectOptions::default() };
    let path = get_path(the_repository());

    trace2::region_enter("fsm_client", "query", None);
    trace2::data_string("fsm_client", None, "query/command", since_token);
    let mut tried_to_spawn = false;
    let answer = loop {
        match ipc_client_try_connect(path, &options) {
            Ok(connection) => {
                let answer = connection.send_command(since_token);
                drop(connection);
                let len = answer.as_ref().map_or(0, Vec::len);
                trace2::data_intmax("fsm_client", None, "query/response-length", len as i64);
                break answer;
            }
            Err(IpcActiveState::NotListening | IpcActiveState::PathNotFound) => {
                if tried_to_spawn {
                    break None;
                }
                tried_to_spawn = true;
                if spawn_daemon() != 0 {
                    break None;
                }
                // Try again, but this time give the daemon a chance to actually
                // create the pipe/socket.
                //
                // Granted, the daemon just started so it can't possibly have any FS
                // cached yet, so we'll always get a trivial answer. BUT the answer
                // should include a new token that can serve as the basis for
                // subsequent requests.
                options.wait_if_not_found = true;
            }
            Err(IpcActiveState::InvalidPath) => {
                error!("fsmonitor_ipc__send_query: invalid path '{}'", b(path));
                break None;
            }
            Err(_) => {
                error!("fsmonitor_ipc__send_query: unspecified error on '{}'", b(path));
                break None;
            }
        }
    };
    trace2::region_leave("fsm_client", "query", None);
    answer
}

/// `fsmonitor_ipc__send_command()`: sends the command to the daemon, which must
/// be running, and returns its answer.
pub fn send_command(command: &[u8]) -> Vec<u8> {
    let options = IpcClientConnectOptions { wait_if_busy: true, ..IpcClientConnectOptions::default() };
    let Ok(connection) = ipc_client_try_connect(get_path(the_repository()), &options) else {
        die!("fsmonitor--daemon is not running");
    };
    let answer = connection.send_command(command);
    answer.unwrap_or_else(|| die!("could not send '{}' command to fsmonitor--daemon", b(command)))
}
