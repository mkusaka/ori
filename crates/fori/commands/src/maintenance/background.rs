//! A re-exec owns the locks from the outset. The caller waits through
//! preflight and foreground work; only the acknowledgement releases it.
use crate::{Context, ExitStatus};
use fori_core::{Error, FileMode, Lock, Result};
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::{Command, Stdio};

const PREFIX: &[u8] = b"--fori-upkeep-child=";

pub(crate) fn enter(args: &[OsString]) -> Result<(bool, &[OsString])> {
    let Some((arg, rest)) = args.split_first() else { return Ok((false, args)) };
    let Some(parent) = arg.as_bytes().strip_prefix(PREFIX) else { return Ok((false, args)) };
    let pid = rustix::process::getppid().ok_or_else(|| Error::invalid("missing maintenance parent"))?;
    if parent != pid.as_raw_pid().to_string().as_bytes() {
        return Err(Error::invalid("maintenance parent changed"));
    }
    rustix::process::setsid().map_err(|e| Error::io("start session", "maintenance", e.into()))?;
    Ok((true, rest))
}

fn worker(ctx: &Context<'_>, command: &str) -> Result<Command> {
    let binary = std::env::current_exe().map_err(|e| Error::io("resolve executable", "fori", e))?;
    let mut cmd = Command::new(binary);
    ctx.repo.child_env(&mut cmd);
    let layout = &ctx.repo.layout;
    cmd.current_dir(layout.worktree.as_ref().unwrap_or(&layout.git_dir));
    cmd.env("GIT_DIR", &layout.git_dir);
    if let Some(worktree) = &layout.worktree {
        cmd.env("GIT_WORK_TREE", worktree);
    }
    cmd.arg(command).stdin(Stdio::null());
    Ok(cmd)
}

// Keep the maintenance lock in the parent if the duplicate remover dies.
pub(crate) fn prune_packed(ctx: &Context<'_>) -> Result<()> {
    let mut child = worker(ctx, "prune-packed")?.spawn().map_err(|e| Error::io("start", "prune-packed", e))?;
    let status = fori_core::child::wait(&mut child).map_err(|e| Error::io("wait for", "prune-packed", e))?;
    if !status.success() {
        return Err(Error::invalid(format!("prune-packed failed: {status}")));
    }
    Ok(())
}

pub(crate) fn spawn(ctx: &Context<'_>, command: &str, args: &[OsString]) -> Result<ExitStatus> {
    let mut cmd = worker(ctx, command)?;
    let binary = Path::new(cmd.get_program()).to_owned();
    if command == "maintenance" {
        cmd.arg("run");
    }
    cmd.arg(format!("--fori-upkeep-child={}", std::process::id())).args(args);
    let mut child = cmd.stdout(Stdio::piped()).spawn().map_err(|e| Error::io("start maintenance", &binary, e))?;
    let mut pipe = child.stdout.take().ok_or_else(|| Error::invalid("missing maintenance pipe"))?;
    let mut byte = [0];
    match pipe.read_exact(&mut byte) {
        Ok(()) if byte == [1] => Ok(ExitStatus::Success),
        Ok(()) => Err(Error::invalid("bad maintenance acknowledgement")),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
            // No task due, lock contention, or an error before detaching.
            let status =
                fori_core::child::wait(&mut child).map_err(|e| Error::io("wait for maintenance", &binary, e))?;
            if status.success() {
                Ok(ExitStatus::Success)
            } else {
                Ok(ExitStatus::Code(status.code().and_then(|n| u8::try_from(n).ok()).unwrap_or(1)))
            }
        }
        Err(e) => Err(Error::io("wait for maintenance", &binary, e)),
    }
}

pub(crate) fn release(log: Option<&Path>) -> Result<Option<Lock>> {
    // The parent waits through foreground work. This acknowledgement, not
    // the earlier re-exec, is the point where maintenance detaches.
    let _detach = log.is_none().then(|| fori_core::trace::region("maintenance", "detach"));
    let null = File::options().write(true).open("/dev/null").map_err(|e| Error::io("open", "/dev/null", e))?;
    let lock = log.map(|path| Lock::take(path, FileMode::Normal)).transpose()?;
    rustix::stdio::dup2_stderr(lock.as_ref().map_or(&null, Lock::file))
        .map_err(|e| Error::io("redirect", "stderr", e.into()))?;
    let mut stdout = io::stdout().lock();
    stdout.write_all(&[1]).and_then(|()| stdout.flush()).map_err(|e| Error::io("signal", "maintenance", e))?;
    rustix::stdio::dup2_stdout(&null).map_err(|e| Error::io("redirect", "stdout", e.into()))?;
    Ok(lock)
}

pub(crate) fn finish(log: Option<Lock>, result: Result<ExitStatus>) -> Result<ExitStatus> {
    let Some(lock) = log else { return result };
    let status = match result {
        Ok(status) => status,
        Err(err) => {
            eprintln!("fatal: {err}");
            ExitStatus::Failure
        }
    };
    if lock.file().metadata().map_err(|e| Error::io("stat", lock.path(), e))?.len() != 0 {
        lock.commit()?;
    }
    Ok(status)
}
