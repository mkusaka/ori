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
    /// A repository-local override in the process environment belongs only
    /// to the top-level command, not to its in-process submodule operations.
    pub fn local_env(&self, key: &str) -> Option<OsString> {
        if self.no_replace_objects && key == "GIT_NO_REPLACE_OBJECTS" {
            return Some("1".into());
        }
        if self.nested { None } else { env::var_os(key) }
    }

    /// Environment shared by commands, filters, and hooks launched from the
    /// repository root. A hook's prospective index is supplied by its caller.
    pub fn child_env(&self, cmd: &mut Command) {
        fori_core::child::prepare_path(cmd);
        if self.nested {
            // Git's sanitize_repo_env keeps command configuration, not
            // repository-local variables. GIT_DIR and GIT_PREFIX follow.
            for name in [
                "GIT_ALTERNATE_OBJECT_DIRECTORIES",
                "GIT_CONFIG",
                "GIT_OBJECT_DIRECTORY",
                "GIT_WORK_TREE",
                "GIT_IMPLICIT_WORK_TREE",
                "GIT_GRAFT_FILE",
                "GIT_INDEX_FILE",
                "GIT_NO_REPLACE_OBJECTS",
                "GIT_REPLACE_REF_BASE",
                "GIT_SHALLOW_FILE",
                "GIT_COMMON_DIR",
            ] {
                cmd.env_remove(name);
            }
        }
        cmd.env("GIT_PREFIX", OsStr::from_bytes(&self.layout.prefix));
        if let Some(dir) = &self.child_git_dir {
            cmd.env("GIT_DIR", dir);
        }
        if self.child_worktree {
            cmd.env("GIT_WORK_TREE", ".");
        }
        if self.no_replace_objects {
            cmd.env("GIT_NO_REPLACE_OBJECTS", "1");
        }
        let paths = self.config.pathspec_defaults;
        if let Some(literal) = paths.literal {
            cmd.env("GIT_LITERAL_PATHSPECS", if literal { "1" } else { "0" });
        }
        for (key, enabled) in [
            ("GIT_GLOB_PATHSPECS", paths.glob),
            ("GIT_NOGLOB_PATHSPECS", paths.noglob),
            ("GIT_ICASE_PATHSPECS", paths.icase),
        ] {
            if enabled {
                cmd.env(key, "1");
            }
        }
        if let Some(parameters) = &self.child_parameters {
            cmd.env("GIT_CONFIG_PARAMETERS", parameters);
        }
        if !self.optional_locks {
            cmd.env("GIT_OPTIONAL_LOCKS", "0");
        }
    }
}
