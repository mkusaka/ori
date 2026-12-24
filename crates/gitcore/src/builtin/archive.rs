//! `git archive`. Ported from builtin/archive.c, which is
//! Copyright (c) 2006 Franck Bui-Huu
//! Copyright (c) 2006 Rene Scharfe

use crate::archive::{archive_format_from_filename, init_archivers, write_archive};
use crate::connect::GitConnectService;
use crate::cstdlib::c_str;
use crate::parse_options::*;
use crate::pkt_line::*;
use crate::remote::remote_get;
use crate::repository::Repository;
use crate::sideband::SidebandType;
use crate::stdio;
use crate::transport::Transport;
use crate::usage::b;
use crate::wrapper::{close, xopen};
use std::cell::RefCell;

fn create_output_file(output_file: &[u8]) {
    let output_fd = xopen(output_file, libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC, 0o666);
    if output_fd != 1 {
        // SAFETY: takes no pointers.
        if unsafe { libc::dup2(output_fd, 1) } < 0 {
            die_errno!("could not redirect output");
        }
        close(output_fd);
    }
}

fn run_remote_archiver(args: &[Vec<u8>], remote: &[u8], exec: &[u8], name_hint: Option<&[u8]>) -> i32 {
    // Upstream crashes without a remote.
    let Some(remote) = remote_get(Some(remote)) else { die!("no such remote '{}'", b(remote)) };
    let mut transport = Transport::new(remote, None);
    let fd = transport.connect(GitConnectService::UploadArchive, exec);

    // Inject a fake --format field at the beginning of the
    // arguments, with the format inferred from our output
    // filename. This way explicit --format options can override
    // it.
    if let Some(format) = name_hint.and_then(archive_format_from_filename) {
        packet_write_fmt(fd[1], format_args!("argument --format={}\n", b(&format)));
    }
    for arg in args.iter().skip(1) {
        packet_write_fmt(fd[1], format_args!("argument {}\n", b(arg)));
    }
    packet_flush(fd[1]);

    let mut reader = PacketReader::new(fd[0], None, PACKET_READ_CHOMP_NEWLINE | PACKET_READ_DIE_ON_ERR_PACKET);
    if reader.read() != PacketReadStatus::Normal {
        die!("git archive: expected ACK/NAK, got a flush packet");
    }
    let line = c_str(reader.line().unwrap_or_default());
    if line != b"ACK" {
        if let Some(reason) = line.strip_prefix(b"NACK ") {
            die!("git archive: NACK {}", b(reason));
        }
        die!("git archive: protocol error");
    }
    if reader.read() != PacketReadStatus::Flush {
        die!("git archive: expected a flush");
    }

    // Now, start reading from fd[0] and spit it out to stdout
    let received = recv_sideband("archive", fd[0], 1);
    let disconnected = transport.disconnect();
    i32::from(received != SidebandType::Flush || disconnected != 0)
}

const PARSE_OPT_KEEP_ALL: u32 =
    PARSE_OPT_KEEP_DASHDASH | PARSE_OPT_KEEP_ARGV0 | PARSE_OPT_KEEP_UNKNOWN_OPT | PARSE_OPT_NO_INTERNAL_HELP;

pub fn cmd_archive(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: Option<&'static Repository>) -> i32 {
    let output: RefCell<OptString> = RefCell::new(None);
    let remote: RefCell<OptString> = RefCell::new(None);
    let exec: RefCell<OptString> = RefCell::new(Some(b"git-upload-archive".to_vec()));
    let local_opts = [
        opt_filename(b'o', "output", &output, "write the archive to this file"),
        opt_string(0, "remote", &remote, "repo", "retrieve the archive from remote repository <repo>"),
        opt_string(0, "exec", &exec, "command", "path to the remote git-upload-archive command"),
    ];
    parse_options(&mut args, prefix, &local_opts, &[] as &[&str], PARSE_OPT_KEEP_ALL);

    init_archivers();

    let output = output.take();
    if let Some(output) = &output {
        create_output_file(output);
    }
    if let Some(remote) = remote.take() {
        return run_remote_archiver(&args, &remote, &exec.take().unwrap_or_default(), output.as_deref());
    }
    stdio::buffer_lines_of_stderr();
    write_archive(args, prefix, repo, output.as_deref(), false)
}
