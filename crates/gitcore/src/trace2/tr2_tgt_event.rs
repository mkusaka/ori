//! The JSON target. Ported from trace2/tr2_tgt_event.c.

use super::At;
use super::tr2_dst::Dst;
use super::tr2_sysenv::{self, Var};
use super::tr2_tgt::{Argv, Meta, Target, ns_to_sec, seconds};
use super::tr2_tls::with_self;
use super::tr2_tmr::Timer;
use super::{tr2_sid, tr2_tbuf};
use crate::config::KeyValueInfo;
use crate::cstdlib::atoi;
use crate::json_writer::JsonWriter;
use crate::parse::git_parse_maybe_bool;
use crate::run_command::ChildProcess;
use crate::trace::upstream_file;
use crate::version::GIT_VERSION;
use std::panic::Location;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

static DST: Dst = Dst::new(Var::Event);

/// The version of the event format. It changes when events are added or
/// existing fields are removed or reinterpreted, but not for new fields.
const EVENT_VERSION: &str = "4";

/// Regions nested deeper than this are not reported.
static MAX_NESTING_LEVELS: AtomicUsize = AtomicUsize::new(2);
/// Omit the time, file and line from most events.
static BE_BRIEF: AtomicBool = AtomicBool::new(false);

pub struct Event;

/// Writes an event with the common fields and those that `add` appends.
fn write(event_name: &str, at: At, repo: Option<i32>, add: impl FnOnce(&mut JsonWriter)) {
    let brief = BE_BRIEF.load(Relaxed);
    let mut jw = JsonWriter::new();
    jw.object_begin(false);
    jw.object_string("event", event_name);
    jw.object_string("sid", tr2_sid::get());
    jw.object_string("thread", with_self(|ctx| ctx.thread_name.clone()));
    if !brief || event_name == "version" || event_name == "atexit" {
        jw.object_string("time", tr2_tbuf::utc_datetime_extended());
    }
    if !brief {
        jw.object_string("file", upstream_file(at.file()));
        jw.object_intmax("line", i64::from(at.line()));
    }
    if let Some(id) = repo {
        jw.object_intmax("repo", i64::from(id));
    }
    add(&mut jw);
    jw.end();
    DST.write_line(jw.json);
}

fn add_argv(jw: &mut JsonWriter, argv: &Argv<'_>) {
    jw.object_inline_begin_array("argv");
    jw.array_argv(argv);
    jw.end();
}

/// The nesting level, unless it is too deep to be reported.
fn nesting() -> Option<i64> {
    let n = with_self(|ctx| ctx.nr_open_regions());
    (n <= MAX_NESTING_LEVELS.load(Relaxed)).then_some(n as i64)
}

fn add_region(jw: &mut JsonWriter, nesting: i64, category: Option<&str>, label: Option<&str>, msg: Option<&[u8]>) {
    jw.object_intmax("nesting", nesting);
    if let Some(category) = category {
        jw.object_string("category", category);
    }
    if let Some(label) = label {
        jw.object_string("label", xstrfmt!("{label}"));
    }
    if let Some(msg) = msg {
        jw.object_string("msg", msg);
    }
}

impl Target for Event {
    fn dst(&self) -> &'static Dst {
        &DST
    }

    fn init(&self) -> bool {
        if !DST.want() {
            return false;
        }
        let nesting = tr2_sysenv::get(Var::EventNesting).map_or(0, |v| atoi(&v));
        if nesting > 0 {
            MAX_NESTING_LEVELS.store(nesting as usize, Relaxed);
        }
        let brief = tr2_sysenv::get(Var::EventBrief).filter(|v| !v.is_empty());
        if let Some(brief) = brief.and_then(|v| git_parse_maybe_bool(Some(&v))) {
            BE_BRIEF.store(brief, Relaxed);
        }
        true
    }

    fn version(&self, at: At) {
        write("version", at, None, |jw| {
            jw.object_string("evt", EVENT_VERSION);
            jw.object_string("exe", GIT_VERSION);
        });
        if DST.has_too_many_files() {
            write("too_many_files", at, None, |_| {});
        }
    }

    fn start(&self, at: At, us_abs: u64, argv: &Argv<'_>) {
        write("start", at, None, |jw| {
            jw.object_double("t_abs", 6, seconds(us_abs));
            add_argv(jw, argv);
        });
    }

    fn exit(&self, at: At, us_abs: u64, code: i32) {
        write("exit", at, None, |jw| {
            jw.object_double("t_abs", 6, seconds(us_abs));
            jw.object_intmax("code", i64::from(code));
        });
    }

    fn signal(&self, us_abs: u64, signo: i32) {
        write("signal", Location::caller(), None, |jw| {
            jw.object_double("t_abs", 6, seconds(us_abs));
            jw.object_intmax("signo", i64::from(signo));
        });
    }

    fn atexit(&self, us_abs: u64, code: i32) {
        write("atexit", Location::caller(), None, |jw| {
            jw.object_double("t_abs", 6, seconds(us_abs));
            jw.object_intmax("code", i64::from(code));
        });
    }

    fn error(&self, at: At, fmt: &[u8], msg: &[u8]) {
        write("error", at, None, |jw| {
            if !fmt.is_empty() {
                jw.object_string("msg", msg);
                // For post-processors that aggregate messages by type.
                jw.object_string("fmt", fmt);
            }
        });
    }

    fn command_path(&self, at: At, pathname: &[u8]) {
        write("cmd_path", at, None, |jw| jw.object_string("path", pathname));
    }

    fn command_ancestry(&self, at: At, parent_names: &[Vec<u8>]) {
        write("cmd_ancestry", at, None, |jw| {
            jw.object_inline_begin_array("ancestry");
            jw.array_argv(parent_names);
            jw.end();
        });
    }

    fn command_name(&self, at: At, name: &[u8], hierarchy: &[u8]) {
        write("cmd_name", at, None, |jw| {
            jw.object_string("name", name);
            if !hierarchy.is_empty() {
                jw.object_string("hierarchy", hierarchy);
            }
        });
    }

    fn command_mode(&self, at: At, mode: &[u8]) {
        write("cmd_mode", at, None, |jw| jw.object_string("name", mode));
    }

    fn alias(&self, at: At, alias: &[u8], argv: &Argv<'_>) {
        write("alias", at, None, |jw| {
            jw.object_string("alias", alias);
            add_argv(jw, argv);
        });
    }

    fn child_start(&self, at: At, _us_abs: u64, cmd: &ChildProcess, argv: &Argv<'_>) {
        write("child_start", at, None, |jw| {
            jw.object_intmax("child_id", i64::from(cmd.trace2_child_id));
            if let Some(hook) = &cmd.trace2_hook_name {
                jw.object_string("child_class", "hook");
                jw.object_string("hook_name", hook);
            } else {
                jw.object_string("child_class", cmd.trace2_child_class.unwrap_or("?"));
            }
            if let Some(dir) = &cmd.dir {
                jw.object_string("cd", dir);
            }
            jw.object_bool("use_shell", cmd.use_shell);
            jw.object_inline_begin_array("argv");
            if cmd.git_cmd {
                jw.array_string("git");
            }
            jw.array_argv(argv);
            jw.end();
        });
    }

    fn child_exit(&self, at: At, _us_abs: u64, cid: i32, pid: i32, code: i32, us_child: u64) {
        write("child_exit", at, None, |jw| {
            jw.object_intmax("child_id", i64::from(cid));
            jw.object_intmax("pid", i64::from(pid));
            jw.object_intmax("code", i64::from(code));
            jw.object_double("t_rel", 6, seconds(us_child));
        });
    }

    fn child_ready(&self, at: At, _us_abs: u64, cid: i32, pid: i32, ready: &str, us_child: u64) {
        write("child_ready", at, None, |jw| {
            jw.object_intmax("child_id", i64::from(cid));
            jw.object_intmax("pid", i64::from(pid));
            jw.object_string("ready", ready);
            jw.object_double("t_rel", 6, seconds(us_child));
        });
    }

    fn thread_start(&self, at: At, _us_abs: u64) {
        write("thread_start", at, None, |_| {});
    }

    fn thread_exit(&self, at: At, _us_abs: u64, us_thread: u64) {
        write("thread_exit", at, None, |jw| jw.object_double("t_rel", 6, seconds(us_thread)));
    }

    fn exec(&self, at: At, _us_abs: u64, exec_id: i32, exe: &[u8], argv: &Argv<'_>) {
        write("exec", at, None, |jw| {
            jw.object_intmax("exec_id", i64::from(exec_id));
            jw.object_string("exe", exe);
            add_argv(jw, argv);
        });
    }

    fn exec_result(&self, at: At, _us_abs: u64, exec_id: i32, code: i32) {
        write("exec_result", at, None, |jw| {
            jw.object_intmax("exec_id", i64::from(exec_id));
            jw.object_intmax("code", i64::from(code));
        });
    }

    fn param(&self, at: At, param: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) {
        write("def_param", at, None, |jw| {
            jw.object_string("scope", kvi.scope.name());
            jw.object_string("param", param);
            if let Some(value) = value {
                jw.object_string("value", value);
            }
        });
    }

    fn repo(&self, at: At, id: i32, worktree: &[u8]) {
        write("def_repo", at, Some(id), |jw| jw.object_string("worktree", worktree));
    }

    fn region_enter(
        &self,
        at: At,
        _us_abs: u64,
        category: Option<&str>,
        label: Option<&str>,
        repo: Option<i32>,
        msg: Option<&[u8]>,
    ) {
        if let Some(nesting) = nesting() {
            write("region_enter", at, repo, |jw| add_region(jw, nesting, category, label, msg));
        }
    }

    fn region_leave(
        &self,
        at: At,
        _us_abs: u64,
        us_region: u64,
        category: Option<&str>,
        label: Option<&str>,
        repo: Option<i32>,
        msg: Option<&[u8]>,
    ) {
        if let Some(nesting) = nesting() {
            write("region_leave", at, repo, |jw| {
                jw.object_double("t_rel", 6, seconds(us_region));
                add_region(jw, nesting, category, label, msg);
            });
        }
    }

    fn data(&self, at: At, us_abs: u64, us_region: u64, category: &str, repo: Option<i32>, key: &str, value: &[u8]) {
        if let Some(nesting) = nesting() {
            write("data", at, repo, |jw| {
                jw.object_double("t_abs", 6, seconds(us_abs));
                jw.object_double("t_rel", 6, seconds(us_region));
                jw.object_intmax("nesting", nesting);
                jw.object_string("category", category);
                jw.object_string("key", key);
                jw.object_string("value", value);
            });
        }
    }

    fn data_json(
        &self,
        at: At,
        us_abs: u64,
        us_region: u64,
        category: &str,
        repo: Option<i32>,
        key: &str,
        value: &JsonWriter,
    ) {
        if let Some(nesting) = nesting() {
            write("data_json", at, repo, |jw| {
                jw.object_double("t_abs", 6, seconds(us_abs));
                jw.object_double("t_rel", 6, seconds(us_region));
                jw.object_intmax("nesting", nesting);
                jw.object_string("category", category);
                jw.object_string("key", key);
                jw.object_sub_jw("value", value);
            });
        }
    }

    fn printf(&self, at: At, us_abs: u64, msg: &[u8]) {
        write("printf", at, None, |jw| {
            jw.object_double("t_abs", 6, seconds(us_abs));
            jw.object_string("msg", msg);
        });
    }

    fn timer(&self, meta: &Meta, timer: &Timer, is_final: bool) {
        write(if is_final { "timer" } else { "th_timer" }, Location::caller(), None, |jw| {
            jw.object_string("category", meta.category);
            jw.object_string("name", meta.name);
            jw.object_intmax("intervals", timer.interval_count as i64);
            jw.object_double("t_total", 6, ns_to_sec(timer.total_ns));
            jw.object_double("t_min", 6, ns_to_sec(timer.min_ns));
            jw.object_double("t_max", 6, ns_to_sec(timer.max_ns));
        });
    }

    fn counter(&self, meta: &Meta, value: u64, is_final: bool) {
        write(if is_final { "counter" } else { "th_counter" }, Location::caller(), None, |jw| {
            jw.object_string("category", meta.category);
            jw.object_string("name", meta.name);
            jw.object_intmax("count", value as i64);
        });
    }
}
