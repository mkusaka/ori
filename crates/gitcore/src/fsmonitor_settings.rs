//! Whether and how to use a file system monitor. Ported from
//! fsmonitor-settings.c and compat/fsmonitor/fsm-settings-unix.c.

use crate::fsmonitor_ipc;
use crate::fsmonitor_path_utils::{get_fs_info, is_fs_remote};
use crate::path::dirname;
use crate::repository::Repository;
use crate::usage::b;
use crate::wrapper::{getenv, xgetcwd};

/// `enum fsmonitor_mode`
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum FsmonitorMode {
    /// See the reason.
    Incompatible,
    Disabled,
    /// `core.fsmonitor=<hook_path>`
    Hook,
    /// `core.fsmonitor=<true>`
    Ipc,
}

/// Incompatibility reasons: `enum fsmonitor_reason`
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum FsmonitorReason {
    /// No incompatibility or when disabled.
    Ok,
    Bare,
    /// FS error probing for compatibility.
    Error,
    Remote,
    /// NTFS,FAT32 do not support Unix sockets.
    NoSockets,
}

/// `struct fsmonitor_settings`
#[derive(Clone, Debug)]
pub struct FsmonitorSettings {
    mode: FsmonitorMode,
    reason: FsmonitorReason,
    hook_path: Option<Vec<u8>>,
}

/// Remote working directories are problematic for FSMonitor.
///
/// The underlying file system on the server machine and/or the remote mount type
/// dictates whether notification events are available at all to remote client
/// machines.
///
/// Kernel differences between the server and client machines also dictate the how
/// (buffering, frequency, de-dup) the events are delivered to client machine
/// processes.
///
/// A client machine (such as a laptop) may choose to suspend/resume and it is
/// unclear (without lots of testing) whether the watcher can resync after a
/// resume.  We might be able to treat this as a normal "events were dropped by
/// the kernel" event and do our normal "flush and resync" --or-- we might need to
/// close the existing (zombie?) notification fd and create a new one.
///
/// In theory, the above issues need to be addressed whether we are using the Hook
/// or IPC API.
///
/// So (for now at least), mark remote working directories as incompatible unless
/// 'fsmonitor.allowRemote' is true.
fn check_remote(r: &'static Repository, worktree: &[u8]) -> FsmonitorReason {
    match is_fs_remote(worktree) {
        Some(false) => FsmonitorReason::Ok,
        Some(true) if r.config_get_bool("fsmonitor.allowremote") == Some(true) => FsmonitorReason::Ok,
        Some(true) => FsmonitorReason::Remote,
        None => FsmonitorReason::Error,
    }
}

/// For the builtin FSMonitor, we create the Unix domain socket for the IPC in the
/// .git directory.  If the working directory is remote, then the socket will be
/// created on the remote file system.  This can fail if the remote file system
/// does not support UDS file types (e.g. smbfs to a Windows server) or if the
/// remote kernel does not allow a non-local process to bind() the socket.  (These
/// problems could be fixed by moving the UDS out of the .git directory and to a
/// well-known local directory on the client machine, but care should be taken to
/// ensure that $HOME is actually local and not a managed file share.)
///
/// FAT32 and NTFS working directories are problematic too.
///
/// The builtin FSMonitor uses a Unix domain socket in the .git directory for IPC.
/// These Windows drive formats do not support Unix domain sockets, so mark them
/// as incompatible for the daemon.
fn check_uds_volume(r: &'static Repository) -> FsmonitorReason {
    match get_fs_info(dirname(fsmonitor_ipc::get_path(r))) {
        None => FsmonitorReason::Error,
        Some(fs) if fs.is_remote || fs.typename == b"msdos" || fs.typename == b"ntfs" => FsmonitorReason::NoSockets,
        Some(_) => FsmonitorReason::Ok,
    }
}

fn check_for_incompatible(r: &'static Repository, ipc: bool) -> FsmonitorReason {
    // Bare repositories don't have a working directory and therefore have nothing
    // to watch.
    let Some(worktree) = r.work_tree() else { return FsmonitorReason::Bare };
    match check_remote(r, worktree) {
        FsmonitorReason::Ok if ipc => check_uds_volume(r),
        reason => reason,
    }
}

impl Repository {
    fn fsmonitor_settings<T>(&'static self, f: impl FnOnce(&FsmonitorSettings) -> T) -> T {
        if self.fsmonitor.borrow().is_none() {
            self.lookup_fsmonitor_settings();
        }
        match &*self.fsmonitor.borrow() {
            Some(s) => f(s),
            None => BUG!("no fsmonitor settings"),
        }
    }

    fn lookup_fsmonitor_settings(&'static self) {
        // Overload the existing "core.fsmonitor" config setting (which has
        // historically been either unset or a hook pathname) to now allow a
        // boolean value to enable the builtin FSMonitor or to turn everything
        // off.  (This does imply that you can't use a hook script named "true" or
        // "false", but that's OK.)
        let hook = match self.config_get_maybe_bool("core.fsmonitor") {
            Some(true) => return self.set_fsmonitor_ipc(),
            Some(false) => None,
            None if self.config_get_value("core.fsmonitor").is_none() => getenv("GIT_TEST_FSMONITOR"),
            None => self.config_get_pathname("core.fsmonitor"),
        };
        match hook.filter(|path| !path.is_empty()) {
            Some(path) => self.set_fsmonitor_hook(&path),
            None => self.set_fsmonitor_disabled(),
        }
    }

    /// `fsm_settings__get_mode()`
    pub fn fsmonitor_mode(&'static self) -> FsmonitorMode {
        self.fsmonitor_settings(|s| s.mode)
    }

    /// `fsm_settings__get_hook_path()`
    pub fn fsmonitor_hook_path(&'static self) -> Option<Vec<u8>> {
        self.fsmonitor_settings(|s| s.hook_path.clone())
    }

    /// `fsm_settings__get_reason()`
    pub fn fsmonitor_reason(&'static self) -> FsmonitorReason {
        self.fsmonitor_settings(|s| s.reason)
    }

    fn set_fsmonitor(&'static self, mode: FsmonitorMode, reason: FsmonitorReason, hook_path: Option<&[u8]>) {
        let (mode, hook_path) = match reason {
            FsmonitorReason::Ok => (mode, hook_path.map(<[u8]>::to_vec)),
            _ => (FsmonitorMode::Incompatible, None),
        };
        *self.fsmonitor.borrow_mut() = Some(FsmonitorSettings { mode, reason, hook_path });
    }

    /// `fsm_settings__set_ipc()`
    pub fn set_fsmonitor_ipc(&'static self) {
        self.set_fsmonitor(FsmonitorMode::Ipc, check_for_incompatible(self, true), None);
    }

    /// `fsm_settings__set_hook()`
    pub fn set_fsmonitor_hook(&'static self, path: &[u8]) {
        self.set_fsmonitor(FsmonitorMode::Hook, check_for_incompatible(self, false), Some(path));
    }

    /// `fsm_settings__set_disabled()`
    pub fn set_fsmonitor_disabled(&'static self) {
        self.set_fsmonitor(FsmonitorMode::Disabled, FsmonitorReason::Ok, None);
    }

    /// `fsm_settings__get_incompatible_msg()`
    pub fn fsmonitor_incompatible_msg(&'static self, reason: FsmonitorReason) -> Vec<u8> {
        let worktree = b(self.work_tree().unwrap_or_default());
        match reason {
            FsmonitorReason::Ok => Vec::new(),
            FsmonitorReason::Bare => {
                xstrfmt!(_("bare repository '{}' is incompatible with fsmonitor"), b(&xgetcwd()))
            }
            FsmonitorReason::Error => {
                xstrfmt!(_("repository '{}' is incompatible with fsmonitor due to errors"), worktree)
            }
            FsmonitorReason::Remote => {
                xstrfmt!(_("remote repository '{}' is incompatible with fsmonitor"), worktree)
            }
            FsmonitorReason::NoSockets => xstrfmt!(
                _("socket directory '{}' is incompatible with fsmonitor due to lack of Unix sockets support"),
                b(dirname(fsmonitor_ipc::get_path(self)))
            ),
        }
    }
}
