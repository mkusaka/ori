//! `git ls-tree`. Ported from builtin/ls-tree.c.
//
// Copyright (C) Linus Torvalds, 2005

use crate::config::repo_config;
use crate::environment::{DEFAULT_ABBREV, git_default_config};
use crate::hash::ObjectId;
use crate::object::ObjectType;
use crate::object_name::{GET_OID_HASH_ANY, repo_find_unique_abbrev, repo_get_oid_with_flags};
use crate::parse_options::*;
use crate::parse_options_cb::opt_abbrev;
use crate::path::relative_path;
use crate::pathspec::{
    PATHSPEC_ALL_MAGIC, PATHSPEC_FROMTOP, PATHSPEC_LITERAL, PATHSPEC_PREFER_CWD, Pathspec, parse_pathspec,
};
use crate::quote::{quote_c_style, write_name_quoted_relative};
use crate::repository::{Repository, the_repository};
use crate::stdio::stdout;
use crate::strbuf::{expand_bad_format, expand_literal, expand_step};
use crate::tree::{ReadTree, parse_tree_indirect, read_tree};
use crate::usage::b;
use std::cell::{Cell, RefCell};

const USAGE: &[&str] = &["git ls-tree [<options>] <tree-ish> [<path>...]"];

fn expand_objectsize(line: &mut Vec<u8>, oid: &ObjectId, type_: ObjectType, padded: bool) {
    let size = match type_ {
        ObjectType::Blob => match the_repository().objects().object_info(oid) {
            Some((_, size)) => size.to_string(),
            None => die!("could not get object info about '{}'", oid),
        },
        _ => "-".to_owned(),
    };
    let width = if padded { 7 } else { 0 };
    addf!(*line, "{:>width$}", size);
}

const LS_RECURSIVE: u32 = 1 << 0;
const LS_TREE_ONLY: u32 = 1 << 1;
const LS_SHOW_TREES: u32 = 1 << 2;

struct LsTreeOptions<'a> {
    null_termination: bool,
    abbrev: i32,
    ls_options: u32,
    pathspec: Pathspec,
    prefix: Option<&'a [u8]>,
    format: Option<&'a [u8]>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Default,
    Long,
    NameOnly,
    NameStatus,
    ObjectOnly,
}

/// The formats that are shown without expanding them.
const FORMATS: [(Mode, &[u8]); 4] = [
    (Mode::Default, b"%(objectmode) %(objecttype) %(objectname)%x09%(path)"),
    (Mode::Long, b"%(objectmode) %(objecttype) %(objectname) %(objectsize:padded)%x09%(path)"),
    (Mode::NameOnly, b"%(path)"),
    (Mode::ObjectOnly, b"%(objectname)"),
];

impl LsTreeOptions<'_> {
    fn show_recursive(&self, base: &[u8], pathname: &[u8]) -> bool {
        self.ls_options & LS_RECURSIVE != 0
            || self.pathspec.items.iter().any(|item| {
                let spec = item.match_.strip_prefix(base).and_then(|spec| spec.strip_prefix(pathname));
                spec.is_some_and(|rest| rest.starts_with(b"/"))
            })
    }

    fn show_tree_fmt(&self, oid: &ObjectId, base: &mut Vec<u8>, pathname: &[u8], mode: u32) {
        let type_ = ObjectType::from_mode(mode);
        let mut format = self.format.unwrap_or_default();
        let mut sb = Vec::new();
        while expand_step(&mut sb, &mut format) {
            let len = expand_literal(&mut sb, format);
            if let Some(rest) = format.strip_prefix(b"%") {
                sb.push(b'%');
                format = rest;
            } else if len != 0 {
                format = &format[len..];
            } else if let Some(rest) = format.strip_prefix(b"(objectmode)") {
                addf!(sb, "{:06o}", mode);
                format = rest;
            } else if let Some(rest) = format.strip_prefix(b"(objecttype)") {
                sb.extend_from_slice(type_.name().as_bytes());
                format = rest;
            } else if let Some(rest) = format.strip_prefix(b"(objectsize:padded)") {
                expand_objectsize(&mut sb, oid, type_, true);
                format = rest;
            } else if let Some(rest) = format.strip_prefix(b"(objectsize)") {
                expand_objectsize(&mut sb, oid, type_, false);
                format = rest;
            } else if let Some(rest) = format.strip_prefix(b"(objectname)") {
                sb.extend_from_slice(self.abbrev(oid).as_bytes());
                format = rest;
            } else if let Some(rest) = format.strip_prefix(b"(path)") {
                let baselen = base.len();
                base.extend_from_slice(pathname);
                let name = relative_path(base, self.prefix);
                if self.null_termination {
                    sb.extend_from_slice(&name);
                } else {
                    quote_c_style(&name, &mut sb, 0);
                }
                base.truncate(baselen);
                format = rest;
            } else {
                expand_bad_format(format, "ls-tree");
            }
        }
        sb.push(if self.null_termination { 0 } else { b'\n' });
        stdout().write(&sb);
    }

    fn abbrev(&self, oid: &ObjectId) -> String {
        repo_find_unique_abbrev(the_repository(), oid, self.abbrev)
    }

    fn show_name(&self, base: &mut Vec<u8>, pathname: &[u8]) {
        let baselen = base.len();
        base.extend_from_slice(pathname);
        if self.null_termination {
            printf!("{}\0", b(&relative_path(base, self.prefix)));
        } else {
            write_name_quoted_relative(base, self.prefix, &mut stdout(), b'\n');
        }
        base.truncate(baselen);
    }

    /// `show` is `None` for a format that has to be expanded.
    fn show_tree(
        &self,
        show: Option<Mode>,
        oid: &ObjectId,
        base: &mut Vec<u8>,
        pathname: &[u8],
        mode: u32,
    ) -> ReadTree {
        let type_ = ObjectType::from_mode(mode);
        let mut ret = ReadTree::Continue;
        if type_ == ObjectType::Blob {
            if self.ls_options & LS_TREE_ONLY != 0 {
                return ret;
            }
        } else if type_ == ObjectType::Tree && self.show_recursive(base, pathname) {
            ret = ReadTree::Recurse;
            if self.ls_options & LS_SHOW_TREES == 0 {
                return ret;
            }
        }
        match show {
            None => self.show_tree_fmt(oid, base, pathname, mode),
            Some(Mode::NameOnly | Mode::NameStatus) => self.show_name(base, pathname),
            Some(Mode::ObjectOnly) => {
                printf!("{}{}", self.abbrev(oid), if self.null_termination { '\0' } else { '\n' });
            }
            Some(Mode::Default) => {
                printf!("{:06o} {} {}\t", mode, type_.name(), self.abbrev(oid));
                self.show_name(base, pathname);
            }
            Some(Mode::Long) => {
                let size = match type_ {
                    ObjectType::Blob => {
                        let info = the_repository().objects().object_info(oid);
                        info.map_or("BAD".to_owned(), |(_, size)| size.to_string())
                    }
                    _ => "-".to_owned(),
                };
                printf!("{:06o} {} {} {:>7}\t", mode, type_.name(), self.abbrev(oid), size);
                self.show_name(base, pathname);
            }
        }
        ret
    }
}

pub fn cmd_ls_tree(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let r = the_repository();
    let ls_options = Cell::new(0u32);
    let (full_tree, null_termination) = (Cell::new(false), Cell::new(false));
    let full_name = Cell::new(prefix.is_none_or(<[u8]>::is_empty));
    let cmdmode = Cell::new(Mode::Default);
    let format: RefCell<OptString> = RefCell::default();
    let abbrev = Cell::new(0i32);
    let options = [
        opt_bit(b'd', "", &ls_options, "only show trees", LS_TREE_ONLY),
        opt_bit(b'r', "", &ls_options, "recurse into subtrees", LS_RECURSIVE),
        opt_bit(b't', "", &ls_options, "show trees when recursing", LS_SHOW_TREES),
        opt_bool(b'z', "", &null_termination, "terminate entries with NUL byte"),
        opt_cmdmode(b'l', "long", &cmdmode, "include object size", Mode::Long),
        opt_cmdmode(0, "name-only", &cmdmode, "list only filenames", Mode::NameOnly),
        opt_cmdmode(0, "name-status", &cmdmode, "list only filenames", Mode::NameStatus),
        opt_cmdmode(0, "object-only", &cmdmode, "list only objects", Mode::ObjectOnly),
        opt_bool(0, "full-name", &full_name, "use full path names"),
        opt_bool(0, "full-tree", &full_tree, "list entire tree; not just current directory (implies --full-name)"),
        opt_string(0, "format", &format, "format", "format to use for the output").flags(PARSE_OPT_NONEG),
        opt_abbrev(&abbrev, || DEFAULT_ABBREV.get()),
    ];
    repo_config(Some(r), &mut |var, value, kvi| git_default_config(var, value, kvi));
    let argc = parse_options(&mut args, prefix, &options, USAGE, 0);

    let prefix = prefix.filter(|_| !full_tree.get());
    let cmdmode = cmdmode.get();
    let mut ls_options = ls_options.get();
    // -d -r should imply -t, but -d by itself should not have to.
    if ls_options & (LS_TREE_ONLY | LS_RECURSIVE) == LS_TREE_ONLY | LS_RECURSIVE {
        ls_options |= LS_SHOW_TREES;
    }

    let format = format.borrow();
    if format.is_some() && cmdmode != Mode::Default {
        usage_msg_opt(format_args!("--format can't be combined with other format-altering options"), USAGE, &options);
    }
    if argc < 1 {
        usage_with_options(USAGE, &options);
    }
    let Ok(oid) = repo_get_oid_with_flags(r, &args[0], GET_OID_HASH_ANY) else {
        die!(raw "Not a valid object name {}", b(&args[0]));
    };

    // show_recursive() rolls its own matching code and is
    // generally ignorant of 'struct pathspec'. The magic mask
    // cannot be lifted until it is converted to use
    // match_pathspec() or tree_entry_interesting()
    let mut pathspec = parse_pathspec(
        PATHSPEC_ALL_MAGIC & !(PATHSPEC_FROMTOP | PATHSPEC_LITERAL),
        PATHSPEC_PREFER_CWD,
        prefix,
        &args[1..],
    );
    for item in &mut pathspec.items {
        item.nowildcard_len = item.match_.len();
    }
    pathspec.has_wildcard = false;
    let Some(tree) = parse_tree_indirect(r, &oid) else { die!("not a tree object") };

    // Expanding a format is slower, so take the fast path if possible.
    let show = match format.as_deref() {
        None => Some(cmdmode),
        Some(format) => FORMATS.iter().find(|(_, fmt)| *fmt == format).map(|(mode, _)| *mode),
    };
    let options = LsTreeOptions {
        null_termination: null_termination.get(),
        abbrev: abbrev.get(),
        ls_options,
        pathspec,
        prefix: prefix.filter(|_| !full_name.get()),
        format: format.as_deref(),
    };
    let ret = read_tree(r, tree, &options.pathspec, &mut |oid, base, pathname, mode| {
        options.show_tree(show, oid, base, pathname, mode)
    });
    i32::from(ret != 0)
}
