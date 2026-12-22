//! `git interpret-trailers`. Ported from builtin/interpret-trailers.c.
//!
//! Copyright (c) 2013, 2014 Christian Couder <chriscool@tuxfamily.org>

use crate::config::repo_config;
use crate::environment::git_default_config;
use crate::parse_options::*;
use crate::repository::{Repository, the_repository};
use crate::strbuf;
use crate::trailer::*;
use crate::usage::b;
use crate::wrapper::write_in_full;
use std::cell::RefCell;

const USAGE: &[&str] = &["git interpret-trailers [--in-place] [--trim-empty]
                       [(--trailer (<key>|<key-alias>)[(=|:)<value>])...]
                       [--parse] [<file>...]"];

fn read_input_file(file: Option<&[u8]>) -> Vec<u8> {
    let mut sb = Vec::new();
    match file {
        Some(file) if strbuf::read_file(&mut sb, file) < 0 => {
            die_errno!("could not read input file '{}'", b(file));
        }
        None if strbuf::read(&mut sb, 0, 0) < 0 => die_errno!("could not read from stdin"),
        _ => (),
    }
    strbuf::complete_line(&mut sb);
    sb
}

fn interpret_trailers(opts: &ProcessTrailerOptions<'_>, new_trailers: &[NewTrailerItem], file: Option<&[u8]>) {
    trailer_config_init();
    let input = read_input_file(file);
    let name = file.unwrap_or(b"(null)");
    let mut tempfile = opts.in_place.then(|| {
        // die(NULL): the reason was given already.
        trailer_create_in_place_tempfile(name).unwrap_or_else(|| crate::stdio::exit(128))
    });
    let mut out = Vec::new();
    process_trailers(opts, new_trailers, &input, &mut out);
    if !write_in_full(tempfile.as_ref().map_or(1, |t| t.fd()), &out) {
        die_errno!("could not write to temporary file '{}'", b(name));
    }
    if let Some(tempfile) = &mut tempfile
        && !tempfile.rename(name)
    {
        die_errno!("could not rename temporary file to {}", b(name));
    }
}

pub fn cmd_interpret_trailers(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let opts = RefCell::new(ProcessTrailerOptions::default());
    let trailers: RefCell<Vec<NewTrailerItem>> = RefCell::default();
    // Applies to the --trailer options that follow.
    let placement: RefCell<NewTrailerItem> = RefCell::default();
    let status = |ok: bool| if ok { 0 } else { -1 };
    macro_rules! flag {
        ($name:literal, $field:ident, $help:literal) => {
            opt_bool(0, $name, Field { owner: &opts, get: |o| &mut o.$field }, $help)
        };
    }
    let options = [
        flag!("in-place", in_place, "edit files in place"),
        flag!("trim-empty", trim_empty, "trim empty trailers"),
        opt_callback(0, "where", "placement", "where to place the new trailer", |_, arg, _| {
            status(trailer_set_where(&mut placement.borrow_mut().where_, arg))
        }),
        opt_callback(0, "if-exists", "action", "action if trailer already exists", |_, arg, _| {
            status(trailer_set_if_exists(&mut placement.borrow_mut().if_exists, arg))
        }),
        opt_callback(0, "if-missing", "action", "action if trailer is missing", |_, arg, _| {
            status(trailer_set_if_missing(&mut placement.borrow_mut().if_missing, arg))
        }),
        flag!("only-trailers", only_trailers, "output only the trailers"),
        flag!("only-input", only_input, "do not apply trailer.<key-alias> configuration variables"),
        flag!("unfold", unfold, "reformat multiline trailer values as single-line values"),
        opt_callback(0, "parse", "", "alias for --only-trailers --only-input --unfold", |_, _, _| {
            let mut opts = opts.borrow_mut();
            (opts.only_trailers, opts.only_input, opts.unfold) = (true, true, true);
            0
        })
        .flags(PARSE_OPT_NOARG | PARSE_OPT_NONEG),
        flag!("no-divider", no_divider, "do not treat \"---\" as the end of input"),
        opt_callback(0, "trailer", "trailer", "trailer(s) to add", |_, arg, unset| {
            if unset {
                trailers.borrow_mut().clear();
                return 0;
            }
            let Some(arg) = arg else { return -1 };
            let p = placement.borrow();
            trailers.borrow_mut().push(NewTrailerItem {
                text: arg.to_vec(),
                where_: p.where_,
                if_exists: p.if_exists,
                if_missing: p.if_missing,
            });
            0
        }),
    ];
    repo_config(Some(the_repository()), &mut git_default_config);
    parse_options(&mut args, prefix, &options, USAGE, 0);
    let (opts, trailers) = (opts.borrow(), trailers.borrow());
    if opts.only_input && !trailers.is_empty() {
        usage_msg_opt(format_args!("--trailer with --only-input does not make sense"), USAGE, &options);
    }
    for file in &args {
        interpret_trailers(&opts, &trailers, Some(file));
    }
    if args.is_empty() {
        if opts.in_place {
            die!("no input file given for in-place editing");
        }
        interpret_trailers(&opts, &trailers, None);
    }
    0
}
