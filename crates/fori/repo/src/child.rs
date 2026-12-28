use crate::Repository;
use std::{
    env,
    ffi::{OsStr, OsString},
    os::unix::ffi::{OsStrExt, OsStringExt},
    process::Command,
};

fn quote(out: &mut Vec<u8>, value: &[u8]) {
    out.push(b'\'');
    for &c in value {
        if matches!(c, b'\'' | b'!') {
            out.extend_from_slice(b"'\\");
            out.push(c);
            out.push(b'\'')
        } else {
            out.push(c)
        }
    }
    out.push(b'\'')
}
pub(crate) fn parameters(args: &[OsString]) -> Option<OsString> {
    if args.is_empty() {
        return None;
    }
    let mut out = env::var_os("GIT_CONFIG_PARAMETERS").unwrap_or_default().into_vec();
    for arg in args {
        if !out.is_empty() {
            out.push(b' ')
        }
        let mut pair = arg.as_bytes().splitn(2, |c| *c == b'=');
        quote(&mut out, pair.next().unwrap_or_default());
        out.push(b'=');
        if let Some(v) = pair.next() {
            quote(&mut out, v)
        }
    }
    Some(OsString::from_vec(out))
}
impl Repository {
    /// Environment shared by commands, filters, and hooks launched from the
    /// repository root. A hook's prospective index is supplied by its caller.
    pub fn child_env(&self, cmd: &mut Command) {
        fori_core::child::prepare_path(cmd);
        cmd.env("GIT_PREFIX", OsStr::from_bytes(&self.layout.prefix));
        if let Some(dir) = &self.child_git_dir {
            cmd.env("GIT_DIR", dir);
        }
        if self.child_worktree {
            cmd.env("GIT_WORK_TREE", ".");
        }
        if let Some(parameters) = &self.child_parameters {
            cmd.env("GIT_CONFIG_PARAMETERS", parameters);
        }
        if !self.optional_locks {
            cmd.env("GIT_OPTIONAL_LOCKS", "0");
        }
    }
}
