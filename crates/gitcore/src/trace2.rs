//! Structured tracing. Placeholder until upstream's trace2/ is ported: it
//! refuses to run when a trace2 target is requested instead of dropping data.

use crate::run_command::ChildProcess;
use crate::wrapper::getenv;

pub fn initialize() {
    for key in ["GIT_TRACE2", "GIT_TRACE2_PERF", "GIT_TRACE2_EVENT"] {
        if getenv(key).is_some_and(|v| !v.is_empty() && v != b"0") {
            die!("not ported: {} (trace2)", key);
        }
    }
}

pub fn initialize_clock() {}
pub fn cmd_start(_argv: &[Vec<u8>]) {}
pub fn cmd_name(_name: &str) {}
pub fn cmd_alias(_alias: &[u8], _argv: &[Vec<u8>]) {}
pub fn collect_process_info_startup() {}
/// Async-signal-safe.
pub fn child_exit_in_signal(_pid: i32, _code: i32) {}
pub fn child_start(_cmd: &mut ChildProcess) {}
pub fn child_exit(_cmd: &ChildProcess, _code: i32) {}
pub fn child_ready(_cmd: &ChildProcess, _what: &str) {}
pub fn exec(_file: &[u8], _argv: &[Vec<u8>]) -> i32 {
    -1
}
pub fn exec_result(_exec_id: i32, _code: i32) {}
pub fn cmd_set_config(_key: &[u8], _value: Option<&[u8]>) {}
pub fn data_string(_category: &str, _key: &str, _value: &[u8]) {}
pub fn def_repo(_repo: &crate::repository::Repository) {}
