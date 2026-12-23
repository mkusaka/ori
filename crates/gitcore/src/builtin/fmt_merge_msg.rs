//! `git fmt-merge-msg`. Ported from builtin/fmt-merge-msg.c.

use crate::config::repo_config;
use crate::fmt_merge_msg::{DEFAULT_MERGE_LOG_LEN, FmtMergeMsgConfig, FmtMergeMsgOpts, fmt_merge_msg};
use crate::parse_options::*;
use crate::repository::{Repository, the_repository};
use crate::strbuf;
use crate::usage::b;
use crate::wrapper::{fopen_read, write_in_full};
use std::cell::{Cell, RefCell};

const USAGE: &[&str] = &["git fmt-merge-msg [-m <message>] [--log[=<n>] | --no-log] [--file <file>]"];

pub fn cmd_fmt_merge_msg(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    repo: Option<&'static Repository>,
) -> i32 {
    let shortlog_len = Cell::new(-1);
    let (message, into_name) = (RefCell::new(OptString::None), RefCell::new(OptString::None));
    let inpath = RefCell::new(OptString::None);
    let options = [
        opt_integer(0, "log", &shortlog_len, "populate log with at most <n> entries from shortlog")
            .flags(PARSE_OPT_OPTARG)
            .defval(DEFAULT_MERGE_LOG_LEN),
        opt_integer(0, "summary", &shortlog_len, "alias for --log (deprecated)")
            .flags(PARSE_OPT_OPTARG | PARSE_OPT_HIDDEN)
            .defval(DEFAULT_MERGE_LOG_LEN),
        opt_string(b'm', "message", &message, "text", "use <text> as start of message"),
        opt_string(0, "into-name", &into_name, "name", "use <name> instead of the real target branch"),
        opt_filename(b'F', "file", &inpath, "file to read from"),
    ];

    let mut config = FmtMergeMsgConfig::default();
    repo_config(Some(repo.unwrap_or_else(the_repository)), &mut |key, value, kvi| config.config(key, value, kvi));
    if parse_options(&mut args, prefix, &options, USAGE, 0) > 0 {
        usage_with_options(USAGE, &options);
    }
    drop(options);
    let shortlog_len = match shortlog_len.get() {
        len if len >= 0 => len,
        _ => config.merge_log.unwrap_or(0).max(0),
    };

    let mut input = Vec::new();
    let file = inpath
        .into_inner()
        .filter(|path| path != b"-")
        .map(|path| fopen_read(&path).unwrap_or_else(|| die_errno!(raw "cannot open '{}'", b(&path))));
    if strbuf::read(&mut input, file.as_ref().map_or(0, |file| file.fd()), 0) < 0 {
        die_errno!("could not read input file");
    }

    let message = message.into_inner();
    let opts = FmtMergeMsgOpts {
        add_title: message.is_none(),
        credit_people: true,
        shortlog_len,
        into_name: into_name.into_inner(),
    };
    let mut output = message.unwrap_or_default();
    fmt_merge_msg(&input, &mut output, &opts, &config);
    _ = write_in_full(1, &output); // unchecked upstream as well
    0
}
