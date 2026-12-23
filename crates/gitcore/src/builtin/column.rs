//! `git column`. Ported from builtin/column.c.

use crate::column::*;
use crate::config::repo_config;
use crate::pager::{pager_in_use, term_columns};
use crate::parse_options::*;
use crate::parse_options_cb::opt_column;
use crate::repository::{Repository, the_repository};
use crate::stdio::stdin;
use crate::strbuf;
use std::cell::{Cell, RefCell};

const USAGE: &[&str] = &["git column [<options>]"];

pub fn cmd_column(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    // This one is special and must be the first one
    let command = args.get(1).and_then(|a| a.strip_prefix(b"--command=")).map(<[u8]>::to_vec);
    let mut configured = 0;
    repo_config(Some(the_repository()), &mut |var, value, _| {
        git_column_config(var, value, command.as_deref(), &mut configured)
    });

    let colopts = Cell::new(configured);
    let real_command: RefCell<OptString> = RefCell::default();
    let (width, padding) = (Cell::new(0), Cell::new(1));
    let indent: RefCell<OptString> = RefCell::default();
    let nl: RefCell<OptString> = RefCell::default();
    let options = [
        opt_string(0, "command", &real_command, "name", "lookup config vars"),
        opt_column(0, "mode", "layout to use", |_, arg, unset| {
            let mut value = colopts.get();
            let ret = parseopt_column_callback(&mut value, arg, unset);
            colopts.set(value);
            ret
        }),
        opt_unsigned(0, "raw-mode", &colopts, "layout to use"),
        opt_integer(0, "width", &width, "maximum width"),
        opt_string(0, "indent", &indent, "string", "padding space on left border"),
        opt_string(0, "nl", &nl, "string", "padding space on right border"),
        opt_integer(0, "padding", &padding, "padding space between columns"),
    ];
    let argc = parse_options(&mut args, prefix, &options, USAGE, 0);
    if padding.get() < 0 {
        die!("{} must be non-negative", "--padding");
    }
    if argc != 0 {
        usage_with_options(USAGE, &options);
    }
    drop(options);
    if real_command.into_inner() != command {
        die!("--command must be the first argument");
    }

    let mut colopts = colopts.get();
    finalize_colopts(&mut colopts, -1, pager_in_use);
    let mut list = Vec::new();
    let mut line = Vec::new();
    while strbuf::getline(&mut line, &mut stdin()) {
        list.push(strbuf::until_nul(&line).to_vec());
    }

    let copts =
        ColumnOptions { width: width.get(), padding: padding.get(), indent: indent.into_inner(), nl: nl.into_inner() };
    print_columns(&list, colopts, Some(&copts), term_columns);
    0
}
