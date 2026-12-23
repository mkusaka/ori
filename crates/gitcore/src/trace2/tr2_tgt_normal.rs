//! The human-readable target. Ported from trace2/tr2_tgt_normal.c.

use super::At;
use super::tr2_dst::Dst;
use super::tr2_sysenv::{self, Var};
use super::tr2_tbuf;
use super::tr2_tgt::{Argv, Meta, Target, ns_to_sec, seconds};
use super::tr2_tmr::Timer;
use crate::config::KeyValueInfo;
use crate::parse::git_parse_maybe_bool;
use crate::quote::{sq_append_quote_argv_pretty, sq_quote_buf_pretty};
use crate::run_command::ChildProcess;
use crate::trace::upstream_file;
use crate::usage::{b, strerror};
use crate::version::GIT_VERSION;
use std::panic::Location;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

static DST: Dst = Dst::new(Var::Normal);
/// Omit the `<time> <file>:<line>` fields.
static BE_BRIEF: AtomicBool = AtomicBool::new(false);

const FL_WIDTH: usize = 50;

pub struct Normal;

fn write_fl(at: At, payload: &[u8]) {
    let mut line = Vec::new();
    if !BE_BRIEF.load(Relaxed) {
        addf!(line, "{} {}:{} ", tr2_tbuf::local_time(), upstream_file(at.file()), at.line());
        if line.len() < FL_WIDTH {
            line.resize(FL_WIDTH, b' ');
        }
    }
    line.extend_from_slice(payload);
    DST.write_line(line);
}

fn write_argv(at: At, mut payload: Vec<u8>, argv: &Argv<'_>) {
    sq_append_quote_argv_pretty(&mut payload, argv);
    write_fl(at, &payload);
}

impl Target for Normal {
    fn dst(&self) -> &'static Dst {
        &DST
    }

    fn init(&self) -> bool {
        if !DST.want() {
            return false;
        }
        let brief = tr2_sysenv::get(Var::NormalBrief).filter(|v| !v.is_empty());
        if let Some(brief) = brief.and_then(|v| git_parse_maybe_bool(Some(&v))) {
            BE_BRIEF.store(brief, Relaxed);
        }
        true
    }

    fn version(&self, at: At) {
        write_fl(at, &xstrfmt!("version {}", GIT_VERSION));
    }

    fn start(&self, at: At, _us_abs: u64, argv: &Argv<'_>) {
        write_argv(at, b"start ".to_vec(), argv);
    }

    fn exit(&self, at: At, us_abs: u64, code: i32) {
        write_fl(at, &xstrfmt!("exit elapsed:{:.6} code:{}", seconds(us_abs), code));
    }

    fn signal(&self, us_abs: u64, signo: i32) {
        write_fl(Location::caller(), &xstrfmt!("signal elapsed:{:.6} code:{}", seconds(us_abs), signo));
    }

    fn atexit(&self, us_abs: u64, code: i32) {
        write_fl(Location::caller(), &xstrfmt!("atexit elapsed:{:.6} code:{}", seconds(us_abs), code));
    }

    fn error(&self, at: At, fmt: &[u8], msg: &[u8]) {
        let sep = if fmt.is_empty() { "" } else { " " };
        write_fl(at, &xstrfmt!("error{}{}", sep, b(msg)));
    }

    fn command_path(&self, at: At, pathname: &[u8]) {
        write_fl(at, &xstrfmt!("cmd_path {}", b(pathname)));
    }

    fn command_ancestry(&self, at: At, parent_names: &[Vec<u8>]) {
        write_fl(at, &[b"cmd_ancestry ", &parent_names.join(&b" <- "[..])[..]].concat());
    }

    fn command_name(&self, at: At, name: &[u8], hierarchy: &[u8]) {
        let mut payload = xstrfmt!("cmd_name {}", b(name));
        if !hierarchy.is_empty() {
            addf!(payload, " ({})", b(hierarchy));
        }
        write_fl(at, &payload);
    }

    fn command_mode(&self, at: At, mode: &[u8]) {
        write_fl(at, &xstrfmt!("cmd_mode {}", b(mode)));
    }

    fn alias(&self, at: At, alias: &[u8], argv: &Argv<'_>) {
        write_argv(at, xstrfmt!("alias {} -> ", b(alias)), argv);
    }

    fn child_start(&self, at: At, _us_abs: u64, cmd: &ChildProcess, argv: &Argv<'_>) {
        let mut payload = xstrfmt!("child_start[{}]", cmd.trace2_child_id);
        if let Some(dir) = &cmd.dir {
            payload.extend_from_slice(b" cd ");
            sq_quote_buf_pretty(&mut payload, dir);
            payload.push(b';');
        }
        payload.push(b' ');
        if cmd.git_cmd {
            payload.extend_from_slice(b"git ");
        }
        write_argv(at, payload, argv);
    }

    fn child_exit(&self, at: At, _us_abs: u64, cid: i32, pid: i32, code: i32, us_child: u64) {
        let elapsed = seconds(us_child);
        write_fl(at, &xstrfmt!("child_exit[{}] pid:{} code:{} elapsed:{:.6}", cid, pid, code, elapsed));
    }

    fn child_ready(&self, at: At, _us_abs: u64, cid: i32, pid: i32, ready: &str, us_child: u64) {
        let elapsed = seconds(us_child);
        write_fl(at, &xstrfmt!("child_ready[{}] pid:{} ready:{} elapsed:{:.6}", cid, pid, ready, elapsed));
    }

    fn exec(&self, at: At, _us_abs: u64, exec_id: i32, exe: &[u8], argv: &Argv<'_>) {
        write_argv(at, xstrfmt!("exec[{}] {} ", exec_id, b(exe)), argv);
    }

    fn exec_result(&self, at: At, _us_abs: u64, exec_id: i32, code: i32) {
        let mut payload = xstrfmt!("exec_result[{}] code:{}", exec_id, code);
        if code > 0 {
            addf!(payload, " err:{}", strerror(code));
        }
        write_fl(at, &payload);
    }

    fn param(&self, at: At, param: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) {
        let mut payload = xstrfmt!("def_param scope:{} {}", kvi.scope.name(), b(param));
        if let Some(value) = value {
            addf!(payload, "={}", b(value));
        }
        write_fl(at, &payload);
    }

    fn repo(&self, at: At, _id: i32, worktree: &[u8]) {
        let mut payload = b"worktree ".to_vec();
        sq_quote_buf_pretty(&mut payload, worktree);
        write_fl(at, &payload);
    }

    fn printf(&self, at: At, _us_abs: u64, msg: &[u8]) {
        write_fl(at, msg);
    }

    fn timer(&self, meta: &Meta, timer: &Timer, is_final: bool) {
        let payload = xstrfmt!(
            "{} {}/{} intervals:{} total:{:8.6} min:{:8.6} max:{:8.6}",
            if is_final { "timer" } else { "th_timer" },
            meta.category,
            meta.name,
            timer.interval_count,
            ns_to_sec(timer.total_ns),
            ns_to_sec(timer.min_ns),
            ns_to_sec(timer.max_ns)
        );
        write_fl(Location::caller(), &payload);
    }

    fn counter(&self, meta: &Meta, value: u64, is_final: bool) {
        let event_name = if is_final { "counter" } else { "th_counter" };
        write_fl(Location::caller(), &xstrfmt!("{} {}/{} value:{}", event_name, meta.category, meta.name, value));
    }
}
