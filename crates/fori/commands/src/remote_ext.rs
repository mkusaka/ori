//! Only the explicit remote-ext driver interprets its command argument.
//! URL protocol permission checks belong to transport selection, not here.
use crate::{ExitStatus, Standalone, output_error};
use fori_core::{Error, Result, child};
use fori_net::process::external_command;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::{OsStrExt, OsStringExt},
    process::{Command, Stdio},
};

// Command scope starts with GIT_CONFIG_COUNT, which helpers already inherit.
// Re-encode the remaining parameters in order, preserving valueless entries.
pub(crate) fn parameters(config: &fori_repo::Config) -> Option<OsString> {
    fn quoted(out: &mut Vec<u8>, word: &[u8]) {
        out.push(b'\'');
        for &byte in word {
            if matches!(byte, b'\'' | b'!') {
                out.extend_from_slice(&[b'\'', b'\\', byte, b'\'']);
            } else {
                out.push(byte);
            }
        }
        out.push(b'\'');
    }
    let count = std::env::var("GIT_CONFIG_COUNT").ok().and_then(|v| v.trim_ascii_start().parse().ok()).unwrap_or(0);
    let mut out = Vec::new();
    for (_, key, value) in
        config.entries().filter(|(s, _, _)| s.scope == fori_repo::Scope::Command && s.file.is_none()).skip(count)
    {
        if !out.is_empty() {
            out.push(b' ');
        }
        quoted(&mut out, key);
        out.push(b'=');
        if let Some(value) = value {
            quoted(&mut out, value);
        }
    }
    (!out.is_empty()).then(|| OsString::from_vec(out))
}

pub(crate) fn run(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let [_, command] = args else { return Ok(ExitStatus::Usage) };
    let stdin = io::stdin();
    let mut line = Vec::new();
    loop {
        // Do not let a buffered line reader steal the beginning of the
        // transport stream that the child will inherit after connect.
        line.clear();
        while line.len() < 4094 {
            let mut byte = [0];
            if rustix::io::read(&stdin, &mut byte).map_err(|e| Error::io("read", "stdin", e.into()))? == 0 {
                if line.is_empty() {
                    return Ok(ExitStatus::Success);
                }
                break;
            }
            let [b] = byte;
            if b == b'\n' {
                break;
            }
            line.push(b);
        }
        match line.trim_ascii_end() {
            b"capabilities" => {
                ctx.out.write_all(b"*connect\n\n").and_then(|()| ctx.out.flush()).map_err(output_error)?
            }
            cmd if let Some(service) = cmd.strip_prefix(b"connect ") => {
                if service.contains(&0) {
                    return Err(Error::invalid("invalid service name"));
                }
                let (mut program, request) = external_command(command, OsStr::from_bytes(service))
                    .map_err(|e| Error::io("prepare", "external transport", e))?;
                ctx.out.write_all(b"\n").and_then(|()| ctx.out.flush()).map_err(output_error)?;
                program.current_dir(&ctx.cwd);
                if let Some(params) = parameters(&ctx.config) {
                    program.env("GIT_CONFIG_PARAMETERS", params);
                }
                let status = relay(program, &request, &stdin).map_err(|e| Error::io("run", "external transport", e))?;
                return Ok(ExitStatus::Code(u8::try_from(child::exit_code(status)).unwrap_or(128)));
            }
            _ => {
                eprint!("Bad command");
                return Ok(ExitStatus::Failure);
            }
        }
    }
}

fn relay(mut program: Command, request: &[u8], stdin: &io::Stdin) -> io::Result<std::process::ExitStatus> {
    if request.is_empty() {
        return fori_core::child::status(&mut program, "transport");
    }
    // With a git:// preamble only stdin needs a pipe. Inheriting stdout
    // lets the child reply without waiting for us to finish sending input.
    let mut child = program.stdin(Stdio::piped()).spawn()?;
    let result = (|| {
        let mut dst = child.stdin.take().ok_or_else(|| io::Error::other("missing external transport input"))?;
        dst.write_all(request)?;
        let mut data = [0; 16384];
        let delay = Timespec { tv_sec: 0, tv_nsec: 100_000_000 };
        loop {
            if let Some(status) = fori_core::child::try_wait(&mut child)? {
                return Ok(status);
            }
            if poll(&mut [PollFd::new(stdin, PollFlags::IN)], Some(&delay))? == 0 {
                continue;
            }
            let n = rustix::io::read(stdin, &mut data)?;
            if n == 0 {
                drop(dst);
                return fori_core::child::wait(&mut child);
            }
            dst.write_all(data.get(..n).ok_or_else(|| io::Error::other("invalid read length"))?)?;
        }
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = fori_core::child::wait(&mut child);
    }
    result
}
