//! `git mailinfo`. Ported from builtin/mailinfo.c.
//!
//! Another stupid program, this one parsing the headers of an email to figure
//! out authorship and subject.

use crate::abspath::prefix_filename;
use crate::environment::get_commit_output_encoding;
use crate::mailinfo::{Mailinfo, mailinfo_parse_quoted_cr_action};
use crate::parse_options::*;
use crate::repository::{Repository, the_repository};
use crate::stdio::{stdin, stdout};
use crate::usage::b;
use std::cell::{Cell, RefCell};

const USAGE: &[&str] = &["git mailinfo [<options>] <msg> <patch> < mail >info"];

#[derive(Clone, Copy)]
enum Charset {
    Default,
    NoReencode,
    Explicit,
}

pub fn cmd_mailinfo(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let mi = RefCell::new(Mailinfo::new(Some(the_repository())));
    let policy = Cell::new(Charset::Default);
    macro_rules! field {
        ($field:ident) => {
            Field { owner: &mi, get: |mi| &mut mi.$field }
        };
    }
    let options = [
        opt_bool(b'k', "", field!(keep_subject), "keep subject"),
        opt_bool(b'b', "", field!(keep_non_patch_brackets_in_subject), "keep non patch brackets in subject"),
        opt_bool(b'm', "message-id", field!(add_message_id), "copy Message-ID to the end of commit message"),
        opt_set(b'u', "", &policy, "re-code metadata to i18n.commitEncoding", Charset::Default),
        opt_set(b'n', "", &policy, "disable charset re-coding of metadata", Charset::NoReencode),
        // The name of the encoding is not used: upstream forgets to hand it on.
        opt_callback(0, "encoding", "encoding", "re-code metadata to this encoding", |_, _, _| {
            policy.set(Charset::Explicit);
            0
        })
        .flags(PARSE_OPT_NONEG),
        opt_bool(0, "scissors", field!(use_scissors), "use scissors"),
        opt_callback(0, "quoted-cr", "<action>", "action when quoted CR is found", |_, arg, _| {
            let arg = arg.unwrap_or_default();
            let Some(action) = mailinfo_parse_quoted_cr_action(arg) else {
                return error!("bad action '{}' for '{}'", b(arg), "--quoted-cr");
            };
            mi.borrow_mut().quoted_cr = action;
            0
        })
        .flags(PARSE_OPT_NONEG),
        opt_hidden_bool(0, "inbody-headers", field!(use_inbody_headers), "use headers in message's body"),
    ];
    parse_options(&mut args, prefix, &options, USAGE, 0);
    let [msg, patch] = &args[..] else { usage_with_options(USAGE, &options) };
    drop(options);
    let mut mi = mi.into_inner();
    if let Charset::Default = policy.get() {
        mi.metainfo_charset = Some(get_commit_output_encoding());
    }
    let mut info = Vec::new();
    let status = mi.run(&mut stdin(), &mut info, &prefix_filename(prefix, msg), &prefix_filename(prefix, patch));
    stdout().write(&info);
    i32::from(status != 0)
}
