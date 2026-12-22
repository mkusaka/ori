//! The client of the file system monitor daemon. Ported from fsmonitor-ipc.c and
//! compat/fsmonitor/fsm-ipc-unix.c.

use crate::fsmonitor_path_utils::is_fs_remote;
use crate::hash::{HashAlgo, HashCtx};
use crate::path::{interpolate_path, repo_git_path};
use crate::repository::{Repository, leak, the_repository};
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
        // By default the socket file is created in the .git directory
        repo_git_path(the_repository(), "fsmonitor--daemon.ipc")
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

/// `fsmonitor_ipc__send_query()`: asks for the set of changed files since the
/// given token; `None` on error.
pub fn send_query(_since_token: &[u8]) -> Option<Vec<u8>> {
    die!("not ported: asking the file system monitor daemon")
}
