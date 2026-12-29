//! Explicit parallel hooks share one driver, not a thread per command.
use super::{exit_code, report_signal};
use crate::{Error, Result, trace};
use smol::{Async, future, io::AsyncRead};
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, Write},
    path::Path,
    pin::Pin,
    process::{Command, ExitStatus, Stdio},
    task::Poll,
};

pub fn hook_exec_error(path: &Path, source: &io::Error) {
    if source.kind() == io::ErrorKind::NotFound {
        eprintln!("fatal: cannot exec '{}': No such file or directory", path.display());
    } else {
        eprintln!("error: cannot exec '{}': {source}", path.display());
    }
}

struct Running<'a> {
    program: &'a OsStr,
    pipe: Option<Async<io::PipeReader>>,
    output: Vec<u8>,
    wait: Pin<Box<dyn Future<Output = io::Result<ExitStatus>>>>,
}

fn start<'a>(
    name: &str,
    (mut cmd, program, shell): (Command, &'a OsStr, bool),
    file: Option<&Path>,
) -> Result<Option<Running<'a>>> {
    let stdin = match file {
        Some(path) => File::open(path).map_err(|e| Error::io("open", path, e))?.into(),
        None => Stdio::null(),
    };
    let error = |e| Error::io("pipe", program, e);
    let (reader, writer) = io::pipe().map_err(error)?;
    let pipe = Async::new(reader).map_err(error)?;
    let stdout = writer.try_clone().map_err(error)?;
    let trace = trace::Child::start(&mut cmd, trace::ChildClass::Hook { name, shell });
    let mut cmd = smol::process::Command::from(cmd);
    let mut child = match cmd.stdin(stdin).stdout(stdout).stderr(writer).kill_on_drop(true).spawn() {
        Ok(child) => child,
        Err(e) => {
            trace.finish(None, -1);
            hook_exec_error(program.as_ref(), &e);
            return Ok(None);
        }
    };
    let wait = Box::pin(async move {
        let result = child.status().await;
        trace.finish(Some(child.id()), result.as_ref().map_or(-1, |s| exit_code(*s)));
        result
    });
    Ok(Some(Running { program, pipe: Some(pipe), output: Vec::new(), wait }))
}

/// Drain every pipe while streaming only its current owner's output. A hook
/// may fill its pipe before another hook can finish or even start.
pub fn parallel_hooks<'a>(
    name: &str,
    jobs: usize,
    commands: impl Iterator<Item = (Command, &'a OsStr, bool)>,
    file: Option<&Path>,
) -> Result<u8> {
    let mut commands = commands.fuse();
    let mut stopped = false;
    let mut running = Vec::new();
    let mut finished = Vec::new();
    let mut error = None;
    let mut status = 0;
    let mut buf = [0; 8192];
    let mut stderr = io::stderr().lock();
    smol::block_on(async {
        loop {
            while !stopped && error.is_none() && running.len() < jobs {
                let Some(command) = commands.next() else { break };
                match start(name, command, file) {
                    Ok(Some(child)) => running.push(child),
                    Ok(None) => {
                        // A failed exec stops new launches, not peers already running.
                        status |= 1;
                        stopped = true;
                    }
                    Err(e) => error = Some(e),
                }
            }
            if running.is_empty() {
                break;
            }
            if let Err(e) = stderr.write_all(&running[0].output) {
                error.get_or_insert_with(|| Error::io("write", "stderr", e));
            }
            running[0].output.clear();
            let done = future::poll_fn(|cx| {
                let mut progress = false;
                for (i, child) in running.iter_mut().enumerate() {
                    if let Some(pipe) = &mut child.pipe {
                        match Pin::new(pipe).poll_read(cx, &mut buf) {
                            Poll::Pending => continue,
                            Poll::Ready(Ok(0)) => child.pipe = None,
                            Poll::Ready(Ok(n)) => {
                                child.output.extend_from_slice(&buf[..n]);
                                progress = true;
                                continue;
                            }
                            Poll::Ready(Err(e)) => {
                                error.get_or_insert_with(|| Error::io("read", child.program, e));
                                child.pipe = None;
                            }
                        }
                    }
                    if let Poll::Ready(result) = child.wait.as_mut().poll(cx) {
                        return Poll::Ready(Some((i, result)));
                    }
                }
                if progress { Poll::Ready(None) } else { Poll::Pending }
            })
            .await;
            if let Some((i, result)) = done {
                let child = running.remove(i);
                match result {
                    Ok(exit) => {
                        report_signal(child.program, exit);
                        status |= u8::try_from(exit_code(exit)).unwrap_or(1);
                    }
                    Err(e) => {
                        error.get_or_insert_with(|| Error::io("wait", child.program, e));
                    }
                }
                if i == 0 {
                    if let Err(e) = stderr.write_all(&finished) {
                        error.get_or_insert_with(|| Error::io("write", "stderr", e));
                    }
                    finished.clear();
                } else {
                    finished.extend_from_slice(&child.output);
                }
                crate::check_interrupt();
            }
        }
    });
    error.map_or(Ok(status), Err)
}
