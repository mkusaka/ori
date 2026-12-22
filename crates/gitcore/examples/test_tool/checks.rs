//! Commands that add objects and check them, like the git commands of the same
//! name.

use crate::objects::open;
use gitcore::config::repo_config;
use gitcore::fsck::*;
use gitcore::hash::ObjectId;
use gitcore::hex::get_oid_hex;
use gitcore::object::ObjectType;
use gitcore::object_file::*;
use gitcore::odb::transaction::*;
use gitcore::usage::b;
use gitcore::wrapper::{fstat, lstat, xopen};
use gitcore::{BUG, die, die_errno, eprintf, printf, stdio, strbuf};

/// `hash-object [-t <type>] [-w] [--path=<file> | --no-filters] [--literally] [--stdin] <file>...`
pub fn cmd_hash_object(args: &mut Vec<Vec<u8>>) -> i32 {
    let (r, _) = open();
    let (mut type_, mut flags) = (ObjectType::Blob, INDEX_FORMAT_CHECK);
    let (mut filters, mut vpath) = (true, None);
    let mut args = args[1..].iter();
    while let Some(arg) = args.next() {
        let (fd, path) = match arg.as_slice() {
            b"-t" => {
                type_ = ObjectType::from_name_or_die(args.next().unwrap());
                continue;
            }
            b"-w" => {
                flags |= INDEX_WRITE_OBJECT;
                continue;
            }
            b"--literally" => {
                flags &= !INDEX_FORMAT_CHECK;
                continue;
            }
            b"--no-filters" => {
                filters = false;
                continue;
            }
            b"--stdin" => (0, vpath),
            _ => match arg.strip_prefix(b"--path=") {
                Some(path) => {
                    vpath = Some(path);
                    continue;
                }
                None => (xopen(arg, 0, 0), vpath.or(Some(arg.as_slice())).filter(|_| filters)),
            },
        };
        let st = fstat(fd).unwrap();
        match index_fd(&r.index(), fd, &st, type_, path, flags) {
            Some(oid) => printf!("{}\n", oid),
            None if flags & INDEX_WRITE_OBJECT != 0 => die!("Unable to add {} to database", b(path.unwrap())),
            None => die!("Unable to hash {}", b(path.unwrap())),
        }
    }
    0
}

/// `add-files <file>...`: writes them in one transaction, like `git add`.
pub fn cmd_add_files(args: &mut Vec<Vec<u8>>) -> i32 {
    let (r, _) = open();
    let transaction = r.objects().transaction_begin_or_die(0);
    for path in &args[1..] {
        let st = lstat(path).unwrap();
        index_path(&r.index(), path, &st, INDEX_WRITE_OBJECT).unwrap_or_else(|| die!("adding files failed"));
    }
    odb_transaction_commit_and_finalize_or_die(Some(transaction));
    0
}

/// `ingest-pack [--receive] [--fsck] [--commit]`: takes a pack from the standard
/// input, and lists the files in the object directory at each step.
pub fn cmd_ingest_pack(args: &mut Vec<Vec<u8>>) -> i32 {
    let (r, _) = open();
    let has = |arg: &str| args.iter().any(|a| a == arg.as_bytes());
    let flags = if has("--receive") { ODB_TRANSACTION_RECEIVE } else { 0 };
    let transaction = r.objects().transaction_begin_or_die(flags);
    let opts = WritePackOpts { fsck_objects: has("--fsck"), quiet: true, ..Default::default() };
    let list = |step: &str| {
        let mut names: Vec<String> = Vec::new();
        for dir in [".git/objects", ".git/objects/pack"] {
            names.extend(std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()));
        }
        names.sort();
        printf!("{}: {}\n", step, names.join(" "));
        for name in names.iter().filter(|name| name.ends_with(".keep")) {
            let keep = std::fs::read_to_string(format!(".git/objects/pack/{name}")).unwrap();
            assert!(keep.starts_with(&format!("receive-pack {} on ", std::process::id())) && keep.ends_with('\n'));
        }
    };
    if let Err(message) = transaction.write_pack(0, &opts) {
        die!("{}", b(&message));
    }
    if !has("--commit") {
        return 0;
    }
    assert!(transaction.env().iter().any(|e| e.starts_with(b"GIT_QUARANTINE_PATH=")));
    if odb_transaction_commit(Some(&transaction)) != 0 {
        return 1;
    }
    list("committed");
    let ret = odb_transaction_finalize(Some(transaction));
    list("finalized");
    ret
}

fn mktag_error(o: &FsckOptions, _: &FsckReport<'_>, type_: FsckMsgType, _: FsckMsgId, message: &[u8]) -> i32 {
    match type_ {
        // `--no-strict`; the option is not a static here.
        FsckMsgType::Warn if o.verbose => {
            eprintf!("warning: tag input does not pass fsck: {}\n", b(message));
            0
        }
        FsckMsgType::Warn | FsckMsgType::Error => {
            eprintf!("error: tag input does not pass fsck: {}\n", b(message));
            1
        }
        _ => BUG!("should never trigger this callback"),
    }
}

/// `mktag [--no-strict]`
pub fn cmd_mktag(args: &mut Vec<Vec<u8>>) -> i32 {
    let (r, _) = open();
    let mut buf = Vec::new();
    if strbuf::read(&mut buf, 0, 0) < 0 {
        die_errno!("could not read from stdin");
    }
    let mut options = FsckOptions::new(r, FsckOptionsType::Strict);
    options.error_func = mktag_error;
    options.verbose = args.len() > 1;
    options.set_msg_type_from_ids(FsckMsgId::ExtraHeaderEntry, FsckMsgType::Warn);
    // config might set fsck.extraHeaderEntry=* again
    repo_config(Some(r), &mut |var, value, kvi| git_fsck_config(&mut options, var, value, kvi));
    let (ret, tagged) = fsck_tag_standalone(None, &buf, &options);
    if ret != 0 {
        die!("tag on stdin did not pass our strict fsck check");
    }
    let (oid, tagged_type) = (tagged.oid.unwrap(), tagged.type_.unwrap());
    let Some((type_, _)) = r.objects().read_object(&oid) else { die!("could not read tagged object '{}'", oid) };
    if type_ != tagged_type {
        die!("object '{}' tagged as '{}', but is a '{}' type", oid, tagged_type.name(), type_.name());
    }
    match r.objects().write_object(&buf, ObjectType::Tag) {
        Some(oid) => printf!("{}\n", oid),
        None => die!("unable to write tag file"),
    }
    0
}

fn fsck_error(o: &FsckOptions, report: &FsckReport<'_>, type_: FsckMsgType, _: FsckMsgId, message: &[u8]) -> i32 {
    let FsckReport::Object { oid: Some(oid), type_: object_type } = report else { BUG!("no object") };
    let what = if type_ == FsckMsgType::Warn { "warning" } else { "error" };
    eprintf!("{} in {} {}: {}\n", what, object_type.name(), b(&o.describe_object(oid)), b(message));
    i32::from(type_ != FsckMsgType::Warn)
}

/// `fsck-objects [--strict] <oid>...`
pub fn cmd_fsck_objects(args: &mut Vec<Vec<u8>>) -> i32 {
    let (r, _) = open();
    let strict = args.get(1).is_some_and(|a| a == b"--strict");
    let mut options = FsckOptions::new(r, if strict { FsckOptionsType::Strict } else { FsckOptionsType::Default });
    options.error_func = fsck_error;
    repo_config(Some(r), &mut |var, value, kvi| git_fsck_config(&mut options, var, value, kvi));
    let mut ret = 0;
    for arg in args.iter().skip(1 + usize::from(strict)) {
        let oid = get_oid_hex(arg, r.hash_algo()).unwrap();
        let (type_, data) = r.objects().read_object(&oid).unwrap();
        // Objects that cannot be parsed are not checked any further.
        let Some(obj) = r.parse_object_buffer(&oid, type_, data.clone()) else { continue };
        if fsck_walk(Some(obj), &mut options, &mut |obj, _, _| i32::from(obj.is_none())) != 0 {
            eprintf!("error in {} {}: broken links\n", type_.name(), oid);
        }
        ret |= fsck_buffer(&oid, type_, Some(&data), &mut options);
    }
    if options.has_queued_checks() {
        ret |= fsck_finish(&mut options);
    }
    i32::from(ret != 0)
}

/// `fsck-names <name> <oid>`: walks everything below an object that has a name,
/// and shows how the others are described.
pub fn cmd_fsck_names(args: &mut Vec<Vec<u8>>) -> i32 {
    let (r, _) = open();
    let mut options = FsckOptions::new(r, FsckOptionsType::Default);
    options.enable_object_names();
    let oid = get_oid_hex(&args[2], r.hash_algo()).unwrap();
    options.put_object_name(&oid, || args[1].clone());
    let mut pending = vec![r.parse_object(&oid).unwrap()];
    let mut seen: Vec<ObjectId> = Vec::new();
    while let Some(obj) = pending.pop() {
        if seen.contains(&obj.oid) {
            continue;
        }
        seen.push(obj.oid);
        stdio::puts(options.describe_object(&obj.oid));
        let ret = fsck_walk(Some(obj), &mut options, &mut |obj, _, _| {
            pending.extend(obj);
            i32::from(obj.is_none())
        });
        printf!("{}\n", ret);
    }
    0
}
