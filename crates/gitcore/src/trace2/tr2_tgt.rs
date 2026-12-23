//! What a trace2 target has to implement. Ported from trace2/tr2_tgt.h, where
//! this is a table of functions.

use super::At;
use super::tr2_dst::Dst;
use super::tr2_tmr::Timer;
use crate::config::KeyValueInfo;
use crate::json_writer::JsonWriter;
use crate::run_command::ChildProcess;
use std::borrow::Cow;

pub type Argv<'a> = [Cow<'a, [u8]>];

/// Metadata of a timer or a counter.
pub struct Meta {
    pub category: &'static str,
    pub name: &'static str,
    /// Also emit an event for each thread when it exits.
    pub want_per_thread_events: bool,
}

/// Times are in microseconds: `us_abs` since the process started, the other
/// ones as named.
pub trait Target: Sync {
    fn dst(&self) -> &'static Dst;
    /// Reads the settings; returns whether the target is wanted.
    fn init(&self) -> bool;

    fn version(&self, at: At);
    fn start(&self, at: At, us_abs: u64, argv: &Argv<'_>);
    fn exit(&self, at: At, us_abs: u64, code: i32);
    fn signal(&self, us_abs: u64, signo: i32);
    fn atexit(&self, us_abs: u64, code: i32);
    fn error(&self, at: At, fmt: &[u8], msg: &[u8]);
    fn command_path(&self, at: At, pathname: &[u8]);
    fn command_ancestry(&self, at: At, parent_names: &[Vec<u8>]);
    fn command_name(&self, at: At, name: &[u8], hierarchy: &[u8]);
    fn command_mode(&self, at: At, mode: &[u8]);
    fn alias(&self, at: At, alias: &[u8], argv: &Argv<'_>);
    /// `argv` is the redacted form of `cmd.args`.
    fn child_start(&self, at: At, us_abs: u64, cmd: &ChildProcess, argv: &Argv<'_>);
    fn child_exit(&self, at: At, us_abs: u64, cid: i32, pid: i32, code: i32, us_child: u64);
    fn child_ready(&self, at: At, us_abs: u64, cid: i32, pid: i32, ready: &str, us_child: u64);
    fn thread_start(&self, _at: At, _us_abs: u64) {}
    fn thread_exit(&self, _at: At, _us_abs: u64, _us_thread: u64) {}
    fn exec(&self, at: At, us_abs: u64, exec_id: i32, exe: &[u8], argv: &Argv<'_>);
    fn exec_result(&self, at: At, us_abs: u64, exec_id: i32, code: i32);
    fn param(&self, at: At, param: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo);
    fn repo(&self, at: At, id: i32, worktree: &[u8]);
    fn region_enter(
        &self,
        _at: At,
        _us_abs: u64,
        _category: Option<&str>,
        _label: Option<&[u8]>,
        _repo: Option<i32>,
        _msg: Option<&[u8]>,
    ) {
    }
    fn region_leave(
        &self,
        _at: At,
        _us_abs: u64,
        _us_region: u64,
        _category: Option<&str>,
        _label: Option<&[u8]>,
        _repo: Option<i32>,
        _msg: Option<&[u8]>,
    ) {
    }
    fn data(
        &self,
        _at: At,
        _us_abs: u64,
        _us_region: u64,
        _category: &str,
        _repo: Option<i32>,
        _key: &str,
        _value: &[u8],
    ) {
    }
    fn data_json(
        &self,
        _at: At,
        _us_abs: u64,
        _us_region: u64,
        _category: &str,
        _repo: Option<i32>,
        _key: &str,
        _value: &JsonWriter,
    ) {
    }
    fn printf(&self, at: At, us_abs: u64, msg: &[u8]);
    fn timer(&self, meta: &Meta, timer: &Timer, is_final: bool);
    fn counter(&self, meta: &Meta, value: u64, is_final: bool);
}

pub fn seconds(us: u64) -> f64 {
    us as f64 / 1_000_000.0
}

pub fn ns_to_sec(ns: u64) -> f64 {
    ns as f64 / 1e9
}
