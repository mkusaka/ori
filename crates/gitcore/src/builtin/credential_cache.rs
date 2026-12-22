//! `git credential-cache`. Ported from builtin/credential-cache.c.

use crate::credential::Credential;
use crate::parse_options::*;
use crate::path::{interpolate_path, xdg_cache_home};
use crate::repository::Repository;
use crate::run_command::{ChildProcess, start_command};
use crate::stdio::stdout;
use crate::strbuf;
use crate::unix_socket::unix_stream_connect;
use crate::usage::{b, errno};
use crate::wrapper::{close, read_in_full, s_isdir, stat, write_in_full};
use crate::write_or_die::write_or_die;
use std::cell::{Cell, RefCell};

const FLAG_SPAWN: u32 = 0x1;
const FLAG_RELAY: u32 = 0x2;

fn connection_closed(error: i32) -> bool {
    matches!(error, libc::ECONNRESET | libc::ECONNABORTED)
}

fn connection_fatally_broken(error: i32) -> bool {
    !matches!(error, libc::ENOENT | libc::ECONNREFUSED)
}

/// False, with errno set, if there is no connection.
fn send_request(socket: &[u8], out: &[u8]) -> bool {
    let fd = unix_stream_connect(socket, false);
    if fd < 0 {
        return false;
    }
    if !write_in_full(fd, out) {
        die_errno!("unable to write to cache daemon");
    }
    // SAFETY: takes no pointers.
    unsafe { libc::shutdown(fd, libc::SHUT_WR) };
    let mut buf = [0; 1024];
    loop {
        let r = read_in_full(fd, &mut buf);
        if r == 0 || (r < 0 && connection_closed(errno())) {
            break;
        }
        if r < 0 {
            die_errno!("read error from cache daemon");
        }
        write_or_die(1, &buf[..r as usize]);
    }
    close(fd);
    true
}

fn spawn_daemon(socket: &[u8]) {
    let mut daemon = ChildProcess::new();
    daemon.arg("credential-cache--daemon");
    daemon.arg(socket);
    daemon.git_cmd = true;
    daemon.no_stdin = true;
    daemon.out = -1;
    if start_command(&mut daemon) != 0 {
        die_errno!("unable to start cache daemon");
    }
    let mut buf = [0; 128];
    let r = read_in_full(daemon.out, &mut buf);
    if r < 0 {
        die_errno!("unable to read result code from cache daemon");
    }
    let answer = &buf[..r as usize];
    if answer != b"ok\n" {
        die!("cache daemon did not start: {}", b(answer.split(|&c| c == 0).next().unwrap_or_default()));
    }
    close(daemon.out);
}

fn do_cache(socket: &[u8], action: &[u8], timeout: i32, flags: u32) {
    let mut buf = xstrfmt!("action={}\ntimeout={}\n", b(action), timeout);
    if flags & FLAG_RELAY != 0 && strbuf::read(&mut buf, 0, 0) < 0 {
        die_errno!("unable to relay credential");
    }
    if !send_request(socket, &buf) {
        if connection_fatally_broken(errno()) {
            die_errno!("unable to connect to cache daemon");
        }
        if flags & FLAG_SPAWN != 0 {
            spawn_daemon(socket);
            if !send_request(socket, &buf) {
                die_errno!("unable to connect to cache daemon");
            }
        }
    }
}

fn get_socket_path() -> Option<Vec<u8>> {
    match interpolate_path(b"~/.git-credential-cache", false) {
        Some(old_dir) if stat(&old_dir).is_some_and(|st| s_isdir(st.st_mode)) => {
            Some([&old_dir[..], b"/socket"].concat())
        }
        _ => xdg_cache_home("credential/socket"),
    }
}

fn announce_capabilities() {
    let mut c = Credential::default();
    c.capa_authtype.request_initial = true;
    c.announce_capabilities(&mut stdout());
}

const USAGE: &[&str] = &["git credential-cache [<options>] <action>"];

pub fn cmd_credential_cache(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let socket_path_arg: RefCell<OptString> = RefCell::new(None);
    let timeout = Cell::new(900i32);
    let options = [
        opt_integer(0, "timeout", &timeout, "number of seconds to cache credentials"),
        opt_string(0, "socket", &socket_path_arg, "path", "path of cache-daemon socket"),
    ];
    parse_options(&mut args, prefix, &options, USAGE, 0);
    let Some(op) = args.first() else { usage_with_options(USAGE, &options) };
    let Some(socket_path) = socket_path_arg.take().or_else(get_socket_path) else {
        die!("unable to find a suitable socket path; use --socket");
    };
    let timeout = timeout.get();
    match &op[..] {
        b"exit" => do_cache(&socket_path, op, timeout, 0),
        b"get" | b"erase" => do_cache(&socket_path, op, timeout, FLAG_RELAY),
        b"store" => do_cache(&socket_path, op, timeout, FLAG_RELAY | FLAG_SPAWN),
        b"capability" => announce_capabilities(),
        _ => (), // ignore unknown operation
    }
    0
}
