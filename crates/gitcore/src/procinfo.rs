//! The names of the processes above this one, for trace2. Ported from
//! compat/linux/procinfo.c and compat/darwin/procinfo.c.

use crate::trace2;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ProcessInfoReason {
    Startup,
    Exit,
}

/// The name and the parent of a process.
#[cfg(target_os = "macos")]
fn get_proc_info(pid: i32) -> Option<(Vec<u8>, i32)> {
    // `struct kinfo_proc` of <sys/sysctl.h>, which the libc crate lacks: its
    // size and the offsets of kp_proc.p_comm and kp_eproc.e_ppid.
    const SIZE: usize = 648;
    const P_COMM: std::ops::Range<usize> = 243..243 + 17;
    const E_PPID: usize = 560;
    let mut mib = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_PID, pid];
    let mut proc_ = [0u8; SIZE];
    let mut size = SIZE;
    // SAFETY: the buffer is valid for `size` bytes and `mib` has four entries.
    let ret =
        unsafe { libc::sysctl(mib.as_mut_ptr(), 4, proc_.as_mut_ptr().cast(), &mut size, std::ptr::null_mut(), 0) };
    if ret < 0 || size != SIZE {
        return None;
    }
    let name = proc_[P_COMM].iter().copied().take_while(|&c| c != 0).collect();
    let ppid = i32::from_ne_bytes(proc_[E_PPID..E_PPID + 4].try_into().ok()?);
    Some((name, ppid))
}

/// The process name in `/proc/<pid>/stat` is enclosed in parentheses, but may
/// itself contain any byte. `64` bytes are enough to reach the field after the
/// parent pid.
#[cfg(any(target_os = "linux", test))]
fn parse_proc_stat(stat: &[u8]) -> Option<(Vec<u8>, i32)> {
    let lhs = stat.iter().position(|&c| c == b'(')?;
    let rhs = stat.iter().rposition(|&c| c == b')')?;
    // ") X ", where X is the state.
    let ppid = stat.get(rhs + 4..)?;
    let ppid = &ppid[..ppid.iter().position(|&c| c == b' ')?];
    let (value, len) = crate::cstdlib::strtol(ppid);
    (len == ppid.len()).then(|| (stat.get(lhs + 1..rhs).unwrap_or_default().to_vec(), value as i32))
}

#[cfg(target_os = "linux")]
fn get_proc_info(pid: i32) -> Option<(Vec<u8>, i32)> {
    use std::io::Read;
    let mut stat = Vec::new();
    std::fs::File::open(format!("/proc/{pid}/stat")).ok()?.take(64).read_to_end(&mut stat).ok()?;
    parse_proc_stat(&stat)
}

pub fn collect_process_info(reason: ProcessInfoReason) {
    // The macOS version of upstream guards against cycles this way.
    const NR_PIDS_LIMIT: usize = if cfg!(target_os = "macos") { 10 } else { usize::MAX };
    // Only Windows has something to report at exit.
    if !trace2::is_enabled() || reason == ProcessInfoReason::Exit {
        return;
    }
    let mut names = Vec::new();
    // SAFETY: a plain query.
    let mut pid = unsafe { libc::getppid() };
    while pid > 0 && names.len() < NR_PIDS_LIMIT {
        let Some((name, ppid)) = get_proc_info(pid) else { break };
        names.push(name);
        if ppid == pid {
            break;
        }
        pid = ppid;
    }
    if !names.is_empty() {
        trace2::cmd_ancestry(&names);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proc_stat_with_odd_names() {
        assert_eq!(parse_proc_stat(b"12 (a) b\n(c) S 34 12 "), Some((b"a) b\n(c".to_vec(), 34)));
        assert_eq!(parse_proc_stat(b"12 (git) R 1 1 0"), Some((b"git".to_vec(), 1)));
        assert_eq!(parse_proc_stat(b"12 (git) R 1"), None);
        assert_eq!(parse_proc_stat(b"garbage"), None);
    }
}
