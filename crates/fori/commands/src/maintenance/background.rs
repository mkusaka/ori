//! A re-exec owns its locks. Detached tasks acknowledge foreground work;
//! supervised pack tasks confirm lock identity and run to completion.
use crate::{Context, ExitStatus, prune_packed::Stamp};
use fori_core::{Error, FileMode, Lock, Result};
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};

const PREFIX: &[u8] = b"--fori-upkeep-child=";

pub(crate) fn enter(args: &[OsString]) -> Result<(bool, &[OsString])> {
    let (child, rest) = parent_arg(args, PREFIX)?;
    if child {
        rustix::process::setsid().map_err(|e| Error::io("start session", "maintenance", e.into()))?;
    }
    Ok((child, rest))
}

pub(super) fn watched(args: &[OsString]) -> Result<(bool, &[OsString])> {
    parent_arg(args, b"--fori-upkeep-watch=")
}

fn parent_arg<'a>(args: &'a [OsString], prefix: &[u8]) -> Result<(bool, &'a [OsString])> {
    let Some((arg, rest)) = args.split_first() else { return Ok((false, args)) };
    let Some(parent) = arg.as_bytes().strip_prefix(prefix) else { return Ok((false, args)) };
    let pid = rustix::process::getppid().ok_or_else(|| Error::invalid("missing maintenance parent"))?;
    if parent != pid.as_raw_pid().to_string().as_bytes() {
        return Err(Error::invalid("maintenance parent changed"));
    }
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

// Explicit pack tasks have no stdout. The worker takes the ordinary exclusive
// lock, then checks the supervisor's descriptor against its own before writing.
pub(super) fn confirm(lock: &Lock) -> Result<()> {
    let mut out = io::stdout().lock();
    let mut exchange = || -> io::Result<()> {
        out.write_all(b"L")?;
        out.flush()?;
        let mut identity = [0; 16];
        io::stdin().read_exact(&mut identity)?;
        let stamp = Stamp::from_metadata(&lock.file().metadata()?);
        if identity[..8] != stamp.device.to_ne_bytes()
            || identity[8..] != stamp.inode.to_ne_bytes()
            || stamp.len != 0
            || !stamp.matches(lock.path())
        {
            return Err(io::Error::other("maintenance lock changed"));
        }
        out.write_all(b"Y")?;
        out.flush()
    };
    exchange().map_err(|e| Error::io("confirm maintenance lock", lock.path(), e))
}

fn observe(child: &mut Child, path: &Path) -> io::Result<Option<(File, Stamp)>> {
    use rustix::fs::{Mode, OFlags, open};
    let mut pipe = child.stdout.take().ok_or_else(|| io::Error::other("missing worker output"))?;
    let mut ack = child.stdin.take().ok_or_else(|| io::Error::other("missing worker input"))?;
    let mut start = [0];
    if pipe.read(&mut start)? == 0 {
        return Ok(None); // contention or failure before acquisition
    }
    if start != *b"L" {
        return Err(io::Error::other("unexpected maintenance output"));
    }
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let pin = match open(path, flags, Mode::empty()) {
        Ok(fd) => Some(File::from(fd)),
        // A restrictive umask can prevent a read. Never infer ownership in that case.
        Err(rustix::io::Errno::ACCESS) => None,
        Err(e) => return Err(e.into()),
    };
    let meta = match &pin {
        Some(file) => file.metadata()?,
        None => path.symlink_metadata()?,
    };
    let stamp = Stamp::from_metadata(&meta);
    ack.write_all(&stamp.device.to_ne_bytes())?;
    ack.write_all(&stamp.inode.to_ne_bytes())?;
    drop(ack);
    // EOF also waits for an inherited writer in the prune-packed subprocess.
    let mut receipt = Vec::new();
    pipe.take(2).read_to_end(&mut receipt)?;
    if receipt != b"Y" {
        return Err(io::Error::other("unconfirmed maintenance lock"));
    }
    Ok(pin.map(|file| (file, stamp)))
}

pub(super) fn supervise(ctx: &Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let path = ctx.repo.layout.objects_dir.join("maintenance.lock");
    let mut child = worker(ctx, "maintenance")?
        .arg("run")
        .arg(format!("--fori-upkeep-watch={}", std::process::id()))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| Error::io("start maintenance worker", &path, e))?;
    let observed = observe(&mut child, &path);
    let status = fori_core::child::wait(&mut child).map_err(|e| Error::io("wait for maintenance worker", &path, e))?;
    let observed = observed.map_err(|e| Error::io("observe maintenance worker", &path, e))?;
    if let Some(code) = status.code() {
        return Ok(if code == 0 { ExitStatus::Success } else { ExitStatus::Code(u8::try_from(code).unwrap_or(1)) });
    }
    // The child is reaped. Keep the inode pinned through the final name check;
    // neither a dead PID nor an empty file by itself permits removal.
    if let Some((_pin, stamp)) = observed
        && stamp.matches(&path)
    {
        std::fs::remove_file(&path).map_err(|e| Error::io("unlock maintenance", &path, e))?;
    }
    Err(Error::invalid(format!("maintenance worker failed: {status}")))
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

pub(crate) struct Diagnostic {
    lock: Lock,
    empty: Stamp,
}

impl Diagnostic {
    fn check(&self) -> Result<u64> {
        let path = self.lock.path();
        let inspect = |e| Error::io("inspect GC diagnostic", path, e);
        // fd 2 and the lock share a file offset. A peer's writes do not advance it.
        let mut file = self.lock.file();
        let written = file.stream_position().map_err(inspect)?;
        let meta = file.metadata().map_err(inspect)?;
        let current = Stamp::from_metadata(&meta);
        if meta.nlink() != 1
            || current.len != written
            || (written == 0 && current != self.empty)
            || !current.matches(path)
        {
            return Err(Error::invalid("gc.log draft changed during collection"));
        }
        Ok(written)
    }
}

pub(crate) fn release(log: Option<(&Path, Option<Stamp>, &crate::gc::Guard)>) -> Result<Option<Diagnostic>> {
    // The parent waits through foreground work. This acknowledgement, not
    // the earlier re-exec, is the point where maintenance detaches.
    let _detach = log.is_none().then(|| fori_core::trace::region("maintenance", "detach"));
    let null = File::options().write(true).open("/dev/null").map_err(|e| Error::io("open", "/dev/null", e))?;
    let lock = if let Some((path, previous, pid)) = log {
        let lock = Lock::take(path, FileMode::Normal)?;
        let ready = Stamp::get(path).and_then(|current| {
            if current != previous {
                return Err(Error::invalid("gc.log changed before detach"));
            }
            pid.check()?;
            let meta = lock.file().metadata().map_err(|e| Error::io("inspect GC diagnostic", lock.path(), e))?;
            let empty = Stamp::from_metadata(&meta);
            if meta.nlink() != 1 || empty.len != 0 || !empty.matches(lock.path()) {
                return Err(Error::invalid("gc.log draft changed before detach"));
            }
            Ok(empty)
        });
        let empty = match ready {
            Ok(empty) => empty,
            Err(err) => {
                lock.close_empty_sealed()?;
                return Err(err);
            }
        };
        Some(Diagnostic { lock, empty })
    } else {
        None
    };
    rustix::stdio::dup2_stderr(lock.as_ref().map_or(&null, |log| log.lock.file()))
        .map_err(|e| Error::io("redirect", "stderr", e.into()))?;
    let mut stdout = io::stdout().lock();
    stdout.write_all(&[1]).and_then(|()| stdout.flush()).map_err(|e| Error::io("signal", "maintenance", e))?;
    rustix::stdio::dup2_stdout(&null).map_err(|e| Error::io("redirect", "stdout", e.into()))?;
    Ok(lock)
}

pub(crate) fn finish(
    log: Option<Diagnostic>,
    result: Result<ExitStatus>,
    path: &Path,
    previous: Option<Stamp>,
    check_owner: impl FnOnce() -> Result<()>,
) -> Result<ExitStatus> {
    let (status, log) = if let Some(log) = log {
        let mut checked = log.check();
        let status = match result {
            Err(err) if checked.is_ok() => {
                // The same full disk can also reject the diagnostic. Never publish a partial line.
                let written = writeln!(io::stderr().lock(), "fatal: {err}");
                checked = log.check();
                written.map(|()| ExitStatus::Failure).map_err(|e| Error::io("write GC diagnostic", log.lock.path(), e))
            }
            status => status,
        };
        // stdout is already /dev/null. Do not append cleanup errors to a disputed draft via fd 2.
        rustix::stdio::dup2_stderr(io::stdout()).map_err(|e| Error::io("redirect", "stderr", e.into()))?;
        let closed = match checked {
            Ok(0) => log.lock.close_empty_sealed()?,
            Ok(_) => log.lock.close_sealed()?,
            Err(err) => {
                log.lock.close_disputed()?;
                return Err(err);
            }
        };
        (status?, Some(closed))
    } else {
        (result?, None)
    };
    // Even a clean worker must not retire a diagnostic after another collector takes over.
    check_owner()?;
    match log {
        Some((lock, meta)) if meta.len() != 0 => {
            if let Some(old) = previous {
                if Stamp::get(path)? != Some(old) {
                    return Err(Error::invalid("gc.log changed during collection"));
                }
                lock.commit()?;
            } else {
                lock.commit_new()?;
            }
        }
        Some((lock, meta)) if !Stamp::from_metadata(&meta).matches(lock.path()) => {
            return Err(Error::invalid("gc.log lock changed during collection"));
        }
        _ if status == ExitStatus::Success && previous.is_some_and(|stamp| stamp.matches(path)) => {
            std::fs::remove_file(path).map_err(|e| Error::io("remove old gc.log", path, e))?;
        }
        _ => {}
    }
    Ok(status)
}
