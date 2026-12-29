use crate::{COMMANDS, Context, ExitStatus, Needs, Standalone};
use fori_core::{Error, Result};
use fori_repo::{DiscoverOptions, Repository};
use std::{
    env,
    ffi::{OsStr, OsString},
    io::Write,
    os::unix::ffi::OsStrExt,
    path::Path,
};

fn config_env(pair: &[u8]) -> Result<OsString> {
    let mut parts = pair.rsplitn(2, |&b| b == b'=');
    let variable =
        parts.next().filter(|s| !s.is_empty()).ok_or_else(|| Error::invalid("missing config environment variable"))?;
    let key = parts.next().filter(|s| !s.is_empty()).ok_or_else(|| Error::invalid("missing config key"))?;
    let value = env::var_os(OsStr::from_bytes(variable))
        .ok_or_else(|| Error::invalid("missing environment variable for config"))?;
    let mut setting = OsStr::from_bytes(key).to_owned();
    setting.push("=");
    setting.push(value);
    Ok(setting)
}

pub(super) fn dispatch(args: &[OsString], out: &mut dyn Write) -> Result<ExitStatus> {
    // Consumers parse these streams. Refuse before discovery rather than
    // silently running a command with a missing or partial trace. GIT_TRACE_BARE
    // and GIT_TRACE2_EVENT_NESTING only modify streams, never enable them.
    for key in [
        "GIT_TRACE2_EVENT",
        "GIT_TRACE2_PERF",
        "GIT_TRACE2",
        "GIT_TRACE_SETUP",
        "GIT_TRACE",
        "GIT_TRACE_PACKET",
        "GIT_TRACE_PACKFILE",
        "GIT_TRACE_CURL",
        "GIT_TRACE_FSMONITOR",
        "GIT_TRACE_WORKING_TREE_ENCODING",
    ] {
        if env::var_os(key).is_some_and(|v| {
            !matches!(v.as_bytes().to_ascii_lowercase().as_slice(), b"" | b"0" | b"false" | b"off" | b"no")
        }) {
            return Err(Error::unsupported("Git tracing"));
        }
    }
    let mut expanded;
    let mut seen = Vec::new();
    let mut args = args.iter();
    let mut cwd = env::current_dir().map_err(|e| Error::io("get working directory", ".", e))?;
    let mut overrides = Vec::new();
    let mut git_dir = env::var_os("GIT_DIR");
    let mut worktree = None;
    let mut optional_locks = env::var_os("GIT_OPTIONAL_LOCKS").is_none_or(|v| {
        !matches!(v.as_bytes().to_ascii_lowercase().as_slice(), b"" | b"0" | b"false" | b"off" | b"no")
    });
    let mut pagination = None;
    let (name, driver) = loop {
        let Some(arg) = args.next() else { return Ok(ExitStatus::Usage) };
        let name = match arg.as_bytes() {
            b"-v" | b"--version" => b"version".as_slice(),
            other => other,
        };
        match name {
            b"--exec-path" => {
                let Some(path) = env::var_os("GIT_EXEC_PATH").filter(|p| !p.is_empty()) else {
                    return Err(Error::unsupported("installation exec path"));
                };
                out.write_all(path.as_bytes()).and_then(|_| out.write_all(b"\n")).map_err(crate::output_error)?;
                return Ok(ExitStatus::Success);
            }
            b"--config-env" => {
                let Some(pair) = args.next() else { return Ok(ExitStatus::Usage) };
                overrides.push(config_env(pair.as_bytes())?);
            }
            value if value.starts_with(b"--config-env=") => {
                overrides.push(config_env(value.strip_prefix(b"--config-env=").unwrap_or_default())?);
            }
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
                if arg == "--git-dir" {
                    git_dir = Some(value.clone())
                } else {
                    worktree = Some(Path::new(value).to_owned())
                }
            }
            bytes if bytes.starts_with(b"--git-dir=") => {
                git_dir = bytes.strip_prefix(b"--git-dir=").map(|v| OsStr::from_bytes(v).to_owned())
            }
            bytes if bytes.starts_with(b"--work-tree=") => {
                worktree = bytes.strip_prefix(b"--work-tree=").map(|v| Path::new(OsStr::from_bytes(v)).to_owned())
            }
            b"--no-optional-locks" => optional_locks = false,
            b"--no-pager" | b"-P" => pagination = Some(false),
            b"--paginate" | b"-p" => pagination = Some(true),
            bytes if bytes.starts_with(b"-") => return Err(Error::unsupported("global option")),
            name if matches!(args.as_slice(),[arg] if arg=="-h") && COMMANDS.iter().any(|(key, _)| *key == name) => {
                let usage: &[u8] = match name {
                    b"status" => b"usage: git status [--porcelain[=<version>]] [-b] [-z] [-u[<mode>]]\n",
                    b"commit" => b"usage: git commit [-a] [-m <message> | -F <file>]\n",
                    _ => return Err(Error::unsupported("command help")),
                };
                out.write_all(usage).map_err(crate::output_error)?;
                return Ok(ExitStatus::Success);
            }
            name => match COMMANDS.iter().find(|(key, _)| *key == name) {
                Some((_, driver)) => break (name, *driver),
                None => {
                    let options = DiscoverOptions {
                        git_dir: git_dir.as_deref().map(Path::new),
                        worktree: worktree.as_deref(),
                        overrides: &overrides,
                    };
                    match crate::alias::resolve(arg, args.as_slice(), &cwd, &options, &mut seen)? {
                        crate::alias::Resolution::Done(status) => return Ok(status),
                        crate::alias::Resolution::Expand(words) => {
                            expanded = words;
                            args = expanded.iter();
                        }
                    }
                }
            },
        }
    };
    let standalone = |run: crate::StandaloneDriver, out: &mut dyn Write| {
        let config = fori_repo::Config::standalone(&cwd, &overrides)?;
        let args = fori_repo::precompose_args(&config, args.as_slice())?;
        let pager = crate::pager::select(&config, name, &args, pagination, &cwd)?;
        crate::pager::run(pager, out, |out| {
            let mut ctx = Standalone { config, cwd: cwd.clone(), overrides: overrides.clone(), out };
            run(&mut ctx, &args)
        })
    };
    let options = DiscoverOptions {
        git_dir: git_dir.as_deref().map(Path::new),
        worktree: worktree.as_deref(),
        overrides: &overrides,
    };
    let (driver, mut repo) = match driver {
        Needs::Nothing(run) => {
            if git_dir.is_some() || worktree.is_some() {
                return Err(Error::unsupported("explicit repository for standalone command"));
            }
            return standalone(run, out);
        }
        Needs::Repository(run) => (run, Repository::discover_with(&cwd, &options)?),
        Needs::RepositoryIfThere(run, fallback) => match Repository::discover_with(&cwd, &options) {
            Ok(repo) => (run, repo),
            Err(error)
                if git_dir.is_none()
                    && worktree.is_none()
                    && matches!(error.reason(),fori_core::Reason::Invalid(message) if message=="not a git repository") =>
            {
                return standalone(fallback, out);
            }
            Err(error) => return Err(error),
        },
    };
    // Git git.c:run_builtin normalizes argv after discovery, using the local policy.
    let args = fori_repo::precompose_args(&repo.config, args.as_slice())?;
    repo.optional_locks = optional_locks;
    let root = repo.layout.worktree.as_deref().filter(|root| cwd.starts_with(root)).unwrap_or(&cwd);
    let pager = crate::pager::select(&repo.config, name, &args, pagination, root)?;
    let paging = pager.is_some();
    crate::pager::run(pager, out, |out| {
        let mut ctx = Context {
            repo,
            out,
            cwd,
            overrides,
            optional_locks,
            git_dir,
            storage: Default::default(),
            author_env: None,
            paging,
        };
        driver(&mut ctx, &args)
    })
}
