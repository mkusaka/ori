//! Generic implementation of background process infrastructure. Ported from
//! sub-process.c.
//!
//! The processes run for the entire lifetime of a Git invocation and are
//! terminated when it ends.

use crate::cstdlib::{c_str, strtol_i};
use crate::pkt_line::{packet_flush_gently, packet_read_line_gently, packet_write_fmt_gently};
use crate::run_command::{ChildProcess, CleanChild, finish_command, start_command};
use crate::sigchain;
use crate::usage::b;
use crate::wrapper::close;
use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

/// `struct subprocess_entry`, with what the user keeps per process.
pub struct SubprocessEntry<T> {
    pub cmd: Vec<u8>,
    pub process: ChildProcess,
    pub data: T,
}

/// Subprocesses by command name; `subprocess_find_entry()` is `get_mut()`.
pub type SubprocessMap<T> = HashMap<Vec<u8>, SubprocessEntry<T>>;

/// `struct subprocess_capability`: the name, and the flag to set if the
/// subprocess supports it.
pub type SubprocessCapability = (&'static str, u32);

/// The commands of the running subprocesses, for messages at exit.
static RUNNING: Mutex<BTreeMap<i32, Vec<u8>>> = Mutex::new(BTreeMap::new());

/// Returns the value from the last `status=<foo>` packet, or else keeps
/// `status`; false on failure.
pub fn subprocess_read_status(fd: i32, status: &mut Vec<u8>) -> bool {
    loop {
        match packet_read_line_gently(fd) {
            None => return false,
            Some(None) => return true,
            Some(Some(line)) => {
                if let Some(value) = c_str(&line).strip_prefix(b"status=") {
                    // the last "status=<foo>" line wins
                    *status = value.to_vec();
                }
            }
        }
    }
}

/// Kills a subprocess that is not in a map (anymore).
pub fn subprocess_stop<T>(mut entry: SubprocessEntry<T>) {
    entry.process.clean_on_exit = false;
    // SAFETY: plain system call.
    unsafe { libc::kill(entry.process.pid, libc::SIGTERM) };
    RUNNING.lock().unwrap().remove(&entry.process.pid);
    finish_command(&mut entry.process);
}

fn subprocess_exit_handler(process: &CleanChild) {
    sigchain::push_ignore(libc::SIGPIPE);
    // Closing the pipe signals the subprocess to initiate a shutdown.
    close(process.in_);
    close(process.out);
    sigchain::pop(libc::SIGPIPE);
    // Finish command will wait until the shutdown is complete.
    let args = RUNNING.lock().unwrap().remove(&process.pid).into_iter().collect();
    finish_command(&mut ChildProcess { args, pid: process.pid, ..ChildProcess::default() });
}

/// Starts a subprocess and adds it to the map.
pub fn subprocess_start<T>(
    map: &mut SubprocessMap<T>,
    cmd: &[u8],
    data: T,
    startfn: impl FnOnce(&mut SubprocessEntry<T>) -> i32,
) -> i32 {
    let process = ChildProcess {
        args: vec![cmd.to_vec()],
        use_shell: true,
        in_: -1,
        out: -1,
        clean_on_exit: true,
        clean_on_exit_handler: Some(subprocess_exit_handler),
        trace2_child_class: Some("subprocess"),
        ..ChildProcess::default()
    };
    let mut entry = SubprocessEntry { cmd: cmd.to_vec(), process, data };
    let err = start_command(&mut entry.process);
    if err != 0 {
        error!("cannot fork to run subprocess '{}'", b(cmd));
        return err;
    }
    RUNNING.lock().unwrap().insert(entry.process.pid, cmd.to_vec());
    let err = startfn(&mut entry);
    if err != 0 {
        error!("initialization for subprocess '{}' failed", b(cmd));
        subprocess_stop(entry);
        return err;
    }
    map.insert(cmd.to_vec(), entry);
    0
}

fn or_flush(line: &Option<Vec<u8>>) -> &[u8] {
    line.as_deref().map_or(b"<flush packet>", c_str)
}

fn handshake_version(process: &ChildProcess, welcome_prefix: &str, versions: &[i32]) -> Result<i32, i32> {
    let cmd = b(&process.args[0]);
    if packet_write_fmt_gently(process.in_, format_args!("{welcome_prefix}-client\n")) != 0 {
        return Err(error!("Could not write client identification"));
    }
    for version in versions {
        if packet_write_fmt_gently(process.in_, format_args!("version={version}\n")) != 0 {
            return Err(error!("Could not write requested version"));
        }
    }
    if packet_flush_gently(process.in_) != 0 {
        return Err(error!("Could not write flush packet"));
    }

    let line = packet_read_line_gently(process.out)
        .ok_or_else(|| error!("could not read greeting from subprocess '{}'", cmd))?;
    if line.as_deref().and_then(|l| c_str(l).strip_prefix(welcome_prefix.as_bytes())) != Some(b"-server") {
        return Err(error!("Unexpected line '{}', expected {}-server", b(or_flush(&line)), welcome_prefix));
    }
    let line = packet_read_line_gently(process.out)
        .ok_or_else(|| error!("could not read version from subprocess '{}'", cmd))?;
    let Some(version) = line.as_deref().and_then(|l| strtol_i(c_str(l).strip_prefix(b"version=")?)) else {
        return Err(error!("Unexpected line '{}', expected version", b(or_flush(&line))));
    };
    let line = packet_read_line_gently(process.out)
        .ok_or_else(|| error!("could not read version flush from subprocess '{}'", cmd))?;
    if let Some(line) = line {
        return Err(error!("Unexpected line '{}', expected flush", b(c_str(&line))));
    }

    // Check to make sure that the version received is supported
    if !versions.contains(&version) {
        return Err(error!("Version {} not supported", version));
    }
    Ok(version)
}

fn handshake_capabilities(process: &ChildProcess, capabilities: &[SubprocessCapability]) -> Result<u32, i32> {
    let mut supported = 0;
    for (name, _) in capabilities {
        if packet_write_fmt_gently(process.in_, format_args!("capability={name}\n")) != 0 {
            return Err(error!("Could not write requested capability"));
        }
    }
    if packet_flush_gently(process.in_) != 0 {
        return Err(error!("Could not write flush packet"));
    }
    loop {
        let Some(line) = packet_read_line_gently(process.out) else {
            return Err(error!("could not read capabilities from subprocess '{}'", b(&process.args[0])));
        };
        let Some(line) = line else { return Ok(supported) };
        let Some(p) = c_str(&line).strip_prefix(b"capability=") else { continue };
        match capabilities.iter().find(|(name, _)| name.as_bytes() == p) {
            Some((_, flag)) => supported |= flag,
            None => {
                die!("subprocess '{}' requested unsupported capability '{}'", b(&process.args[0]), b(p));
            }
        }
    }
}

/// Performs the version and capability negotiation as described in the
/// "Handshake" section of long-running-process-protocol.adoc. Returns the
/// chosen version and the flags of the supported capabilities.
pub fn subprocess_handshake(
    process: &ChildProcess,
    welcome_prefix: &str,
    versions: &[i32],
    capabilities: &[SubprocessCapability],
) -> Result<(i32, u32), i32> {
    sigchain::push_ignore(libc::SIGPIPE);
    let result = handshake_version(process, welcome_prefix, versions)
        .and_then(|version| Ok((version, handshake_capabilities(process, capabilities)?)));
    sigchain::pop(libc::SIGPIPE);
    result
}
