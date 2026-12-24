//! What the commands of the tests find in `$PATH`: the programs that an
//! installation has, and never those of another Git, like the one of the system.

#![allow(dead_code)]

use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::Command;

/// The programs that another Git has in a directory of `$PATH`.
const OTHERS: [&str; 7] =
    ["git", "git-upload-pack", "git-receive-pack", "git-upload-archive", "git-shell", "git-cvsserver", "scalar"];

/// Links our programs into `bin`, with the names that `compat/install.sh` uses.
/// Those of other crates are there only if they have been built as well.
pub fn install(git: &Path, bin: &Path) {
    let out = Command::new(git).arg("--list-cmds=builtins").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    symlink(git, bin.join("git")).unwrap();
    for name in String::from_utf8(out.stdout).unwrap().lines().chain(["submodule"]) {
        let _ = symlink(git, bin.join(format!("git-{name}")));
    }
    for name in [
        "git-daemon",
        "git-http-backend",
        "git-http-fetch",
        "git-http-push",
        "git-imap-send",
        "git-merge-octopus",
        "git-merge-one-file",
        "git-merge-resolve",
        "git-remote-http",
        "git-sh-i18n--envsubst",
        "git-shell",
        "scalar",
    ] {
        let program = git.with_file_name(name);
        if program.is_file() {
            symlink(program, bin.join(name)).unwrap();
        }
    }
}

/// Makes `dir`, for `$PATH` ahead of the directories of the system: what would
/// be found there of another Git fails, and `check_others()` tells of it.
pub fn refuse_others(dir: &Path) -> &Path {
    if !dir.is_dir() {
        std::fs::create_dir(dir).unwrap();
        let log = dir.join("reached");
        let script =
            format!("#!/bin/sh\necho \"another Git was reached: $0 $*\" | tee -a '{}' >&2\nexit 99\n", log.display());
        for name in OTHERS {
            std::fs::write(dir.join(name), &script).unwrap();
            std::fs::set_permissions(dir.join(name), PermissionsExt::from_mode(0o755)).unwrap();
        }
    }
    dir
}

/// Removes the directory, and fails if one of the programs in it was started.
/// Both sides of a comparison may have done that, so that they are equal.
pub fn check_others(dir: &Path) {
    let reached = std::fs::read_to_string(dir.join("reached")).unwrap_or_default();
    let _ = std::fs::remove_dir_all(dir);
    if !std::thread::panicking() {
        assert!(reached.is_empty(), "{reached}");
    }
}
