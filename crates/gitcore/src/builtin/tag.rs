//! `git tag`. Ported from builtin/tag.c.
//
// Copyright (c) 2007 Kristian Høgsberg <krh@redhat.com>,
//                    Carlos Rica <jasampler@gmail.com>
// Based on git-tag.sh and mktag.c by Linus Torvalds.

use crate::advice::Advice;
use crate::color::{GitColorbool, git_color_config, parse_color_option};
use crate::column::*;
use crate::commit::{add_header_signature, find_commit_subject, lookup_commit_reference};
use crate::config::{config_error_nonbool, git_config_bool, repo_config};
use crate::date::{DateModeType, show_date};
use crate::editor::launch_editor;
use crate::environment::{DEFAULT_ABBREV, comment_line_str, git_default_config};
use crate::git::setup_auto_pager;
use crate::gpg_interface::*;
use crate::hash::ObjectId;
use crate::ident::{IDENT_STRICT, git_committer_info};
use crate::object::ObjectType;
use crate::object_file::hash_object_file;
use crate::object_file_convert::convert_object_file;
use crate::object_name::{repo_find_unique_abbrev, repo_get_oid};
use crate::pager::pager_in_use;
use crate::parse_options::*;
use crate::parse_options_cb::*;
use crate::path::repo_git_path;
use crate::ref_filter::setup_ref_filter_porcelain_msg;
use crate::ref_filter::*;
use crate::refs::{REF_FORCE_CREATE_REFLOG, REF_NO_DEREF, RefValue, check_tag_ref, get_main_ref_store};
use crate::repository::{Repository, the_repository};
use crate::stdio::exit;
use crate::strbuf;
use crate::string_list::StringList;
use crate::tag::gpg_verify_tag;
use crate::trailer::{amend_file_with_trailers, trailer_config_init};
use crate::usage::b;
use crate::wrapper::{close, getenv, unlink_or_warn, xopen};
use crate::write_or_die::write_or_die;
use std::cell::{Cell, RefCell};

const GIT_TAG_USAGE: &[&str] = &[
    "git tag [-a | -s | -u <key-id>] [-f] [-m <msg> | -F <file>] [-e]
        [(--trailer <token>[(=|:)<value>])...]
        <tagname> [<commit> | <object>]",
    "git tag -d <tagname>...",
    "git tag [-n[<num>]] -l [--contains <commit>] [--no-contains <commit>]
        [--points-at <object>] [--column[=<options>] | --no-column]
        [--create-reflog] [--sort=<key>] [--format=<format>]
        [--merged <commit>] [--no-merged <commit>] [<pattern>...]",
    "git tag -v [--format=<format>] <tagname>...",
];

fn list_tags(filter: &mut RefFilter, lines: i32, sorting: &[RefSorting], format: Option<Vec<u8>>, mut f: RefFormat) {
    let lines = if lines == -1 { 0 } else { lines };
    f.format = format.unwrap_or_else(|| {
        if lines != 0 {
            format!("%(align:15)%(refname:lstrip=2)%(end) %(contents:lines={lines})").into_bytes()
        } else {
            b"%(refname:lstrip=2)".to_vec()
        }
    });
    if verify_ref_format(&mut f) != 0 {
        die!("unable to parse format string");
    }
    filter.with_commit_tag_algo = true;
    filter_and_format_refs(filter, FILTER_REFS_TAGS, sorting, &f);
}

/// Calls `f` with the name, the full name and the value of each tag.
fn for_each_tag_name(args: &[Vec<u8>], mut f: impl FnMut(&[u8], Vec<u8>, ObjectId) -> bool) -> i32 {
    let mut had_error = 0;
    for name in args {
        let ref_ = [b"refs/tags/", &name[..]].concat();
        let Some(oid) = get_main_ref_store(the_repository()).read_ref(&ref_) else {
            error!("tag '{}' not found.", b(name));
            had_error = 1;
            continue;
        };
        if !f(name, ref_, oid) {
            had_error = 1;
        }
    }
    had_error
}

fn delete_tags(args: &[Vec<u8>]) -> i32 {
    let r = the_repository();
    let mut refs_to_delete: StringList = StringList::new();
    let mut oids = Vec::new();
    let mut result = for_each_tag_name(args, |_, ref_, oid| {
        refs_to_delete.append(ref_);
        oids.push(oid);
        true
    });
    let refs = get_main_ref_store(r);
    if refs.delete_refs(None, &refs_to_delete, REF_NO_DEREF) != 0 {
        result = 1;
    }
    for (name, oid) in refs_to_delete.strings().zip(&oids) {
        if !refs.ref_exists(name) {
            let abbrev = repo_find_unique_abbrev(r, oid, DEFAULT_ABBREV.get());
            printf!(_("Deleted tag '{}' (was {})\n"), b(&name[10..]), abbrev);
        }
    }
    result
}

fn verify_tag(name: &[u8], oid: ObjectId, format: Option<&RefFormat>) -> bool {
    let flags = if format.is_some() { GPG_VERIFY_OMIT_STATUS } else { GPG_VERIFY_VERBOSE };
    if !gpg_verify_tag(the_repository(), &oid, Some(name), flags) {
        return false;
    }
    if let Some(format) = format {
        pretty_print_ref(name, oid, None, format);
    }
    true
}

/// Appends the signature. Returns the name of the object in the other hash
/// function if there is one, or an error.
fn do_sign(buffer: &mut Vec<u8>) -> Result<Option<ObjectId>, ()> {
    let r = the_repository();
    let keyid = get_signing_key();
    let sign = |buffer: &[u8]| {
        let mut sig = Vec::new();
        if sign_buffer(buffer, &mut sig, keyid.as_deref(), 0) != 0 { Err(()) } else { Ok(sig) }
    };

    let sig = sign(buffer)?;
    let mut compat_oid = None;
    if let Some(compat) = r.compat_hash_algo() {
        let algo = r.hash_algo();
        let mut compat_buf = convert_object_file(r, algo, compat, buffer, ObjectType::Tag, true).ok_or(())?;
        let compat_sig = sign(&compat_buf)?;
        add_header_signature(&mut compat_buf, &sig, algo);
        compat_buf.extend_from_slice(&compat_sig);
        compat_oid = Some(hash_object_file(compat, &compat_buf, ObjectType::Tag));
        if !compat_sig.is_empty() {
            add_header_signature(buffer, &compat_sig, compat);
        }
    }
    buffer.extend_from_slice(&sig);
    Ok(compat_oid)
}

fn write_tag_body(fd: i32, oid: &ObjectId) {
    let Some((ObjectType::Tag, buf)) = the_repository().objects().read_object(oid) else { return };
    let payload = parse_signature(&buf).map(|(payload, _)| payload);
    let buf = payload.as_ref().unwrap_or(&buf);
    // skip header
    if let Some(sp) = strbuf::until_nul(buf).windows(2).position(|w| w == b"\n\n") {
        write_or_die(fd, &buf[sp + 2..]);
    }
}

fn build_tag_object(buf: &mut Vec<u8>, sign: bool) -> Result<ObjectId, i32> {
    let mut compat_oid = None;
    if sign {
        compat_oid = do_sign(buf).map_err(|()| error!("unable to sign the tag"))?;
    }
    let oid = the_repository().objects().write_object_ext(buf, ObjectType::Tag, compat_oid.as_ref(), 0);
    oid.ok_or_else(|| error!("unable to write tag file"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CleanupMode {
    None,
    Space,
    All,
}

struct CreateTagOptions {
    message_given: bool,
    use_editor: bool,
    sign: bool,
    cleanup_mode: CleanupMode,
}

fn create_tag(
    object: &ObjectId,
    object_ref: &[u8],
    tag: &[u8],
    mut buf: Vec<u8>,
    opt: &CreateTagOptions,
    prev: Option<&ObjectId>,
    trailer_args: &[Vec<u8>],
    path: &[u8],
) -> ObjectId {
    let Some(type_) = the_repository().objects().object_type(object) else { die!("bad object type.") };
    if type_ == ObjectType::Tag {
        advise_if_enabled!(
            Advice::NestedTag,
            "You have created a nested tag. The object referred to by your new tag is\n\
             already a tag. If you meant to tag the object that it points to, use:\n\
             \n\
             \tgit tag -f {} {}^{{}}",
            b(tag),
            b(object_ref)
        );
    }

    let header = xstrfmt!(
        "object {}\ntype {}\ntag {}\ntagger {}\n\n",
        object,
        type_.name(),
        b(tag),
        b(&git_committer_info(IDENT_STRICT))
    );

    let should_edit = opt.use_editor || !opt.message_given;
    if should_edit || !trailer_args.is_empty() {
        // write the template message before editing:
        let fd = xopen(path, libc::O_CREAT | libc::O_TRUNC | libc::O_WRONLY, 0o600);
        if opt.message_given && !buf.is_empty() {
            if !buf.ends_with(b"\n") {
                buf.push(b'\n');
            }
            write_or_die(fd, &buf);
            buf.clear();
        } else if let Some(prev) = prev {
            write_tag_body(fd, prev);
        } else {
            let comment = comment_line_str();
            let (name, start) = (b(tag), b(&comment));
            let text = if opt.cleanup_mode == CleanupMode::All {
                tr!("\nWrite a message for tag:\n  {}\nLines starting with '{}' will be ignored.\n", name, start)
            } else {
                tr!(
                    "\nWrite a message for tag:\n  {}\nLines starting with '{}' will be kept; you may remove them \
                     yourself if you want to.\n",
                    name,
                    start
                )
            };
            let mut template = b"\n".to_vec();
            strbuf::commented_addf(&mut template, &comment, format_args!("{}", text));
            write_or_die(fd, &template);
        }
        close(fd);

        if !trailer_args.is_empty() && amend_file_with_trailers(path, trailer_args) != 0 {
            die!("unable to pass trailers to --trailers");
        }

        if should_edit {
            if launch_editor(path, Some(&mut buf), &[]) != 0 {
                eprintf!(_("Please supply the message using either -m or -F option.\n"));
                exit(1);
            }
        } else {
            buf.clear();
            if strbuf::read_file(&mut buf, path) < 0 {
                die_errno!("failed to read '{}'", b(path));
            }
        }
    }

    if opt.cleanup_mode != CleanupMode::None {
        let comment = (opt.cleanup_mode == CleanupMode::All).then(comment_line_str);
        strbuf::stripspace(&mut buf, comment.as_deref());
    }
    if !opt.message_given && buf.is_empty() {
        die!("no tag message?");
    }

    buf.splice(0..0, header);
    build_tag_object(&mut buf, opt.sign).unwrap_or_else(|_| {
        eprintf!(_("The tag message has been left in {}\n"), b(path));
        exit(128)
    })
}

fn create_reflog_msg(oid: &ObjectId) -> Vec<u8> {
    let r = the_repository();
    let mut sb = getenv("GIT_REFLOG_ACTION")
        .unwrap_or_else(|| xstrfmt!("tag: tagging {}", repo_find_unique_abbrev(r, oid, DEFAULT_ABBREV.get())));
    sb.extend_from_slice(b" (");
    match r.objects().object_type(oid) {
        Some(ObjectType::Commit) => {
            match r.objects().read_object(oid) {
                Some((_, buf)) => {
                    let (subject, len) = find_commit_subject(&buf);
                    sb.extend_from_slice(&subject[..len]);
                }
                None => sb.extend_from_slice(b"commit object"),
            }
            if let Some(c) = lookup_commit_reference(r, oid) {
                addf!(sb, ", {}", b(&show_date(c.date(), 0, &DateModeType::Short.into())));
            }
        }
        Some(ObjectType::Tree) => sb.extend_from_slice(b"tree object"),
        Some(ObjectType::Blob) => sb.extend_from_slice(b"blob object"),
        Some(ObjectType::Tag) => sb.extend_from_slice(b"other tag object"),
        _ => sb.extend_from_slice(b"object of unknown type"),
    }
    sb.push(b')');
    sb
}

pub fn cmd_tag(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let r = the_repository();
    let (cmdmode, lines) = (Cell::new(0u8), Cell::new(-1i32));
    let (annotate, force, edit_flag) = (Cell::new(false), Cell::new(false), Cell::new(false));
    let (create_reflog, icase, omit_empty) = (Cell::new(false), Cell::new(false), Cell::new(false));
    let sign = Cell::new(-1i32);
    let msg: RefCell<OptString> = RefCell::default();
    let (cleanup_arg, msgfile): (RefCell<OptString>, RefCell<OptString>) = Default::default();
    let (keyid, format_arg): (RefCell<OptString>, RefCell<OptString>) = Default::default();
    let trailer_args: RefCell<Vec<Vec<u8>>> = RefCell::default();
    let filter = RefCell::new(RefFilter::default());
    let points_at = RefCell::default();
    let sorting_options: RefCell<StringList> = RefCell::default();
    let use_color = Cell::new(GitColorbool::Unknown);
    let colopts = Cell::new(0u32);

    let options = [
        opt_cmdmode(b'l', "list", &cmdmode, "list tag names", b'l'),
        opt_integer(b'n', "", &lines, "print <n> lines of each tag message").flags(PARSE_OPT_OPTARG).defval(1),
        opt_cmdmode(b'd', "delete", &cmdmode, "delete tags", b'd'),
        opt_cmdmode(b'v', "verify", &cmdmode, "verify tags", b'v'),
        opt_group("Tag creation options"),
        opt_bool(b'a', "annotate", &annotate, "annotated tag, needs a message"),
        opt_callback(b'm', "message", "message", "tag message", |_, arg, unset| {
            bug_on_opt_neg(unset);
            let Some(arg) = arg else { return -1 };
            let mut msg = msg.borrow_mut();
            let msg = msg.get_or_insert_default();
            if !msg.is_empty() {
                msg.extend_from_slice(b"\n\n");
            }
            msg.extend_from_slice(arg);
            0
        })
        .flags(PARSE_OPT_NONEG),
        opt_filename(b'F', "file", &msgfile, "read message from file"),
        opt_strvec(0, "trailer", &trailer_args, "trailer", "add custom trailer(s)"),
        opt_bool(b'e', "edit", &edit_flag, "force edit of tag message"),
        opt_bool(b's', "sign", &sign, "annotated and GPG-signed tag"),
        opt_cleanup(&cleanup_arg),
        opt_string(b'u', "local-user", &keyid, "key-id", "use another key to sign the tag"),
        opt_force(&force, "replace the tag if exists", 0),
        opt_bool(0, "create-reflog", &create_reflog, "create a reflog"),
        opt_group("Tag listing options"),
        opt_column(0, "column", "show tag list in columns", |_, arg, unset| {
            let mut value = colopts.get();
            let ret = parseopt_column_callback(&mut value, arg, unset);
            colopts.set(value);
            ret
        }),
        opt_contains("print only tags that contain the commit", |arg| add_with_commit(&filter, arg)),
        opt_no_contains("print only tags that don't contain the commit", |arg| add_no_commit(&filter, arg)),
        opt_with("print only tags that contain the commit", |arg| add_with_commit(&filter, arg)),
        opt_without("print only tags that don't contain the commit", |arg| add_no_commit(&filter, arg)),
        opt_merged(&filter, "print only tags that are merged"),
        opt_no_merged(&filter, "print only tags that are not merged"),
        opt_bool(0, "omit-empty", &omit_empty, "do not output a newline after empty formatted refs"),
        opt_ref_sort(&sorting_options),
        opt_callback(0, "points-at", "object", "print only tags of the object", |_, arg, unset| {
            parse_opt_object_name(&points_at, arg, unset)
        })
        .flags(PARSE_OPT_LASTARG_DEFAULT)
        .defval("HEAD"),
        opt_string(0, "format", &format_arg, "format", "format to use for the output"),
        opt_color(&use_color, "respect format colors", parse_color_option),
        opt_bool(b'i', "ignore-case", &icase, "sorting and filtering are case insensitive"),
    ];

    setup_ref_filter_porcelain_msg();

    // Try to set sort keys from config. If config does not set any,
    // fall back on default (refname) sorting.
    let (mut config_sign_tag, mut force_sign_annotate) = (false, false);
    repo_config(Some(r), &mut |var, value, kvi| {
        match var {
            b"tag.gpgsign" => config_sign_tag = git_config_bool(var, value),
            b"tag.sort" => {
                let Some(value) = value else { return config_error_nonbool(var) };
                sorting_options.borrow_mut().append(value);
            }
            b"tag.forcesignannotated" => force_sign_annotate = git_config_bool(var, value),
            _ if var.starts_with(b"column.") => {
                let mut opts = colopts.get();
                let ret = git_column_config(var, value, Some(b"tag"), &mut opts);
                colopts.set(opts);
                return ret;
            }
            _ => {
                if git_color_config(var, value, git_config_bool) < 0 {
                    return -1;
                }
                return git_default_config(var, value, kvi);
            }
        }
        0
    });
    if sorting_options.borrow().is_empty() {
        sorting_options.borrow_mut().append("refname");
    }

    parse_options(&mut args, prefix, &options, GIT_TAG_USAGE, 0);

    let filter = &mut *filter.borrow_mut();
    filter.points_at = points_at.take();
    let only_in_list = [
        (lines.get() != -1, "-n"),
        (!filter.with_commit.is_empty(), "--contains"),
        (!filter.no_commit.is_empty(), "--no-contains"),
        (!filter.points_at.is_empty(), "--points-at"),
        (!filter.reachable_from.is_empty(), "--merged"),
        (!filter.unreachable_from.is_empty(), "--no-merged"),
    ];
    let only_in_list = only_in_list.iter().find_map(|&(given, name)| given.then_some(name));
    let mut mode = cmdmode.get();
    if mode == 0 && (args.is_empty() || only_in_list.is_some()) {
        mode = b'l';
    }

    if mode == b'l' {
        setup_auto_pager("tag", true);
    }

    let trailer_args = trailer_args.take();
    if !trailer_args.is_empty() {
        trailer_config_init();
    }

    let mut sign = if sign.get() == -1 { mode == 0 && config_sign_tag } else { sign.get() != 0 };
    if let Some(keyid) = keyid.take() {
        sign = true;
        set_signing_key(&keyid);
    }
    let (msg, msgfile) = (msg.take(), msgfile.take());
    let message_given = msg.is_some() || msgfile.is_some();
    let create_tag_object = sign || annotate.get() || message_given || edit_flag.get() || !trailer_args.is_empty();
    if (create_tag_object || force.get()) && mode != 0 {
        usage_with_options(GIT_TAG_USAGE, &options);
    }

    let mut colopts = colopts.get();
    finalize_colopts(&mut colopts, -1, pager_in_use);
    if mode == b'l' && lines.get() != -1 {
        if explicitly_enable_column(colopts) {
            die!("options '{}' and '{}' cannot be used together", "--column", "-n");
        }
        colopts = 0;
    }
    let mut sorting = ref_sorting_options(&sorting_options.borrow());
    ref_sorting_set_sort_flags_all(&mut sorting, REF_SORTING_ICASE, icase.get());
    filter.ignore_case = icase.get();
    let format_arg = format_arg.take();
    let mut format = RefFormat { use_color: use_color.get(), omit_empty: omit_empty.get(), ..RefFormat::default() };
    match mode {
        b'l' => {
            if column_active(colopts) {
                let copts = ColumnOptions { padding: 2, ..ColumnOptions::default() };
                if run_column_filter(colopts, Some(&copts)) != 0 {
                    die!("could not start 'git column'");
                }
            }
            filter.name_patterns = args;
            list_tags(filter, lines.get(), &sorting, format_arg, format);
            if column_active(colopts) {
                stop_column_filter();
            }
            return 0;
        }
        _ if only_in_list.is_some() => {
            die!("the '{}' option is only allowed in list mode", only_in_list.unwrap_or_default());
        }
        b'd' => return delete_tags(&args),
        b'v' => {
            let has_format = format_arg.is_some();
            format.format = format_arg.unwrap_or_default();
            if has_format && verify_ref_format(&mut format) != 0 {
                usage_with_options(GIT_TAG_USAGE, &options);
            }
            return for_each_tag_name(&args, |name, _, oid| verify_tag(name, oid, has_format.then_some(&format)));
        }
        _ => {}
    }

    let mut buf = Vec::new();
    match (msg, &msgfile) {
        (Some(_), Some(_)) => die!("options '{}' and '{}' cannot be used together", "-F", "-m"),
        (Some(msg), None) => buf = msg,
        (None, Some(msgfile)) if msgfile == b"-" => {
            if strbuf::read(&mut buf, 0, 1024) < 0 {
                die_errno!("cannot read '{}'", b(msgfile));
            }
        }
        (None, Some(msgfile)) => {
            if strbuf::read_file(&mut buf, msgfile) < 0 {
                die_errno!("could not open or read '{}'", b(msgfile));
            }
        }
        (None, None) => {}
    }

    let tag = &args[0][..];
    if args.len() > 2 {
        die!("too many arguments");
    }
    let object_ref = args.get(1).map_or(&b"HEAD"[..], |arg| arg);
    let Some(mut object) = repo_get_oid(r, object_ref) else {
        die!("Failed to resolve '{}' as a valid ref.", b(object_ref));
    };
    let mut ref_ = Vec::new();
    if !check_tag_ref(&mut ref_, tag) {
        die!("'{}' is not a valid tag name.", b(tag));
    }
    let refs = get_main_ref_store(r);
    let prev = refs.read_ref(&ref_);
    if prev.is_some() && !force.get() {
        die!("tag '{}' already exists", b(tag));
    }

    let cleanup_mode = match cleanup_arg.take().as_deref() {
        None | Some(b"strip") => CleanupMode::All,
        Some(b"verbatim") => CleanupMode::None,
        Some(b"whitespace") => CleanupMode::Space,
        Some(cleanup_arg) => die!("Invalid cleanup mode {}", b(cleanup_arg)),
    };

    let reflog_msg = create_reflog_msg(&object);

    let mut path = None;
    if create_tag_object {
        let opt = CreateTagOptions {
            message_given,
            use_editor: edit_flag.get(),
            sign: sign || (force_sign_annotate && !annotate.get()),
            cleanup_mode,
        };
        let path = path.insert(repo_git_path(r, "TAG_EDITMSG"));
        object = create_tag(&object, object_ref, tag, buf, &opt, prev.as_ref(), &trailer_args, path);
    }

    let null = r.hash_algo().null_oid();
    let mut err = Vec::new();
    let mut transaction = refs.transaction_begin(0);
    let old = Some(RefValue::Oid(prev.as_ref().unwrap_or(&null)));
    let flags = if create_reflog.get() { REF_FORCE_CREATE_REFLOG } else { 0 };
    if transaction.update(&ref_, Some(RefValue::Oid(&object)), old, flags, Some(&reflog_msg), &mut err).is_err()
        || transaction.commit(&mut err).is_err()
    {
        if let Some(path) = &path {
            eprintf!(_("The tag message has been left in {}\n"), b(path));
        }
        die!("{}", b(&err));
    }
    if let Some(path) = &path {
        unlink_or_warn(path);
    }
    if let Some(prev) = prev.filter(|prev| force.get() && *prev != object) {
        let abbrev = repo_find_unique_abbrev(r, &prev, DEFAULT_ABBREV.get());
        printf!(_("Updated tag '{}' (was {})\n"), b(tag), abbrev);
    }
    0
}
