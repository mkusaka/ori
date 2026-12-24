//! `git remote-ext`. Ported from builtin/remote-ext.c.

use super::remote_fd::{read_command, reply};
use crate::pkt_line::packet_write_fmt;
use crate::repository::Repository;
use crate::run_command::{ChildProcess, finish_command, start_command};
use crate::transport_helper::bidirectional_transfer_loop;
use crate::usage::{b, show_usage_if_asked};
use crate::wrapper::setenv;

const USAGE: &str = "git remote-ext <remote> <url>";

/// The program to run, and what to send to it first.
///
/// URL syntax: `command [arg1 [arg2 [...]]]` invokes a command with the given
/// arguments. Special characters:
///
/// - `% `: Literal space in argument.
/// - `%%`: Literal percent sign.
/// - `%S`: Name of service (git-upload-pack/git-upload-archive/git-receive-pack).
/// - `%s`: Same as `%S`, but with possible git- prefix stripped.
/// - `%G`: Only allowed as first 'character' of argument. Do not pass this
///   argument to command, instead send this as name of repository in in-line
///   git://-style request (also activates sending this style of request).
/// - `%V`: Only allowed as first 'character' of argument. Used in conjunction
///   with `%G`: Do not pass this argument to command, instead send this as vhost
///   in git://-style request (note: does not activate sending git:// style
///   request).
#[derive(Default, Debug, PartialEq)]
struct Command {
    args: Vec<Vec<u8>>,
    git_req: Option<Vec<u8>>,
    git_req_vhost: Option<Vec<u8>>,
}

impl Command {
    fn parse(mut url: &[u8], service: &[u8]) -> Command {
        let service_noprefix = service.strip_prefix(b"git-").unwrap_or(service);
        let mut command = Command::default();
        while !url.is_empty() {
            let mut arg = Vec::new();
            let mut special = 0;
            let mut pos = 0;
            while pos < url.len() && url[pos] != b' ' {
                if url[pos] != b'%' {
                    arg.push(url[pos]);
                    pos += 1;
                    continue;
                }
                match url.get(pos + 1) {
                    None => die!("remote-ext command has incomplete placeholder"),
                    Some(c @ (b' ' | b'%')) => arg.push(*c),
                    Some(b's') => arg.extend_from_slice(service_noprefix),
                    Some(b'S') => arg.extend_from_slice(service),
                    Some(c @ (b'G' | b'V')) if pos == 0 => special = *c,
                    Some(c) => die!("Bad remote-ext placeholder '%{}'.", b(&[*c])),
                }
                pos += 2;
            }
            // Skip over space
            url = url.get(pos + 1..).unwrap_or_default();
            match special {
                b'G' => command.git_req = Some(arg),
                b'V' => command.git_req_vhost = Some(arg),
                _ => command.args.push(arg),
            }
        }
        command
    }

    fn send_git_request(&self, stdin_fd: i32, service: &[u8]) {
        let Some(repo) = &self.git_req else { return };
        match &self.git_req_vhost {
            None => packet_write_fmt(stdin_fd, format_args!("{} {}\0", b(service), b(repo))),
            Some(vhost) => {
                packet_write_fmt(stdin_fd, format_args!("{} {}\0host={}\0", b(service), b(repo), b(vhost)));
            }
        }
    }
}

fn run_child(url: &[u8], service: &[u8]) -> i32 {
    // Pass the service to command.
    if !url.is_empty() {
        setenv("GIT_EXT_SERVICE", service);
        setenv("GIT_EXT_SERVICE_NOPREFIX", service.strip_prefix(b"git-").unwrap_or(service));
    }
    let command = Command::parse(url, service);
    let mut child = ChildProcess::new();
    child.in_ = -1;
    child.out = -1;
    child.args(&command.args);

    if start_command(&mut child) < 0 {
        die!("Can't run specified command");
    }
    command.send_git_request(child.in_, service);

    let r = bidirectional_transfer_loop(child.out, child.in_);
    let status = finish_command(&mut child);
    if r == 0 { status } else { r }
}

pub fn cmd_remote_ext(args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    if let Some(prefix) = prefix {
        BUG!("unexpected prefix in builtin: {}", b(prefix));
    }
    show_usage_if_asked(&args, USAGE);
    let [_, _, url] = &args[..] else { usagef!("{}", USAGE) };

    loop {
        let Some(line) = read_command(|| die!(raw "Command input error")) else { crate::stdio::exit(0) };
        if line == b"capabilities" {
            reply("*connect\n\n");
        } else if let Some(service) = line.strip_prefix(b"connect ") {
            reply("\n");
            return run_child(url, service);
        } else {
            eprintf!("Bad command");
            return 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholders() {
        let command = Command::parse(b"ssh -p%% a% b  %S %Grepo%s %Vhost ", b"git-upload-pack");
        let args: &[&[u8]] = &[b"ssh", b"-p%", b"a b", b"", b"git-upload-pack"];
        assert_eq!(command.args, args);
        assert_eq!(command.git_req.as_deref(), Some(&b"repoupload-pack"[..]));
        assert_eq!(command.git_req_vhost.as_deref(), Some(&b"host"[..]));
        assert_eq!(Command::parse(b"", b"x"), Command::default());
    }
}
