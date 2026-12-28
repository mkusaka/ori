//! `git imap-send`: drops patches into a folder of an IMAP server. Ported from
//! imap-send.c, which is
//! Copyright (C) 2000-2002 Michael R. Elkins <me@mutt.org>
//! Copyright (C) 2002-2004 Oswald Buddenhagen <ossi@users.sf.net>
//! Copyright (C) 2004 Theodore Y. Ts'o <tytso@mit.edu>
//! Copyright (C) 2006 Mike McCormack
//!
//! It is derived from isync/mbsync, a mailbox synchronizer.
//!
//! libcurl talks to servers, and the code of this module only to the command
//! `imap.tunnel`. With OpenSSL, which upstream does not use on macOS, this code can
//! do both (`--no-curl`), and knows TLS and SASL.

use crate::curl::*;
use crate::http::{Buffer, RequestBody, http_trace_curl_no_data, setup_curl_trace};
use crate::openssl::{self, Ssl};
use curl_sys::*;
use gitcore::config::{config_error_nonbool, git_config_bool, git_config_int, git_config_string, repo_config};
use gitcore::credential::Credential;
use gitcore::cstdlib::{c_str, strtol_i};
use gitcore::environment::git_default_config;
use gitcore::parse_options::*;
use gitcore::parse_options_cb::opt_verbosity;
use gitcore::repository::the_repository;
use gitcore::run_command::{ChildProcess, finish_command, start_command};
use gitcore::setup::setup_git_directory_gently;
use gitcore::stdio::{puts, stdout};
use gitcore::usage::{b, errno, set_c_format, strerror};
use gitcore::wrapper::{close, getenv, write_in_full, xread};
use gitcore::{addf, advise, die, eprintf, error, error_errno, printf, strbuf, warning, xstrfmt};
use std::cell::{Cell, RefCell};
use std::ffi::{c_char, c_long, c_void};

const USAGE: [&str; 2] =
    ["git imap-send [-v] [-q] [--[no-]curl] [--[no-]draft] [(--folder|-f) <folder>] < <mbox>", "git imap-send --list"];

/// `struct imap_server_conf` and the global options
struct ImapServerConf {
    tunnel: Option<Vec<u8>>,
    host: Option<Vec<u8>>,
    port: i32,
    folder: Option<Vec<u8>>,
    user: Option<Vec<u8>>,
    pass: Option<Vec<u8>>,
    use_ssl: bool,
    ssl_verify: bool,
    use_html: bool,
    auth_method: Option<Vec<u8>>,

    verbosity: i32,
    list_folders: bool,
    draft: bool,
}

impl ImapServerConf {
    fn host(&self) -> &[u8] {
        self.host.as_deref().unwrap_or_default()
    }

    fn folder(&self) -> &[u8] {
        self.folder.as_deref().unwrap_or_default()
    }

    fn info(&self, msg: &[u8]) {
        if self.verbosity >= 0 {
            let mut out = stdout();
            out.write(msg);
            out.flush();
        }
    }
}

const LITERALPLUS: u32 = 1 << 2;

/// A bit for each of the capabilities, in this order.
const CAP_LIST: [&[u8]; 9] = [
    b"LOGINDISABLED",
    b"UIDPLUS",
    b"LITERAL+",
    b"NAMESPACE",
    b"STARTTLS",
    b"AUTH=PLAIN",
    b"AUTH=CRAM-MD5",
    b"AUTH=OAUTHBEARER",
    b"AUTH=XOAUTH2",
];
const NOLOGIN: u32 = 1 << 0;
const STARTTLS: u32 = 1 << 4;
const AUTH_PLAIN: u32 = 1 << 5;

/// The mechanisms for `AUTHENTICATE`, in the order of their capabilities.
#[derive(Clone, Copy)]
enum AuthMethod {
    Plain,
    CramMd5,
    OauthBearer,
    Xoauth2,
}

const AUTH_METHODS: [(&str, AuthMethod); 4] = [
    ("PLAIN", AuthMethod::Plain),
    ("CRAM-MD5", AuthMethod::CramMd5),
    ("OAUTHBEARER", AuthMethod::OauthBearer),
    ("XOAUTH2", AuthMethod::Xoauth2),
];

impl AuthMethod {
    /// The answer to a request of the server
    fn response(self, prompt: &[u8], user: &[u8], pass: &[u8]) -> Vec<u8> {
        match self {
            // RFC4616: "\0user\0pass"
            AuthMethod::Plain => openssl::base64(&[b"\0", user, b"\0", pass].concat()),
            AuthMethod::CramMd5 => openssl::cram(prompt, user, pass),
            // RFC5801 and RFC7628: the gs2 header, then pairs of keys and values
            AuthMethod::OauthBearer => {
                openssl::base64(&[b"n,a=", user, b",\x01auth=Bearer ", pass, b"\x01\x01"].concat())
            }
            // https://developers.google.com/workspace/gmail/imap/xoauth2-protocol#initial_client_response
            AuthMethod::Xoauth2 => openssl::base64(&[b"user=", user, b"\x01auth=Bearer ", pass, b"\x01\x01"].concat()),
        }
    }
}

const RESP_OK: i32 = 0;
const RESP_NO: i32 = 1;
const RESP_BAD: i32 = 2;

fn perror(func: &str) {
    eprintf!("{}: {}\n", func, strerror(errno()));
}

fn skip_space(s: &[u8]) -> &[u8] {
    &s[s.iter().take_while(|c| matches!(c, b' ' | b'\t'..=b'\r')).count()..]
}

fn next_arg<'a>(s: &mut Option<&'a [u8]>) -> Option<&'a [u8]> {
    let rest = skip_space(s.take()?);
    let (ret, rest) = match rest.first()? {
        b'"' => {
            let rest = &rest[1..];
            rest.split_at(rest.iter().position(|&c| c == b'"').unwrap_or(rest.len()))
        }
        _ => rest.split_at(rest.iter().position(|c| matches!(c, b' ' | b'\t'..=b'\r')).unwrap_or(rest.len())),
    };
    // Without the character that ends the argument.
    *s = rest.get(1..).filter(|rest| !rest.is_empty());
    Some(ret)
}

/// Returns what follows the list.
fn skip_imap_list_l(mut s: &[u8], level: u32) -> Option<&[u8]> {
    loop {
        s = skip_space(s);
        match s.first() {
            Some(b')') if level > 0 => return Some(&s[1..]),
            // sublist
            Some(b'(') => s = skip_imap_list_l(&s[1..], level + 1)?,
            // quoted string
            Some(b'"') => s = &s[1 + s[1..].iter().position(|&c| c == b'"')? + 1..],
            // atom
            _ => {
                let end = |&c: &u8| matches!(c, b' ' | b'\t'..=b'\r') || (level > 0 && c == b')');
                s = &s[s.iter().position(end).unwrap_or(s.len())..];
            }
        }
        if level == 0 {
            return Some(s);
        }
        if s.is_empty() {
            return None;
        }
    }
}

fn skip_list(s: &mut Option<&[u8]>) {
    if let Some(rest) = s.and_then(|s| skip_imap_list_l(s, 0)) {
        *s = Some(rest);
    }
}

struct ImapCmd {
    cmd: Vec<u8>,
    tag: i32,
    /// A literal that the server has not asked for yet.
    data: Option<Vec<u8>>,
    /// Answers requests to continue the command.
    cont: Option<AuthMethod>,
}

/// `struct imap_store`, `struct imap` and the parts of it
struct Imap<'a> {
    cfg: &'a ImapServerConf,
    /// currently open mailbox
    name: Vec<u8>,
    tunnel: Option<ChildProcess>,
    user: Vec<u8>,
    pass: Vec<u8>,

    // CAPABILITY results
    caps: u32,
    rcaps: u32,

    // command queue
    nexttag: i32,
    literal_pending: bool,
    in_progress: Vec<ImapCmd>,

    /// To read from and to write to; -1 after an error.
    fd: [i32; 2],
    ssl: Option<Ssl>,
    bytes: usize,
    offset: usize,
    buf: [u8; 1024],
}

impl Imap<'_> {
    fn socket_failed(&mut self, func: &str, ret: isize) {
        match &self.ssl {
            Some(ssl) => ssl.perror(ret),
            None if ret < 0 => perror(func),
            None => eprintf!("{}: unexpected EOF\n", func),
        }
        self.fd.iter().for_each(|&fd| _ = close(fd));
        self.fd = [-1; 2];
    }

    fn socket_write(&mut self, buf: &[u8]) -> bool {
        let n = match &mut self.ssl {
            Some(ssl) => ssl.write(buf),
            None if write_in_full(self.fd[1], buf) => return true,
            None => -1,
        };
        let written = n == buf.len() as isize;
        if !written {
            self.socket_failed("write", n);
        }
        written
    }

    fn socket_read(&mut self) -> isize {
        let buf = &mut self.buf[self.bytes..];
        match &mut self.ssl {
            Some(ssl) => ssl.read(buf),
            None => xread(self.fd[0], buf),
        }
    }

    /// `ssl_socket_connect()`
    fn start_tls(&mut self, use_tls_only: bool) -> bool {
        let (host, verify) = (self.cfg.host(), self.cfg.ssl_verify);
        self.ssl = Ssl::new(self.fd, host, verify, use_tls_only);
        self.ssl.as_mut().is_some_and(|ssl| ssl.connect(host, verify))
    }

    /// simple line buffering
    fn buffer_gets(&mut self) -> Option<Vec<u8>> {
        let mut start = self.offset;
        loop {
            // make sure we have enough data to read the \r\n sequence
            if self.offset + 1 >= self.bytes {
                if start > 0 {
                    // shift down used bytes
                    self.buf.copy_within(start..self.bytes, 0);
                    self.offset -= start;
                    self.bytes -= start;
                    start = 0;
                }
                let n = self.socket_read();
                if n <= 0 {
                    self.socket_failed("read", n);
                    return None;
                }
                self.bytes += n as usize;
                if self.offset + 1 >= self.bytes {
                    continue;
                }
            }
            if self.buf[self.offset..].starts_with(b"\r\n") {
                let line = c_str(&self.buf[start..self.offset]).to_vec();
                self.offset += 2; // next line
                let is_list = || line.windows(6).any(|w| w == b"* LIST");
                if self.cfg.verbosity > 0 || (self.cfg.list_folders && is_list()) {
                    puts(&line);
                }
                return Some(line);
            }
            self.offset += 1;
        }
    }

    /// `data` is a literal at the end of the command.
    fn issue_imap_cmd(&mut self, cmd: Vec<u8>, data: Option<Vec<u8>>, cont: Option<AuthMethod>) -> Option<i32> {
        self.nexttag += 1;
        let mut cmd = ImapCmd { cmd, tag: self.nexttag, data, cont };
        // Upstream waits forever if the connection is gone.
        while self.literal_pending && self.fd[0] != -1 {
            self.get_cmd_result(None);
        }

        let mut buf = xstrfmt!("{} {}", cmd.tag, b(&cmd.cmd));
        if let Some(data) = &cmd.data {
            addf!(buf, "{{{}{}}}", data.len(), if self.caps & LITERALPLUS != 0 { "+" } else { "" });
        }
        buf.extend_from_slice(b"\r\n");
        if i32::try_from(buf.len()).is_err() {
            die!("imap command overflow!");
        }

        if self.cfg.verbosity > 0 {
            if !self.in_progress.is_empty() {
                printf!("({} in progress) ", self.in_progress.len());
            }
            if cmd.cmd.starts_with(b"LOGIN") {
                printf!(">>> {} LOGIN <user> <pass>\n", cmd.tag);
            } else {
                printf!(">>> {}", b(&buf));
            }
        }
        if !self.socket_write(&buf) {
            return None;
        }
        if cmd.data.is_some() {
            if self.caps & LITERALPLUS != 0 {
                let data = cmd.data.take().unwrap_or_default();
                if !self.socket_write(&data) || !self.socket_write(b"\r\n") {
                    return None;
                }
            } else {
                self.literal_pending = true;
            }
        } else if cont.is_some() {
            self.literal_pending = true;
        }
        let tag = cmd.tag;
        self.in_progress.push(cmd);
        Some(tag)
    }

    fn exec_cb(&mut self, cmd: Vec<u8>, data: Option<Vec<u8>>, cont: Option<AuthMethod>) -> i32 {
        match self.issue_imap_cmd(cmd, data, cont) {
            Some(tag) => self.get_cmd_result(Some(tag)),
            None => RESP_BAD,
        }
    }

    fn exec(&mut self, cmd: Vec<u8>) -> i32 {
        self.exec_cb(cmd, None, None)
    }

    fn parse_capability(&mut self, mut cmd: Option<&[u8]>) {
        self.caps = 0x8000_0000;
        while let Some(arg) = next_arg(&mut cmd) {
            if let Some(i) = CAP_LIST.iter().position(|&cap| cap == arg) {
                self.caps |= 1 << i;
            }
        }
        self.rcaps = self.caps;
    }

    fn parse_response_code(&mut self, s: Option<&[u8]>) -> i32 {
        let Some(s) = s.and_then(|s| s.strip_prefix(b"[")) else {
            return RESP_OK; // no response code
        };
        let Some(end) = s.iter().position(|&c| c == b']') else {
            eprintf!("IMAP error: malformed response code\n");
            return RESP_BAD;
        };
        let (mut s, p) = (Some(&s[..end]), &s[end + 1..]);
        let Some(arg) = next_arg(&mut s) else {
            eprintf!("IMAP error: empty response code\n");
            return RESP_BAD;
        };
        match arg {
            b"UIDVALIDITY" | b"UIDNEXT" => {
                if next_arg(&mut s).and_then(strtol_i).is_none_or(|n| n == 0) {
                    let name = if arg == b"UIDNEXT" { "NEXTUID" } else { "UIDVALIDITY" };
                    eprintf!("IMAP error: malformed {} status\n", name);
                    return RESP_BAD;
                }
            }
            b"CAPABILITY" => self.parse_capability(s),
            // RFC2060 says that these messages MUST be displayed
            // to the user
            b"ALERT" => eprintf!("*** IMAP ALERT *** {}\n", b(skip_space(p))),
            _ => {}
        }
        RESP_OK
    }

    /// Handles replies until the one for `tcmd`, or for anything if there is no
    /// such command.
    fn get_cmd_result(&mut self, tcmd: Option<i32>) -> i32 {
        loop {
            let Some(line) = self.buffer_gets() else { return RESP_BAD };
            let mut cmd = Some(&line[..]);
            let Some(arg) = next_arg(&mut cmd) else {
                eprintf!("IMAP error: empty response\n");
                return RESP_BAD;
            };
            match arg.first() {
                Some(b'*') => {
                    let Some(arg) = next_arg(&mut cmd) else {
                        eprintf!("IMAP error: unable to parse untagged response\n");
                        return RESP_BAD;
                    };
                    match arg {
                        // rfc2342 NAMESPACE response: personal, others' and shared mailboxes
                        b"NAMESPACE" => (0..3).for_each(|_| skip_list(&mut cmd)),
                        b"OK" | b"BAD" | b"NO" | b"BYE" => {
                            let resp = self.parse_response_code(cmd);
                            if resp != RESP_OK {
                                return resp;
                            }
                        }
                        b"CAPABILITY" => self.parse_capability(cmd),
                        // Unhandled response-data with at least two words.
                        // Ignore it.
                        _ if next_arg(&mut cmd).is_some() => {}
                        _ => {
                            eprintf!("IMAP error: unable to parse untagged response\n");
                            return RESP_BAD;
                        }
                    }
                }
                _ if self.in_progress.is_empty() => {
                    eprintf!("IMAP error: unexpected reply: {} {}\n", b(arg), b(cmd.unwrap_or_default()));
                    return RESP_BAD;
                }
                Some(b'+') => {
                    // This can happen only with the last command underway, as
                    // it enforces a round-trip.
                    let last = self.in_progress.last_mut();
                    let (data, cont) = last.map_or((None, None), |last| (last.data.take(), last.cont));
                    if let Some(data) = data {
                        if !self.socket_write(&data) {
                            return RESP_BAD;
                        }
                    } else if let Some(method) = cont {
                        let response = method.response(cmd.unwrap_or_default(), &self.user, &self.pass);
                        if !self.socket_write(&response) {
                            let (name, _) = AUTH_METHODS[method as usize];
                            set_c_format(format_args!("IMAP error: sending {name} response failed"));
                            error!("IMAP error: sending {} response failed", name);
                            return RESP_BAD;
                        }
                    } else {
                        eprintf!("IMAP error: unexpected command continuation request\n");
                        return RESP_BAD;
                    }
                    if !self.socket_write(b"\r\n") {
                        return RESP_BAD;
                    }
                    if cont.is_none() {
                        self.literal_pending = false;
                    }
                    if tcmd.is_none() {
                        return RESP_OK;
                    }
                }
                _ => {
                    let Some(tag) = strtol_i(arg) else {
                        eprintf!("IMAP error: malformed tag {}\n", b(arg));
                        return RESP_BAD;
                    };
                    let Some(i) = self.in_progress.iter().position(|cmd| cmd.tag == tag) else {
                        eprintf!("IMAP error: unexpected tag {}\n", b(arg));
                        return RESP_BAD;
                    };
                    let done = self.in_progress.remove(i);
                    if done.data.is_some() || done.cont.is_some() {
                        self.literal_pending = false;
                    }
                    let arg = next_arg(&mut cmd).unwrap_or_default();
                    let mut resp = RESP_OK;
                    if arg != b"OK" {
                        resp = if arg == b"NO" { RESP_NO } else { RESP_BAD };
                        let name = if done.cmd.starts_with(b"LOGIN") { b"LOGIN <user> <pass>" } else { &done.cmd[..] };
                        eprintf!(
                            "IMAP command '{}' returned response ({}) - {}\n",
                            b(name),
                            b(arg),
                            b(cmd.unwrap_or_default())
                        );
                    }
                    resp = resp.max(self.parse_response_code(cmd));
                    if tcmd.is_none_or(|tcmd| tcmd == tag) {
                        return resp;
                    }
                }
            }
        }
    }

    /// `imap_close_store()`
    fn close(mut self) {
        if self.fd[0] != -1 {
            self.exec(b"LOGOUT".to_vec());
            if let Some(ssl) = self.ssl.take() {
                ssl.shutdown();
            }
            // The connection may have been closed after an error.
            self.fd.into_iter().filter(|&fd| fd != -1).for_each(|fd| _ = close(fd));
        }
        if let Some(tunnel) = &mut self.tunnel {
            finish_command(tunnel);
        }
    }

    /// Returns whether we are logged in.
    fn login(&mut self, cred: &mut Credential) -> bool {
        // read the greeting string
        let Some(line) = self.buffer_gets() else {
            eprintf!("IMAP error: no greeting response\n");
            return false;
        };
        let mut rsp = Some(&line[..]);
        let greeting = next_arg(&mut rsp).filter(|arg| arg.first() == Some(&b'*')).and_then(|_| next_arg(&mut rsp));
        let Some(arg) = greeting else {
            eprintf!("IMAP error: invalid greeting response\n");
            return false;
        };
        let preauth = arg == b"PREAUTH";
        if !preauth && arg != b"OK" {
            eprintf!("IMAP error: unknown greeting response\n");
            return false;
        }
        self.parse_response_code(rsp);
        if self.caps == 0 && self.exec(b"CAPABILITY".to_vec()) != RESP_OK {
            return false;
        }
        if preauth {
            return true;
        }

        if openssl::AVAILABLE && !self.cfg.use_ssl && self.caps & STARTTLS != 0 {
            // capabilities may have changed, so get the new capabilities
            if self.exec(b"STARTTLS".to_vec()) != RESP_OK
                || !self.start_tls(true)
                || self.exec(b"CAPABILITY".to_vec()) != RESP_OK
            {
                return false;
            }
        }

        self.cfg.info(b"Logging in...\n");
        (self.user, self.pass) = server_fill_credential(self.cfg, cred);
        if let Some(auth_method) = &self.cfg.auth_method {
            let Some(&(name, method)) = AUTH_METHODS.iter().find(|(name, _)| name.as_bytes() == auth_method) else {
                eprintf!("unknown authentication mechanism: {}\n", b(auth_method));
                return false;
            };
            if self.caps & (AUTH_PLAIN << method as u32) == 0 {
                eprintf!(
                    "You specified {} as authentication method, but {} doesn't support it.\n",
                    name,
                    b(self.cfg.host())
                );
                return false;
            }
            if !openssl::AVAILABLE {
                eprintf!(
                    "If you want to use {} authentication mechanism, \
                     you have to build git-imap-send with OpenSSL library.",
                    name
                );
                return false;
            }
            if self.exec_cb(xstrfmt!("AUTHENTICATE {}", name), None, Some(method)) != RESP_OK {
                eprintf!("IMAP error: AUTHENTICATE {} failed\n", name);
                return false;
            }
            return true;
        }
        if self.caps & NOLOGIN != 0 {
            eprintf!("skipping account {}@{}, server forbids LOGIN\n", b(&self.user), b(self.cfg.host()));
            return false;
        }
        if self.ssl.is_none() && self.cfg.verbosity > -2 {
            eprintf!("*** IMAP Warning *** Password is being sent in the clear\n");
        }
        if self.exec(xstrfmt!("LOGIN \"{}\" \"{}\"", b(&self.user), b(&self.pass))) != RESP_OK {
            eprintf!("IMAP error: LOGIN failed\n");
            return false;
        }
        true
    }

    /// Stores `msg`. Returns whether that worked.
    fn store_msg(&mut self, mut msg: Vec<u8>) -> bool {
        lf_to_crlf(&mut msg);
        let draft = if self.cfg.draft { "(\\Draft) " } else { "" };
        let cmd = xstrfmt!("APPEND \"{}\" {}", b(&self.name), draft);
        let ret = self.exec_cb(cmd, Some(msg), None);
        self.caps = self.rcaps;
        ret == RESP_OK
    }
}

/// Returns the user and the password.
fn server_fill_credential(srvc: &ImapServerConf, cred: &mut Credential) -> (Vec<u8>, Vec<u8>) {
    if let (Some(user), Some(pass)) = (&srvc.user, &srvc.pass) {
        return (user.clone(), pass.clone());
    }
    cred.protocol = Some(if srvc.use_ssl { &b"imaps"[..] } else { b"imap" }.to_vec());
    cred.host = Some(xstrfmt!("{}:{}", b(srvc.host()), srvc.port));
    cred.username.clone_from(&srvc.user);
    cred.password.clone_from(&srvc.pass);

    cred.fill(the_repository(), true);

    let or = |ours: &Option<Vec<u8>>, theirs: &Option<Vec<u8>>| ours.clone().or(theirs.clone()).unwrap_or_default();
    (or(&srvc.user, &cred.username), or(&srvc.pass, &cred.password))
}

fn imap_open_store<'a>(srvc: &'a ImapServerConf, folder: &[u8]) -> Option<Imap<'a>> {
    let mut cred = Credential::default();
    let mut ctx = Imap {
        cfg: srvc,
        name: folder.to_vec(),
        fd: [-1; 2],
        ssl: None,
        tunnel: None,
        user: Vec::new(),
        pass: Vec::new(),
        caps: 0,
        rcaps: 0,
        nexttag: 0,
        literal_pending: false,
        in_progress: Vec::new(),
        bytes: 0,
        offset: 0,
        buf: [0; 1024],
    };
    if let Some(command) = &srvc.tunnel {
        srvc.info(&xstrfmt!("Starting tunnel '{}'... ", b(command)));
        let mut tunnel = ChildProcess::new();
        tunnel.arg(command);
        tunnel.use_shell = true;
        (tunnel.in_, tunnel.out) = (-1, -1);
        if start_command(&mut tunnel) != 0 {
            die!(raw "cannot start proxy {}", b(command));
        }
        ctx.fd = [tunnel.out, tunnel.in_];
        ctx.tunnel = Some(tunnel);
        srvc.info(b"OK\n");
    } else {
        let Some(s) = openssl::connect(srvc.host(), srvc.port, |msg| srvc.info(msg)) else {
            ctx.close();
            return None;
        };
        // SAFETY: only duplicates a descriptor.
        ctx.fd = [s, unsafe { libc::dup(s) }];
        if srvc.use_ssl && !ctx.start_tls(false) {
            // The end of the connection for reading is already closed when the
            // server gets the LOGOUT.
            close(s);
            ctx.close();
            return None;
        }
        srvc.info(b"OK\n");
    }

    let logged_in = ctx.login(&mut cred);
    if cred.username.is_some() {
        if logged_in {
            cred.approve(the_repository());
        } else {
            cred.reject(the_repository());
        }
    }
    if !logged_in {
        ctx.close();
        return None;
    }

    // check the target mailbox exists
    let missing = match ctx.exec(xstrfmt!("EXAMINE \"{}\"", b(folder))) {
        RESP_OK => return Some(ctx),
        RESP_NO => true,
        _ => false,
    };
    if !missing {
        eprintf!("IMAP error: could not check mailbox\n");
    } else if ctx.exec(xstrfmt!("CREATE \"{}\"", b(folder))) == RESP_OK {
        srvc.info(b"Created missing mailbox\n");
        return Some(ctx);
    } else {
        eprintf!("IMAP error: could not create missing mailbox\n");
    }
    ctx.close();
    None
}

/// Insert CR characters as necessary in `msg` to ensure that every LF
/// character in it is preceded by a CR.
fn lf_to_crlf(msg: &mut Vec<u8>) {
    let mut new_msg = Vec::with_capacity(msg.len());
    let mut lastc = 0;
    for &c in msg.iter() {
        if c == b'\n' && lastc != b'\r' {
            new_msg.push(b'\r');
        }
        lastc = c;
        new_msg.push(c);
    }
    *msg = new_msg;
}

/// `strstr()`, which only sees what precedes the first NUL.
fn strstr(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    c_str(haystack).windows(needle.len()).position(|w| w == needle)
}

fn wrap_in_html(msg: &mut Vec<u8>) {
    let Some(body) = strstr(msg, b"\n\n") else {
        return; // Headers but no body; no wrapping needed
    };
    let mut buf = msg[..=body].to_vec();
    buf.extend_from_slice(b"Content-Type: text/html;\n\n<pre>\n");
    strbuf::addstr_xml_quoted(&mut buf, c_str(&msg[body + 2..]));
    buf.extend_from_slice(b"</pre>\n");
    *msg = buf;
}

fn has_required_headers(msg: &[u8]) -> bool {
    let mut line = c_str(msg);
    let mut found = [false; 3];
    while let Some(i) = line.iter().position(|&c| c == b'\n') {
        line = &line[i..];
        if line.starts_with(b"\n\n") || line.starts_with(b"\n\r\n") {
            break;
        }
        line = &line[1..];
        for (name, found) in [&b"From: "[..], b"Date: ", b"Subject: "].iter().zip(&mut found) {
            *found |= line.get(..name.len()).is_some_and(|start| start.eq_ignore_ascii_case(name));
        }
    }
    found == [true; 3]
}

fn count_messages(all_msgs: &[u8]) -> i32 {
    let mut count = 0;
    let mut p = c_str(all_msgs);
    loop {
        if p.starts_with(b"From ") && has_required_headers(p) {
            count += 1;
        }
        let Some(next) = p.get(5..).and_then(|p| strstr(p, b"\nFrom ")) else { break };
        p = &p[5 + next + 1..];
    }
    count
}

/// Copy the next message from `all_msgs`, starting at offset `ofs`, to
/// `msg`. Update `ofs` to the start of the following message. Return
/// true iff a message was successfully copied.
fn split_msg(all_msgs: &[u8], msg: &mut Vec<u8>, ofs: &mut usize) -> bool {
    let mut data = &all_msgs[*ofs..];
    if !data.starts_with(b"From ") {
        return false;
    }
    if let Some(p) = strstr(data, b"\n") {
        data = &data[p + 1..];
        *ofs += p + 1;
    }
    if let Some(p) = strstr(data, b"\nFrom ") {
        data = &data[..=p];
    }
    msg.extend_from_slice(data);
    *ofs += data.len();
    true
}

fn show_progress(n: i32, total: i32) {
    eprintf!("{:4}% ({}/{}) done\r", n.wrapping_mul(100) / total, n, total);
}

fn show_start(server: &ImapServerConf, total: i32) {
    eprintf!("Sending {} message{} to {} folder...\n", total, if total != 1 { "s" } else { "" }, b(server.folder()));
}

fn append_msgs_to_imap(server: &ImapServerConf, all_msgs: &[u8], total: i32) -> i32 {
    let Some(mut ctx) = imap_open_store(server, server.folder()) else {
        eprintf!("failed to open store\n");
        return 1;
    };
    show_start(server, total);
    let (mut ofs, mut n) = (0, 0);
    loop {
        show_progress(n, total);
        let mut msg = Vec::new();
        if !split_msg(all_msgs, &mut msg, &mut ofs) {
            break;
        }
        if server.use_html {
            wrap_in_html(&mut msg);
        }
        if !ctx.store_msg(msg) {
            break;
        }
        n += 1;
    }
    eprintf!("\n");
    ctx.close();
    0
}

fn list_imap_folders(server: &ImapServerConf) -> i32 {
    let Some(mut ctx) = imap_open_store(server, b"INBOX") else {
        eprintf!("failed to connect to IMAP server\n");
        return 1;
    };
    eprintf!("Fetching the list of available folders...\n");
    // Issue the LIST command and print the results
    let ok = ctx.exec(b"LIST \"\" \"*\"".to_vec()) == RESP_OK;
    if !ok {
        eprintf!("failed to list folders\n");
    }
    ctx.close();
    i32::from(!ok)
}

fn setup_curl(srvc: &ImapServerConf, cred: &mut Credential) -> Easy {
    if !global_init() {
        die!("curl_global_init failed");
    }
    let curl = Easy::init();
    if curl.is_null() {
        die!("curl_easy_init failed");
    }

    let (user, pass) = server_fill_credential(srvc, cred);
    curl.string(CURLOPT_USERNAME, Some(&user));

    // Use CURLOPT_PASSWORD irrespective of whether there is
    // an auth method specified or not, unless it's OAuth2.0,
    // where we use CURLOPT_XOAUTH2_BEARER.
    let oauth = matches!(srvc.auth_method.as_deref(), Some(b"XOAUTH2" | b"OAUTHBEARER"));
    if !oauth {
        curl.string(CURLOPT_PASSWORD, Some(&pass));
    }

    let mut path = xstrfmt!("{}{}", if srvc.use_ssl { "imaps://" } else { "imap://" }, b(srvc.host()));
    if path.last() != Some(&b'/') {
        path.push(b'/');
    }
    if !srvc.list_folders {
        match curl.escape(srvc.folder()) {
            Some(folder) => path.extend_from_slice(&folder),
            None => die!("failed to encode server folder"),
        }
    }
    curl.string(CURLOPT_URL, Some(&path));
    curl.long(CURLOPT_PORT, c_long::from(srvc.port));

    if oauth {
        // While CURLOPT_XOAUTH2_BEARER looks as if it only supports XOAUTH2,
        // upon debugging, it has been found that it is capable of detecting
        // the best option out of OAUTHBEARER and XOAUTH2.
        curl.string(CURLOPT_XOAUTH2_BEARER, Some(&pass));
    } else if let Some(auth_method) = &srvc.auth_method {
        curl.string(CURLOPT_LOGIN_OPTIONS, Some(&xstrfmt!("AUTH={}", b(auth_method))));
    }

    if !srvc.use_ssl {
        curl.long(CURLOPT_USE_SSL, CURLUSESSL_TRY as c_long);
    }
    curl.long(CURLOPT_SSL_VERIFYPEER, c_long::from(srvc.ssl_verify));
    curl.long(CURLOPT_SSL_VERIFYHOST, c_long::from(srvc.ssl_verify));

    if srvc.verbosity > 0 || getenv("GIT_CURL_VERBOSE").is_some() {
        http_trace_curl_no_data();
    }
    setup_curl_trace(curl);
    curl
}

/// `CURLOPT_READFUNCTION`
unsafe extern "C" fn fread_buffer(ptr: *mut c_char, eltsize: usize, nmemb: usize, buffer: *mut c_void) -> usize {
    if eltsize * nmemb == 0 {
        return 0;
    }
    // SAFETY: libcurl lends eltsize * nmemb writable bytes, initialized here before
    // borrowing. CURLOPT_READDATA is a RefCell<Buffer> used only between transfers otherwise.
    let (out, buffer) = unsafe {
        ptr.write_bytes(0, eltsize * nmemb);
        (std::slice::from_raw_parts_mut(ptr.cast::<u8>(), eltsize * nmemb), &*buffer.cast::<RefCell<Buffer>>())
    };
    buffer.borrow_mut().read(out)
}

fn finish_curl(curl: Easy, res: CURLcode, cred: &mut Credential) -> i32 {
    curl.cleanup();
    global_cleanup();
    if cred.username.is_some() {
        if res == CURLE_OK {
            cred.approve(the_repository());
        } else if res == CURLE_LOGIN_DENIED {
            cred.reject(the_repository());
        }
    }
    i32::from(res != CURLE_OK)
}

fn curl_append_msgs_to_imap(server: &ImapServerConf, all_msgs: &[u8], total: i32) -> i32 {
    let msgbuf = RefCell::new(Buffer::default());
    let mut cred = Credential::default();
    let curl = setup_curl(server, &mut cred);
    curl.long(CURLOPT_UPLOAD, 1);
    // SAFETY: the options take a function of this type and its argument, which
    // lives until the handle has been cleaned up.
    unsafe {
        curl.pointer(CURLOPT_READFUNCTION, fread_buffer as *const c_void);
        curl.pointer(CURLOPT_READDATA, std::ptr::from_ref(&msgbuf).cast());
    }
    if server.draft {
        if version_num() >= 0x08_0d00 {
            curl.long(CURLOPT_UPLOAD_FLAGS, CURLULFLAG_DRAFT);
        } else {
            warning!("--draft requires libcurl 8.13.0 or later");
        }
    }
    show_start(server, total);
    let (mut ofs, mut n) = (0, 0);
    let mut res = CURLE_OK;
    loop {
        show_progress(n, total);
        {
            let buf = &mut msgbuf.borrow_mut().buf;
            let prev_len = buf.len();
            if !split_msg(all_msgs, buf, &mut ofs) {
                break;
            }
            if server.use_html {
                wrap_in_html(buf);
            }
            lf_to_crlf(buf);
            curl.off_t(CURLOPT_INFILESIZE_LARGE, buf.len() as i64 - prev_len as i64);
        }
        res = curl.perform();
        if res != CURLE_OK {
            eprintf!("curl_easy_perform() failed: {}\n", b(&easy_strerror(res)));
            break;
        }
        n += 1;
    }
    eprintf!("\n");
    finish_curl(curl, res, &mut cred)
}

fn curl_list_imap_folders(server: &ImapServerConf) -> i32 {
    let mut cred = Credential::default();
    eprintf!("Fetching the list of available folders...\n");
    let curl = setup_curl(server, &mut cred);
    // libcurl writes to the standard output.
    stdout().flush();
    let res = curl.perform();
    finish_curl(curl, res, &mut cred)
}

pub fn cmd_main(mut argv: Vec<Vec<u8>>) -> i32 {
    let mut server = ImapServerConf {
        tunnel: None,
        host: None,
        port: 0,
        folder: None,
        user: None,
        pass: None,
        use_ssl: false,
        ssl_verify: true,
        use_html: false,
        auth_method: None,
        verbosity: 0,
        list_folders: false,
        draft: false,
    };
    let mut nongit_ok = 0;
    setup_git_directory_gently(the_repository(), Some(&mut nongit_ok));
    repo_config(Some(the_repository()), &mut |var, val, kvi| {
        let cfg = &mut server;
        let dest = match var {
            b"imap.sslverify" => {
                cfg.ssl_verify = git_config_bool(var, val);
                return 0;
            }
            b"imap.preformattedhtml" => {
                cfg.use_html = git_config_bool(var, val);
                return 0;
            }
            b"imap.port" => {
                cfg.port = git_config_int(var, val, kvi);
                return 0;
            }
            b"imap.host" => {
                let Some(mut val) = val else { return config_error_nonbool(var) };
                if let Some(rest) = val.strip_prefix(b"imap:") {
                    val = rest;
                } else if let Some(rest) = val.strip_prefix(b"imaps:") {
                    val = rest;
                    cfg.use_ssl = true;
                }
                cfg.host = Some(val.strip_prefix(b"//").unwrap_or(val).to_vec());
                return 0;
            }
            b"imap.folder" => &mut cfg.folder,
            b"imap.user" => &mut cfg.user,
            b"imap.pass" => &mut cfg.pass,
            b"imap.tunnel" => &mut cfg.tunnel,
            b"imap.authmethod" => &mut cfg.auth_method,
            _ => return git_default_config(var, val, kvi),
        };
        *dest = None;
        git_config_string(dest, var, val)
    });

    let verbosity = Cell::new(0);
    let (use_curl, draft, list_folders) = (Cell::new(true), Cell::new(false), Cell::new(false));
    let folder: RefCell<OptString> = RefCell::new(None);
    let [verbose, quiet] = opt_verbosity(&verbosity);
    let options = [
        verbose,
        quiet,
        opt_bool(0, "curl", &use_curl, "use libcurl to communicate with the IMAP server"),
        opt_bool(0, "draft", &draft, "mark uploaded messages with the IMAP \\Draft flag"),
        opt_string(b'f', "folder", &folder, "folder", "specify the IMAP folder"),
        opt_bool(0, "list", &list_folders, "list all folders on the IMAP server"),
    ];
    parse_options(&mut argv, Some(b""), &options, &USAGE, 0);
    if let Some(folder) = folder.take() {
        server.folder = Some(folder);
    }
    if !argv.is_empty() {
        usage_with_options(&USAGE, &options);
    }
    (server.verbosity, server.list_folders, server.draft) = (verbosity.get(), list_folders.get(), draft.get());
    if !use_curl.get() && !openssl::AVAILABLE {
        use_curl.set(true);
        warning!("--no-curl not supported in this build");
    }

    if server.port == 0 {
        server.port = if server.use_ssl { 993 } else { 143 };
    }
    if server.host.is_none() {
        if server.tunnel.is_none() {
            error!("no IMAP host specified");
            advise!(
                "set the IMAP host with 'git config imap.host <host>'.\n\
                 (e.g., 'git config imap.host imaps://imap.example.com')"
            );
            return 1;
        }
        server.host = Some(b"tunnel".to_vec());
    }

    if server.list_folders {
        return if server.tunnel.is_some() || !use_curl.get() {
            list_imap_folders(&server)
        } else {
            curl_list_imap_folders(&server)
        };
    }
    if server.folder.is_none() {
        error!("no IMAP folder specified");
        advise!(
            "set the target folder with 'git config imap.folder <folder>'.\n\
             (e.g., 'git config imap.folder Drafts')"
        );
        return 1;
    }

    // read the messages
    let mut all_msgs = Vec::new();
    if strbuf::read(&mut all_msgs, 0, 0) < 0 {
        error_errno!("could not read from stdin");
        return 1;
    }
    if all_msgs.is_empty() {
        eprintf!("nothing to send\n");
        return 1;
    }
    let total = count_messages(&all_msgs);
    if total == 0 {
        eprintf!("no messages found to send\n");
        return 1;
    }

    // write it to the imap server
    if server.tunnel.is_some() || !use_curl.get() {
        append_msgs_to_imap(&server, &all_msgs, total)
    } else {
        curl_append_msgs_to_imap(&server, &all_msgs, total)
    }
}
