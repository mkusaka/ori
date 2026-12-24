//! `git remote-fd`. Ported from builtin/remote-fd.c.

use crate::repository::Repository;
use crate::stdio::{flush_stdout, stdin};
use crate::transport_helper::bidirectional_transfer_loop;
use crate::usage::{b, show_usage_if_asked};

const USAGE: &str = "git remote-fd <remote> <url>";

/// `MAXCOMMAND` without the byte that upstream spares and the final NUL.
const MAXCOMMAND: usize = 4096 - 2;

/// Reads a command for a remote helper without the white space at its end.
pub(super) fn read_command(fail: fn() -> !) -> Option<Vec<u8>> {
    let mut input = stdin();
    let mut line = Vec::new();
    while line.len() < MAXCOMMAND && line.last() != Some(&b'\n') {
        let Some(c) = input.getc() else { break };
        line.push(c);
    }
    if line.is_empty() || input.error() {
        if input.error() {
            fail();
        }
        return None;
    }
    // A NUL ends the command.
    line.truncate(crate::cstdlib::c_str(&line).len());
    while line.last().is_some_and(|c| matches!(c, b' ' | b'\t' | b'\n' | b'\r')) {
        line.pop();
    }
    Some(line)
}

pub(super) fn reply(text: &str) {
    printf!("{}", text);
    flush_stdout();
}

fn command_loop(input_fd: i32, output_fd: i32) {
    while let Some(line) = read_command(|| die!(raw "Input error")) {
        if line == b"capabilities" {
            reply("*connect\n\n");
        } else if line.starts_with(b"connect ") {
            reply("\n");
            if bidirectional_transfer_loop(input_fd, output_fd) != 0 {
                die!("Copying data between file descriptors failed");
            }
            return;
        } else {
            die!("Bad command: {}", b(&line));
        }
    }
}

/// URL syntax:
///
/// - `fd::<inoutfd>[/<anything>]`: Read/write socket pair `<inoutfd>`.
/// - `fd::<infd>,<outfd>[/<anything>]`: Read pipe `<infd>` and write pipe
///   `<outfd>`.
///
/// `[foo]` indicates `foo` is optional. `<anything>` is any string.
///
/// The data output to `<outfd>`/`<inoutfd>` should be passed unmolested to
/// git-receive-pack/git-upload-pack/git-upload-archive and output of
/// git-receive-pack/git-upload-pack/git-upload-archive should be passed
/// unmolested to `<infd>`/`<inoutfd>`.
fn parse_url(url: &[u8]) -> Option<(i32, i32)> {
    let (input_fd, end) = strtoul(url);
    match url.get(end) {
        _ if end == 0 => None,
        None | Some(b'/') => Some((input_fd, input_fd)),
        Some(b',') => {
            let rest = &url[end + 1..];
            let (output_fd, end) = strtoul(rest);
            (end != 0 && matches!(rest.get(end), None | Some(b'/'))).then_some((input_fd, output_fd))
        }
        Some(_) => None,
    }
}

/// `(int)strtoul()` and the length of the number.
fn strtoul(text: &[u8]) -> (i32, usize) {
    let (value, len) = crate::cstdlib::strtoumax(text);
    (value as i32, len)
}

pub fn cmd_remote_fd(args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    if let Some(prefix) = prefix {
        BUG!("unexpected prefix in builtin: {}", b(prefix));
    }
    show_usage_if_asked(&args, USAGE);
    let [_, _, url] = &args[..] else { usagef!("{}", USAGE) };
    let Some((input_fd, output_fd)) = parse_url(url) else { die!("Bad URL syntax") };
    command_loop(input_fd, output_fd);
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(parse_url(b"3"), Some((3, 3)));
        assert_eq!(parse_url(b"3/x,y"), Some((3, 3)));
        assert_eq!(parse_url(b"3,4/x"), Some((3, 4)));
        for bad in [&b""[..], b"x", b"3x", b"3,", b"3,4x", b"3,x"] {
            assert_eq!(parse_url(bad), None);
        }
    }
}
