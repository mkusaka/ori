//! `git shortlog`. Ported from builtin/shortlog.c.

use crate::config::repo_config;
use crate::cstdlib::strtoumax;
use crate::environment::git_default_config;
use crate::hash::HashAlgo;
use crate::pager::isatty;
use crate::parse_options::*;
use crate::pretty::CmitFmt;
use crate::repository::{Repository, the_repository};
use crate::revision::{RevInfo, setup_revisions};
use crate::setup::have_repository;
use crate::shortlog::*;
use crate::stdio;
use crate::strbuf::until_nul;
use crate::usage::b;
use std::cell::{Cell, RefCell};

const SHORTLOG_USAGE: [&str; 2] = [
    "git shortlog [<options>] [<revision-range>] [[--] <path>...]",
    "git log --pretty=short | git shortlog [<options>]",
];

fn read_from_stdin(log: &mut Shortlog) {
    if log.groups.count_ones() > 1 {
        die!("using multiple --group options with stdin is not supported");
    }
    let matches: [&[u8]; 2] = match log.groups {
        SHORTLOG_GROUP_AUTHOR => [b"Author: ", b"author "],
        SHORTLOG_GROUP_COMMITTER => [b"Commit: ", b"committer "],
        SHORTLOG_GROUP_TRAILER => die!("using {} with stdin is not supported", "--group=trailer"),
        SHORTLOG_GROUP_FORMAT => die!("using {} with stdin is not supported", "--group=format"),
        _ => BUG!("unhandled shortlog group"),
    };

    // At the end of the input the buffer is empty.
    let getline = |sb: &mut Vec<u8>| {
        sb.clear();
        let found = stdio::stdin().read_until(b'\n', sb);
        if sb.last() == Some(&b'\n') {
            sb.pop();
        }
        found
    };
    let (mut ident, mut oneline) = (Vec::new(), Vec::new());
    while getline(&mut ident) {
        let Some(v) = matches.iter().find_map(|m| until_nul(&ident).strip_prefix(*m)) else { continue };
        // discard headers
        while getline(&mut oneline) && !oneline.is_empty() {}
        // discard blanks
        while getline(&mut oneline) && oneline.is_empty() {}

        if let Some(mapped_ident) = log.parse_ident(v) {
            log.insert_one_record(&mapped_ident, until_nul(&oneline));
        }
    }
}

fn get_from_rev(rev: &mut RevInfo, log: &mut Shortlog) {
    if !rev.prepare_walk() {
        die!("revision walk setup failed");
    }
    while let Some(commit) = rev.get_revision() {
        log.add_commit(commit);
    }
}

/// Reads a number up to the separator, which is skipped. Returns `None` if there
/// is something else.
fn parse_uint(arg: &mut &[u8], comma: u8, defval: i32) -> Option<i32> {
    let (value, len) = strtoumax(arg);
    let rest = &arg[len..];
    if rest.first().is_some_and(|&c| c != comma) {
        return None;
    }
    let value = i32::try_from(value).ok()?;
    let value = if len == 0 { defval } else { value };
    *arg = rest.get(1..).unwrap_or_default();
    Some(value)
}

fn parse_wrap_args(log: &mut Shortlog, arg: Option<&[u8]>, unset: bool) -> i32 {
    log.wrap_lines = !unset;
    if unset {
        return 0;
    }
    let mut arg = arg.unwrap_or_default();
    let wrap = parse_uint(&mut arg, b',', DEFAULT_WRAPLEN);
    let in1 = parse_uint(&mut arg, b',', DEFAULT_INDENT1);
    let in2 = parse_uint(&mut arg, b'\0', DEFAULT_INDENT2);
    if let (Some(wrap), Some(in1), Some(in2)) = (wrap, in1, in2) {
        (log.wrap, log.in1, log.in2) = (wrap, in1, in2);
        if wrap == 0 || (in1 == 0 || wrap > in1) && (in2 == 0 || wrap > in2) {
            return 0;
        }
    }
    error!("-w[<width>[,<indent1>[,<indent2>]]]")
}

fn parse_group_option(log: &mut Shortlog, arg: Option<&[u8]>, unset: bool) -> i32 {
    let arg = arg.unwrap_or_default();
    if unset {
        log.groups = 0;
        log.trailers.clear();
        log.format.clear();
    } else if arg.eq_ignore_ascii_case(b"author") {
        log.groups |= SHORTLOG_GROUP_AUTHOR;
    } else if arg.eq_ignore_ascii_case(b"committer") {
        log.groups |= SHORTLOG_GROUP_COMMITTER;
    } else if let Some(field) = arg.strip_prefix(b"trailer:") {
        log.groups |= SHORTLOG_GROUP_TRAILER;
        log.trailers.push(field.to_vec());
    } else if let Some(field) = arg.strip_prefix(b"format:") {
        log.groups |= SHORTLOG_GROUP_FORMAT;
        log.format.push(field.to_vec());
    } else if arg.contains(&b'%') {
        log.groups |= SHORTLOG_GROUP_FORMAT;
        log.format.push(arg.to_vec());
    } else {
        return error!("unknown group type: {}", b(arg));
    }
    0
}

pub fn cmd_shortlog(args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _: Option<&'static Repository>) -> i32 {
    let r = the_repository();
    let nongit = !have_repository();

    // NEEDSWORK: Later on we'll call parse_revision_opt which relies on
    // the hash algorithm being set but since we are operating outside of a
    // Git repository we cannot determine one. This is only needed because
    // parse_revision_opt expects hexsz for --abbrev which is irrelevant
    // for shortlog outside of a git repository. For now explicitly set
    // SHA1, but ideally the parsing machinery would be split between
    // git/nongit so that we do not have to do this.
    if nongit && r.hash_algo_opt().is_none() {
        r.set_hash_algo(HashAlgo::Sha1);
    }

    repo_config(Some(r), &mut git_default_config);
    let log = RefCell::new(Shortlog::new());
    let sort_by_number = Cell::new(false);
    let summary = Cell::new(false);
    let email = Cell::new(false);
    let options = [
        opt_callback(b'c', "committer", "", "group by committer rather than author", |_, _, unset| {
            let mut log = log.borrow_mut();
            log.groups =
                if unset { log.groups & !SHORTLOG_GROUP_COMMITTER } else { log.groups | SHORTLOG_GROUP_COMMITTER };
            0
        })
        .flags(PARSE_OPT_NOARG),
        opt_bool(b'n', "numbered", &sort_by_number, "sort output according to the number of commits per author"),
        opt_bool(b's', "summary", &summary, "suppress commit descriptions, only provides commit count"),
        opt_bool(b'e', "email", &email, "show the email address of each author"),
        opt_callback(b'w', "", "<w>[,<i1>[,<i2>]]", "linewrap output", |_, arg, unset| {
            parse_wrap_args(&mut log.borrow_mut(), arg, unset)
        })
        .flags(PARSE_OPT_OPTARG),
        opt_callback(0, "group", "field", "group by field", |_, arg, unset| {
            parse_group_option(&mut log.borrow_mut(), arg, unset)
        }),
    ];

    let mut rev = RevInfo::new(r, prefix);
    let mut ctx = parse_options_start(args, prefix, &options, PARSE_OPT_KEEP_DASHDASH | PARSE_OPT_KEEP_ARGV0);
    loop {
        match parse_options_step(&mut ctx, &options, &SHORTLOG_USAGE) {
            ParseOptResult::NonOption | ParseOptResult::Unknown => {}
            ParseOptResult::Help | ParseOptResult::Complete => stdio::exit(0),
            ParseOptResult::HelpError | ParseOptResult::Error | ParseOptResult::Subcommand => stdio::exit(129),
            ParseOptResult::Done => break,
        }
        rev.parse_revision_opt(&mut ctx, &options, &SHORTLOG_USAGE);
    }
    rev.revision_opts_finish();
    let args = parse_options_end(ctx);

    if nongit && args.len() > 1 {
        error!("too many arguments given outside repository");
        usage_with_options(&SHORTLOG_USAGE, &options);
    }

    if !nongit && let Some(arg) = setup_revisions(args, &mut rev, None).get(1) {
        error!("unrecognized argument: {}", b(arg));
        usage_with_options(&SHORTLOG_USAGE, &options);
    }

    drop(options);
    let mut log = log.into_inner();
    log.sort_by_number = sort_by_number.get();
    log.summary = summary.get();
    log.email = email.get();
    log.user_format = rev.commit_format == CmitFmt::Userformat;
    log.abbrev = rev.abbrev;
    log.date_mode = rev.date_mode.clone();

    if log.groups == 0 {
        log.groups = SHORTLOG_GROUP_AUTHOR;
    }
    log.finish_setup();

    // assume HEAD if from a tty
    if !nongit && rev.pending.is_empty() && isatty(0) {
        rev.add_head_to_pending();
    }
    if rev.pending.is_empty() {
        if isatty(0) {
            eprintf!(_("(reading log message from standard input)\n"));
        }
        read_from_stdin(&mut log);
    } else {
        get_from_rev(&mut rev, &mut log);
    }

    log.output(&rev.diffopt);
    0
}
