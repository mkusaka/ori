//! Port of t/helper/test-trace2.c.

use gitcore::config::KeyValueInfo;
use gitcore::exec_cmd::execv_git_cmd;
use gitcore::repository::the_repository;
use gitcore::run_command::{ChildProcess, run_command};
use gitcore::trace2::{self, CounterId, TimerId};
use gitcore::usage::b;
use gitcore::wrapper::sleep_millisec;
use gitcore::{BUG, bug, die, eprintf, error, stdio, xstrfmt};

fn get_i(data: Option<&Vec<u8>>) -> Option<i32> {
    std::str::from_utf8(data?).ok()?.parse::<i64>().ok().map(|v| v as i32)
}

fn exit_code(argv: &[Vec<u8>]) -> i32 {
    get_i(argv.first()).unwrap_or_else(|| die!("expect <exit_code>"))
}

fn ut_002exit(argv: &[Vec<u8>]) -> i32 {
    stdio::exit(exit_code(argv))
}

fn ut_003error(argv: &[Vec<u8>]) -> i32 {
    if argv.first().is_none_or(Vec::is_empty) {
        die!("expect <error_message>");
    }
    for a in argv {
        error!("{}", b(a));
    }
    0
}

fn ut_004child(argv: &[Vec<u8>]) -> i32 {
    if argv.is_empty() {
        return 0;
    }
    let mut cmd = ChildProcess::new();
    cmd.args(argv);
    stdio::exit(run_command(&mut cmd))
}

fn ut_005exec(argv: &[Vec<u8>]) -> i32 {
    if argv.is_empty() { 0 } else { execv_git_cmd(argv) }
}

fn ut_006data(argv: &[Vec<u8>]) -> i32 {
    let usage_error = "expect <cat0> <k0> <v0> [<cat1> <k1> <v1> [...]]";
    if !argv.len().is_multiple_of(3) {
        die!("{}", usage_error);
    }
    for a in argv.chunks(3) {
        if a.iter().any(Vec::is_empty) {
            die!("{}", usage_error);
        }
        let s = |i: usize| std::str::from_utf8(&a[i]).unwrap();
        trace2::data_string(s(0), Some(the_repository()), s(1), &a[2]);
    }
    0
}

fn ut_007bug(_: &[Vec<u8>]) -> i32 {
    BUG!("the bug message")
}

fn ut_008bug(_: &[Vec<u8>]) -> i32 {
    bug!("a bug message");
    bug!("another bug message");
    // BUG_if_bug()
    BUG!("an explicit BUG_if_bug() following bug() call(s) is nice, but not required")
}

fn ut_009bug(_: &[Vec<u8>]) -> i32 {
    bug!("a bug message");
    bug!("another bug message");
    0
}

fn ut_010bug(_: &[Vec<u8>]) -> i32 {
    bug!("a {} message", "bug");
    BUG!("a {} message", "BUG")
}

fn intervals(timer: TimerId, count: i32, delay: i32) {
    for _ in 0..count {
        trace2::timer_start(timer);
        sleep_millisec(delay);
        trace2::timer_stop(timer);
    }
}

fn ints<const N: usize>(argv: &[Vec<u8>], usage_error: &str) -> [i32; N] {
    if argv.len() != N {
        die!("{}", usage_error);
    }
    std::array::from_fn(|i| get_i(argv.get(i)).unwrap_or_else(|| die!("{}", usage_error)))
}

fn in_threads(n: i32, name: &'static str, f: impl Fn() + Copy + Send + 'static) {
    let threads: Vec<_> = (0..n)
        .map(|_| {
            std::thread::spawn(move || {
                trace2::thread_start(name);
                f();
                trace2::thread_exit();
            })
        })
        .collect();
    threads.into_iter().for_each(|t| t.join().unwrap());
}

fn ut_100timer(argv: &[Vec<u8>]) -> i32 {
    let [count, delay] = ints(argv, "expect <count> <ms_delay>");
    intervals(TimerId::Test1, count, delay);
    0
}

fn ut_101timer(argv: &[Vec<u8>]) -> i32 {
    let [count, delay, threads] = ints(argv, "expect <count> <ms_delay> <threads>");
    in_threads(threads, "ut_101", move || intervals(TimerId::Test2, count, delay));
    0
}

fn ut_200counter(argv: &[Vec<u8>]) -> i32 {
    let usage_error = "expect <v1> [<v2> [...]]";
    if argv.is_empty() {
        die!("{}", usage_error);
    }
    for a in argv {
        let v = get_i(Some(a)).unwrap_or_else(|| die!("invalid value[{}] -- {}", b(a), usage_error));
        trace2::counter_add(CounterId::Test1, v as u64);
    }
    0
}

fn ut_201counter(argv: &[Vec<u8>]) -> i32 {
    let [v1, v2, threads] = ints(argv, "expect <v1> <v2> <threads>");
    in_threads(threads, "ut_201", move || {
        trace2::counter_add(CounterId::Test2, v1 as u64);
        trace2::counter_add(CounterId::Test2, v2 as u64);
    });
    0
}

fn ut_300redact_start(argv: &[Vec<u8>]) -> i32 {
    if argv.is_empty() {
        die!("expect <argv...>");
    }
    trace2::cmd_start(argv);
    0
}

fn ut_301redact_child_start(argv: &[Vec<u8>]) -> i32 {
    if argv.is_empty() {
        die!("expect <argv...>");
    }
    let mut cmd = ChildProcess::new();
    cmd.args(argv);
    trace2::child_start(&mut cmd);
    0
}

fn ut_302redact_exec(argv: &[Vec<u8>]) -> i32 {
    if argv.is_empty() {
        die!("expect <exe> <argv...>");
    }
    trace2::exec(&argv[0], &argv[1..]);
    0
}

fn ut_303redact_def_param(argv: &[Vec<u8>]) -> i32 {
    if argv.len() < 2 {
        die!("expect <key> <value>");
    }
    trace2::def_param(&argv[0], Some(&argv[1]), &KeyValueInfo::default());
    0
}

fn ut_400ancestry(argv: &[Vec<u8>]) -> i32 {
    if argv.len() < 3 {
        die!("expect <target> <output_file> <child_command_line>");
    }
    let mut cmd = ChildProcess::new();
    for e in ["GIT_TRACE2=", "GIT_TRACE2_PERF=", "GIT_TRACE2_EVENT=", "GIT_TRACE2_BRIEF=1"] {
        cmd.env(e);
    }
    let var = match &argv[0][..] {
        b"normal" => "GIT_TRACE2",
        b"perf" => "GIT_TRACE2_PERF",
        b"event" => "GIT_TRACE2_EVENT",
        t => die!("invalid target '{}', expected: normal, perf, event", b(t)),
    };
    cmd.env(xstrfmt!("{}={}", var, b(&argv[1])));
    cmd.args(&argv[2..]);
    stdio::exit(run_command(&mut cmd))
}

type UnitTest = (&'static str, &'static str, fn(&[Vec<u8>]) -> i32);

const UT_TABLE: &[UnitTest] = &[
    ("001return", "<exit_code>", exit_code),
    ("002exit", "<exit_code>", ut_002exit),
    ("003error", "<error_message>+", ut_003error),
    ("004child", "[<child_command_line>]", ut_004child),
    ("005exec", "<git_command_args>", ut_005exec),
    ("006data", "[<category> <key> <value>]+", ut_006data),
    ("007bug", "", ut_007bug),
    ("008bug", "", ut_008bug),
    ("009bug_BUG", "", ut_009bug),
    ("010bug_BUG", "", ut_010bug),
    ("100timer", "<count> <ms_delay>", ut_100timer),
    ("101timer", "<count> <ms_delay> <threads>", ut_101timer),
    ("200counter", "<v1> [<v2> [<v3> [...]]]", ut_200counter),
    ("201counter", "<v1> <v2> <threads>", ut_201counter),
    ("300redact_start", "<argv...>", ut_300redact_start),
    ("301redact_child_start", "<argv...>", ut_301redact_child_start),
    ("302redact_exec", "<exe> <argv...>", ut_302redact_exec),
    ("303redact_def_param", "<key> <value>", ut_303redact_def_param),
    ("400ancestry", "<target> <output_file> [<child_command_line>]", ut_400ancestry),
];

pub fn cmd_trace2(args: &mut Vec<Vec<u8>>) -> i32 {
    if let Some(name) = args.get(1)
        && let Some((_, _, f)) = UT_TABLE.iter().find(|t| t.0.as_bytes() == name)
    {
        return f(&args[2..]);
    }
    eprintf!("usage:\n");
    for (name, usage, _) in UT_TABLE {
        eprintf!("\ttest-tool trace2 {} {}\n", name, usage);
    }
    129
}
