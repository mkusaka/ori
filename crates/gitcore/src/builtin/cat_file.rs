//! `git cat-file`. Ported from builtin/cat-file.c.
//
// Copyright (C) Linus Torvalds, 2005

use super::ls_tree::cmd_ls_tree;
use crate::alias::split_cmdline;
use crate::config::repo_config;
use crate::convert::{CheckoutMetadata, convert_to_working_tree};
use crate::cstdlib::c_str;
use crate::ctype::isspace;
use crate::diff::textconv_object;
use crate::environment::git_default_config;
use crate::fetch_object_info::FetchObjectInfoResults;
use crate::hash::{MAX_HEXSZ, ObjectId};
use crate::hex::get_oid_hex;
use crate::ident::apply_mailmap_to_header;
use crate::list_objects_filter_options::*;
use crate::mailmap::Mailmap;
use crate::object::{ObjectType, S_IFGITLINK, S_IFINVALID, S_IFMT, S_IFREG};
use crate::object_name::*;
use crate::odb::*;
use crate::oid_array::OidArray;
use crate::oidset::OidSet;
use crate::packfile::PackedGit;
use crate::parse::{git_env_bool, git_parse_maybe_bool};
use crate::parse_options::*;
use crate::promisor_remote::repo_has_promisor_remote;
use crate::remote::remote_get;
use crate::replace_object::disable_replace_refs;
use crate::repository::{Repository, the_repository};
use crate::stdio::{flush_stdout, stdin, stdout};
use crate::strbuf;
use crate::transport::Transport;
use crate::usage::b;
use crate::userdiff::userdiff_config;
use crate::write_or_die::write_or_die;
use std::cell::{Cell, RefCell};

/// Maximum length for a remote URL. While no universal standard exists,
/// 8K is assumed to be a reasonable limit.
const MAX_REMOTE_URL_LEN: usize = 8 * 1024;
/// Maximum number of objects allowed in a single remote-object-info request.
const MAX_ALLOWED_OBJ_LIMIT: usize = 10000;
/// Maximum input size permitted for the remote-object-info command.
const MAX_REMOTE_OBJ_INFO_LINE: usize = MAX_REMOTE_URL_LEN + MAX_ALLOWED_OBJ_LIMIT * (MAX_HEXSZ + 1);

#[derive(Clone, Copy, PartialEq, Eq)]
enum BatchMode {
    Contents,
    Info,
    QueueAndDispatch,
}

struct BatchOptions<'a> {
    objects_filter: &'a ListObjectsFilterOptions,
    follow_symlinks: bool,
    batch_mode: BatchMode,
    buffer_output: bool,
    all_objects: bool,
    unordered: bool,
    /// May be 'w' or 'c' for --filters or --textconv.
    transform_mode: u8,
    input_delim: u8,
    output_delim: u8,
    format: Option<&'a [u8]>,
}

/// The mailmap, once it was needed, and whether to use it.
#[derive(Default)]
struct UseMailmap {
    enabled: bool,
    mailmap: Option<Mailmap>,
}

impl UseMailmap {
    fn set(&mut self, enabled: bool) {
        self.enabled = enabled;
        if enabled {
            self.mailmap.get_or_insert_with(|| {
                let mut mailmap = Mailmap::default();
                mailmap.read(the_repository());
                mailmap
            });
        }
    }

    fn replace_idents(&self, buf: &mut Vec<u8>) {
        if let Some(mailmap) = self.mailmap.as_ref().filter(|_| self.enabled) {
            apply_mailmap_to_header(buf, &[b"author ", b"committer ", b"tagger "], mailmap);
        }
    }
}

fn filter_object(path: &[u8], mode: u32, oid: &ObjectId) -> Option<Vec<u8>> {
    let r = the_repository();
    let Some((type_, buf)) = r.objects().read_object(oid) else {
        error!("cannot read object {} '{}'", oid, b(path));
        return None;
    };
    if type_ == ObjectType::Blob && mode & S_IFMT == S_IFREG {
        let meta = CheckoutMetadata::new(None, None, Some(oid));
        if let Some(converted) = convert_to_working_tree(Some(&r.index()), path, &buf, Some(&meta)) {
            return Some(converted);
        }
    }
    Some(buf)
}

fn stream_blob(oid: &ObjectId) {
    if the_repository().objects().stream_blob_to_fd(1, oid, None, false) != 0 {
        die!("unable to stream {} to stdout", oid);
    }
}

fn cat_one_file(
    opt: u8,
    exp_type: Option<&[u8]>,
    obj_name: &[u8],
    force_path: Option<&[u8]>,
    use_mailmap: &UseMailmap,
) -> i32 {
    let r = the_repository();
    let odb = r.objects();
    let mut get_oid_flags = GET_OID_RECORD_PATH | GET_OID_ONLY_TO_DIE | GET_OID_HASH_ANY;
    if force_path.is_none() && matches!(opt, b'c' | b'w') {
        get_oid_flags |= GET_OID_REQUIRE_PATH;
    }
    let Ok((oid, obj_context)) = get_oid_with_context(r, obj_name, get_oid_flags) else {
        die!(raw "Not a valid object name {}", b(obj_name));
    };
    let path = force_path.or(obj_context.path.as_deref()).unwrap_or_default();
    let mode = if obj_context.mode == S_IFINVALID { 0o100644 } else { obj_context.mode };
    let read_info = |want: u32| {
        let mut oi = ObjectInfo::new(want);
        if odb.read_object_info(&oid, Some(&mut oi), OBJECT_INFO_LOOKUP_REPLACE).is_err() {
            die!("git cat-file: could not get object info");
        }
        oi
    };

    let buf = match opt {
        b't' => {
            printf!("{}\n", read_info(WANT_TYPE).type_.name());
            return 0;
        }
        b's' => {
            let size = if use_mailmap.enabled {
                let oi = read_info(WANT_SIZE | WANT_TYPE | WANT_CONTENT);
                let mut buf = oi.content.unwrap_or_default();
                if matches!(oi.type_, ObjectType::Commit | ObjectType::Tag) {
                    use_mailmap.replace_idents(&mut buf);
                }
                buf.len()
            } else {
                read_info(WANT_SIZE).size
            };
            printf!("{}\n", size);
            return 0;
        }
        b'e' => {
            let flags = ODB_HAS_OBJECT_RECHECK_PACKED | ODB_HAS_OBJECT_FETCH_PROMISOR;
            return i32::from(!odb.has_object(&oid, flags));
        }
        b'w' => match filter_object(path, mode, &oid) {
            Some(buf) => Some(buf),
            None => return -1,
        },
        b'c' | b'p' => {
            let converted = if opt == b'c' { textconv_object(r, path, mode, &oid, true) } else { None };
            if let Some(converted) = converted {
                Some(converted.to_vec())
            } else {
                match odb.object_type(&oid) {
                    None => die!(raw "Not a valid object name {}", b(obj_name)),
                    // custom pretty-print here
                    Some(ObjectType::Tree) => {
                        return cmd_ls_tree(vec![b"ls-tree".to_vec(), obj_name.to_vec()], None, Some(r));
                    }
                    Some(ObjectType::Blob) => {
                        stream_blob(&oid);
                        return 0;
                    }
                    Some(_) => {}
                }
                let Some((_, mut buf)) = odb.read_object(&oid) else { die!("Cannot read object {}", b(obj_name)) };
                use_mailmap.replace_idents(&mut buf);
                // otherwise just spit out the data
                Some(buf)
            }
        }
        0 => {
            let exp_type_id = ObjectType::from_name_or_die(exp_type.unwrap_or_default());
            if exp_type_id == ObjectType::Blob {
                let mut blob_oid = oid;
                if odb.object_type(&oid) == Some(ObjectType::Tag) {
                    let Some((_, buffer)) = odb.read_object(&oid) else { die!("unable to read {}", oid) };
                    let target = buffer.strip_prefix(b"object ").and_then(|hex| get_oid_hex(hex, oid.algo()));
                    blob_oid = target.unwrap_or_else(|| die!("{} not a valid tag", oid));
                }
                if odb.object_type(&blob_oid) == Some(ObjectType::Blob) {
                    stream_blob(&blob_oid);
                    return 0;
                }
                // we attempted to dereference a tag to a blob
                // and failed; there may be new dereference
                // mechanisms this code is not aware of.
                // fall-back to the usual case.
            }
            odb.read_object_peeled(&oid, exp_type_id).map(|(_, mut buf)| {
                use_mailmap.replace_idents(&mut buf);
                buf
            })
        }
        _ => die!("git cat-file: unknown option: {}", b(exp_type.unwrap_or(b"(null)"))),
    };
    let Some(buf) = buf else { die!("git cat-file {}: bad file", b(obj_name)) };
    write_or_die(1, &buf);
    0
}

struct ExpandData {
    oid: ObjectId,
    type_: Option<ObjectType>,
    size: usize,
    mode: u32,
    disk_size: i64,
    rest: Option<Vec<u8>>,
    delta_base_oid: Option<ObjectId>,
    /// If set, we do not expand anything, but rather just mark in `want` the
    /// items we wish to query.
    mark_query: bool,
    /// Whether to split the input on whitespace before looking up the name; this
    /// is decided during the `mark_query` phase based on whether we have a
    /// `%(rest)` token in our format.
    split_on_whitespace: bool,
    /// What to request from [`Odb::read_object_info`].
    want: u32,
    /// Set if the requested batch format and options don't require us to look
    /// up the object, which can then be optimized out.
    skip_object_info: bool,
    /// Atoms (i.e. "objectsize") that the server supports, while showing an
    /// object of a remote.
    remote_allowed_atoms: Option<Vec<&'static [u8]>>,
}

fn expand_atom(sb: &mut Vec<u8>, atom: &[u8], data: &mut ExpandData) -> bool {
    let mark = data.mark_query;
    if data.remote_allowed_atoms.as_ref().is_some_and(|allowed| !allowed.contains(&atom)) {
        return true;
    }
    match atom {
        b"objectname" if !mark => addf!(*sb, "{}", data.oid),
        b"objectname" => {}
        b"objecttype" if mark => data.want |= WANT_TYPE,
        b"objecttype" => sb.extend_from_slice(data.type_.map_or("", ObjectType::name).as_bytes()),
        b"objectsize" if mark => data.want |= WANT_SIZE,
        b"objectsize" => addf!(*sb, "{}", data.size),
        b"objectsize:disk" if mark => data.want |= WANT_DISK_SIZE,
        // Negative if an index is damaged
        b"objectsize:disk" => addf!(*sb, "{}", data.disk_size as u64),
        b"rest" if mark => data.split_on_whitespace = true,
        b"rest" => sb.extend_from_slice(data.rest.as_deref().unwrap_or_default()),
        b"deltabase" if mark => data.want |= WANT_DELTA_BASE,
        b"deltabase" => addf!(*sb, "{}", data.delta_base_oid.unwrap_or(data.oid.algo().null_oid())),
        b"objectmode" => {
            if !mark && data.mode != S_IFINVALID {
                addf!(*sb, "{:06o}", data.mode);
            }
        }
        _ => return false,
    }
    true
}

fn expand_format(sb: &mut Vec<u8>, mut start: &[u8], data: &mut ExpandData) {
    while strbuf::expand_step(sb, &mut start) {
        if let Some(rest) = start.strip_prefix(b"%") {
            start = rest;
            sb.push(b'%');
        } else if !start.starts_with(b"(") {
            sb.push(b'%');
        } else {
            match start.iter().position(|&c| c == b')') {
                Some(end) if expand_atom(sb, &start[1..end], data) => start = &start[end + 1..],
                _ => strbuf::expand_bad_format(start, "cat-file"),
            }
        }
    }
}

fn batch_write(opt: &BatchOptions<'_>, data: &[u8]) {
    if opt.buffer_output {
        let mut out = stdout();
        out.write(data);
        if out.error() {
            die_errno!("unable to write to stdout");
        }
    } else {
        write_or_die(1, data);
    }
}

fn print_object_or_die(opt: &BatchOptions<'_>, data: &ExpandData, use_mailmap: &UseMailmap) {
    let r = the_repository();
    let oid = &data.oid;
    if data.type_ == Some(ObjectType::Blob) {
        if opt.buffer_output {
            flush_stdout();
        }
        if opt.transform_mode == 0 {
            return stream_blob(oid);
        }
        let Some(rest) = &data.rest else { die!("missing path for '{}'", oid) };
        let contents = match opt.transform_mode {
            b'w' => filter_object(rest, 0o100644, oid),
            b'c' => match textconv_object(r, rest, 0o100644, oid, true) {
                Some(converted) => Some(converted.to_vec()),
                None => r.objects().read_object(oid).map(|(_, buf)| buf),
            },
            mode => BUG!("invalid transform_mode: {}", char::from(mode)),
        };
        let Some(contents) = contents else { die!("could not convert '{}' {}", oid, b(rest)) };
        batch_write(opt, &contents);
    } else {
        let Some((type_, mut contents)) = r.objects().read_object(oid) else { die!("object {} disappeared", oid) };
        use_mailmap.replace_idents(&mut contents);
        if Some(type_) != data.type_ {
            die!("object {} changed type!?", oid);
        }
        if data.want & WANT_SIZE != 0 && contents.len() != data.size && !use_mailmap.enabled {
            die!("object {} changed size!?", oid);
        }
        batch_write(opt, &contents);
    }
}

fn report_object_status(opt: &BatchOptions<'_>, obj_name: Option<&[u8]>, oid: &ObjectId, status: &str) {
    match obj_name {
        Some(name) => printf!("{} {}{}", b(name), status, char::from(opt.output_delim)),
        None => printf!("{} {}{}", oid, status, char::from(opt.output_delim)),
    }
    flush_stdout();
}

/// `packed` tells the pack and the offset at which the object may be accessed.
fn batch_object_write(
    obj_name: Option<&[u8]>,
    scratch: &mut Vec<u8>,
    opt: &BatchOptions<'_>,
    data: &mut ExpandData,
    use_mailmap: &UseMailmap,
    packed: Option<(&'static PackedGit, i64)>,
) {
    use ListObjectsFilterChoice as Filter;
    let odb = the_repository().objects();
    if !data.skip_object_info {
        let filter = &opt.objects_filter.choice;
        if use_mailmap.enabled || matches!(filter, Filter::BlobNone | Filter::BlobLimit(_) | Filter::ObjectType(_)) {
            data.want |= WANT_TYPE;
        }
        if matches!(filter, Filter::BlobLimit(_)) {
            data.want |= WANT_SIZE;
        }
        let mut oi = ObjectInfo::new(data.want);
        let found = match packed {
            Some((pack, offset)) => pack.packed_object_info(None, offset, None, &mut oi),
            None => odb.read_object_info(&data.oid, Some(&mut oi), OBJECT_INFO_LOOKUP_REPLACE).is_ok(),
        };
        if !found {
            if data.mode == S_IFGITLINK {
                report_object_status(opt, None, &data.oid, "submodule");
            } else {
                report_object_status(opt, obj_name, &data.oid, "missing");
            }
            return;
        }
        if oi.wants(WANT_TYPE) {
            data.type_ = Some(oi.type_);
        }
        data.size = oi.size;
        data.disk_size = oi.disk_size;
        data.delta_base_oid = oi.delta_base_oid;

        let excluded = match filter {
            Filter::Disabled => false,
            Filter::BlobNone => data.type_ == Some(ObjectType::Blob),
            Filter::BlobLimit(limit) => data.type_ == Some(ObjectType::Blob) && data.size as u64 >= *limit,
            Filter::ObjectType(type_) => data.type_ != Some(*type_),
            _ => BUG!("unsupported objects filter"),
        };
        if excluded {
            if !opt.all_objects {
                report_object_status(opt, obj_name, &data.oid, "excluded");
            }
            return;
        }

        if use_mailmap.enabled && matches!(data.type_, Some(ObjectType::Commit | ObjectType::Tag)) {
            let Some((type_, mut buf)) = odb.read_object(&data.oid) else { die!("unable to read {}", data.oid) };
            use_mailmap.replace_idents(&mut buf);
            data.type_ = Some(type_);
            data.size = buf.len();
        }
    }

    scratch.clear();
    match opt.format {
        None => addf!(*scratch, "{} {} {}", data.oid, data.type_.map_or("", ObjectType::name), data.size),
        Some(format) => expand_format(scratch, format, data),
    }
    scratch.push(opt.output_delim);
    batch_write(opt, scratch);

    if opt.batch_mode == BatchMode::Contents {
        print_object_or_die(opt, data, use_mailmap);
        batch_write(opt, &[opt.output_delim]);
    }
}

fn batch_one_object(
    obj_name: &[u8],
    scratch: &mut Vec<u8>,
    opt: &BatchOptions<'_>,
    data: &mut ExpandData,
    use_mailmap: &UseMailmap,
) {
    let flags = GET_OID_HASH_ANY | if opt.follow_symlinks { GET_OID_FOLLOW_SYMLINKS } else { 0 };
    let delim = char::from(opt.output_delim);
    let report_symlink = |what: &str, name: &[u8]| {
        printf!("{} {}{}{}{}", what, name.len(), delim, b(name), delim);
        flush_stdout();
    };
    match get_oid_with_context(the_repository(), obj_name, flags) {
        Err(GetOidError::MissingObject) => report_object_status(opt, Some(obj_name), &data.oid, "missing"),
        Err(GetOidError::ShortNameAmbiguous) => report_object_status(opt, Some(obj_name), &data.oid, "ambiguous"),
        Err(GetOidError::DanglingSymlink) => report_symlink("dangling", obj_name),
        Err(GetOidError::SymlinkLoop) => report_symlink("loop", obj_name),
        Err(GetOidError::NotDir) => report_symlink("notdir", obj_name),
        Ok((_, ctx)) if ctx.mode == 0 => report_symlink("symlink", &ctx.symlink_path),
        Ok((oid, ctx)) => {
            data.oid = oid;
            data.mode = ctx.mode;
            batch_object_write(Some(obj_name), scratch, opt, data, use_mailmap, None);
        }
    }
}

/// The state that the commands of `--batch-command` work on.
struct Batch<'o, 'a> {
    opt: &'o mut BatchOptions<'a>,
    output: Vec<u8>,
    data: ExpandData,
    use_mailmap: &'o mut UseMailmap,
}

type ParseCmdFn = fn(&mut Batch<'_, '_>, &[u8]);

fn parse_cmd_contents(batch: &mut Batch<'_, '_>, line: &[u8]) {
    let saved_want = batch.data.want;
    batch.data.want |= WANT_TYPE;
    batch.opt.batch_mode = BatchMode::Contents;
    batch_one_object(line, &mut batch.output, batch.opt, &mut batch.data, batch.use_mailmap);
    if saved_want & WANT_TYPE == 0 {
        batch.data.want &= !WANT_TYPE;
    }
}

fn parse_cmd_info(batch: &mut Batch<'_, '_>, line: &[u8]) {
    batch.opt.batch_mode = BatchMode::Info;
    batch_one_object(line, &mut batch.output, batch.opt, &mut batch.data, batch.use_mailmap);
}

fn parse_cmd_mailmap(batch: &mut Batch<'_, '_>, line: &[u8]) {
    match git_parse_maybe_bool(Some(line)) {
        Some(enabled) => batch.use_mailmap.set(enabled),
        None => die!("mailmap: invalid boolean '{}'", b(line)),
    }
}

fn get_remote_info(args: &[Vec<u8>], results: &mut FetchObjectInfoResults) -> Option<OidArray> {
    let hexsz = the_repository().hash_algo().hexsz();
    let Some(remote) = remote_get(args.first().map(Vec::as_slice)) else {
        die!("must supply valid remote when using remote-object-info");
    };
    let mut object_info_oids = OidArray::default();
    for arg in args.iter().skip(1) {
        let Some(oid) = get_oid_hex(arg, the_repository().hash_algo()) else {
            if (4..hexsz).contains(&arg.len()) && arg.iter().all(u8::is_ascii_hexdigit) {
                die!("remote-object-info does not support short oids, {} characters required", hexsz);
            }
            die!("not a valid object name '{}'", b(arg));
        };
        object_info_oids.append(oid);
    }
    if object_info_oids.is_empty() {
        die!("remote-object-info requires objects");
    }

    let mut gtransport = Transport::new(remote, None);
    let done = gtransport.smart_options().is_some() && gtransport.fetch_object_info(&object_info_oids, results) == 0;
    gtransport.disconnect();
    done.then_some(object_info_oids)
}

fn parse_cmd_remote_object_info(batch: &mut Batch<'_, '_>, line: &[u8]) {
    if line.len() >= MAX_REMOTE_OBJ_INFO_LINE {
        die!("remote-object-info command too long");
    }
    let args =
        split_cmdline(line).unwrap_or_else(|err| die!("remote-object-info: failed to parse command line: {}", err));
    if args.len() > MAX_ALLOWED_OBJ_LIMIT + 1 {
        die!("remote-object-info supports at most {} objects", MAX_ALLOWED_OBJ_LIMIT);
    }

    let data = &mut batch.data;
    let mut results = FetchObjectInfoResults {
        wants_size: data.want & WANT_SIZE != 0,
        wants_type: data.want & WANT_TYPE != 0,
        ..Default::default()
    };
    let Some(object_info_oids) = get_remote_info(&args, &mut results) else {
        die!("failed to get object info from the remote: {}", b(args.first().map_or(&b"(null)"[..], Vec::as_slice)));
    };
    let mut allowed = vec![&b"objectname"[..]];
    allowed.extend(results.sizes.is_some().then_some(&b"objectsize"[..]));
    allowed.extend(results.types.is_some().then_some(&b"objecttype"[..]));

    data.skip_object_info = true;
    for (i, &unrecognized) in results.unrecognized.iter().enumerate() {
        data.oid = object_info_oids.oid[i];
        if unrecognized {
            report_object_status(batch.opt, None, &data.oid, "missing");
            continue;
        }
        // When reaching here, it means remote-object-info can retrieve
        // information from server without downloading them.
        if let Some(sizes) = &results.sizes {
            data.size = sizes[i];
        }
        if let Some(types) = &results.types {
            data.type_ = Some(types[i]);
        }
        batch.opt.batch_mode = BatchMode::Info;
        data.remote_allowed_atoms = Some(allowed.clone());
        batch_object_write(Some(&args[i + 1]), &mut batch.output, batch.opt, data, batch.use_mailmap, None);
        data.remote_allowed_atoms = None;
    }
    data.skip_object_info = false;
}

const COMMANDS: &[(&str, Option<ParseCmdFn>)] = &[
    ("contents", Some(parse_cmd_contents)),
    ("flush", None),
    ("info", Some(parse_cmd_info)),
    ("mailmap", Some(parse_cmd_mailmap)),
    ("remote-object-info", Some(parse_cmd_remote_object_info)),
];

fn batch_objects_command(batch: &mut Batch<'_, '_>) {
    let mut input = Vec::new();
    let mut queued_cmd: Vec<(ParseCmdFn, Vec<u8>)> = Vec::new();
    fn dispatch_calls(batch: &mut Batch<'_, '_>, queued_cmd: &mut Vec<(ParseCmdFn, Vec<u8>)>) {
        if !batch.opt.buffer_output {
            die!("flush is only for --buffer mode");
        }
        for (f, line) in queued_cmd.drain(..) {
            f(batch, &line);
        }
        flush_stdout();
    }

    while strbuf::getdelim_strip_crlf(&mut input, &mut stdin(), batch.opt.input_delim) {
        if input.is_empty() {
            die!("empty command in input");
        }
        let line = c_str(&input);
        if line.first().is_some_and(|&c| isspace(c)) {
            die!("whitespace before command: '{}'", b(line));
        }
        let found = COMMANDS.iter().find_map(|(name, f)| Some((name, f, line.strip_prefix(name.as_bytes())?)));
        let Some((name, f, rest)) = found else { die!("unknown command: '{}'", b(line)) };
        match f {
            Some(f) => {
                let Some(arg) = rest.strip_prefix(b" ") else { die!("{} requires arguments", name) };
                if batch.opt.buffer_output {
                    queued_cmd.push((*f, arg.to_vec()));
                } else {
                    f(batch, arg);
                }
            }
            None => {
                if !rest.is_empty() {
                    die!("{} takes no arguments", name);
                }
                dispatch_calls(batch, &mut queued_cmd);
            }
        }
    }

    if batch.opt.buffer_output && !queued_cmd.is_empty() && !git_env_bool("GIT_TEST_CAT_FILE_NO_FLUSH_ON_EXIT", false) {
        dispatch_calls(batch, &mut queued_cmd);
    }
}

const DEFAULT_FORMAT: &[u8] = b"%(objectname) %(objecttype) %(objectsize)";

/// Calls `f` with each object and where it is in a pack.
fn batch_each_object(
    opt: &BatchOptions<'_>,
    flags: u32,
    f: &mut dyn FnMut(&ObjectId, Option<(&'static PackedGit, i64)>),
) {
    let opts = ForEachObjectOptions { flags, prefix: None, filter: Some(opt.objects_filter) };
    the_repository().objects().for_each_object(Some(&ObjectInfo::new(WANT_SOURCE)), &opts, &mut |oid, oi| {
        let packed = oi.and_then(|oi| oi.source.as_ref()?.packed);
        f(oid, packed.map(|(pack, offset, _)| (pack, offset)));
        0
    });
}

fn batch_objects(opt: &mut BatchOptions<'_>, use_mailmap: &mut UseMailmap) -> i32 {
    let r = the_repository();
    let mut data = ExpandData {
        oid: r.hash_algo().null_oid(),
        type_: None,
        size: 0,
        mode: S_IFINVALID,
        disk_size: 0,
        rest: None,
        delta_base_oid: None,
        mark_query: true,
        split_on_whitespace: false,
        want: 0,
        skip_object_info: false,
        remote_allowed_atoms: None,
    };
    // Expand once with our special mark_query flag, which will prime what
    // to request for each object.
    expand_format(&mut Vec::new(), opt.format.unwrap_or(DEFAULT_FORMAT), &mut data);
    data.mark_query = false;
    if opt.transform_mode != 0 {
        data.split_on_whitespace = true;
    }
    if opt.format == Some(DEFAULT_FORMAT) {
        opt.format = None;
    }
    // If we are printing out the object, then always fill in the type,
    // since we will want to decide whether or not to stream.
    if opt.batch_mode == BatchMode::Contents {
        data.want |= WANT_TYPE;
    }
    let mut output = Vec::new();

    if opt.all_objects {
        if data.want == 0 && opt.objects_filter.choice == ListObjectsFilterChoice::Disabled {
            data.skip_object_info = true;
        }
        if repo_has_promisor_remote(r) {
            warning!("This repository uses promisor remotes. Some objects may not be loaded.");
        }
        disable_replace_refs();

        if opt.unordered {
            let mut seen = OidSet::default();
            batch_each_object(opt, ODB_FOR_EACH_OBJECT_PACK_ORDER, &mut |oid, packed| {
                if seen.insert(*oid) {
                    data.oid = *oid;
                    batch_object_write(None, &mut output, opt, &mut data, use_mailmap, packed);
                }
            });
        } else {
            let mut sa = OidArray::default();
            batch_each_object(opt, 0, &mut |oid, _| sa.append(*oid));
            sa.for_each_unique(|oid| {
                data.oid = *oid;
                batch_object_write(None, &mut output, opt, &mut data, use_mailmap, None);
                0
            });
        }
        return 0;
    }

    // We are going to look up a potentially very large number of
    // objects. In most large cases, these will be actual object names. The
    // cost to double-check that each one is not also a ref (just so we can
    // warn) ends up dwarfing the actual cost of the object lookups
    // themselves. We can work around it by just turning off the warning.
    let save_warning = r.cfg().warn_on_object_refname_ambiguity.replace(false);
    let mut batch = Batch { opt, output, data, use_mailmap };
    if batch.opt.batch_mode == BatchMode::QueueAndDispatch {
        batch_objects_command(&mut batch);
    } else {
        let mut input = Vec::new();
        while strbuf::getdelim_strip_crlf(&mut input, &mut stdin(), batch.opt.input_delim) {
            let mut name = c_str(&input);
            if batch.data.split_on_whitespace {
                // Split at first whitespace, saving the remainder (or None).
                let blank = |c: &u8| matches!(c, b' ' | b'\t');
                batch.data.rest = name.iter().position(blank).map(|at| {
                    let rest = &name[at..];
                    name = &name[..at];
                    rest[rest.iter().take_while(|c| blank(c)).count()..].to_vec()
                });
            }
            batch_one_object(name, &mut batch.output, batch.opt, &mut batch.data, batch.use_mailmap);
        }
    }
    r.cfg().warn_on_object_refname_ambiguity.set(save_warning);
    0
}

const USAGE: &[&str] = &[
    "git cat-file <type> <object>",
    "git cat-file (-e | -p | -t | -s) <object>",
    "git cat-file (--textconv | --filters)\n             [<rev>:<path|tree-ish> | --path=<path|tree-ish> <rev>]",
    "git cat-file (--batch | --batch-check | --batch-command) [--batch-all-objects]\n             [--buffer] [--follow-symlinks] [--unordered]\n             [--textconv | --filters] [-Z]",
];

pub fn cmd_cat_file(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let r = the_repository();
    let opt = Cell::new(0u8);
    let enabled: Cell<Option<BatchMode>> = Cell::new(None);
    let format: RefCell<OptString> = RefCell::default();
    let buffer_output = Cell::new(-1i32);
    let (follow_symlinks, unordered) = (Cell::new(false), Cell::new(false));
    let objects_filter: RefCell<ListObjectsFilterOptions> = RefCell::default();
    let (unknown_type, use_mailmap) = (Cell::new(false), Cell::new(false));
    let (input_nul_terminated, nul_terminated) = (Cell::new(false), Cell::new(false));
    let force_path: RefCell<OptString> = RefCell::default();
    let batch_option_callback = |mode: BatchMode, arg: Option<&[u8]>, unset: bool| {
        bug_on_opt_neg(unset);
        if enabled.get().is_some() {
            return error!("only one batch option may be specified");
        }
        enabled.set(Some(mode));
        *format.borrow_mut() = arg.map(<[u8]>::to_vec);
        0
    };
    let options = [
        // Simple queries
        opt_group("Check object existence or emit object contents"),
        opt_cmdmode(b'e', "", &opt, "check if <object> exists", b'e'),
        opt_cmdmode(b'p', "", &opt, "pretty-print <object> content", b'p'),
        opt_group("Emit [broken] object attributes"),
        opt_cmdmode(b't', "", &opt, "show object type (one of 'blob', 'tree', 'commit', 'tag', ...)", b't'),
        opt_cmdmode(b's', "", &opt, "show object size", b's'),
        opt_hidden_bool(0, "allow-unknown-type", &unknown_type, "historical option -- no-op"),
        opt_bool(0, "use-mailmap", &use_mailmap, "use mail map file"),
        opt_alias(0, "mailmap", "use-mailmap"),
        // Batch mode
        opt_group("Batch objects requested on stdin (or --batch-all-objects)"),
        opt_callback(0, "batch", "format", "show full <object> or <rev> contents", |_, arg, unset| {
            batch_option_callback(BatchMode::Contents, arg, unset)
        })
        .flags(PARSE_OPT_OPTARG | PARSE_OPT_NONEG),
        opt_callback(0, "batch-check", "format", "like --batch, but don't emit <contents>", |_, arg, unset| {
            batch_option_callback(BatchMode::Info, arg, unset)
        })
        .flags(PARSE_OPT_OPTARG | PARSE_OPT_NONEG),
        opt_bool(b'z', "", &input_nul_terminated, "stdin is NUL-terminated").flags(PARSE_OPT_HIDDEN),
        opt_bool(b'Z', "", &nul_terminated, "stdin and stdout is NUL-terminated"),
        opt_callback(0, "batch-command", "format", "read commands from stdin", |_, arg, unset| {
            batch_option_callback(BatchMode::QueueAndDispatch, arg, unset)
        })
        .flags(PARSE_OPT_OPTARG | PARSE_OPT_NONEG),
        opt_cmdmode(
            0,
            "batch-all-objects",
            &opt,
            "with --batch[-check]: ignores stdin, batches all known objects",
            b'b',
        ),
        // Batch-specific options
        opt_group("Change or optimize batch output"),
        opt_bool(0, "buffer", &buffer_output, "buffer --batch output"),
        opt_bool(0, "follow-symlinks", &follow_symlinks, "follow in-tree symlinks"),
        opt_bool(0, "unordered", &unordered, "do not order objects before emitting them"),
        // Textconv options, stand-alone
        opt_group("Emit object (blob or tree) with conversion or filter (stand-alone, or with batch)"),
        opt_cmdmode(0, "textconv", &opt, "run textconv on object's content", b'c'),
        opt_cmdmode(0, "filters", &opt, "run filters on object's content", b'w'),
        opt_string(0, "path", &force_path, "blob|tree", "use a <path> for (--textconv | --filters); Not with 'batch'"),
        opt_parse_list_objects_filter(&objects_filter),
    ];

    repo_config(Some(r), &mut |var, value, kvi| {
        if userdiff_config(var, value) < 0 {
            return -1;
        }
        git_default_config(var, value, kvi)
    });
    let argc = parse_options(&mut args, prefix, &options, USAGE, 0);
    let opt = opt.get();
    let opt_cw = matches!(opt, b'c' | b'w');
    let mut mailmap = UseMailmap::default();
    mailmap.set(use_mailmap.get());

    let objects_filter = objects_filter.borrow();
    match &objects_filter.choice {
        ListObjectsFilterChoice::Disabled => {}
        ListObjectsFilterChoice::BlobNone
        | ListObjectsFilterChoice::BlobLimit(_)
        | ListObjectsFilterChoice::ObjectType(_) => {
            if enabled.get().is_none() {
                usagef!("objects filter only supported in batch mode");
            }
        }
        choice => usagef!("objects filter not supported: '{}'", choice.config_name()),
    }

    let all_objects = opt == b'b';
    let force_path = force_path.borrow();

    // Option compatibility
    if force_path.is_some() && !opt_cw {
        usage_msg_opt(
            format_args!("'{}=<{}>' needs '{}' or '{}'", "--path", "path|tree-ish", "--filters", "--textconv"),
            USAGE,
            &options,
        );
    }

    // Option compatibility with batch mode
    let Some(batch_mode) = enabled.get() else {
        let batch_only = [
            (follow_symlinks.get(), "--follow-symlinks"),
            (buffer_output.get() >= 0, "--buffer"),
            (all_objects, "--batch-all-objects"),
            (input_nul_terminated.get(), "-z"),
            (nul_terminated.get(), "-Z"),
        ];
        if let Some((_, option)) = batch_only.iter().find(|(given, _)| *given) {
            usage_msg_opt(format_args!("'{}' requires a batch mode", option), USAGE, &options);
        }
        r.settings_mut().command_requires_full_index = false;

        let (exp_type, obj_name) = if opt != 0 {
            match (&args[..], opt) {
                ([], b'c') => usage_msg_opt(format_args!("<rev> required with '--textconv'"), USAGE, &options),
                ([], b'w') => usage_msg_opt(format_args!("<rev> required with '--filters'"), USAGE, &options),
                ([], _) => {
                    usage_msg_opt(format_args!("<object> required with '-{}'", char::from(opt)), USAGE, &options)
                }
                ([obj_name], _) => (None, obj_name),
                _ => usage_msg_opt(format_args!("too many arguments"), USAGE, &options),
            }
        } else {
            match &args[..] {
                [] => usage_with_options(USAGE, &options),
                [exp_type, obj_name] => (Some(exp_type.as_slice()), obj_name),
                _ => usage_msg_opt(
                    format_args!("only two arguments allowed in <type> <object> mode, not {}", argc),
                    USAGE,
                    &options,
                ),
            }
        };
        return cat_one_file(opt, exp_type, obj_name, force_path.as_deref(), &mailmap);
    };

    r.settings_mut().command_requires_full_index = false;
    if !opt_cw && opt != 0 && !all_objects {
        usage_msg_opt(format_args!("'-{}' is incompatible with batch mode", char::from(opt)), USAGE, &options);
    } else if !opt_cw && argc != 0 {
        usage_msg_opt(format_args!("batch modes take no arguments"), USAGE, &options);
    }

    let format = format.borrow();
    let nul_terminated = nul_terminated.get();
    let mut batch = BatchOptions {
        objects_filter: &objects_filter,
        follow_symlinks: follow_symlinks.get(),
        batch_mode,
        // Batch defaults
        buffer_output: if buffer_output.get() < 0 { all_objects } else { buffer_output.get() != 0 },
        all_objects,
        unordered: unordered.get(),
        transform_mode: if opt_cw { opt } else { 0 },
        input_delim: if nul_terminated || input_nul_terminated.get() { 0 } else { b'\n' },
        output_delim: if nul_terminated { 0 } else { b'\n' },
        format: format.as_deref(),
    };
    batch_objects(&mut batch, &mut mailmap)
}
