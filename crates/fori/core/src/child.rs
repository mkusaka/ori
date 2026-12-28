//! The caller sets argv, environment and working directory on a standard Command.
use crate::{Error, Result};
use smol::{block_on, future, io::AsyncWriteExt};
use std::{
    io,
    os::unix::process::ExitStatusExt,
    process::{Command, ExitStatus, Output, Stdio},
};

pub fn exit_code(status: ExitStatus) -> i32 {
    status.code().unwrap_or_else(|| 128i32.saturating_add(status.signal().unwrap_or_default()))
}

pub fn capture(command: Command, input: &[u8]) -> Result<Output> {
    run(command, Some(input), Stdio::piped(), Stdio::piped())
}

/// Hook stdout also goes to the parent's stderr. An absent input means /dev/null.
pub fn hook(mut command: Command, input: Option<&[u8]>) -> Result<i32> {
    let stderr = rustix::io::dup(io::stderr()).map_err(|e| Error::io("duplicate", "stderr", e.into()))?;
    if input.is_none() {
        let status = command
            .stdin(Stdio::null())
            .stdout(Stdio::from(stderr))
            .stderr(Stdio::inherit())
            .status()
            .map_err(|e| Error::io("run", command.get_program(), e))?;
        return Ok(exit_code(status));
    }
    let output = run(command, input, stderr.into(), Stdio::inherit())?;
    Ok(exit_code(output.status))
}

fn run(command: Command, input: Option<&[u8]>, stdout: Stdio, stderr: Stdio) -> Result<Output> {
    let mut command = smol::process::Command::from(command);
    command
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(stdout)
        .stderr(stderr)
        .kill_on_drop(true);
    let mut child = command.spawn().map_err(|e| Error::io("start", command.get_program(), e))?;
    let stdin = child.stdin.take();
    let feed = async move {
        if let (Some(mut writer), Some(bytes)) = (stdin, input) {
            match writer.write_all(bytes).await {
                Err(e) if e.kind() == io::ErrorKind::BrokenPipe => (),
                result => result?,
            }
        }
        io::Result::Ok(())
    };
    let (_, output) =
        block_on(future::try_zip(feed, child.output())).map_err(|e| Error::io("run", command.get_program(), e))?;
    Ok(output)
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
    fn signal_exit() -> Result<()> {
        let mut command = Command::new("sh");
        command.args(["-c", "kill -TERM $$"]);
        assert_eq!(hook(command, None)?, 143);
        Ok(())
    }
}
