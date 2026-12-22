//! "diff --no-index" support. Ported from diff-no-index.c.
//!
//! Copyright (c) 2007 by Johannes Schindelin
//! Copyright (c) 2008 by Junio C Hamano

use crate::abspath::prefix_filename;
use crate::diff::*;
use crate::diffcore::{DiffFilespec, FileData, diff_queue};
use crate::dir::{get_dtype, match_leading_pathspec, read_dir};
use crate::hash::HashAlgo;
use crate::object::{S_IFLNK, S_IFMT, create_ce_mode, s_isdir};
use crate::parse_options::*;
use crate::pathspec::*;
use crate::strbuf;
use crate::usage::b;
use crate::wrapper::{close, lstat, stat, xopen};
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::rc::Rc;

/// The sorted names in a directory; `None` after an error.
fn read_directory_contents(path: &[u8], pathspec: Option<&Pathspec>, match_: &[u8]) -> Option<BTreeSet<Vec<u8>>> {
    let Some(dir) = read_dir(path) else {
        error!("Could not open directory {}", b(path));
        return None;
    };
    let mut dir_path = path.to_vec();
    strbuf::complete(&mut dir_path, b'/');
    let is_wanted = |e: &crate::dir::DirEntry| {
        pathspec.is_none_or(|pathspec| {
            let is_dir = get_dtype(e, &dir_path, false) == libc::DT_DIR;
            match_leading_pathspec(None, pathspec, &[match_, &e.name].concat(), 0, None, is_dir) != 0
        })
    };
    Some(dir.filter(is_wanted).map(|e| e.name).collect())
}

/// For paths given on the command-line we treat "-" as stdin and named
/// pipes and symbolic links to named pipes specially.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Special {
    None,
    Stdin,
    Pipe,
}

/// A path to compare. Stdin should be "(standard input)" or something, but it
/// will probably expose many more breakages in the way no-index code
/// is bolted onto the diff callchain.
#[derive(Clone)]
struct Path {
    name: Vec<u8>,
    is_stdin: bool,
}

/// One side of a comparison
#[derive(Clone, Copy)]
struct Side<'a> {
    name: Option<&'a [u8]>,
    mode: u32,
    special: Special,
}

const ABSENT: Side<'static> = Side { name: None, mode: 0, special: Special::None };

fn is_fifo(mode: u32) -> bool {
    mode & S_IFMT == u32::from(libc::S_IFIFO)
}

/// `get_mode()`. `path` is absent if the file only exists on the other side.
/// Paths can only be special if we're not recursing.
fn get_side<'a>(path: Option<&'a Path>, recursing: bool) -> Option<Side<'a>> {
    let Some(path) = path else { return Some(ABSENT) };
    let mut side = Side { name: Some(&path.name), mode: 0, special: Special::None };
    if path.name == b"/dev/null" {
        // not there
    } else if path.is_stdin {
        side.mode = create_ce_mode(0o666);
        side.special = Special::Stdin;
    } else {
        let Some(st) = lstat(&path.name) else {
            error!("Could not access '{}'", b(&path.name));
            return None;
        };
        side.mode = u32::from(st.st_mode);
    }
    // For paths on the command-line treat named pipes and symbolic
    // links that resolve to a named pipe specially.
    let leads_to_fifo =
        || side.mode & S_IFMT == S_IFLNK && stat(&path.name).is_some_and(|st| is_fifo(u32::from(st.st_mode)));
    if !recursing && (is_fifo(side.mode) || leads_to_fifo()) {
        side.mode = create_ce_mode(0o666);
        side.special = Special::Pipe;
    }
    Some(side)
}

fn populate_from(s: &DiffFilespec, buf: Vec<u8>) {
    s.size.set(buf.len() as u64);
    *s.data.borrow_mut() = Some(Rc::new(FileData::Owned(buf)));
    s.is_stdin.set(true);
}

fn noindex_filespec(algop: HashAlgo, side: &Side<'_>) -> Rc<DiffFilespec> {
    let s = DiffFilespec::new(side.name.unwrap_or(b"/dev/null"));
    s.fill(&algop.null_oid(), false, side.mode);
    let mut buf = Vec::new();
    match side.special {
        Special::Stdin => {
            if strbuf::read(&mut buf, 0, 0) < 0 {
                die_errno!("error while reading from stdin");
            }
            populate_from(&s, buf);
        }
        Special::Pipe => {
            let path = s.path();
            let fd = xopen(&path, libc::O_RDONLY, 0);
            if strbuf::read(&mut buf, fd, 0) < 0 {
                die_errno!("error while reading from '{}'", b(&path));
            }
            close(fd);
            populate_from(&s, buf);
        }
        Special::None => {}
    }
    s
}

/// The entry `name` of a directory, and where it is relative to the root of the
/// comparison (if that matters).
fn descend(dir: &[u8], name: &[u8], match_: &[u8]) -> (Path, Vec<u8>) {
    let mut path = dir.to_vec();
    strbuf::complete(&mut path, b'/');
    path.extend_from_slice(name);
    (Path { name: path, is_stdin: false }, [match_, name, b"/"].concat())
}

/// Returns false after an error.
fn queue_diff(
    o: &mut DiffOptions,
    algop: HashAlgo,
    paths: [Option<&Path>; 2],
    recursing: bool,
    ps: Option<&Pathspec>,
    ps_match: [&[u8]; 2],
) -> bool {
    let Some(mut side1) = get_side(paths[0], recursing) else { return false };
    let Some(mut side2) = get_side(paths[1], recursing) else { return false };

    if side1.mode != 0 && side2.mode != 0 && s_isdir(side1.mode) != s_isdir(side2.mode) {
        let (mut d1, mut d2);
        if s_isdir(side1.mode) {
            // 2 is file that is created
            d1 = noindex_filespec(algop, &ABSENT);
            d2 = noindex_filespec(algop, &side2);
            side2 = ABSENT;
        } else {
            // 1 is file that is deleted
            d1 = noindex_filespec(algop, &side1);
            d2 = noindex_filespec(algop, &ABSENT);
            side1 = ABSENT;
        }
        // emit that file
        if o.flags.reverse_diff {
            std::mem::swap(&mut d1, &mut d2);
        }
        diff_queue(&mut o.queue, d1, d2);

        // and then let the entire directory be created or deleted
    }

    if !s_isdir(side1.mode) && !s_isdir(side2.mode) {
        if o.flags.reverse_diff {
            std::mem::swap(&mut side1, &mut side2);
        }
        let d1 = noindex_filespec(algop, &side1);
        let d2 = noindex_filespec(algop, &side2);
        diff_queue(&mut o.queue, d1, d2);
        return true;
    }

    let contents = |side: &Side<'_>, match_: &[u8]| match side.name {
        Some(name) => read_directory_contents(name, ps, match_),
        None => Some(BTreeSet::new()),
    };
    let Some(p1) = contents(&side1, ps_match[0]) else { return false };
    let Some(p2) = contents(&side2, ps_match[1]) else { return false };
    let (mut p1, mut p2) = (p1.iter().peekable(), p2.iter().peekable());
    loop {
        let comp = match (p1.peek(), p2.peek()) {
            (None, None) => return true,
            (None, _) => Ordering::Greater,
            (_, None) => Ordering::Less,
            (Some(n1), Some(n2)) => n1.cmp(n2),
        };
        let n1 = if comp.is_le() { p1.next() } else { None };
        let n2 = if comp.is_ge() { p2.next() } else { None };
        let below = |side: &Side<'_>, name: Option<&Vec<u8>>, match_: &[u8]| {
            name.map(|name| descend(side.name.unwrap_or_default(), name, match_))
        };
        let n1 = below(&side1, n1, ps_match[0]);
        let n2 = below(&side2, n2, ps_match[1]);
        let paths = [&n1, &n2].map(|n| n.as_ref().map(|(path, _)| path));
        // Nothing is there to be matched below an absent directory.
        let matches = [(&n1, ps_match[0]), (&n2, ps_match[1])].map(|(n, m)| n.as_ref().map_or(m, |(_, m)| &m[..]));
        if !queue_diff(o, algop, paths, true, ps, matches) {
            return false;
        }
    }
}

/// append basename of F to D
fn append_basename(dir: &[u8], file: &[u8]) -> Vec<u8> {
    let end = dir.iter().rposition(|&c| c != b'/').map_or(0, |p| p + 1);
    let tail = file.iter().rposition(|&c| c == b'/').map_or(file, |p| &file[p + 1..]);
    [&dir[..end], b"/", tail].concat()
}

/// DWIM "diff D F" into "diff D/F F" and "diff F D" into "diff F D/F"
/// Note that we append the basename of F to D/, so "diff a/b/file D"
/// becomes "diff a/b/file D/file", not "diff a/b/file D/a/b/file".
///
/// Return true if both paths are directories, false otherwise.
fn fixup_paths(path: &mut [Path; 2]) -> bool {
    let mode = |path: &Path| match path.is_stdin {
        true => 0,
        false => stat(&path.name).map_or(0, |st| u32::from(st.st_mode)),
    };
    let modes = [mode(&path[0]), mode(&path[1])];
    let isdir = modes.map(s_isdir);
    let ispipe = modes.map(is_fifo);

    if path[0].is_stdin && isdir[1] || isdir[0] && path[1].is_stdin {
        die!("cannot compare stdin to a directory");
    }
    if isdir[0] && ispipe[1] || ispipe[0] && isdir[1] {
        die!("cannot compare a named pipe to a directory");
    }

    // if both paths are directories, we will enable pathspecs
    if isdir[0] && isdir[1] {
        return true;
    }
    if isdir[0] {
        path[0].name = append_basename(&path[0].name, &path[1].name);
    } else if isdir[1] {
        path[1].name = append_basename(&path[1].name, &path[0].name);
    }
    false
}

const DIFF_NO_INDEX_USAGE: &[&str] = &["git diff --no-index [<options>] <path> <path> [<pathspec>...]"];

/// Returns the exit code.
pub fn diff_no_index(
    diffopt: DiffOptions,
    prefix: Option<&'static [u8]>,
    algop: HashAlgo,
    implicit_no_index: bool,
    mut args: Vec<Vec<u8>>,
) -> i32 {
    let diffopt = RefCell::new(diffopt);
    let mut pathspec = None;
    let no_index = Cell::new(0);
    let mut paths;
    {
        let own = [opt_bool(0, "no-index", &no_index, "").flags(PARSE_OPT_NONEG | PARSE_OPT_HIDDEN)];
        let options = parse_options_concat(&own, &add_diff_options(&diffopt));
        let argc = parse_options(&mut args, prefix, &options, DIFF_NO_INDEX_USAGE, 0);
        if argc < 2 {
            if implicit_no_index {
                warning!("Not a git repository. Use --no-index to compare two paths outside a working tree");
            }
            usage_with_options(DIFF_NO_INDEX_USAGE, &options);
        }
        paths = [&args[0], &args[1]].map(|p| {
            // stdin should be spelled as "-"; if you have
            // path that is "-", spell it as "./-".
            let is_stdin = p == b"-";
            let name = if is_stdin || prefix.is_none() { p.clone() } else { prefix_filename(prefix, p) };
            Path { name, is_stdin }
        });

        if fixup_paths(&mut paths) {
            let flags = PATHSPEC_PREFER_FULL | PATHSPEC_NO_REPOSITORY;
            let ps = parse_pathspec(PATHSPEC_FROMTOP | PATHSPEC_ATTR, flags, None, &args[2..]);
            pathspec = (ps.nr() != 0).then_some(ps);
        } else if argc > 2 {
            warning!("Limiting comparison with pathspecs is only supported if both paths are directories.");
            usage_with_options(DIFF_NO_INDEX_USAGE, &options);
        }
    }

    let mut opt = diffopt.into_inner();
    opt.skip_stat_unmatch = 1;
    if opt.output_format == 0 {
        opt.output_format = DIFF_FORMAT_PATCH;
    }
    opt.flags.no_index = true;
    opt.flags.relative_name = true;
    opt.prefix = prefix.map(<[u8]>::to_vec);
    diff_setup_done(&mut opt);

    setup_diff_pager(&opt);
    opt.flags.exit_with_status = true;

    let sides = [Some(&paths[0]), Some(&paths[1])];
    if !queue_diff(&mut opt, algop, sides, false, pathspec.as_ref(), [b"", b""]) {
        return 1;
    }
    diff_set_mnemonic_prefix(&mut opt, b"1/", b"2/");
    diffcore_std(&mut opt);
    diff_flush(&mut opt);

    // The return code for --no-index imitates diff(1):
    // 0 = no changes, 1 = changes, else error
    diff_result_code(&opt)
}
