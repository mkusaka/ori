//! The caller sets argv, environment and working directory on a standard Command.
mod hooks;
use crate::{Error, Result, trace::ChildClass};
pub use hooks::{HookInput, hook_exec_error, parallel_hooks};
use rustix::net::{SendFlags, send};
use smol::{Async, block_on, future};
use std::os::{fd::OwnedFd, unix::net::UnixStream};
use std::{
    io,
    os::unix::process::ExitStatusExt,
    process::{Command, ExitStatus, Output, Stdio},
};

/// There is no private exec path for fori. Only prepend one selected by the caller.
pub fn prepare_path(command: &mut Command) {
    if let Some(mut path) = std::env::var_os("GIT_EXEC_PATH").filter(|s| !s.is_empty()) {
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin".into()));
        command.env("PATH", path);
    }
}

/// Like Git's prepare_shell_cmd, avoid a shell that could convert a signal
/// into an ordinary exit. Extra arguments are always passed as data.
pub fn shell(program: &std::ffi::OsStr, arguments: bool) -> Command {
    if !program.as_encoded_bytes().iter().any(|b| b"|&;<>()$`\\\"' \t\n*?[#~=%".contains(b)) {
        return Command::new(program);
    }
    let mut script = program.to_owned();
    if arguments {
        script.push(" \"$@\"");
    }
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg(script).arg(program);
    cmd
}

/// Match run-command.c: a normal exit of 128 + N is not a signal.
pub fn report_signal(program: &std::ffi::OsStr, status: ExitStatus) {
    report_termination(program, status, false);
}

/// A cleanup kill may race a child already dying from a different signal.
pub fn report_termination(program: &std::ffi::OsStr, status: ExitStatus, cleanup: bool) {
    use signal_hook::consts::signal::{SIGINT, SIGKILL, SIGPIPE, SIGQUIT};
    if let Some(signal) = status.signal()
        && !matches!(signal, SIGINT | SIGQUIT | SIGPIPE)
        && !(cleanup && signal == SIGKILL)
    {
        eprintln!("error: {} died of signal {signal}", program.to_string_lossy());
    }
}

pub fn exit_code(status: ExitStatus) -> i32 {
    status.code().unwrap_or_else(|| 128i32.saturating_add(status.signal().unwrap_or_default()))
}

pub fn capture(command: Command, input: &[u8]) -> Result<Output> {
    run(command, input, Stdio::piped(), Stdio::piped(), "?".into())
}

/// Hook stdout also goes to the parent's stderr. An absent input means /dev/null.
pub fn hook(command: Command, input: Option<&[u8]>) -> Result<i32> {
    let program = command.get_program().to_owned();
    let status = run_hook(command, input, "hook".into())?;
    report_signal(&program, status);
    Ok(exit_code(status))
}

/// The pre-push hook receives ref updates on stdin but keeps stdout
/// separate from diagnostics, unlike hooks invoked by `hook run`.
pub fn pre_push(command: Command, input: &[u8], class: ChildClass<'_>) -> Result<ExitStatus> {
    Ok(run(command, input, Stdio::inherit(), Stdio::inherit(), class)?.status)
}

pub fn run_hook(mut command: Command, input: Option<&[u8]>, class: ChildClass<'_>) -> Result<ExitStatus> {
    let stderr = rustix::io::dup(io::stderr()).map_err(|e| Error::io("duplicate", "stderr", e.into()))?;
    let Some(input) = input else {
        command.stdin(Stdio::null()).stdout(Stdio::from(stderr)).stderr(Stdio::inherit());
        return status(&mut command, class).map_err(|e| Error::io("run", command.get_program(), e));
    };
    Ok(run(command, input, stderr.into(), Stdio::inherit(), class)?.status)
}

/// All child completions, including errors, cross this boundary before a
/// caller can turn the result into a publication or start another process.
pub(crate) fn completed<T>(result: T) -> T {
    crate::check_interrupt();
    result
}

pub fn output(command: &mut Command) -> io::Result<Output> {
    completed(command.output())
}

pub fn wait(child: &mut std::process::Child) -> io::Result<ExitStatus> {
    completed(child.wait())
}

pub fn try_wait(child: &mut std::process::Child) -> io::Result<Option<ExitStatus>> {
    completed(child.try_wait())
}

pub fn status<'a>(command: &mut Command, class: impl Into<ChildClass<'a>>) -> io::Result<ExitStatus> {
    let trace = crate::trace::Child::start(command, class);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            trace.finish(None, -1);
            return Err(e);
        }
    };
    let result = wait(&mut child)?;
    trace.finish(Some(child.id()), exit_code(result));
    Ok(result)
}

fn run(mut command: Command, input: &[u8], stdout: Stdio, stderr: Stdio, class: ChildClass<'_>) -> Result<Output> {
    let program = command.get_program().to_owned();
    let (reader, writer) = socket_input().map_err(|e| Error::io("pipe", &program, e))?;
    let writer = Async::new(writer.0).map_err(|e| Error::io("poll", &program, e))?;
    let trace = crate::trace::Child::start(&mut command, class);
    let mut command = smol::process::Command::from(command);
    command.stdin(reader).stdout(stdout).stderr(stderr).kill_on_drop(true);
    let child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            trace.finish(None, -1);
            return Err(Error::io("start", &program, e));
        }
    };
    let pid = child.id();
    drop(command);
    let (_, output) = completed(block_on(future::try_zip(feed(writer, input), child.output())))
        .map_err(|e| Error::io("run", &program, e))?;
    trace.finish(Some(pid), exit_code(output.status));
    Ok(output)
}

// A hook may exit before consuming its input. Suppress SIGPIPE on this send only,
// not on stdout or on unrelated writes while the cleanup listener is installed.
pub struct ChildInput(UnixStream);

pub fn socket_input() -> io::Result<(Stdio, ChildInput)> {
    let (reader, writer) = UnixStream::pair()?;
    #[cfg(target_vendor = "apple")]
    rustix::net::sockopt::set_socket_nosigpipe(&writer, true)?;
    Ok((Stdio::from(OwnedFd::from(reader)), ChildInput(writer)))
}

impl io::Write for ChildInput {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        send_input(&self.0, data)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn send_input(fd: &UnixStream, bytes: &[u8]) -> io::Result<usize> {
    #[cfg(target_vendor = "apple")]
    let flags = SendFlags::empty();
    #[cfg(not(target_vendor = "apple"))]
    let flags = SendFlags::NOSIGNAL;
    send(fd, bytes, flags).map_err(Into::into)
}

async fn feed(writer: Async<UnixStream>, mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        match writer.write_with(|fd| send_input(fd, bytes)).await {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => bytes = bytes.get(n..).ok_or(io::ErrorKind::InvalidData)?,
            Err(e) if matches!(e.kind(), io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset) => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn drains_both_streams_before_child_reads() -> Result<()> {
        let mut command = Command::new("sh");
        command.args(["-c","dd if=/dev/zero bs=65536 count=16 2>/dev/null; dd if=/dev/zero bs=65536 count=16 >&2 2>/dev/null; cat; exit 12"]);
        let bytes = vec![0; 1 << 20];
        let out = capture(command, &bytes)?;
        assert_eq!(out.stdout.len(), 2 << 20);
        assert_eq!(out.stderr.len(), 1 << 20);
        assert_eq!(exit_code(out.status), 12);
        Ok(())
    }
    #[test]
    fn hook_signal_is_not_an_explicit_exit() -> Result<()> {
        for (script, signal) in [("kill -TERM $$", Some(15)), ("exit 143", None)] {
            let mut command = Command::new("sh");
            command.args(["-c", script]);
            let status = pre_push(command, b"", "hook".into())?;
            assert_eq!(status.signal(), signal);
            assert_eq!(exit_code(status), 143);
        }
        Ok(())
    }
    #[test]
    fn signal_exit() -> Result<()> {
        let mut command = Command::new("sh");
        command.args(["-c", "kill -TERM $$"]);
        assert_eq!(hook(command, None)?, 143);
        Ok(())
    }
}
