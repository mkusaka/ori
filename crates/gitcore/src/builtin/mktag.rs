//! `git mktag`. Ported from builtin/mktag.c.

use crate::config::repo_config;
use crate::fsck::*;
use crate::hash::ObjectId;
use crate::object::ObjectType;
use crate::object_file::check_object_signature;
use crate::parse_options::*;
use crate::replace_object::lookup_replace_object;
use crate::repository::{Repository, the_repository};
use crate::stdio::puts;
use crate::strbuf;
use crate::usage::b;
use std::cell::Cell;

const USAGE: &[&str] = &["git mktag"];

thread_local! {
    static OPTION_STRICT: Cell<bool> = const { Cell::new(true) };
}

fn mktag_fsck_error_func(
    _o: &FsckOptions,
    _report: &FsckReport<'_>,
    msg_type: FsckMsgType,
    _msg_id: FsckMsgId,
    message: &[u8],
) -> i32 {
    match msg_type {
        FsckMsgType::Warn if !OPTION_STRICT.get() => {
            eprintf!("{}\n", tr!("warning: tag input does not pass fsck: {}", b(message)));
            0
        }
        // We treat both warnings and errors as errors, things
        // like missing "tagger" lines are "only" warnings
        // under fsck, we've always considered them an error.
        FsckMsgType::Warn | FsckMsgType::Error => {
            eprintf!("{}\n", tr!("error: tag input does not pass fsck: {}", b(message)));
            1
        }
        _ => BUG!("{} (FSCK_IGNORE?) should never trigger this callback", msg_type as i32),
    }
}

fn verify_object_in_tag(oid: &ObjectId, tagged_type: ObjectType) -> bool {
    let r = the_repository();
    let Some((type_, buffer)) = r.objects().read_object(oid) else {
        die!("could not read tagged object '{}'", oid);
    };
    if type_ != tagged_type {
        die!("object '{}' tagged as '{}', but is a '{}' type", oid, tagged_type.name(), type_.name());
    }
    check_object_signature(r, &lookup_replace_object(r, oid), &buffer, tagged_type)
}

pub fn cmd_mktag(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let r = the_repository();
    let strict = Cell::new(true);
    let options = [opt_bool(0, "strict", &strict, "enable more strict checking")];
    parse_options(&mut args, prefix, &options, USAGE, 0);
    OPTION_STRICT.set(strict.get());

    let mut buf = Vec::new();
    if strbuf::read(&mut buf, 0, 0) < 0 {
        die_errno!("could not read from stdin");
    }

    let mut fsck_options = FsckOptions::new(r, FsckOptionsType::Strict);
    fsck_options.error_func = mktag_fsck_error_func;
    fsck_options.set_msg_type_from_ids(FsckMsgId::ExtraHeaderEntry, FsckMsgType::Warn);
    // config might set fsck.extraHeaderEntry=* again
    repo_config(Some(r), &mut |var, value, kvi| git_fsck_config(&mut fsck_options, var, value, kvi));
    let (ret, tagged) = fsck_tag_standalone(None, &buf, &fsck_options);
    // Both are known unless there was an error.
    let (0, TaggedObject { oid: Some(oid), type_: Some(type_) }) = (ret, tagged) else {
        die!("tag on stdin did not pass our strict fsck check");
    };
    if !verify_object_in_tag(&oid, type_) {
        die!("tag on stdin did not refer to a valid object");
    }
    let Some(result) = r.objects().write_object(&buf, ObjectType::Tag) else { die!("unable to write tag file") };
    puts(result.to_string());
    0
}
