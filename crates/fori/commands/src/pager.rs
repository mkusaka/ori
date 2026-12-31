//! A failed preflight and a silent command must not start a child. Keep the
//! selected command dormant until the first write, close stdin before wait.
use crate::{ExitStatus, output_error};
use fori_core::{Error, Result};
use fori_repo::Config;
use std::{
    env,
    ffi::{OsStr, OsString},
    io::{self, IsTerminal, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::{Child, Command, Stdio},
};

fn default_on(name: &[u8], args: &[OsString]) -> bool {
    let has = |v: &str| args.iter().any(|a| a == v);
    // Git git.c USE_PAGER and builtins that delay their choice until parsing.
    match name {
        b"log" | b"show" | b"shortlog" | b"range-diff" | b"blame" | b"annotate" => true,
        b"reflog" => args.first().is_none_or(|a| {
            !matches!(a.as_bytes(), b"expire" | b"delete" | b"drop" | b"write" | b"exists")
                && !crate::help::subcommands::display_flag(a.as_bytes(), args.len() == 1)
        }),
        b"branch" => {
            !has("--show-current")
                && (args.is_empty()
                    || has("--list")
                    || matches!(args, [flag] if matches!(flag.as_bytes(), b"-a" | b"-r" | b"-v" | b"-vv" | b"--all" | b"--remotes")))
        }
        b"tag" => args.is_empty() || has("-l") || has("--list"),
        b"diff" | b"grep" => !has("--quiet") && !has("--exit-code"),
        // The dispatcher already excluded non-paged config actions using the config parser.
        b"config" => true,
        _ => false,
    }
}

#[test]
fn reflog_displays_do_not_page_by_default() {
    for flag in ["-h", "--help-all", "--git-completion-helper", "--git-completion-helper-all"] {
        assert!(!default_on(b"reflog", &[flag.into()]));
    }
    assert!(default_on(b"reflog", &["show".into()]));
}

pub(crate) fn program(config: &Config, selected: Option<&[u8]>) -> Option<OsString> {
    let program = env::var_os("GIT_PAGER")
        .or_else(|| selected.or_else(|| config.get("core.pager")).map(|s| OsStr::from_bytes(s).to_owned()))
        .or_else(|| env::var_os("PAGER"))
        .unwrap_or_else(|| "less".into());
    (!program.is_empty() && program != "cat").then_some(program)
}

pub(super) fn select(
    config: &Config,
    name: &[u8],
    args: &[OsString],
    forced: Option<bool>,
    cwd: &Path,
) -> Result<Option<Command>> {
    if forced == Some(false) {
        return Ok(None);
    }
    let mut selected = None;
    // git.c checks pager.<cmd> only during setup. Delayed builtins
    // request it themselves only for selected actions.
    if forced.is_none()
        && (matches!(
            name,
            b"check-ref-format"
                | b"clone"
                | b"hash-object"
                | b"help"
                | b"init"
                | b"rev-parse"
                | b"stripspace"
                | b"verify-pack"
                | b"version"
        ) || matches!(name, b"branch" | b"tag") && !default_on(name, args))
    {
        return Ok(None);
    }
    if !io::stdout().is_terminal() {
        return Ok(None);
    }
    if forced.is_none() && name == b"grep" && crate::grep::opens_files(args) {
        return Ok(None);
    }
    if forced.is_none() {
        let key = format!("pager.{}", String::from_utf8_lossy(name));
        let enabled = match config.raw(&key) {
            None => default_on(name, args),
            Some(value) => match fori_repo::config_boolean(value) {
                Ok(enabled) => enabled,
                Err(_) => {
                    selected = value;
                    true
                }
            },
        };
        if !enabled {
            return Ok(None);
        }
    }
    let Some(pager) = program(config, selected) else { return Ok(None) };
    let mut cmd = if pager.as_bytes().iter().any(|b| b"|&;<>()$`\\\"' \t\n*?[#~=%".contains(b)) {
        let mut shell = Command::new("/bin/sh");
        shell.arg("-c").arg(&pager).arg(&pager);
        shell
    } else {
        Command::new(pager)
    };
    cmd.current_dir(cwd).stdin(Stdio::piped()).env_remove("GIT_PAGER_IN_USE");
    for (key, value) in [("LESS", "FRX"), ("LV", "-c")] {
        if env::var_os(key).is_none() {
            cmd.env(key, value);
        }
    }
    Ok(Some(cmd))
}

struct Pipe {
    command: Command,
    child: Option<Child>,
}
impl Write for Pipe {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        if self.child.is_none() {
            self.child = Some(self.command.spawn()?);
        }
        self.child
            .as_mut()
            .and_then(|child| child.stdin.as_mut())
            .ok_or_else(|| io::Error::from(io::ErrorKind::BrokenPipe))?
            .write(data)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn run(
    command: Option<Command>,
    out: &mut dyn Write,
    driver: impl FnOnce(&mut dyn Write) -> Result<ExitStatus>,
) -> Result<ExitStatus> {
    let Some(command) = command else { return driver(out) };
    let mut pipe = Pipe { command, child: None };
    let mut buffer = io::BufWriter::new(&mut pipe);
    let result = driver(&mut buffer);
    let flushed = buffer.flush().map_err(output_error);
    let _ = buffer.into_parts();
    if let Some(mut child) = pipe.child {
        drop(child.stdin.take());
        // The pager's status is not the status of the command it displayed.
        fori_core::child::wait(&mut child).map_err(|e| Error::io("wait for pager", "pager", e))?;
    }
    flushed.and(result)
}
