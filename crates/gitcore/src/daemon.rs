//! `git daemon`, a server for the Git protocol. Ported from daemon.c.

use crate::abspath::{is_dir_sep, is_directory};
use crate::cstdlib::{c_str, strtol_i, strtoumax};
use crate::path::daemon_path_is_unaliased;
use crate::pkt_line::{LARGE_PACKET_MAX, packet_read, packet_write_fmt};
use crate::repository::the_repository;
use crate::run_command::{ChildProcess, finish_command, start_command};
use crate::setup::{ENTER_REPO_STRICT, daemonize, enter_repo};
use crate::stdio::{self, Stream};
use crate::strbuf;
use crate::usage::{b, errno, set_die_routine, set_errno, strerror};
use crate::wrapper::*;
use libc::{c_char, c_int, sockaddr, sockaddr_in, sockaddr_in6, sockaddr_storage, socklen_t};
use std::ffi::{CStr, CString};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

const LOG_DESTINATION_UNSET: i32 = -1;
const LOG_DESTINATION_NONE: i32 = 0;
const LOG_DESTINATION_STDERR: i32 = 1;
const LOG_DESTINATION_SYSLOG: i32 = 2;

const DEFAULT_GIT_PORT: i32 = 9418;
/// The size of the longest IPv6 address in text form.
const INET6_ADDRSTRLEN: usize = 46;

static LOG_DESTINATION: AtomicI32 = AtomicI32::new(LOG_DESTINATION_UNSET);
static VERBOSE: AtomicBool = AtomicBool::new(false);

const DAEMON_USAGE: &str = "\
git daemon [--verbose] [--syslog] [--export-all]
           [--timeout=<n>] [--init-timeout=<n>] [--max-connections=<n>]
           [--strict-paths] [--base-path=<path>] [--base-path-relaxed]
           [--user-path | --user-path=<path>]
           [--interpolated-path=<path>]
           [--reuseaddr] [--pid-file=<file>]
           [--(enable|disable|allow-override|forbid-override)=<service>]
           [--access-hook=<path>]
           [--inetd | [--listen=<host_or_ipaddr>] [--port=<n>]
                      [--detach] [--user=<user> [--group=<group>]]
           [--log-destination=(stderr|syslog|none)]
           [<directory>...]";

unsafe extern "C" {
    fn inet_ntop(af: c_int, src: *const libc::c_void, dst: *mut c_char, size: socklen_t) -> *const c_char;
}

#[derive(Clone, Copy)]
struct DaemonService {
    name: &'static str,
    config_name: &'static str,
    enabled: bool,
    overridable: bool,
}

/// The settings from the command line.
struct Daemon {
    reuseaddr: bool,
    informative_errors: bool,
    /// List of acceptable pathname prefixes
    ok_paths: Vec<Vec<u8>>,
    strict_paths: bool,
    /// If this is set, git-daemon-export-ok is not required
    export_all_trees: bool,
    /// Take all paths relative to this one if set
    base_path: Option<Vec<u8>>,
    interpolated_path: Option<Vec<u8>>,
    base_path_relaxed: bool,
    /// If defined, ~user notation is allowed and the string is inserted after
    /// ~user/. E.g. a request to git://host/~alice/frotz would go to
    /// /home/alice/pub_git/frotz with --user-path=pub_git.
    user_path: Option<Vec<u8>>,
    timeout: u32,
    init_timeout: u32,
    access_hook: Option<Vec<u8>>,
    /// 0 means unlimited.
    max_connections: usize,
    services: [DaemonService; 3],
}

#[derive(Default)]
struct HostInfo {
    hostname: Vec<u8>,
    canon_hostname: Vec<u8>,
    ip_address: Vec<u8>,
    tcp_port: Vec<u8>,
    hostname_lookup_done: bool,
    saw_extended_args: bool,
}

impl HostInfo {
    fn get_canon_hostname(&mut self) -> &[u8] {
        self.lookup_hostname();
        &self.canon_hostname
    }

    fn get_ip_address(&mut self) -> &[u8] {
        self.lookup_hostname();
        &self.ip_address
    }

    /// Locates the canonical hostname and its IP address.
    fn lookup_hostname(&mut self) {
        if self.hostname_lookup_done || self.hostname.is_empty() {
            return;
        }
        if let Ok(ai) = AddrInfo::get(Some(&self.hostname), None, libc::AI_CANONNAME, 0, 0)
            && let Some(first) = ai.iter().next()
        {
            if first.ai_family != libc::AF_INET && first.ai_family != libc::AF_INET6 {
                die!("unexpected address family: {}", first.ai_family);
            }
            // SAFETY: getaddrinfo() returned an address of that family.
            self.ip_address = unsafe { ip2str(first.ai_family, first.ai_addr) }.into_bytes();
            if first.ai_canonname.is_null() {
                self.canon_hostname.extend_from_slice(&self.ip_address);
            } else {
                // SAFETY: a string that lives as long as the list.
                let name = unsafe { CStr::from_ptr(first.ai_canonname) };
                sanitize_client(&mut self.canon_hostname, name.to_bytes());
            }
        }
        self.hostname_lookup_done = true;
    }

    /// Reads the host as supplied by the client connection. Returns what
    /// follows the NUL that ends the host argument, or everything if there is
    /// none.
    fn parse_host_arg<'a>(&mut self, mut extra_args: &'a [u8]) -> &'a [u8] {
        let given = |args: &[u8]| args.first().is_some_and(|&c| c != 0);
        if given(extra_args) {
            self.saw_extended_args = true;
            if extra_args.len() >= 5 && extra_args[..5].eq_ignore_ascii_case(b"host=") {
                let val = c_str(&extra_args[5..]);
                loginfo(format_args!("Extended attribute \"host\": {}", b(val)));
                if !val.is_empty() {
                    // Split <host>:<port> at colon.
                    let (host, port) = parse_host_and_port(val);
                    if let Some(port) = port {
                        sanitize_client(&mut self.tcp_port, port);
                    }
                    // Lower case makes life easier on the admin.
                    sanitize_client(&mut self.hostname, host);
                    self.hostname.make_ascii_lowercase();
                    self.hostname_lookup_done = false;
                }
                // On to the next one
                extra_args = extra_args.get(5 + val.len() + 1..).unwrap_or_default();
            }
            if given(extra_args) {
                die!("Invalid request");
            }
        }
        extra_args
    }

    fn parse_extra_args(&mut self, env: &mut Vec<Vec<u8>>, extra_args: &[u8]) {
        // First look for the host argument
        let mut extra_args = self.parse_host_arg(extra_args);

        // Look for additional arguments placed after a second NUL byte. They
        // all go to the 'GIT_PROTOCOL' envvar of the service that will be run.
        let mut git_protocol = Vec::new();
        while !extra_args.is_empty() {
            let arg = c_str(extra_args);
            if !arg.is_empty() {
                if !git_protocol.is_empty() {
                    git_protocol.push(b':');
                }
                git_protocol.extend_from_slice(arg);
            }
            extra_args = extra_args.get(arg.len() + 1..).unwrap_or_default();
        }
        if !git_protocol.is_empty() {
            loginfo(format_args!("Extended attribute \"protocol\": {}", b(&git_protocol)));
            env.push([b"GIT_PROTOCOL=", &git_protocol[..]].concat());
        }
    }
}

/// The result of `getaddrinfo()`.
struct AddrInfo(*mut libc::addrinfo);

impl AddrInfo {
    /// The error is a message.
    fn get(
        host: Option<&[u8]>,
        port: Option<i32>,
        flags: i32,
        socktype: i32,
        protocol: i32,
    ) -> Result<AddrInfo, String> {
        let host = host.map(cstr);
        let port = port.map(|port| cstr(port.to_string().as_bytes()));
        let ptr = |s: &Option<CString>| s.as_ref().map_or(std::ptr::null(), |s| s.as_ptr());
        let mut ai = std::ptr::null_mut();
        // SAFETY: zero is valid for the hints; the strings are NUL-terminated
        // or null, and all pointers are valid during the call.
        unsafe {
            let mut hints: libc::addrinfo = std::mem::zeroed();
            hints.ai_family = libc::AF_UNSPEC;
            hints.ai_flags = flags;
            hints.ai_socktype = socktype;
            hints.ai_protocol = protocol;
            match libc::getaddrinfo(ptr(&host), ptr(&port), &hints, &mut ai) {
                0 => Ok(AddrInfo(ai)),
                gai => Err(CStr::from_ptr(libc::gai_strerror(gai)).to_string_lossy().into_owned()),
            }
        }
    }

    fn iter(&self) -> impl Iterator<Item = &libc::addrinfo> {
        // SAFETY: the pointers are null or valid until the list is freed,
        // which cannot be while it is borrowed.
        std::iter::successors(unsafe { self.0.as_ref() }, |ai| unsafe { ai.ai_next.as_ref() })
    }
}

impl Drop for AddrInfo {
    fn drop(&mut self) {
        // SAFETY: the list came from getaddrinfo() and is freed once.
        unsafe { libc::freeaddrinfo(self.0) };
    }
}

fn logreport(priority: c_int, msg: &[u8]) {
    match LOG_DESTINATION.load(Ordering::Relaxed) {
        LOG_DESTINATION_SYSLOG => {
            let msg = cstr(&msg[..msg.len().min(1023)]);
            // SAFETY: the format takes one string.
            unsafe { libc::syslog(priority, c"%s".as_ptr(), msg.as_ptr()) };
        }
        // Since each message is written at once, the logging of different
        // processes will not overlap.
        LOG_DESTINATION_STDERR => eprintf!("[{}] {}\n", std::process::id(), b(msg)),
        LOG_DESTINATION_NONE => {}
        _ => BUG!("log destination not initialized correctly"),
    }
}

fn logerror(err: fmt::Arguments<'_>) {
    let e = errno();
    logreport(libc::LOG_ERR, &xstrfmt!("{err}"));
    set_errno(e);
}

fn loginfo(err: fmt::Arguments<'_>) {
    if VERBOSE.load(Ordering::Relaxed) {
        logreport(libc::LOG_INFO, &xstrfmt!("{err}"));
    }
}

fn daemon_die(err: &[u8]) -> ! {
    logreport(libc::LOG_ERR, err);
    stdio::exit(1)
}

/// A path that is limited like the buffers of the original.
fn limited(what: &str, path: Vec<u8>) -> Option<Vec<u8>> {
    if path.len() >= libc::PATH_MAX as usize {
        logerror(format_args!("{what} too large: {}", b(&path[..libc::PATH_MAX as usize - 1])));
        return None;
    }
    Some(path)
}

fn parse_host_and_port(hostport: &[u8]) -> (&[u8], Option<&[u8]>) {
    if let Some(rest) = hostport.strip_prefix(b"[") {
        let Some(end) = rest.iter().position(|&c| c == b']') else { die!("Invalid request ('[' without ']')") };
        let port = match &rest[end + 1..] {
            [] => None,
            [b':', port @ ..] => Some(port),
            _ => die!("Garbage after end of host part"),
        };
        return (&rest[..end], port);
    }
    match hostport.iter().rposition(|&c| c == b':') {
        Some(colon) => (&hostport[..colon], Some(&hostport[colon + 1..])),
        None => (hostport, None),
    }
}

/// Sanitizes a string from the client so that it's OK to be inserted into a
/// filesystem path. Specifically, we disallow directory separators, runs of
/// "..", and trailing and leading dots, which means that the client cannot
/// escape our base path via ".." traversal.
fn sanitize_client(out: &mut Vec<u8>, in_: &[u8]) {
    for &c in in_ {
        if is_dir_sep(c) || (c == b'.' && matches!(out.last(), None | Some(b'.'))) {
            continue;
        }
        out.push(c);
    }
    while out.last() == Some(&b'.') {
        out.pop();
    }
}

fn copy_to_log(fd: i32) {
    let mut fp = Stream::from_fd(fd);
    let mut line = Vec::new();
    while fp.read_until(b'\n', &mut line) {
        logerror(format_args!("{}", b(c_str(line.strip_suffix(b"\n").unwrap_or(&line)))));
        line.clear();
    }
}

fn run_service_command(cld: &mut ChildProcess) -> i32 {
    cld.arg(".");
    cld.git_cmd = true;
    cld.err = -1;
    if start_command(cld) != 0 {
        return -1;
    }
    close(0);
    close(1);
    copy_to_log(cld.err);
    finish_command(cld)
}

impl Daemon {
    fn path_ok(&self, directory: &[u8], hi: &mut HostInfo) -> Option<Vec<u8>> {
        let mut dir = directory.to_vec();
        if !daemon_path_is_unaliased(&dir) {
            logerror(format_args!("'{}': aliased", b(&dir)));
            return None;
        }
        if dir[0] == b'~' {
            let Some(user_path) = &self.user_path else {
                logerror(format_args!("'{}': User-path not allowed", b(&dir)));
                return None;
            };
            if !user_path.is_empty() {
                // Got either "~alice" or "~alice/foo"; rewrite them to
                // "~alice/%s" or "~alice/%s/foo".
                let namlen = dir.iter().position(|&c| c == b'/').unwrap_or(dir.len());
                let (name, slash) = dir.split_at(namlen);
                loginfo(format_args!(
                    "userpath <{}>, request <{}>, namlen {namlen}, restlen {}, slash <{}>",
                    b(user_path),
                    b(&dir),
                    slash.len(),
                    b(slash)
                ));
                dir = limited("user-path", [name, b"/", user_path, slash].concat())?;
            }
        } else if let Some(interpolated_path) = &self.interpolated_path
            && hi.saw_extended_args
        {
            if dir[0] != b'/' {
                // Allow only absolute
                let why = "Non-absolute path denied (interpolated-path active)";
                logerror(format_args!("'{}': {why}", b(&dir)));
                return None;
            }
            let mut expanded_path = Vec::new();
            let mut format = &interpolated_path[..];
            while strbuf::expand_step(&mut expanded_path, &mut format) {
                let mut skip = |prefix: &[u8]| {
                    let rest = format.strip_prefix(prefix);
                    format = rest.unwrap_or(format);
                    rest.is_some()
                };
                expanded_path.extend_from_slice(if skip(b"%") {
                    b"%"
                } else if skip(b"H") {
                    &hi.hostname
                } else if skip(b"CH") {
                    hi.get_canon_hostname()
                } else if skip(b"IP") {
                    hi.get_ip_address()
                } else if skip(b"P") {
                    &hi.tcp_port
                } else if skip(b"D") {
                    directory
                } else {
                    b"%"
                });
            }
            dir = limited("interpolated path", expanded_path)?;
            loginfo(format_args!("Interpolated dir '{}'", b(&dir)));
        } else if let Some(base_path) = &self.base_path {
            if dir[0] != b'/' {
                // Allow only absolute
                logerror(format_args!("'{}': Non-absolute path denied (base-path active)", b(&dir)));
                return None;
            }
            dir = limited("base-path", [&base_path[..], &dir].concat())?;
        }

        let enter_repo_flags = if self.strict_paths { ENTER_REPO_STRICT } else { 0 };
        let mut path = enter_repo(the_repository(), &dir, enter_repo_flags);
        if path.is_none() && self.base_path.is_some() && self.base_path_relaxed {
            // if we fail and base_path_relaxed is enabled, try without
            // prefixing the base path
            dir = directory.to_vec();
            path = enter_repo(the_repository(), &dir, enter_repo_flags);
        }
        let Some(path) = path else {
            logerror(format_args!("'{}' does not appear to be a git repository", b(&dir)));
            return None;
        };

        // The validation is done on the paths after enter_repo appends
        // optional {.git,.git/.git} and friends, but it does not use getcwd().
        // So if your /pub is a symlink to /mnt/pub, you can include /pub and
        // do not have to say /mnt/pub. Do not say /pub/.
        let ok = if self.ok_paths.is_empty() {
            // be backwards compatible
            !self.strict_paths
        } else {
            self.ok_paths.iter().any(|pp| {
                path.strip_prefix(&pp[..])
                    .is_some_and(|rest| rest.is_empty() || (!self.strict_paths && rest[0] == b'/'))
            })
        };
        if !ok {
            logerror(format_args!("'{}': not in directory list", b(&path)));
            return None;
        }
        Some(path)
    }

    fn daemon_error(&self, dir: &[u8], msg: &[u8]) -> i32 {
        let msg = if self.informative_errors { msg } else { b"access denied or repository not exported" };
        packet_write_fmt(1, format_args!("ERR {}: {}", b(msg), b(dir)));
        -1
    }

    fn run_access_hook(
        &self,
        access_hook: &[u8],
        service: &DaemonService,
        dir: &[u8],
        path: &[u8],
        hi: &mut HostInfo,
    ) -> i32 {
        let mut child = ChildProcess::new();
        child.args([access_hook, service.name.as_bytes(), path, &hi.hostname]);
        child.arg(hi.get_canon_hostname()).arg(hi.get_ip_address()).arg(&hi.tcp_port);
        child.use_shell = true;
        child.no_stdin = true;
        child.no_stderr = true;
        child.out = -1;
        let mut buf = Vec::new();
        if start_command(&mut child) != 0 {
            logerror(format_args!("daemon access hook '{}' failed to start", b(access_hook)));
        } else {
            let mut seen_errors = false;
            if strbuf::read(&mut buf, child.out, 0) < 0 {
                logerror(format_args!("failed to read from pipe to daemon access hook '{}'", b(access_hook)));
                buf.clear();
                seen_errors = true;
            }
            if close(child.out) < 0 {
                logerror(format_args!("failed to close pipe to daemon access hook '{}'", b(access_hook)));
                seen_errors = true;
            }
            if finish_command(&mut child) != 0 {
                seen_errors = true;
            }
            if !seen_errors {
                return 0;
            }
        }
        strbuf::ltrim(&mut buf);
        if buf.is_empty() {
            buf.extend_from_slice(b"service rejected");
        }
        let line = c_str(buf.split(|&c| c == b'\n').next().unwrap_or_default());
        self.daemon_error(dir, line)
    }

    fn run_service(&self, dir: &[u8], service: &DaemonService, hi: &mut HostInfo, env: Vec<Vec<u8>>) -> i32 {
        let mut enabled = service.enabled;
        loginfo(format_args!("Request {} for '{}'", service.name, b(dir)));
        if !enabled && !service.overridable {
            logerror(format_args!("'{}': service not enabled.", service.name));
            return self.daemon_error(dir, b"service not enabled");
        }
        let Some(path) = self.path_ok(dir, hi) else { return self.daemon_error(dir, b"no such repository") };

        // Security on the cheap.
        //
        // We want a readable HEAD, usable "objects" directory, and a
        // "git-daemon-export-ok" flag that says that the other side is ok with
        // us doing this.
        //
        // path_ok() uses enter_repo() and checks for included directories. We
        // only need to make sure the repository is exported.
        if !self.export_all_trees && access(b"git-daemon-export-ok", libc::F_OK) != 0 {
            logerror(format_args!("'{}': repository not exported.", b(&path)));
            return self.daemon_error(dir, b"repository not exported");
        }
        if service.overridable
            && let Some(value) = the_repository().config_get_bool(&format!("daemon.{}", service.config_name))
        {
            enabled = value;
        }
        if !enabled {
            logerror(format_args!("'{}': service not enabled for '{}'", service.name, b(&path)));
            return self.daemon_error(dir, b"service not enabled");
        }

        // Optionally, a hook can choose to deny access to the repository
        // depending on the phase of the moon.
        if let Some(access_hook) = &self.access_hook
            && self.run_access_hook(access_hook, service, dir, &path, hi) != 0
        {
            return -1;
        }

        // We'll ignore SIGTERM from now on, we have a good client.
        // SAFETY: no handler is involved.
        unsafe { libc::signal(libc::SIGTERM, libc::SIG_IGN) };

        let mut cld = ChildProcess::new();
        cld.arg(service.name);
        if service.name == "upload-pack" {
            cld.arg("--strict").arg(format!("--timeout={}", self.timeout));
        }
        cld.env = env;
        run_service_command(&mut cld)
    }

    fn service(&mut self, name: &[u8]) -> &mut DaemonService {
        match self.services.iter_mut().find(|s| s.name.as_bytes() == name) {
            Some(service) => service,
            None => die!("No such service {}", b(name)),
        }
    }

    fn execute(&self) -> i32 {
        if let Some(addr) = getenv("REMOTE_ADDR") {
            let port = getenv("REMOTE_PORT").unwrap_or_else(|| b"?".to_vec());
            loginfo(format_args!("Connection from {}:{}", b(&addr), b(&port)));
        }
        set_keep_alive(0);
        // SAFETY: takes no pointers.
        let alarm = |seconds| unsafe { libc::alarm(seconds) };
        alarm(if self.init_timeout != 0 { self.init_timeout } else { self.timeout });
        let mut packet = Vec::new();
        packet_read(0, &mut packet, LARGE_PACKET_MAX, 0);
        alarm(0);

        let line = c_str(&packet);
        let mut hi = HostInfo::default();
        let mut env = Vec::new();
        // parse additional args hidden behind a NUL byte
        if line.len() != packet.len() {
            hi.parse_extra_args(&mut env, &packet[line.len() + 1..]);
        }
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        for s in &self.services {
            if let Some(arg) = line.strip_prefix(b"git-")
                && let Some([b' ', arg @ ..]) = arg.strip_prefix(s.name.as_bytes())
            {
                // Note: The directory here is probably context sensitive, and
                // might depend on the actual service being performed.
                return self.run_service(arg, s, &mut hi, env);
            }
        }
        logerror(format_args!("Protocol error: '{}'", b(line)));
        -1
    }

    fn set_reuse_addr(&self, sockfd: i32) -> bool {
        !self.reuseaddr || setsockopt(sockfd, libc::SOL_SOCKET, libc::SO_REUSEADDR)
    }

    fn setup_named_sock(&self, listen_addr: Option<&[u8]>, listen_port: i32, socklist: &mut Vec<i32>) -> usize {
        let flags = libc::AI_PASSIVE;
        let ai0 = match AddrInfo::get(listen_addr, Some(listen_port), flags, libc::SOCK_STREAM, libc::IPPROTO_TCP) {
            Ok(ai0) => ai0,
            Err(err) => {
                let listen_addr = b(listen_addr.unwrap_or(b"(null)"));
                logerror(format_args!("getaddrinfo() for {listen_addr} failed: {err}"));
                return 0;
            }
        };
        let mut socknum = 0;
        for ai in ai0.iter() {
            // SAFETY: takes no pointers.
            let sockfd = unsafe { libc::socket(ai.ai_family, ai.ai_socktype, ai.ai_protocol) };
            if sockfd < 0 {
                continue;
            }
            if ai.ai_family == libc::AF_INET6 {
                // Note: error is not fatal
                setsockopt(sockfd, libc::IPPROTO_IPV6, libc::IPV6_V6ONLY);
            }
            if !self.set_reuse_addr(sockfd) {
                logerror(format_args!("Could not set SO_REUSEADDR: {}", strerror(errno())));
                close(sockfd);
                continue;
            }
            set_keep_alive(sockfd);
            // Errors below are not fatal
            // SAFETY: the address comes from getaddrinfo() with its length.
            if unsafe { libc::bind(sockfd, ai.ai_addr, ai.ai_addrlen) } < 0 {
                let err = strerror(errno());
                // SAFETY: as above.
                let ip = unsafe { ip2str(ai.ai_family, ai.ai_addr) };
                logerror(format_args!("Could not bind to {ip}: {err}"));
                close(sockfd);
                continue;
            }
            // SAFETY: takes no pointers.
            if unsafe { libc::listen(sockfd, 5) } < 0 {
                let err = strerror(errno());
                // SAFETY: as above.
                let ip = unsafe { ip2str(ai.ai_family, ai.ai_addr) };
                logerror(format_args!("Could not listen to {ip}: {err}"));
                close(sockfd);
                continue;
            }
            crate::run_command::set_cloexec(sockfd);
            socklist.push(sockfd);
            socknum += 1;
        }
        socknum
    }

    fn socksetup(&self, listen_addr: &[Vec<u8>], listen_port: i32) -> Vec<i32> {
        let mut socklist = Vec::new();
        if listen_addr.is_empty() {
            self.setup_named_sock(None, listen_port, &mut socklist);
        }
        for addr in listen_addr {
            if self.setup_named_sock(Some(addr), listen_port, &mut socklist) == 0 {
                logerror(format_args!(
                    "unable to allocate any listen sockets for host {} on port {}",
                    b(addr),
                    listen_port as u32
                ));
            }
        }
        socklist
    }

    fn serve(
        &self,
        listen_addr: &[Vec<u8>],
        listen_port: i32,
        cred: Option<&Credentials>,
        cld_argv: Vec<Vec<u8>>,
    ) -> ! {
        let socklist = self.socksetup(listen_addr, listen_port);
        if socklist.is_empty() {
            die!("unable to allocate any listen sockets on port {}", listen_port as u32);
        }
        if let Some(cred) = cred {
            cred.drop_privileges();
        }
        loginfo(format_args!("Ready to rumble"));
        Children { max_connections: self.max_connections, cld_argv, list: Vec::new() }.service_loop(&socklist)
    }
}

/// Sets an integer option to 1.
fn setsockopt(sockfd: i32, level: c_int, name: c_int) -> bool {
    let on: c_int = 1;
    // SAFETY: the value is an int of the given size.
    unsafe { libc::setsockopt(sockfd, level, name, (&raw const on).cast(), size_of::<c_int>() as socklen_t) == 0 }
}

fn set_keep_alive(sockfd: i32) {
    if !setsockopt(sockfd, libc::SOL_SOCKET, libc::SO_KEEPALIVE) && errno() != libc::ENOTSOCK {
        logerror(format_args!("unable to set SO_KEEPALIVE on socket: {}", strerror(errno())));
    }
}

/// The address in text form.
///
/// # Safety
/// `sin` must point to a socket address of the given family.
unsafe fn ip2str(family: c_int, sin: *const sockaddr) -> String {
    let mut ip = [0 as c_char; INET6_ADDRSTRLEN];
    // SAFETY: guaranteed by the caller; the buffer is large enough for both
    // kinds, and it is NUL-terminated even if nothing is written.
    unsafe {
        let addr: *const libc::c_void = match family {
            libc::AF_INET6 => (&raw const (*sin.cast::<sockaddr_in6>()).sin6_addr).cast(),
            libc::AF_INET => (&raw const (*sin.cast::<sockaddr_in>()).sin_addr).cast(),
            _ => return "<unknown>".to_string(),
        };
        inet_ntop(family, addr, ip.as_mut_ptr(), ip.len() as socklen_t);
        CStr::from_ptr(ip.as_ptr()).to_string_lossy().into_owned()
    }
}

/// The address of a client: its text form, which identifies it, and the port.
#[derive(Clone)]
struct Peer {
    family: c_int,
    ip: String,
    port: u16,
}

impl Peer {
    fn new(addr: &sockaddr_storage) -> Peer {
        let family = c_int::from(addr.ss_family);
        let ptr: *const sockaddr = (&raw const *addr).cast();
        // SAFETY: the storage is large and aligned enough for every address,
        // and the kernel wrote one of that family.
        let (ip, port) = unsafe {
            let port = match family {
                libc::AF_INET => (*ptr.cast::<sockaddr_in>()).sin_port,
                libc::AF_INET6 => (*ptr.cast::<sockaddr_in6>()).sin6_port,
                _ => 0,
            };
            (ip2str(family, ptr), port)
        };
        Peer { family, ip, port: u16::from_be(port) }
    }

    /// `!addrcmp()`
    fn same_address(&self, other: &Peer) -> bool {
        self.family == other.family && self.ip == other.ip
    }
}

struct Child {
    cld: ChildProcess,
    address: Peer,
}

/// The connections that are being served, with those from the same address
/// next to each other, the newest first.
struct Children {
    max_connections: usize,
    cld_argv: Vec<Vec<u8>>,
    list: Vec<Child>,
}

impl Children {
    fn add_child(&mut self, cld: ChildProcess, address: Peer) {
        let pos = self.list.iter().position(|c| c.address.same_address(&address)).unwrap_or(self.list.len());
        self.list.insert(pos, Child { cld, address });
    }

    /// This gets called if the number of connections grows past
    /// `max_connections`.
    ///
    /// We kill the newest connection from a duplicate IP.
    fn kill_some_child(&self) {
        if let Some(pair) = self.list.windows(2).find(|pair| pair[0].address.same_address(&pair[1].address)) {
            // SAFETY: takes no pointers.
            unsafe { libc::kill(pair[0].cld.pid, libc::SIGTERM) };
        }
    }

    fn check_dead_children(&mut self) {
        self.list.retain(|child| {
            let mut status = 0;
            // SAFETY: the status is writable.
            let pid = unsafe { libc::waitpid(child.cld.pid, &mut status, libc::WNOHANG) };
            if pid > 1 {
                let dead = if status != 0 { " (with error)" } else { "" };
                loginfo(format_args!("[{pid}] Disconnected{dead}"));
            }
            pid <= 1
        });
    }

    fn handle(&mut self, incoming: i32, address: Peer) {
        if self.max_connections != 0 && self.list.len() >= self.max_connections {
            self.kill_some_child();
            // give it some time to die
            // SAFETY: takes no pointers.
            unsafe { libc::sleep(1) };
            self.check_dead_children();
            if self.list.len() >= self.max_connections {
                close(incoming);
                logerror(format_args!("Too many children, dropping connection"));
                return;
            }
        }

        let mut cld = ChildProcess::new();
        match address.family {
            libc::AF_INET => _ = cld.env(format!("REMOTE_ADDR={}", address.ip)),
            libc::AF_INET6 => _ = cld.env(format!("REMOTE_ADDR=[{}]", address.ip)),
            _ => {}
        }
        if matches!(address.family, libc::AF_INET | libc::AF_INET6) {
            cld.env(format!("REMOTE_PORT={}", address.port));
        }
        cld.args(&self.cld_argv);
        cld.in_ = incoming;
        // SAFETY: takes no pointers.
        cld.out = unsafe { libc::dup(incoming) };
        if start_command(&mut cld) != 0 {
            logerror(format_args!("unable to fork"));
        } else {
            self.add_child(cld, address);
        }
    }

    fn service_loop(&mut self, socklist: &[i32]) -> ! {
        let mut pfd: Vec<_> =
            socklist.iter().map(|&fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }).collect();

        /// Otherwise empty handler because systemcalls should get interrupted
        /// upon signal receipt.
        extern "C" fn child_handler(_signo: c_int) {}
        // SAFETY: zero is valid for the structure; the handler does nothing.
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            libc::sigemptyset(&mut sa.sa_mask);
            sa.sa_flags = libc::SA_NOCLDSTOP;
            sa.sa_sigaction = child_handler as extern "C" fn(c_int) as libc::sighandler_t;
            libc::sigaction(libc::SIGCHLD, &sa, std::ptr::null_mut());
        }

        loop {
            self.check_dead_children();
            // SAFETY: the array has the given length.
            if unsafe { libc::poll(pfd.as_mut_ptr(), pfd.len() as libc::nfds_t, -1) } < 0 {
                if errno() != libc::EINTR {
                    logerror(format_args!("Poll failed, resuming: {}", strerror(errno())));
                    // SAFETY: takes no pointers.
                    unsafe { libc::sleep(1) };
                }
                continue;
            }
            for p in &pfd {
                if p.revents & libc::POLLIN != 0
                    && let Some((incoming, address)) = accept(p.fd)
                {
                    self.handle(incoming, address);
                }
            }
        }
    }
}

fn accept(fd: i32) -> Option<(i32, Peer)> {
    let mut retry = 3;
    loop {
        // SAFETY: zero is valid for the structure, whose size is passed.
        let (incoming, ss) = unsafe {
            let mut ss: sockaddr_storage = std::mem::zeroed();
            let mut sslen = size_of::<sockaddr_storage>() as socklen_t;
            (libc::accept(fd, (&raw mut ss).cast(), &mut sslen), ss)
        };
        if incoming >= 0 {
            return Some((incoming, Peer::new(&ss)));
        }
        match errno() {
            libc::EINTR => {
                retry -= 1;
                if retry == 0 {
                    return None;
                }
            }
            libc::EAGAIN | libc::ECONNABORTED => return None,
            _ => die_errno!("accept returned"),
        }
    }
}

struct Credentials {
    name: CString,
    uid: libc::uid_t,
    gid: libc::gid_t,
}

impl Credentials {
    fn drop_privileges(&self) {
        // SAFETY: the name is NUL-terminated.
        let failed = unsafe {
            libc::initgroups(self.name.as_ptr(), self.gid as _) != 0
                || libc::setgid(self.gid) != 0
                || libc::setuid(self.uid) != 0
        };
        if failed {
            die!("cannot drop privileges");
        }
    }
}

fn prepare_credentials(user_name: &[u8], group_name: Option<&[u8]>) -> Credentials {
    // SAFETY: the names are NUL-terminated, and the static results are copied
    // before the next call.
    unsafe {
        let Some(pass) = libc::getpwnam(cstr(user_name).as_ptr()).as_ref() else {
            die!("user not found - {}", b(user_name));
        };
        let mut cred =
            Credentials { name: CStr::from_ptr(pass.pw_name).to_owned(), uid: pass.pw_uid, gid: pass.pw_gid };
        if let Some(group_name) = group_name {
            let Some(group) = libc::getgrnam(cstr(group_name).as_ptr()).as_ref() else {
                die!("group not found - {}", b(group_name));
            };
            cred.gid = group.gr_gid;
        }
        cred
    }
}

/// `strtoul_ui()`; negative values are refused.
fn strtoul_ui(s: &[u8]) -> Option<u32> {
    let (value, used) = strtoumax(s);
    if s.contains(&b'-') || used == 0 || used != s.len() { None } else { u32::try_from(value).ok() }
}

/// `strtoul(v, &end, 0)` of the whole string.
fn parse_port(v: &[u8]) -> Option<i32> {
    let v = cstr(v);
    let mut end = std::ptr::null_mut();
    // SAFETY: the string is NUL-terminated, and the end is within it.
    let (n, rest) = unsafe {
        let n = libc::strtoul(v.as_ptr(), &mut end, 0);
        (n, *end)
    };
    (!v.is_empty() && rest == 0).then_some(n as i32)
}

pub fn cmd_main(argv: Vec<Vec<u8>>) -> i32 {
    let service = |name, config_name, enabled| DaemonService { name, config_name, enabled, overridable: true };
    let mut d = Daemon {
        reuseaddr: false,
        informative_errors: false,
        ok_paths: Vec::new(),
        strict_paths: false,
        export_all_trees: false,
        base_path: None,
        interpolated_path: None,
        base_path_relaxed: false,
        user_path: None,
        timeout: 0,
        init_timeout: 0,
        access_hook: None,
        max_connections: 32,
        services: [
            service("upload-archive", "uploadarch", false),
            service("upload-pack", "uploadpack", true),
            service("receive-pack", "receivepack", false),
        ],
    };
    let mut listen_port = 0;
    let mut listen_addr: Vec<Vec<u8>> = Vec::new();
    let (mut serve_mode, mut inetd_mode, mut detach) = (false, false, false);
    let (mut pid_file, mut user_name, mut group_name) = (None, None, None);
    let mut log_destination = LOG_DESTINATION_UNSET;

    for (i, arg) in argv.iter().enumerate().skip(1) {
        // The name with the equals sign, and the value.
        let eq = arg.iter().position(|&c| c == b'=').map_or(arg.len(), |eq| eq + 1);
        let (name, v) = arg.split_at(eq);
        match name {
            b"--listen=" => listen_addr.push(v.to_ascii_lowercase()),
            b"--port=" if parse_port(v).is_some() => listen_port = parse_port(v).unwrap_or_default(),
            b"--serve" => serve_mode = true,
            b"--inetd" => inetd_mode = true,
            b"--verbose" => VERBOSE.store(true, Ordering::Relaxed),
            b"--syslog" => log_destination = LOG_DESTINATION_SYSLOG,
            b"--log-destination=" => {
                log_destination = match v {
                    b"syslog" => LOG_DESTINATION_SYSLOG,
                    b"stderr" => LOG_DESTINATION_STDERR,
                    b"none" => LOG_DESTINATION_NONE,
                    _ => die!("unknown log destination '{}'", b(v)),
                }
            }
            b"--export-all" => d.export_all_trees = true,
            b"--access-hook=" => d.access_hook = Some(v.to_vec()),
            b"--timeout=" => {
                d.timeout = strtoul_ui(v)
                    .unwrap_or_else(|| die!("invalid timeout '{}', expecting a non-negative integer", b(v)));
            }
            b"--init-timeout=" => {
                d.init_timeout = strtoul_ui(v)
                    .unwrap_or_else(|| die!("invalid init-timeout '{}', expecting a non-negative integer", b(v)));
            }
            b"--max-connections=" => {
                let Some(value) = strtol_i(v) else {
                    die!("invalid max-connections '{}', expecting an integer", b(v));
                };
                // A negative value indicates unlimited children.
                d.max_connections = value.max(0) as usize;
            }
            b"--strict-paths" => d.strict_paths = true,
            b"--base-path=" => d.base_path = Some(v.to_vec()),
            b"--base-path-relaxed" => d.base_path_relaxed = true,
            b"--interpolated-path=" => d.interpolated_path = Some(v.to_vec()),
            b"--reuseaddr" => d.reuseaddr = true,
            b"--user-path" => d.user_path = Some(Vec::new()),
            b"--user-path=" => d.user_path = Some(v.to_vec()),
            b"--pid-file=" => pid_file = Some(v),
            b"--detach" => detach = true,
            b"--user=" => user_name = Some(v),
            b"--group=" => group_name = Some(v),
            b"--enable=" => d.service(v).enabled = true,
            b"--disable=" => d.service(v).enabled = false,
            b"--allow-override=" => d.service(v).overridable = true,
            b"--forbid-override=" => d.service(v).overridable = false,
            b"--informative-errors" => d.informative_errors = true,
            b"--no-informative-errors" => d.informative_errors = false,
            b"--" => {
                d.ok_paths = argv[i + 1..].to_vec();
                break;
            }
            _ if arg.first() != Some(&b'-') => {
                d.ok_paths = argv[i..].to_vec();
                break;
            }
            _ => usagef!("{DAEMON_USAGE}"),
        }
    }

    if log_destination == LOG_DESTINATION_UNSET {
        log_destination = if inetd_mode || detach { LOG_DESTINATION_SYSLOG } else { LOG_DESTINATION_STDERR };
    }
    LOG_DESTINATION.store(log_destination, Ordering::Relaxed);
    if log_destination == LOG_DESTINATION_SYSLOG {
        // SAFETY: the identification is static, as openlog() keeps it.
        unsafe { libc::openlog(c"git-daemon".as_ptr(), libc::LOG_PID, libc::LOG_DAEMON) };
        set_die_routine(Some(daemon_die));
    }

    if inetd_mode && (detach || group_name.is_some() || user_name.is_some()) {
        die!("--detach, --user and --group are incompatible with --inetd");
    }
    if inetd_mode && (listen_port != 0 || !listen_addr.is_empty()) {
        die!("--listen= and --port= are incompatible with --inetd");
    } else if listen_port == 0 {
        listen_port = DEFAULT_GIT_PORT;
    }
    if group_name.is_some() && user_name.is_none() {
        die!("--group supplied without --user");
    }
    let cred = user_name.map(|user_name| prepare_credentials(user_name, group_name));
    if d.strict_paths && d.ok_paths.is_empty() {
        die!("option --strict-paths requires '<directory>' arguments");
    }
    if let Some(base_path) = &d.base_path
        && !is_directory(base_path)
    {
        die!("base-path '{}' does not exist or is not a directory", b(base_path));
    }

    if log_destination != LOG_DESTINATION_STDERR {
        let fd = open(b"/dev/null", libc::O_WRONLY, 0);
        // SAFETY: takes no pointers.
        if fd < 0 || unsafe { libc::dup2(fd, 2) } < 0 {
            die_errno!("failed to redirect stderr to /dev/null");
        }
        close(fd);
    }

    if inetd_mode || serve_mode {
        return d.execute();
    }
    if detach {
        daemonize();
    }
    if let Some(pid_file) = pid_file {
        write_file_buf(pid_file, format!("{}\n", std::process::id()).as_bytes());
    }
    // prepare argv for serving-processes
    let mut cld_argv = argv.clone(); // git-daemon
    cld_argv.insert(1, b"--serve".to_vec());
    d.serve(&listen_addr, listen_port, cred.as_ref(), cld_argv)
}
