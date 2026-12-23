//! The column-based performance target. Ported from trace2/tr2_tgt_perf.c.

use super::At;
use super::tr2_dst::Dst;
use super::tr2_sysenv::{self, Var};
use super::tr2_tgt::{Argv, Meta, Target, ns_to_sec, seconds};
use super::tr2_tls::{MAX_THREAD_NAME, with_self};
use super::tr2_tmr::Timer;
use super::{tr2_sid, tr2_tbuf};
use crate::config::KeyValueInfo;
use crate::json_writer::JsonWriter;
use crate::parse::git_parse_maybe_bool;
use crate::quote::{sq_append_quote_argv_pretty, sq_quote_buf_pretty};
use crate::run_command::ChildProcess;
use crate::trace::upstream_file;
use crate::usage::{b, strerror};
use crate::version::GIT_VERSION;
use std::panic::Location;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

static DST: Dst = Dst::new(Var::Perf);
/// Omit the `<time> <file>:<line>` fields.
static BE_BRIEF: AtomicBool = AtomicBool::new(false);

const FL_WIDTH: usize = 28;
const MAX_EVENT_NAME: usize = 12;
const REPO_WIDTH: usize = 3;
const CATEGORY_WIDTH: usize = 12;
const INDENT: usize = 2;

pub struct Perf;

/// The optional columns of a line.
#[derive(Default)]
struct Columns<'a> {
    repo: Option<i32>,
    us_abs: Option<u64>,
    us_rel: Option<u64>,
    category: Option<&'a str>,
}

impl Columns<'_> {
    fn abs(us_abs: u64) -> Self {
        Columns { us_abs: Some(us_abs), ..Columns::default() }
    }

    fn abs_rel(us_abs: u64, us_rel: u64) -> Self {
        Columns { us_abs: Some(us_abs), us_rel: Some(us_rel), ..Columns::default() }
    }
}

fn pad_to(buf: &mut Vec<u8>, len: usize) {
    if buf.len() < len {
        buf.resize(len, b' ');
    }
}

fn write_fl(at: At, event_name: &str, columns: &Columns<'_>, payload: &[u8]) {
    let (thread_name, open_regions) = with_self(|ctx| (ctx.thread_name.clone(), ctx.nr_open_regions()));
    let mut buf = Vec::new();
    if !BE_BRIEF.load(Relaxed) {
        addf!(buf, "{} ", tr2_tbuf::local_time());
        let fl_end_col = buf.len() + FL_WIDTH;
        let fl = format!("{}:{}", upstream_file(at.file()), at.line());
        if fl.len() <= FL_WIDTH {
            buf.extend_from_slice(fl.as_bytes());
        } else {
            buf.extend_from_slice(b"...");
            buf.extend_from_slice(&fl.as_bytes()[fl.len() - (FL_WIDTH - 3)..]);
        }
        pad_to(&mut buf, fl_end_col);
        buf.extend_from_slice(b" | ");
    }
    addf!(buf, "d{} | {:MAX_THREAD_NAME$} | {:MAX_EVENT_NAME$} | ", tr2_sid::depth(), b(&thread_name), event_name);
    let len = buf.len() + REPO_WIDTH;
    if let Some(id) = columns.repo {
        addf!(buf, "r{} ", id);
    }
    pad_to(&mut buf, len);
    buf.extend_from_slice(b" | ");
    for us in [columns.us_abs, columns.us_rel] {
        match us {
            Some(us) => addf!(buf, "{:9.6} | ", seconds(us)),
            None => addf!(buf, "{:9} | ", ""),
        }
    }
    addf!(buf, "{:CATEGORY_WIDTH$.CATEGORY_WIDTH$} | ", b(columns.category.unwrap_or("")));
    buf.resize(buf.len() + open_regions.saturating_sub(1) * INDENT, b'.');
    buf.extend_from_slice(payload);
    DST.write_line(buf);
}

fn quoted_argv(mut payload: Vec<u8>, argv: &Argv<'_>) -> Vec<u8> {
    sq_append_quote_argv_pretty(&mut payload, argv);
    payload.push(b']');
    payload
}

fn region_payload(label: Option<&[u8]>, msg: Option<&[u8]>) -> Vec<u8> {
    let mut payload = Vec::new();
    if let Some(label) = label {
        addf!(payload, "label:{}", b(label));
    }
    if let Some(msg) = msg {
        addf!(payload, " {}", b(msg));
    }
    payload
}

impl Target for Perf {
    fn dst(&self) -> &'static Dst {
        &DST
    }

    fn init(&self) -> bool {
        if !DST.want() {
            return false;
        }
        let brief = tr2_sysenv::get(Var::PerfBrief).filter(|v| !v.is_empty());
        if let Some(brief) = brief.and_then(|v| git_parse_maybe_bool(Some(&v))) {
            BE_BRIEF.store(brief, Relaxed);
        }
        true
    }

    fn version(&self, at: At) {
        write_fl(at, "version", &Columns::default(), GIT_VERSION.as_bytes());
    }

    fn start(&self, at: At, us_abs: u64, argv: &Argv<'_>) {
        let mut payload = Vec::new();
        sq_append_quote_argv_pretty(&mut payload, argv);
        write_fl(at, "start", &Columns::abs(us_abs), &payload);
    }

    fn exit(&self, at: At, us_abs: u64, code: i32) {
        write_fl(at, "exit", &Columns::abs(us_abs), &xstrfmt!("code:{}", code));
    }

    fn signal(&self, us_abs: u64, signo: i32) {
        write_fl(Location::caller(), "signal", &Columns::abs(us_abs), &xstrfmt!("signo:{}", signo));
    }

    fn atexit(&self, us_abs: u64, code: i32) {
        write_fl(Location::caller(), "atexit", &Columns::abs(us_abs), &xstrfmt!("code:{}", code));
    }

    fn error(&self, at: At, _fmt: &[u8], msg: &[u8]) {
        write_fl(at, "error", &Columns::default(), msg);
    }

    fn command_path(&self, at: At, pathname: &[u8]) {
        write_fl(at, "cmd_path", &Columns::default(), pathname);
    }

    fn command_ancestry(&self, at: At, parent_names: &[Vec<u8>]) {
        // Not an argv, but the rules are basically the same.
        let mut payload = b"ancestry:[".to_vec();
        sq_append_quote_argv_pretty(&mut payload, parent_names);
        payload.push(b']');
        write_fl(at, "cmd_ancestry", &Columns::default(), &payload);
    }

    fn command_name(&self, at: At, name: &[u8], hierarchy: &[u8]) {
        let mut payload = name.to_vec();
        if !hierarchy.is_empty() {
            addf!(payload, " ({})", b(hierarchy));
        }
        write_fl(at, "cmd_name", &Columns::default(), &payload);
    }

    fn command_mode(&self, at: At, mode: &[u8]) {
        write_fl(at, "cmd_mode", &Columns::default(), mode);
    }

    fn alias(&self, at: At, alias: &[u8], argv: &Argv<'_>) {
        let payload = quoted_argv(xstrfmt!("alias:{} argv:[", b(alias)), argv);
        write_fl(at, "alias", &Columns::default(), &payload);
    }

    fn child_start(&self, at: At, us_abs: u64, cmd: &ChildProcess, argv: &Argv<'_>) {
        let mut payload = match &cmd.trace2_hook_name {
            Some(hook) => xstrfmt!("[ch{}] class:hook hook:{}", cmd.trace2_child_id, b(hook)),
            None => xstrfmt!("[ch{}] class:{}", cmd.trace2_child_id, cmd.trace2_child_class.unwrap_or("?")),
        };
        if let Some(dir) = &cmd.dir {
            payload.extend_from_slice(b" cd:");
            sq_quote_buf_pretty(&mut payload, dir);
        }
        payload.extend_from_slice(b" argv:[");
        if cmd.git_cmd {
            payload.extend_from_slice(if argv.is_empty() { b"git" } else { b"git " });
        }
        write_fl(at, "child_start", &Columns::abs(us_abs), &quoted_argv(payload, argv));
    }

    fn child_exit(&self, at: At, us_abs: u64, cid: i32, pid: i32, code: i32, us_child: u64) {
        let payload = xstrfmt!("[ch{}] pid:{} code:{}", cid, pid, code);
        write_fl(at, "child_exit", &Columns::abs_rel(us_abs, us_child), &payload);
    }

    fn child_ready(&self, at: At, us_abs: u64, cid: i32, pid: i32, ready: &str, us_child: u64) {
        let payload = xstrfmt!("[ch{}] pid:{} ready:{}", cid, pid, ready);
        write_fl(at, "child_ready", &Columns::abs_rel(us_abs, us_child), &payload);
    }

    fn thread_start(&self, at: At, us_abs: u64) {
        write_fl(at, "thread_start", &Columns::abs(us_abs), b"");
    }

    fn thread_exit(&self, at: At, us_abs: u64, us_thread: u64) {
        write_fl(at, "thread_exit", &Columns::abs_rel(us_abs, us_thread), b"");
    }

    fn exec(&self, at: At, us_abs: u64, exec_id: i32, exe: &[u8], argv: &Argv<'_>) {
        let sep = if argv.is_empty() { "" } else { " " };
        let payload = quoted_argv(xstrfmt!("id:{} argv:[{}{}", exec_id, b(exe), sep), argv);
        write_fl(at, "exec", &Columns::abs(us_abs), &payload);
    }

    fn exec_result(&self, at: At, us_abs: u64, exec_id: i32, code: i32) {
        let mut payload = xstrfmt!("id:{} code:{}", exec_id, code);
        if code > 0 {
            addf!(payload, " err:{}", strerror(code));
        }
        write_fl(at, "exec_result", &Columns::abs(us_abs), &payload);
    }

    fn param(&self, at: At, param: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) {
        let mut payload = param.to_vec();
        if let Some(value) = value {
            addf!(payload, ":{}", b(value));
        }
        let scope = format!("scope:{}", kvi.scope.name());
        write_fl(at, "def_param", &Columns { category: Some(&scope), ..Columns::default() }, &payload);
    }

    fn repo(&self, at: At, id: i32, worktree: &[u8]) {
        let mut payload = b"worktree:".to_vec();
        sq_quote_buf_pretty(&mut payload, worktree);
        write_fl(at, "def_repo", &Columns { repo: Some(id), ..Columns::default() }, &payload);
    }

    fn region_enter(
        &self,
        at: At,
        us_abs: u64,
        category: Option<&str>,
        label: Option<&[u8]>,
        repo: Option<i32>,
        msg: Option<&[u8]>,
    ) {
        let columns = Columns { repo, us_abs: Some(us_abs), us_rel: None, category };
        write_fl(at, "region_enter", &columns, &region_payload(label, msg));
    }

    fn region_leave(
        &self,
        at: At,
        us_abs: u64,
        us_region: u64,
        category: Option<&str>,
        label: Option<&[u8]>,
        repo: Option<i32>,
        msg: Option<&[u8]>,
    ) {
        let columns = Columns { repo, us_abs: Some(us_abs), us_rel: Some(us_region), category };
        write_fl(at, "region_leave", &columns, &region_payload(label, msg));
    }

    fn data(&self, at: At, us_abs: u64, us_region: u64, category: &str, repo: Option<i32>, key: &str, value: &[u8]) {
        let columns = Columns { repo, us_abs: Some(us_abs), us_rel: Some(us_region), category: Some(category) };
        write_fl(at, "data", &columns, &xstrfmt!("{}:{}", key, b(value)));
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
        let columns = Columns { repo, us_abs: Some(us_abs), us_rel: Some(us_region), category: Some(category) };
        write_fl(at, "data_json", &columns, &xstrfmt!("{}:{}", key, b(&value.json)));
    }

    fn printf(&self, at: At, us_abs: u64, msg: &[u8]) {
        write_fl(at, "printf", &Columns::abs(us_abs), msg);
    }

    fn timer(&self, meta: &Meta, timer: &Timer, is_final: bool) {
        let payload = xstrfmt!(
            "name:{} intervals:{} total:{:8.6} min:{:8.6} max:{:8.6}",
            meta.name,
            timer.interval_count,
            ns_to_sec(timer.total_ns),
            ns_to_sec(timer.min_ns),
            ns_to_sec(timer.max_ns)
        );
        let columns = Columns { category: Some(meta.category), ..Columns::default() };
        write_fl(Location::caller(), if is_final { "timer" } else { "th_timer" }, &columns, &payload);
    }

    fn counter(&self, meta: &Meta, value: u64, is_final: bool) {
        let payload = xstrfmt!("name:{} value:{}", meta.name, value);
        let columns = Columns { category: Some(meta.category), ..Columns::default() };
        write_fl(Location::caller(), if is_final { "counter" } else { "th_counter" }, &columns, &payload);
    }
}
