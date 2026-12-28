use crate::{COMMANDS, Context, ExitStatus};
use fori_core::{Error, Result};
use fori_repo::{DiscoverOptions, Repository};
use std::{
    env,
    ffi::{OsStr, OsString},
    io::Write,
    os::unix::ffi::OsStrExt,
    path::Path,
};

pub(super) fn dispatch(args: &[OsString], out: &mut dyn Write) -> Result<ExitStatus> {
    let mut args = args.iter();
    let mut cwd = env::current_dir().map_err(|e| Error::io("get working directory", ".", e))?;
    let mut overrides = Vec::new();
    let mut git_dir = env::var_os("GIT_DIR");
    let mut worktree = None;
    let mut optional_locks = env::var_os("GIT_OPTIONAL_LOCKS").is_none_or(|v| {
        !matches!(v.as_bytes().to_ascii_lowercase().as_slice(), b"" | b"0" | b"false" | b"off" | b"no")
    });
    let driver = loop {
        let Some(arg) = args.next() else { return Ok(ExitStatus::Usage) };
        match arg.as_bytes() {
            b"-C" => {
                let Some(dir) = args.next() else { return Ok(ExitStatus::Usage) };
                if !dir.is_empty() {
                    let path = cwd.join(dir);
                    cwd = path.canonicalize().map_err(|e| Error::io("change directory to", &path, e))?;
                    if !cwd.is_dir() {
                        return Err(Error::invalid("not a directory"));
                    }
                }
            }
            b"-c" => {
                let Some(v) = args.next() else { return Ok(ExitStatus::Usage) };
                overrides.push(v.clone());
            }
            b"--git-dir" | b"--work-tree" => {
                let Some(value) = args.next() else { return Ok(ExitStatus::Usage) };
                if arg == "--git-dir" { git_dir = Some(value.clone()) } else { worktree = Some(Path::new(value)) }
            }
            bytes if bytes.starts_with(b"--git-dir=") => {
                git_dir = bytes.strip_prefix(b"--git-dir=").map(|v| OsStr::from_bytes(v).to_owned())
            }
            bytes if bytes.starts_with(b"--work-tree=") => {
                worktree = bytes.strip_prefix(b"--work-tree=").map(|v| Path::new(OsStr::from_bytes(v)))
            }
            b"--no-optional-locks" => optional_locks = false,
            b"--no-pager" | b"-P" => (),
            bytes if bytes.starts_with(b"-") => return Err(Error::unsupported("global option")),
            name => match COMMANDS.iter().find(|(key, _)| *key == name) {
                Some((_, driver)) => break *driver,
                None => return Err(Error::unsupported("command")),
            },
        }
    };
    let options = DiscoverOptions { git_dir: git_dir.as_deref().map(Path::new), worktree, overrides: &overrides };
    let mut repo = Repository::discover_with(&cwd, &options)?;
    repo.optional_locks = optional_locks;
    let mut ctx =
        Context { repo, out, cwd, overrides, optional_locks, git_dir, storage: Default::default(), author_env: None };
    driver(&mut ctx, args.as_slice())
}
