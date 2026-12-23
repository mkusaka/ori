//! `git upload-archive`. Ported from builtin/upload-archive.c, which is
//! Copyright (c) 2006 Franck Bui-Huu

use crate::archive::{init_archivers, write_archive};
use crate::pkt_line::{LARGE_PACKET_MAX, packet_flush, packet_read_line, packet_write_fmt};
use crate::repository::{Repository, the_repository};
use crate::run_command::{ChildProcess, finish_command, start_command};
use crate::setup::enter_repo;
use crate::usage::{b, errno, show_usage_if_asked, strerror};
use crate::write_or_die::write_or_die;

const USAGE: &str = "git upload-archive <repository>";

const DEADCHILD: &str = "git upload-archive: archiver died with error";

const MAX_ARGS: usize = 64;

pub fn cmd_upload_archive_writer(
    args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    show_usage_if_asked(&args, USAGE);
    let [_, dir] = &args[..] else { usagef!("{}", USAGE) };
    if enter_repo(the_repository(), dir, 0).is_none() {
        die!("'{}' does not appear to be a git repository", b(dir));
    }
    init_archivers();

    // put received options in sent_argv[]
    let mut sent_argv = vec![b"git-upload-archive".to_vec()];
    // Until we get a flush.
    while let Some(buf) = packet_read_line(0) {
        if sent_argv.len() > MAX_ARGS {
            die!("Too many options (>{})", MAX_ARGS - 1);
        }
        // Text ends at a NUL, as in C.
        let text = buf.split(|&c| c == 0).next().unwrap_or_default();
        let Some(arg) = text.strip_prefix(b"argument ") else { die!("'argument' token or flush expected") };
        sent_argv.push(arg.to_vec());
    }

    // parse all options sent by the client
    write_archive(sent_argv, prefix, Some(the_repository()), None, true)
}

/// `send_sideband()`; private until sideband.c is ported.
fn send_sideband(fd: i32, band: u8, data: &[u8]) {
    for chunk in data.chunks(LARGE_PACKET_MAX - 5) {
        let mut packet = format!("{:04x}", chunk.len() + 5).into_bytes();
        packet.push(band);
        packet.extend_from_slice(chunk);
        write_or_die(fd, &packet);
    }
}

fn error_clnt(msg: &str) -> ! {
    send_sideband(1, 3, msg.as_bytes());
    die!("sent error to the client: {}", msg);
}

/// Passes on what there is to read. Returns 0 at the end and -1 on error.
fn process_input(child_fd: i32, band: u8) -> isize {
    let mut buf = [0u8; 16384];
    // SAFETY: the buffer is writable for its whole length.
    let sz = unsafe { libc::read(child_fd, buf.as_mut_ptr().cast(), buf.len()) };
    if sz < 0 {
        if !matches!(errno(), libc::EAGAIN | libc::EINTR) {
            error_clnt(&format!("read error: {}\n", strerror(errno())));
        }
        return sz;
    }
    send_sideband(1, band, &buf[..sz as usize]);
    sz
}

pub fn cmd_upload_archive(
    args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    if let Some(prefix) = prefix {
        BUG!("unexpected prefix in builtin: {}", b(prefix));
    }
    show_usage_if_asked(&args, USAGE);

    // Set up sideband subprocess.
    //
    // We (parent) monitor and read from child, sending its fd#1 and fd#2
    // multiplexed out to our fd#1.  If the child dies, we tell the other
    // end over channel #3.
    let mut writer = ChildProcess::new();
    (writer.out, writer.err) = (-1, -1);
    writer.git_cmd = true;
    writer.arg("upload-archive--writer");
    writer.args.extend_from_slice(&args[1..]);
    if start_command(&mut writer) != 0 {
        let err = errno();
        packet_write_fmt(1, format_args!("NACK unable to spawn subprocess\n"));
        die!("upload-archive: {}", strerror(err));
    }

    packet_write_fmt(1, format_args!("ACK\n"));
    packet_flush(1);

    loop {
        let mut pfd = [writer.out, writer.err].map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 });
        // SAFETY: there are two valid entries.
        if unsafe { libc::poll(pfd.as_mut_ptr(), 2, -1) } < 0 {
            if errno() != libc::EINTR {
                error_errno!("poll failed resuming");
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
            continue;
        }
        // Status stream ready
        if pfd[1].revents & libc::POLLIN != 0 && process_input(pfd[1].fd, 2) != 0 {
            continue;
        }
        // Data stream ready
        if pfd[0].revents & libc::POLLIN != 0 && process_input(pfd[0].fd, 1) != 0 {
            continue;
        }
        if finish_command(&mut writer) != 0 {
            error_clnt(DEADCHILD);
        }
        packet_flush(1);
        break;
    }
    0
}
