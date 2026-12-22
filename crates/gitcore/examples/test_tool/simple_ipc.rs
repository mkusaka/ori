//! Port of t/helper/test-simple-ipc.c: verify that the Inter-Process
//! Communication works.

use gitcore::parse_options::*;
use gitcore::run_command::{ChildProcess, StartBgResult, start_bg_command};
use gitcore::simple_ipc::*;
use gitcore::usage::b;
use gitcore::wrapper::sleep_millisec;
use gitcore::{die, error, error_errno, printf, trace2, warning, xstrfmt};
use std::cell::{Cell, RefCell};
use std::fmt::Write as _;
use std::time::{Duration, Instant};

const ROWS: usize = 10000;
const SLOW_ROWS: usize = 1000;
const SLOW_DELAY_MS: i32 = 10;

fn row(i: usize) -> Vec<u8> {
    format!("big: {i:075}\n").into_bytes()
}

/// The client sent a command followed by a (possibly very) large buffer.
fn app_sendbytes_command(ballast: &[u8], reply: &IpcServerReply) -> i32 {
    // Verify that the ballast is n copies of a single letter. And that the
    // multi-threaded IO layer didn't cross the streams.
    let first = ballast.first().copied().unwrap_or_default();
    let errs = ballast.iter().filter(|&&c| c != first).count();
    reply.send(&if errs > 0 {
        xstrfmt!("errs:{}\n", errs)
    } else {
        xstrfmt!("rcvd:{}{:08}\n", first as char, ballast.len())
    })
}

/// This is the "application callback" that sits on top of the "ipc-server".  It
/// completely defines the set of commands supported by this application.
fn test_app_cb(command: &[u8], reply: &IpcServerReply) -> i32 {
    match command {
        // Tell the ipc-server layer to start shutting down, without a response.
        b"quit" => SIMPLE_IPC_QUIT,
        b"ping" => reply.send(b"pong"),
        // A single very large buffer: long responses are chunked somewhere.
        b"big" => reply.send(&(0..ROWS).flat_map(row).collect::<Vec<u8>>()),
        // Incrementally computed responses.
        b"chunk" => (0..ROWS).fold(0, |_, i| reply.send(&row(i))),
        b"slow" => (0..SLOW_ROWS).fold(0, |_, i| {
            let ret = reply.send(&row(i));
            sleep_millisec(SLOW_DELAY_MS);
            ret
        }),
        _ => match command.strip_prefix(b"sendbytes ") {
            Some(ballast) => app_sendbytes_command(ballast, reply),
            None => reply.send(&xstrfmt!("unhandled command: {}", b(command))),
        },
    }
}

struct ClArgs {
    path: Vec<u8>,
    token: Option<Vec<u8>>,
    nr_threads: i32,
    max_wait_sec: i32,
    bytecount: usize,
    batchsize: usize,
    bytevalue: u8,
}

/// This process will run as a simple-ipc server and listen for IPC commands from
/// client processes.
fn daemon_run_server(cl_args: &ClArgs) -> i32 {
    let opts = IpcServerOpts { nr_threads: cl_args.nr_threads, uds_disallow_chdir: false };
    let ret = ipc_server_run(&cl_args.path, &opts, Box::new(test_app_cb));
    match ret {
        -2 => _ = error!("socket/pipe already in use: '{}'", b(&cl_args.path)),
        -1 => _ = error_errno!("could not start server on: '{}'", b(&cl_args.path)),
        _ => {}
    }
    ret
}

fn daemon_start_server(cl_args: &ClArgs) -> i32 {
    let mut cp = ChildProcess { no_stdin: true, no_stdout: true, no_stderr: true, ..ChildProcess::default() };
    cp.args(["test-tool", "simple-ipc", "run-daemon"]);
    cp.arg(xstrfmt!("--name={}", b(&cl_args.path))).arg(format!("--threads={}", cl_args.nr_threads));
    let mut wait_cb = |_: &ChildProcess| match ipc_get_active_state(&cl_args.path) {
        IpcActiveState::Listening => 0,
        // give child more time
        IpcActiveState::NotListening | IpcActiveState::PathNotFound => 1,
        // all the time in world won't help
        IpcActiveState::InvalidPath | IpcActiveState::OtherError => -1,
    };
    match start_bg_command(&mut cp, &mut wait_cb, cl_args.max_wait_sec as _) {
        StartBgResult::Ready => 0,
        StartBgResult::Timeout => error!("daemon not online yet"),
        StartBgResult::Died => error!("daemon terminated"),
        _ => error!("daemon failed to start"),
    }
}

/// This process will run a quick probe to see if a simple-ipc server is active on
/// this path.
fn client_probe_server(path: &[u8]) -> i32 {
    match ipc_get_active_state(path) {
        IpcActiveState::Listening => 0,
        IpcActiveState::NotListening => error!("no server listening at '{}'", b(path)),
        IpcActiveState::PathNotFound => error!("path not found '{}'", b(path)),
        IpcActiveState::InvalidPath => error!("invalid pipe/socket name '{}'", b(path)),
        IpcActiveState::OtherError => error!("other error for '{}'", b(path)),
    }
}

/// Send an IPC command token to an already-running server daemon and print the
/// response.
fn client_send_ipc(path: &[u8], token: Option<&[u8]>) -> i32 {
    let command = token.filter(|t| !t.is_empty()).unwrap_or(b"(no-command)");
    let options = IpcClientConnectOptions { wait_if_busy: true, ..IpcClientConnectOptions::default() };
    let Some(buf) = ipc_client_send_command(path, &options, command) else {
        return error!("failed to send '{}' to '{}'", b(command), b(path));
    };
    if !buf.is_empty() {
        printf!("{}\n", b(&buf));
    }
    0
}

/// Send an IPC command to an already-running server and ask it to shutdown.
/// "send quit" is an async request and queues a shutdown event in the server, so
/// we spin and wait here for it to actually shutdown.
fn client_stop_server(cl_args: &ClArgs) -> i32 {
    let limit = Instant::now() + Duration::from_secs(cl_args.max_wait_sec as u64);
    let ret = client_send_ipc(&cl_args.path, Some(b"quit"));
    if ret != 0 {
        return ret;
    }
    loop {
        sleep_millisec(100);
        if ipc_get_active_state(&cl_args.path) != IpcActiveState::Listening {
            return 0;
        }
        if Instant::now() > limit {
            return error!("daemon has not shutdown yet");
        }
    }
}

/// Send an IPC command followed by ballast to confirm that a large message can be
/// sent and that the kernel or pkt-line layers will properly chunk it and that the
/// daemon receives the entire message. Returns what to print.
fn do_sendbytes(bytecount: usize, byte: u8, path: &[u8], uds_disallow_chdir: bool) -> Option<String> {
    let options = IpcClientConnectOptions { wait_if_busy: true, uds_disallow_chdir, ..Default::default() };
    let message = [b"sendbytes ".as_slice(), &vec![byte; bytecount]].concat();
    let Some(resp) = ipc_client_send_command(path, &options, &message) else {
        error!("client failed to sendbytes({}, '{}') to '{}'", bytecount, byte as char, b(path));
        return None;
    };
    Some(format!("sent:{}{bytecount:08} {}\n", byte as char, b(resp.trim_ascii_end())))
}

/// Start a client-side thread pool.  Each thread sends a series of IPC requests.
/// Each request is on a new connection to the server.
fn client_multiple(cl_args: &ClArgs) -> i32 {
    let batchsize = cl_args.batchsize;
    let (out, good, failed) = std::thread::scope(|s| {
        let mut threads = Vec::new();
        for k in 0..cl_args.nr_threads as usize {
            let bytecount = cl_args.bytecount + batchsize * (k / 26);
            let letter = b'A' + (k % 26) as u8;
            let thread = std::thread::Builder::new().spawn_scoped(s, move || {
                trace2::thread_start("multiple");
                let results = (0..batchsize).map(|k| do_sendbytes(bytecount + k, letter, &cl_args.path, true));
                let results: Vec<_> = results.collect();
                trace2::thread_exit();
                results
            });
            match thread {
                Ok(thread) => threads.push(thread),
                Err(_) => {
                    warning!("failed to create thread[{}] skipping remainder", k);
                    break;
                }
            }
        }
        let results = threads.into_iter().flat_map(|t| t.join().unwrap());
        results.fold((String::new(), 0, 0), |(mut out, good, failed), line| match line {
            Some(line) => {
                let _ = out.write_str(&line);
                (out, good + 1, failed)
            }
            None => (out, good, failed + 1),
        })
    });
    printf!("{}client (good {}) (join {}), (errors {})\n", out, good, 0, failed);
    i32::from(failed != 0)
}

pub fn cmd_simple_ipc(args: &mut Vec<Vec<u8>>) -> i32 {
    let usage = [
        "test-helper simple-ipc is-active    [<name>] [<options>]",
        "test-helper simple-ipc run-daemon   [<name>] [<threads>]",
        "test-helper simple-ipc start-daemon [<name>] [<threads>] [<max-wait>]",
        "test-helper simple-ipc stop-daemon  [<name>] [<max-wait>]",
        "test-helper simple-ipc send         [<name>] [<token>]",
        "test-helper simple-ipc sendbytes    [<name>] [<bytecount>] [<byte>]",
        "test-helper simple-ipc multiple     [<name>] [<threads>] [<bytecount>] [<batchsize>]",
    ];
    let path = RefCell::new(Some(b"ipc-test".to_vec()));
    let (token, byte) = (RefCell::new(None), RefCell::new(None));
    let (nr_threads, max_wait) = (Cell::new(5i32), Cell::new(60i32));
    let (bytecount, batchsize) = (Cell::new(1024i32), Cell::new(10i32));
    let options = [
        opt_string(0, "name", &path, "name", "name or pathname of unix domain socket"),
        opt_integer(0, "threads", &nr_threads, "number of threads in server thread pool"),
        opt_integer(0, "max-wait", &max_wait, "seconds to wait for daemon to start or stop"),
        opt_integer(0, "bytecount", &bytecount, "number of bytes"),
        opt_integer(0, "batchsize", &batchsize, "number of requests per thread"),
        opt_string(0, "byte", &byte, "byte", "ballast character"),
        opt_string(0, "token", &token, "token", "command token to send to the server"),
    ];
    if args.len() < 2 {
        usage_with_options(&usage, &options);
    }
    show_usage_with_options_if_asked(args, &usage, &options);
    if args.len() == 2 && args[1] == b"SUPPORTS_SIMPLE_IPC" {
        return 0;
    }
    args.remove(0);
    let subcommand = args[0].clone();
    parse_options(args, None, &options, &usage, 0);
    drop(options);
    let cl_args = ClArgs {
        path: path.take().unwrap_or_default(),
        token: token.take(),
        nr_threads: nr_threads.get().max(1),
        max_wait_sec: max_wait.get().max(0),
        bytecount: bytecount.get().max(1) as usize,
        batchsize: batchsize.get().max(1) as usize,
        bytevalue: byte.take().and_then(|v: Vec<u8>| v.first().copied()).unwrap_or(b'x'),
    };
    let ret = match subcommand.as_slice() {
        b"is-active" => client_probe_server(&cl_args.path),
        b"run-daemon" => daemon_run_server(&cl_args),
        b"start-daemon" => daemon_start_server(&cl_args),
        // Client commands follow.  Ensure a server is running before sending any
        // data.
        b"stop-daemon" | b"send" | b"sendbytes" | b"multiple" if client_probe_server(&cl_args.path) != 0 => 1,
        b"stop-daemon" => client_stop_server(&cl_args),
        b"send" => client_send_ipc(&cl_args.path, cl_args.token.as_deref()),
        b"sendbytes" => match do_sendbytes(cl_args.bytecount, cl_args.bytevalue, &cl_args.path, false) {
            Some(line) => {
                printf!("{}", line);
                0
            }
            None => -1,
        },
        b"multiple" => client_multiple(&cl_args),
        _ => die!("Unhandled subcommand: '{}'", b(&subcommand)),
    };
    i32::from(ret != 0)
}
