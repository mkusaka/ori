//! `git mailsplit`. Ported from builtin/mailsplit.c.
//!
//! Totally braindamaged mbox splitter program.
//!
//! It just splits a mbox into a list of files: "0001" "0002" ..
//! so you can process them further from there.

use crate::cstdlib::strtol;
use crate::ctype::{isdigit, isspace};
use crate::dir::read_dir;
use crate::repository::Repository;
use crate::stdio::{self, Stream, stdin};
use crate::strbuf::getwholeline;
use crate::string_list::StringList;
use crate::usage::{b, errno, show_usage_if_asked};
use crate::wrapper::{fopen_read, s_isdir, stat, xopen};
use std::cmp::Ordering;

const USAGE: &str = "git mailsplit [-d<prec>] [-f<n>] [-b] [--keep-cr] -o<directory> [(<mbox>|<Maildir>)...]";

fn is_from_line(line: &[u8]) -> bool {
    if line.len() < 20 || !line.starts_with(b"From ") {
        return false;
    }
    // The last colon, not counting the last two bytes.
    let Some(colon) = line[5..line.len() - 2].iter().rposition(|&c| c == b':').map(|i| i + 5) else { return false };
    if ![colon - 4, colon - 2, colon - 1, colon + 1, colon + 2]
        .iter()
        .all(|&i| line.get(i).is_some_and(|&c| isdigit(c)))
    {
        return false;
    }
    // year; anything after 1990 is
    // close enough
    strtol(&line[colon + 3..]).0 > 90
}

fn is_gtfrom(buf: &[u8]) -> bool {
    let ngt = buf.iter().take_while(|&&c| c == b'>').count();
    ngt > 0 && buf[ngt..].starts_with(b"From ")
}

struct Splitter<'a> {
    dir: &'a [u8],
    allow_bare: bool,
    keep_cr: bool,
    mboxrd: bool,
    nr_prec: usize,
    /// the number of the last message written
    nr: i32,
    /// the line that was read last
    buf: Vec<u8>,
}

impl Splitter<'_> {
    /// Called with the first line (potentially partial)
    /// already in `buf` -- normally that should begin with
    /// the Unix "From " line.  Write it into the next
    /// file. Returns whether the mailbox has ended.
    fn split_one(&mut self, mbox: &mut Stream, allow_bare: bool) -> bool {
        self.nr += 1;
        let name = xstrfmt!("{}/{:0width$}", b(self.dir), self.nr, width = self.nr_prec);
        let is_bare = !is_from_line(&self.buf);
        if is_bare && !allow_bare {
            eprintf!("corrupt mailbox\n");
            stdio::exit(1);
        }
        let fd = xopen(&name, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL, 0o666);
        let output = Stream::from_fd(fd).shared();
        // Copy it out, while searching for a line that begins with
        // "From " and having something that looks like a date format.
        let ended = loop {
            let buf = &mut self.buf;
            if !self.keep_cr && buf.ends_with(b"\r\n") {
                buf.truncate(buf.len() - 2);
                buf.push(b'\n');
            }
            if self.mboxrd && is_gtfrom(buf) {
                buf.remove(0);
            }
            output.borrow_mut().write(buf);
            if output.borrow().error() {
                die_errno!("cannot write output");
            }
            if !getwholeline(buf, mbox, b'\n') {
                if mbox.eof() {
                    break true;
                }
                die_errno!("cannot read mbox");
            }
            if !is_bare && is_from_line(buf) {
                break false; // done with one message
            }
        };
        output.borrow_mut().close_shared();
        ended
    }

    fn split_maildir(&mut self, maildir: &[u8]) -> bool {
        let Some(list) = maildir_list(maildir) else { return false };
        for item in list.strings() {
            let file = [maildir, b"/", item].concat();
            let Some(mut f) = fopen_read(&file) else {
                error_errno!("cannot open mail {}", b(&file));
                return false;
            };
            if !getwholeline(&mut self.buf, &mut f, b'\n') {
                error_errno!("cannot read mail {}", b(&file));
                return false;
            }
            self.split_one(&mut f, true);
            f.close();
        }
        true
    }

    fn split_mbox(&mut self, file: &[u8]) -> bool {
        if file == b"-" {
            return self.split_stream(&mut stdin(), None);
        }
        let Some(mut f) = fopen_read(file) else {
            error_errno!("cannot open mbox {}", b(file));
            return false;
        };
        let ret = self.split_stream(&mut f, Some(file));
        f.close();
        ret
    }

    /// `file` is the name to report, unless this is standard input.
    fn split_stream(&mut self, f: &mut Stream, file: Option<&[u8]>) -> bool {
        // SAFETY: isatty only inspects the descriptor.
        if unsafe { libc::isatty(f.fd()) } != 0 {
            warning!("reading patches from stdin/tty...");
        }

        let peek = loop {
            match f.getc() {
                Some(c) if isspace(c) => {}
                Some(c) => break c,
                None => {
                    if let Some(file) = file {
                        error!("empty mbox: '{}'", b(file));
                    }
                    // empty stdin is OK
                    return file.is_none();
                }
            }
        };
        f.ungetc(peek);

        if !getwholeline(&mut self.buf, f, b'\n') {
            // empty stdin is OK
            if let Some(file) = file {
                error!("cannot read mbox {}", b(file));
            }
            return file.is_none();
        }
        while !self.split_one(f, self.allow_bare) {}
        true
    }
}

fn maildir_list(path: &[u8]) -> Option<StringList> {
    let mut list = StringList::with_cmp(maildir_filename_cmp);
    for sub in ["cur", "new"] {
        let name = xstrfmt!("{}/{}", b(path), sub);
        let Some(dir) = read_dir(&name) else {
            if errno() == libc::ENOENT {
                continue;
            }
            error_errno!("cannot opendir {}", b(&name));
            return None;
        };
        for entry in dir.filter(|entry| entry.name.first() != Some(&b'.')) {
            list.insert(xstrfmt!("{}/{}", sub, b(&entry.name)));
        }
    }
    Some(list)
}

fn maildir_filename_cmp(mut a: &[u8], mut b: &[u8]) -> Ordering {
    while let (Some(&ca), Some(&cb)) = (a.first(), b.first()) {
        if isdigit(ca) && isdigit(cb) {
            let ((na, a_len), (nb, b_len)) = (strtol(a), strtol(b));
            // C returns the difference as an int.
            match na.wrapping_sub(nb) as i32 {
                _ if na == nb => {}
                diff => return diff.cmp(&0),
            }
            (a, b) = (&a[a_len..], &b[b_len..]);
        } else {
            if ca != cb {
                return ca.cmp(&cb);
            }
            (a, b) = (&a[1..], &b[1..]);
        }
    }
    a.first().cmp(&b.first())
}

pub fn cmd_mailsplit(args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    if prefix.is_some_and(|p| !p.is_empty()) {
        BUG!("unexpected prefix in builtin");
    }
    show_usage_if_asked(&args, USAGE);

    let mut splitter =
        Splitter { dir: b"", allow_bare: false, keep_cr: false, mboxrd: false, nr_prec: 4, nr: 0, buf: Vec::new() };
    let mut dir: Option<&[u8]> = None;
    let mut rest = &args[1..];
    while let Some((arg, after)) = rest.split_first() {
        // do flags here
        match &arg[..] {
            [b'-', b'd', prec @ ..] => match strtol(prec).0 as i32 {
                prec @ 3..10 => splitter.nr_prec = prec as usize,
                _ => usagef!("{}", USAGE),
            },
            [b'-', b'f', nr @ ..] => splitter.nr = strtol(nr).0 as i32,
            b"-b" => splitter.allow_bare = true,
            b"--keep-cr" => splitter.keep_cr = true,
            [b'-', b'o', name @ ..] if !name.is_empty() => dir = Some(name),
            b"--mboxrd" => splitter.mboxrd = true,
            b"--" => {
                rest = after; // -- marks end of options
                break;
            }
            [b'-', ..] => die!("unknown option: {}", b(arg)),
            _ => break,
        }
        rest = after;
    }

    let stdin_only = [b"-".to_vec()];
    splitter.dir = match (dir, rest) {
        // New usage: if no more argument, parse stdin
        (Some(dir), []) => {
            rest = &stdin_only;
            dir
        }
        (Some(dir), _) => dir,
        // Backwards compatibility: if no -o specified, accept
        // <mbox> <dir> or just <dir>
        (None, [dir]) => {
            rest = &stdin_only;
            dir
        }
        (None, [_, dir]) => {
            rest = &rest[..1];
            dir
        }
        _ => usagef!("{}", USAGE),
    };

    let first = splitter.nr;
    for arg in rest {
        let ok = if arg == b"-" {
            splitter.split_mbox(arg)
        } else {
            let Some(st) = stat(arg) else {
                error_errno!("cannot stat {}", b(arg));
                return 1;
            };
            if s_isdir(st.st_mode) { splitter.split_maildir(arg) } else { splitter.split_mbox(arg) }
        };
        if !ok {
            if arg == b"-" {
                error!("cannot split patches from stdin");
            } else {
                error!("cannot split patches from {}", b(arg));
            }
            return 1;
        }
    }
    printf!("{}\n", splitter.nr - first);
    0
}
