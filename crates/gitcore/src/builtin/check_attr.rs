//! `git check-attr`. Ported from builtin/check-attr.c.

use crate::attr::{
    AttrCheck, AttrValue, GitAttrDirection, git_all_attrs, git_attr, git_attr_set_direction, git_check_attr,
    set_git_attr_source,
};
use crate::config::repo_config;
use crate::environment::git_default_config;
use crate::object_name::repo_get_oid_tree;
use crate::parse_options::*;
use crate::quote::{quote_c_style, unquote_c_style};
use crate::repository::{Repository, the_repository};
use crate::setup::{prefix_path, setup_work_tree};
use crate::stdio::stdin;
use crate::strbuf;
use crate::usage::b;
use crate::write_or_die::maybe_flush_stdout_or_die;
use std::cell::{Cell, RefCell};

const USAGE: &[&str] = &[
    "git check-attr [--source <tree-ish>] [-a | --all | <attr>...] [--] <pathname>...",
    "git check-attr --stdin [-z] [--source <tree-ish>] [-a | --all | <attr>...]",
];

struct CheckAttr {
    repo: &'static Repository,
    prefix: Option<&'static [u8]>,
    nul_term_line: bool,
    collect_all: bool,
    check: AttrCheck,
}

impl CheckAttr {
    fn output_attr(&self, file: &[u8]) {
        for item in &self.check.items {
            let value = match &item.value {
                AttrValue::True => &b"set"[..],
                AttrValue::False => b"unset",
                AttrValue::Unset => b"unspecified",
                AttrValue::Value(value) => &value[..],
            };
            let name = b(item.attr.name());
            if self.nul_term_line {
                printf!("{}\0{}\0{}\0", b(file), name, b(value));
            } else {
                let mut quoted = Vec::new();
                quote_c_style(file, &mut quoted, 0);
                printf!("{}: {}: {}\n", b(&quoted), name, b(value));
            }
        }
    }

    fn check_attr(&mut self, file: &[u8]) {
        let full_path = prefix_path(self.repo, self.prefix, file);
        let index = self.repo.index();
        if self.collect_all {
            git_all_attrs(Some(&index), &full_path, &mut self.check);
        } else {
            git_check_attr(Some(&index), &full_path, &mut self.check);
        }
        self.output_attr(file);
    }

    fn check_attr_stdin_paths(&mut self) {
        let mut buf = Vec::new();
        let term = if self.nul_term_line { 0 } else { b'\n' };
        while strbuf::getdelim(&mut buf, &mut stdin(), term) {
            if !self.nul_term_line && buf.first() == Some(&b'"') {
                match unquote_c_style(&buf) {
                    Some((unquoted, _)) => buf = unquoted,
                    None => die!("line is badly quoted"),
                }
            }
            self.check_attr(strbuf::until_nul(&buf));
            maybe_flush_stdout_or_die("attribute to stdout");
        }
    }
}

pub fn cmd_check_attr(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let repo = the_repository();
    if !repo.is_bare() {
        setup_work_tree(repo);
    }

    repo_config(Some(repo), &mut |var, value, kvi| git_default_config(var, value, kvi));

    let [all_attrs, cached_attrs, stdin_paths, nul_term_line] = [const { Cell::new(false) }; 4];
    let source = RefCell::<OptString>::default();
    let options = [
        opt_bool(b'a', "all", &all_attrs, "report all attributes set on file"),
        opt_bool(0, "cached", &cached_attrs, "use .gitattributes only from the index"),
        opt_bool(0, "stdin", &stdin_paths, "read file names from stdin"),
        opt_bool(b'z', "", &nul_term_line, "terminate input and output records by a NUL character"),
        opt_string(0, "source", &source, "<tree-ish>", "which tree-ish to check attributes at"),
    ];
    let argc = parse_options(&mut args, prefix, &options, USAGE, PARSE_OPT_KEEP_DASHDASH);

    repo.settings_mut().command_requires_full_index = false;
    repo.read_index();

    if cached_attrs.get() {
        git_attr_set_direction(GitAttrDirection::Index);
    }

    let error_with_usage = |msg: &str| -> ! {
        error!("{}", msg);
        usage_with_options(USAGE, &options)
    };
    let (all_attrs, stdin_paths) = (all_attrs.get(), stdin_paths.get());

    // Process --all and/or attribute arguments:
    let (cnt, filei) = match args.iter().position(|arg| arg == b"--") {
        Some(1..) if all_attrs => error_with_usage("Attributes and --all both specified"),
        doubledash if all_attrs => (0, doubledash.map_or(0, |_| 1)),
        Some(0) => error_with_usage("No attribute specified"),
        Some(doubledash) => (doubledash, doubledash + 1),
        None if argc == 0 => error_with_usage("No attribute specified"),
        // Treat all arguments as attribute names.
        None if stdin_paths => (argc, argc),
        // Treat exactly one argument as an attribute name.
        None => (1, 1),
    };

    // Check file argument(s):
    if stdin_paths && filei < argc {
        error_with_usage("Can't specify files with --stdin");
    }
    if !stdin_paths && filei >= argc {
        error_with_usage("No file specified");
    }

    let mut check = AttrCheck::new();
    for arg in &args[..cnt] {
        let Some(attr) = git_attr(arg) else { return error!("{}: not a valid attribute name", b(arg)) };
        check.append(attr);
    }

    if let Some(source) = &*source.borrow() {
        if repo_get_oid_tree(repo, source).is_none() {
            die!("{}: not a valid tree-ish source", b(source));
        }
        set_git_attr_source(source);
    }

    let mut check = CheckAttr { repo, prefix, nul_term_line: nul_term_line.get(), collect_all: all_attrs, check };
    if stdin_paths {
        check.check_attr_stdin_paths();
    } else {
        args[filei..].iter().for_each(|file| check.check_attr(file));
        maybe_flush_stdout_or_die("attribute to stdout");
    }
    0
}
