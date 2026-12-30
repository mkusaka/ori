//! Parallel hooks share one driver, not a thread per command.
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

#[derive(Clone, Copy)]
pub enum HookInput<'a> {
    File(Option<&'a Path>),
    Updates(&'a [u8]),
}

type Feed<'a> = Pin<Box<dyn Future<Output = io::Result<()>> + 'a>>;

struct Running<'a> {
    program: &'a OsStr,
    feed: Option<Feed<'a>>,
    pipe: Option<Async<io::PipeReader>>,
    output: Vec<u8>,
    wait: Pin<Box<dyn Future<Output = io::Result<ExitStatus>>>>,
}

fn start<'a>(
    name: &str,
    (mut cmd, program, shell): (Command, &'a OsStr, bool),
    input: HookInput<'a>,
) -> Result<Option<Running<'a>>> {
    let error = |e| Error::io("pipe", program, e);
    let mut feed: Option<Feed<'a>> = None;
    let stdin = match input {
        HookInput::File(Some(path)) => File::open(path).map_err(|e| Error::io("open", path, e))?.into(),
        HookInput::File(None) => Stdio::null(),
        HookInput::Updates(bytes) => {
            // Each reader advances independently over the same immutable ref list.
            let (reader, writer) = super::socket_input().map_err(error)?;
            feed = Some(Box::pin(super::feed(Async::new(writer.0).map_err(error)?, bytes)));
            reader
        }
    };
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
    Ok(Some(Running { program, feed, pipe: Some(pipe), output: Vec::new(), wait }))
}

/// Drain every pipe while streaming only its current owner's output. A hook
/// may fill its pipe before another hook can finish or even start.
pub fn parallel_hooks<'a>(
    name: &str,
    jobs: usize,
    commands: impl Iterator<Item = (Command, &'a OsStr, bool)>,
    input: HookInput<'a>,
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
                match start(name, command, input) {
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
                    // Feed and drain together: either side may fill first, or close early.
                    if let Some(feed) = &mut child.feed
                        && let Poll::Ready(result) = feed.as_mut().poll(cx)
                    {
                        child.feed = None;
                        if let Err(e) = result {
                            error.get_or_insert_with(|| Error::io("write", child.program, e));
                        }
                    }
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

#[test]
fn pre_push_readers_advance_independently() -> Result<()> {
    // Exceed socket capacity. Output EOF must not stop delivery to a live reader.
    let bytes = vec![0; 1 << 20];
    let scripts = [
        "exec 0<&-; exit 2",
        "exec 1>&- 2>&-; test $(wc -c) -eq 1048576 || exit 8",
        "test $(wc -c) -eq 1048576 || exit 16; exit 4",
    ];
    let commands = scripts.into_iter().map(|script| {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        (command, OsStr::new("sh"), false)
    });
    assert_eq!(parallel_hooks("pre-push", 2, commands, HookInput::Updates(&bytes))?, 6);
    Ok(())
}
