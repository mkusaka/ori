//! `git credential-cache--daemon`. Ported from
//! builtin/credential-cache--daemon.c.

use crate::abspath::is_absolute_path;
use crate::credential::{Credential, CredentialOpType, TIME_MAX, now};
use crate::cstdlib::atoi;
use crate::parse_options::*;
use crate::path::{dirname, safe_create_leading_directories};
use crate::repository::{Repository, the_repository};
use crate::stdio::{Stream, exit, flush_stdout};
use crate::strbuf;
use crate::tempfile::register_tempfile;
use crate::unix_socket::{UnixStreamListenOpts, unix_stream_listen};
use crate::usage::{b, errno, set_c_format};
use crate::wrapper::{chdir, close, mkdir, open, stat};
use std::cell::Cell;

struct CacheEntry {
    item: Credential,
    expiration: u64,
}

#[derive(Default)]
struct Cache {
    entries: Vec<CacheEntry>,
    wait_for_entry_until: u64,
    /// The last line of a request.
    item: Vec<u8>,
}

impl Cache {
    fn cache_credential(&mut self, item: Credential, timeout: i32) {
        self.entries.push(CacheEntry { item, expiration: now().wrapping_add_signed(timeout.into()) });
    }

    fn lookup_credential(&mut self, c: &Credential) -> Option<&mut CacheEntry> {
        self.entries.iter_mut().find(|e| c.matches(&e.item, false))
    }

    fn remove_credential(&mut self, c: &Credential, match_password: bool) {
        for e in self.entries.iter_mut().filter(|e| c.matches(&e.item, match_password)) {
            e.expiration = 0;
        }
    }

    /// The seconds until something expires; zero when it is time to end.
    fn check_expirations(&mut self) -> u64 {
        let now = now();
        let mut next = TIME_MAX;
        // Initially give the client 30 seconds to actually contact us
        // and store a credential before we decide there's no point in
        // keeping the daemon around.
        if self.wait_for_entry_until == 0 {
            self.wait_for_entry_until = now + 30;
        }
        let mut i = 0;
        while i < self.entries.len() {
            if self.entries[i].expiration <= now {
                self.entries.swap_remove(i);
                // Stick around 30 seconds in case a new credential
                // shows up (e.g., because we just removed a failed
                // one, and we will soon get the correct one).
                self.wait_for_entry_until = now + 30;
            } else {
                next = next.min(self.entries[i].expiration);
                i += 1;
            }
        }
        if self.entries.is_empty() {
            if self.wait_for_entry_until <= now {
                return 0;
            }
            next = self.wait_for_entry_until;
        }
        next - now
    }

    /// The rest of the next line, which has to start with `key`.
    fn request_line(&mut self, fh: &mut Stream, key: &str) -> Option<Vec<u8>> {
        strbuf::getdelim(&mut self.item, fh, b'\n');
        let line = self.item.split(|&c| c == 0).next().unwrap_or_default();
        let value = line.strip_prefix(key.as_bytes()).and_then(|rest| rest.strip_prefix(b"="));
        if value.is_none() {
            set_c_format(format_args!("client sent bogus {key} line: %s"));
            error!("client sent bogus {} line: {}", key, b(line));
        }
        value.map(<[u8]>::to_vec)
    }

    fn read_request(&mut self, fh: &mut Stream, c: &mut Credential) -> Option<(Vec<u8>, i32)> {
        let action = self.request_line(fh, "action")?;
        let timeout = atoi(&self.request_line(fh, "timeout")?);
        c.set_all_capabilities(CredentialOpType::Initial);
        (c.read(fh, CredentialOpType::Helper) >= 0).then_some((action, timeout))
    }

    fn serve_one_client(&mut self, in_: &mut Stream, out: &mut Stream) {
        let mut c = Credential::default();
        let Some((action, timeout)) = self.read_request(in_, &mut c) else { return };
        match &action[..] {
            b"get" => {
                let Some(CacheEntry { item: e, .. }) = self.lookup_credential(&c) else { return };
                e.capa_authtype.request_initial = true;
                e.capa_authtype.request_helper = true;
                out.printf(format_args!("capability[]=authtype\n"));
                let mut item = |key: &str, value: &Option<Vec<u8>>| {
                    if let Some(value) = value {
                        out.printf(format_args!("{key}={}\n", b(value)));
                    }
                };
                item("username", &e.username);
                item("password", &e.password);
                if c.capa_authtype.has(CredentialOpType::Response) {
                    item("authtype", &e.authtype);
                    item("credential", &e.credential);
                }
                if e.password_expiry_utc != TIME_MAX {
                    item("password_expiry_utc", &Some(e.password_expiry_utc.to_string().into_bytes()));
                }
                item("oauth_refresh_token", &e.oauth_refresh_token);
            }
            // It's important that we clean up our socket first, and then
            // signal the client only once we have finished the cleanup.
            // Calling exit() directly does this, because we clean up in
            // our atexit() handler, and then signal the client when our
            // process actually ends, which closes the socket and gives
            // them EOF.
            b"exit" => exit(0),
            b"erase" => self.remove_credential(&c, true),
            b"store" => {
                if timeout < 0 {
                    warning!("cache client didn't specify a timeout");
                } else if (c.username.is_none() || c.password.is_none())
                    && c.authtype.is_none()
                    && c.credential.is_none()
                {
                    warning!("cache client gave us a partial credential");
                } else if c.ephemeral {
                    warning!("not storing ephemeral credential");
                } else {
                    self.remove_credential(&c, false);
                    self.cache_credential(c, timeout);
                }
            }
            _ => warning!("cache client sent unknown action: {}", b(&action)),
        }
    }

    fn serve_cache_loop(&mut self, fd: i32) -> bool {
        let wakeup = self.check_expirations();
        if wakeup == 0 {
            return false;
        }
        let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        // SAFETY: `pfd` is one valid entry. The timeout is truncated as in C.
        if unsafe { libc::poll(&mut pfd, 1, wakeup.wrapping_mul(1000) as i32) } < 0 {
            if errno() != libc::EINTR {
                die_errno!("poll failed");
            }
            return true;
        }
        if pfd.revents & libc::POLLIN != 0 {
            // SAFETY: the address of the peer is not asked for.
            let client = unsafe { libc::accept(fd, std::ptr::null_mut(), std::ptr::null_mut()) };
            if client < 0 {
                warning_errno!("accept failed");
                return true;
            }
            // SAFETY: takes no pointers.
            let client2 = unsafe { libc::dup(client) };
            if client2 < 0 {
                warning_errno!("dup failed");
                close(client);
                return true;
            }
            let (mut in_, mut out) = (Stream::from_fd(client), Stream::from_fd(client2));
            self.serve_one_client(&mut in_, &mut out);
        }
        true
    }
}

fn serve_cache(socket_path: &[u8], debug: bool) {
    let fd = unix_stream_listen(socket_path, &UnixStreamListenOpts::default());
    if fd < 0 {
        die_errno!("unable to bind to '{}'", b(socket_path));
    }
    printf!("ok\n");
    flush_stdout();
    close(1);
    if !debug {
        let null = open(b"/dev/null", libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC, 0o666);
        // SAFETY: takes no pointers.
        if null < 0 || unsafe { libc::dup2(null, 2) } < 0 {
            die_errno!("unable to point stderr to /dev/null");
        }
        close(null);
    }
    let mut cache = Cache::default();
    while cache.serve_cache_loop(fd) {}
    close(fd);
}

fn init_socket_directory(path: &[u8]) {
    let dir = dirname(path);
    if let Some(st) = stat(dir) {
        if st.st_mode & 0o077 != 0 {
            die!(
                "The permissions on your socket directory are too loose; other\n\
                 users may be able to read your cached credentials. Consider running:\n\
                 \n\
                 \tchmod 0700 {}",
                b(dir)
            );
        }
    } else {
        // We must be sure to create the directory with the correct mode,
        // not just chmod it after the fact; otherwise, there is a race
        // condition in which somebody can chdir to it, sleep, then try to open
        // our protected socket.
        if safe_create_leading_directories(Some(the_repository()), dir).is_err() {
            die_errno!("unable to create directories for '{}'", b(dir));
        }
        if mkdir(dir, 0o700) < 0 {
            die_errno!("unable to mkdir '{}'", b(dir));
        }
    }
    // We don't actually care what our cwd is; we chdir here just to
    // be a friendly daemon and avoid tying up our original cwd.
    // If this fails, it's OK to just continue without that benefit.
    chdir(dir);
}

const USAGE: &[&str] = &["git credential-cache--daemon [--debug] <socket-path>"];

pub fn cmd_credential_cache_daemon(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let debug = Cell::new(false);
    let options = [opt_bool(0, "debug", &debug, "print debugging messages to stderr")];
    let ignore_sighup = the_repository().config_get_bool("credentialcache.ignoresighup").unwrap_or(false);
    parse_options(&mut args, prefix, &options, USAGE, 0);
    let Some(socket_path) = args.first() else { usage_with_options(USAGE, &options) };
    if !is_absolute_path(socket_path) {
        die!("socket directory must be an absolute path");
    }
    init_socket_directory(socket_path);
    let mut socket_file = register_tempfile(socket_path);
    if ignore_sighup {
        // SAFETY: SIG_IGN needs no handler.
        unsafe { libc::signal(libc::SIGHUP, libc::SIG_IGN) };
    }
    serve_cache(socket_path, debug.get());
    socket_file.delete();
    0
}
