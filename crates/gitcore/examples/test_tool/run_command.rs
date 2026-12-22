//! Port of t/helper/test-run-command.c, without the test suite runner and the
//! Windows parts.

use gitcore::run_command::*;
use gitcore::usage::{b, errno};
use gitcore::wrapper::write_in_full;
use gitcore::{die, die_errno, eprintf, stdio, xstrfmt};

struct Parallel<'a> {
    proc_: &'a ChildProcess,
    callbacks: i32,
    no_job: bool,
    abort: bool,
}

fn say(out: Option<&mut Vec<u8>>, msg: &str) {
    match out {
        Some(out) => out.extend_from_slice(msg.as_bytes()),
        None => eprintf!("{}", msg),
    }
}

impl ParallelTasks for Parallel<'_> {
    /// Lines that are still to be fed.
    type Task = i32;

    fn get_next_task(&mut self, cp: &mut ChildProcess, out: Option<&mut Vec<u8>>) -> Option<i32> {
        if self.no_job {
            say(out, "no further jobs available\n");
            return None;
        }
        if self.callbacks >= 4 {
            return None;
        }
        cp.args(&self.proc_.args);
        cp.in_ = self.proc_.in_;
        cp.no_stdin = self.proc_.no_stdin;
        say(out, "preloaded output of a child\n");
        self.callbacks += 1;
        Some(2)
    }

    fn feed_pipe(&mut self, fd: i32, lines_remaining: &mut i32) -> i32 {
        if *lines_remaining != 0 {
            *lines_remaining -= 1;
            if !write_in_full(fd, &xstrfmt!("sample stdin {}\n", *lines_remaining)) {
                if errno() == libc::EPIPE {
                    return 1;
                }
                die_errno!("write");
            }
        }
        i32::from(*lines_remaining == 0)
    }

    fn task_finished(&mut self, _: i32, out: Option<&mut Vec<u8>>, _: &mut i32) -> i32 {
        if self.abort {
            say(out, "asking for a quick stop\n");
        }
        i32::from(self.abort)
    }
}

pub fn cmd_run_command(args: &mut Vec<Vec<u8>>) -> i32 {
    let mut proc_ = ChildProcess::new();
    let mut argv = &args[..];
    if argv.len() < 3 {
        return 1;
    }
    while argv[1] == b"env" {
        let Some(env) = argv.get(2) else { die!("env specifier without a value") };
        proc_.env(env);
        argv = &argv[2..];
    }
    if argv.len() < 3 {
        return 1;
    }
    proc_.args(&argv[2..]);
    match &argv[1][..] {
        b"start-command-ENOENT" => {
            if start_command(&mut proc_) < 0 && errno() == libc::ENOENT {
                return 0;
            }
            eprintf!("FAIL {}\n", b(&argv[1]));
            return 1;
        }
        b"run-command" => return run_command(&mut proc_),
        _ => (),
    }
    let ungroup = argv[1] == b"--ungroup";
    if ungroup {
        argv = &argv[1..];
    }
    let processes = std::str::from_utf8(&argv[2]).unwrap().parse().unwrap();
    proc_.args.clear();
    proc_.args(&argv[3..]);
    let (no_job, abort) = match &argv[1][..] {
        b"run-command-parallel" => (false, false),
        b"run-command-abort" => (false, true),
        b"run-command-no-jobs" => (true, true),
        b"run-command-stdin" => {
            proc_.in_ = -1;
            proc_.no_stdin = false;
            (false, false)
        }
        _ => {
            eprintf!("check usage\n");
            return 1;
        }
    };
    let opts = RunProcessParallelOpts { tr2_category: None, tr2_label: None, processes, ungroup };
    // C hands over the zeroed `no_stdin` as well.
    run_processes_parallel(&opts, &mut Parallel { proc_: &proc_, callbacks: 0, no_job, abort });
    stdio::exit(0)
}
