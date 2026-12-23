//! `git log`, `git show` and other commands that show commits. Ported from
//! builtin/log.c.
//!
//! (C) Copyright 2006 Linus Torvalds
//!               2006 Junio Hamano

mod cherry;
mod format_patch;

pub use cherry::cmd_cherry;
pub use format_patch::cmd_format_patch;

use crate::commit::{list_free, set_commit_buffer};
use crate::config::{
    KeyValueInfo, config_error_nonbool, git_config_bool, git_config_int, git_config_string, repo_config,
};
use crate::date::parse_date_format;
use crate::diff::*;
use crate::diff_lib::rev_result_code;
use crate::diff_merges::{
    diff_merges_config, diff_merges_default_to_dense_combined, diff_merges_default_to_first_parent,
};
use crate::environment::get_log_output_encoding;
use crate::grep::grep_config;
use crate::hash::ObjectId;
use crate::line_log::line_log_init;
use crate::log_tree::{DecorationFilter, load_ref_decorations, parse_decorate_color_config};
use crate::mailmap::Mailmap;
use crate::notes::load_display_notes;
use crate::object::{ObjectType, add_object_array, s_isdir};
use crate::object_name::{GET_OID_RECORD_PATH, get_oid_with_context};
use crate::pager::{isatty, pager_in_use, setup_pager};
use crate::parse::git_parse_maybe_bool;
use crate::parse_options::*;
use crate::parse_options_cb::{opt_quiet, opt_string_list};
use crate::pathspec::Pathspec;
use crate::pretty::{
    CmitFmt, PrettyPrintContext, UserformatWant, get_commit_format, pp_user_info, userformat_find_requirements,
};
use crate::reflog_walk::ReflogWalkInfo;
use crate::refs::{DecorationType, ref_namespaces};
use crate::repository::{Repository, the_repository};
use crate::revision::*;
use crate::stdio;
use crate::string_list::StringList;
use crate::tree::{ReadTree, read_tree};
use crate::usage::{b, you_still_use_that};
use crate::write_or_die::write_or_die;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const FORMAT_PATCH_NAME_MAX_DEFAULT: i32 = 64;

const LOG_USAGE: [&str; 2] =
    ["git log [<options>] [<revision-range>] [[--] <path>...]", "git show [<options>] <object>..."];

fn session_is_interactive() -> bool {
    isatty(1) || pager_in_use()
}

fn auto_decoration_style() -> i32 {
    if session_is_interactive() { DECORATE_SHORT_REFS } else { 0 }
}

/// Returns `None` for an unknown style.
fn parse_decoration_style(value: Option<&[u8]>) -> Option<i32> {
    match (git_parse_maybe_bool(value), value) {
        (Some(true), _) | (None, Some(b"short")) => Some(DECORATE_SHORT_REFS),
        (Some(false), _) => Some(0),
        (None, Some(b"full")) => Some(DECORATE_FULL_REFS),
        (None, Some(b"auto")) => Some(auto_decoration_style()),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DefaultFollow {
    No,
    Yes,
    Merges,
}

struct LogConfig {
    default_abbrev_commit: bool,
    default_show_root: bool,
    default_follow: DefaultFollow,
    default_show_signature: bool,
    default_encode_email_headers: bool,
    decoration_style: i32,
    use_mailmap_config: bool,
    fmt_patch_subject_prefix: Option<Vec<u8>>,
    fmt_patch_name_max: i32,
    fmt_pretty: Option<Vec<u8>>,
    default_date_mode: Option<Vec<u8>>,

    /// Note: `git_log_config()` does not touch this member and that
    /// is very deliberate. This member is only to be used to
    /// resurrect whatchanged that is deprecated.
    i_still_use_this: bool,
}

impl LogConfig {
    fn new() -> LogConfig {
        LogConfig {
            default_abbrev_commit: false,
            default_show_root: true,
            default_follow: DefaultFollow::No,
            default_show_signature: false,
            default_encode_email_headers: true,
            decoration_style: auto_decoration_style(),
            use_mailmap_config: true,
            fmt_patch_subject_prefix: Some(b"PATCH".to_vec()),
            fmt_patch_name_max: FORMAT_PATCH_NAME_MAX_DEFAULT,
            fmt_pretty: None,
            default_date_mode: None,
            i_still_use_this: false,
        }
    }

    /// The configuration of all commands but format-patch
    fn read() -> LogConfig {
        let mut cfg = LogConfig::new();
        init_diff_ui_defaults();
        repo_config(Some(the_repository()), &mut |var, value, kvi| git_log_config(var, value, kvi, &mut cfg));
        cfg
    }
}

/// `repo_init_revisions()` followed by the configuration of the grep filter
fn init_revisions(prefix: Option<&[u8]>) -> RevInfo {
    let r = the_repository();
    let mut rev = RevInfo::new(r, prefix);
    repo_config(Some(r), &mut |var, value, _| grep_config(var, value, &mut rev.grep_filter.params));
    rev
}

fn cmd_log_init_defaults(rev: &mut RevInfo, cfg: &LogConfig) {
    if cfg.fmt_pretty.is_some() {
        get_commit_format(cfg.fmt_pretty.as_deref(), rev);
    }
    if cfg.default_follow != DefaultFollow::No {
        rev.diffopt.flags.default_follow_renames = true;
    }
    if cfg.default_follow == DefaultFollow::Merges {
        rev.diffopt.flags.default_follow_merges = true;
    }
    rev.verbose_header = true;
    init_diffstat_widths(&mut rev.diffopt);
    rev.diffopt.flags.recursive = true;
    rev.diffopt.flags.allow_textconv = true;
    rev.abbrev_commit = cfg.default_abbrev_commit;
    rev.show_root_diff = cfg.default_show_root;
    rev.subject_prefix.clone_from(&cfg.fmt_patch_subject_prefix);
    rev.patch_name_max = cfg.fmt_patch_name_max;
    rev.show_signature = cfg.default_show_signature;
    rev.encode_email_headers = cfg.default_encode_email_headers;

    if let Some(mode) = &cfg.default_date_mode {
        rev.date_mode = parse_date_format(mode, pager_in_use);
    }
}

fn set_default_decoration_filter(filter: &mut DecorationFilter, mut use_default: bool) {
    let r = the_repository();
    if let Ok(Some(config_exclude)) = r.config_get_string_multi("log.excludeDecoration") {
        filter.exclude_ref_config_pattern.extend(config_exclude);
    }

    // By default, decorate_all is disabled. Enable it if
    // log.initialDecorationSet=all. Don't ever disable it by config,
    // since the command-line takes precedent.
    if use_default && r.config_get_string("log.initialdecorationset").as_deref() == Some(b"all") {
        use_default = false;
    }

    if !use_default
        || !filter.exclude_ref_pattern.is_empty()
        || !filter.include_ref_pattern.is_empty()
        || !filter.exclude_ref_config_pattern.is_empty()
    {
        return;
    }

    // No command-line or config options were given, so
    // populate with sensible defaults.
    for info in ref_namespaces() {
        if info.decoration != DecorationType::None {
            filter.include_ref_pattern.push(info.ref_.to_vec());
        }
    }
}

fn strings(list: &StringList) -> Vec<Vec<u8>> {
    list.iter().map(|item| item.string.clone()).collect()
}

fn cmd_log_init_finish(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    rev: &mut RevInfo,
    opt: &SetupRevisionOpt,
    cfg: &mut LogConfig,
) {
    let r = the_repository();
    let quiet = Cell::new(0);
    let source = Cell::new(false);
    let mailmap = Cell::new(cfg.use_mailmap_config);
    let i_still_use_this = Cell::new(cfg.i_still_use_this);
    let decoration_style = Cell::new(cfg.decoration_style);
    let decoration_given = Cell::new(false);
    let use_default_decoration_filter = Cell::new(true);
    let decorate_refs_include = RefCell::new(StringList::new());
    let decorate_refs_exclude = RefCell::new(StringList::new());
    let line_args = RefCell::new(StringList::new());
    let options = [
        opt_quiet(&quiet, "suppress diff output"),
        opt_bool(0, "source", &source, "show source"),
        opt_bool(0, "use-mailmap", &mailmap, "use mail map file"),
        opt_hidden_bool(0, "i-still-use-this", &i_still_use_this, "<use this deprecated command>"),
        opt_alias(0, "mailmap", "use-mailmap"),
        opt_callback(0, "clear-decorations", "", "clear all previously-defined decoration filters", |_, _, _| {
            decorate_refs_include.borrow_mut().clear();
            decorate_refs_exclude.borrow_mut().clear();
            use_default_decoration_filter.set(false);
            0
        })
        .flags(PARSE_OPT_NOARG | PARSE_OPT_NONEG),
        opt_string_list(
            0,
            "decorate-refs",
            &decorate_refs_include,
            "pattern",
            "only decorate refs that match <pattern>",
        ),
        opt_string_list(
            0,
            "decorate-refs-exclude",
            &decorate_refs_exclude,
            "pattern",
            "do not decorate refs that match <pattern>",
        ),
        opt_callback(0, "decorate", "", "decorate options", |_, arg, unset| {
            decoration_style.set(match arg {
                _ if unset => 0,
                Some(arg) => {
                    parse_decoration_style(Some(arg)).unwrap_or_else(|| die!("invalid --decorate option: {}", b(arg)))
                }
                None => DECORATE_SHORT_REFS,
            });
            decoration_given.set(true);
            0
        })
        .flags(PARSE_OPT_OPTARG),
        opt_callback(
            b'L',
            "",
            "range:file",
            "trace the evolution of line range <start>,<end> or function :<funcname> in <file>",
            |_, arg, unset| {
                bug_on_opt_neg(unset);
                let Some(arg) = arg else { return -1 };
                line_args.borrow_mut().append(arg);
                0
            },
        ),
    ];

    parse_options(
        &mut args,
        prefix,
        &options,
        &LOG_USAGE,
        PARSE_OPT_KEEP_ARGV0 | PARSE_OPT_KEEP_UNKNOWN_OPT | PARSE_OPT_KEEP_DASHDASH,
    );
    drop(options);
    cfg.i_still_use_this = i_still_use_this.get();
    cfg.decoration_style = decoration_style.get();
    let line_args = line_args.into_inner();
    if !line_args.is_empty() {
        rev.line_level_traverse = true;
    }

    if quiet.get() != 0 {
        rev.diffopt.output_format |= DIFF_FORMAT_NO_OUTPUT;
    }
    let args = setup_revisions(args, rev, Some(opt));

    // Any arguments at this point are not recognized
    if let Some(arg) = args.get(1) {
        die!("unrecognized argument: {}", b(arg));
    }

    if rev.line_level_traverse && !rev.prune_data.items.is_empty() {
        die!("-L<range>:<file> cannot be used with pathspec");
    }

    let mut w = UserformatWant::default();
    userformat_find_requirements(None, &mut w);

    if !rev.show_notes_given && (!rev.pretty_given || w.notes) {
        rev.show_notes = true;
    }
    if rev.show_notes {
        load_display_notes(Some(&rev.notes_opt));
    }

    if rev.diffopt.pickaxe_opts & DIFF_PICKAXE_KINDS_MASK != 0
        || rev.diffopt.filter != 0
        || rev.diffopt.flags.follow_renames
    {
        rev.always_show_header = false;
    }

    if source.get() || w.source {
        rev.sources = Some(Default::default());
    }

    if mailmap.get() {
        let mut map = Mailmap::default();
        map.read(r);
        rev.mailmap = Some(Rc::new(map));
    }

    if rev.pretty_given && rev.commit_format == CmitFmt::Raw {
        // "log --pretty=raw" is special; ignore UI oriented
        // configuration variables such as decoration.
        if !decoration_given.get() {
            cfg.decoration_style = 0;
        }
        if !rev.abbrev_commit_given {
            rev.abbrev_commit = false;
        }
    }

    if rev.commit_format == CmitFmt::Userformat {
        if !w.decorate {
            // Disable decoration loading if the format will not
            // show them anyway.
            cfg.decoration_style = 0;
        } else if cfg.decoration_style == 0 {
            // If we are going to show them, make sure we do load
            // them here, but taking care not to override a
            // specific style set by config or --decorate.
            cfg.decoration_style = DECORATE_SHORT_REFS;
        }
    }

    if cfg.decoration_style != 0 || rev.simplify_by_decoration {
        let mut filter = DecorationFilter {
            include_ref_pattern: strings(&decorate_refs_include.borrow()),
            exclude_ref_pattern: strings(&decorate_refs_exclude.borrow()),
            exclude_ref_config_pattern: Vec::new(),
        };
        set_default_decoration_filter(&mut filter, use_default_decoration_filter.get());

        if cfg.decoration_style != 0 {
            rev.show_decorations = true;
        }

        load_ref_decorations(Some(&filter), cfg.decoration_style);
    }

    if rev.line_level_traverse {
        line_log_init(rev, prefix, &line_args);
    }

    setup_pager(r);
}

fn cmd_log_init(
    args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    rev: &mut RevInfo,
    opt: &SetupRevisionOpt,
    cfg: &mut LogConfig,
) {
    cmd_log_init_defaults(rev, cfg);
    cmd_log_init_finish(args, prefix, rev, opt, cfg);
}

fn cmd_log_walk_no_free(rev: &mut RevInfo) -> i32 {
    let mut saved_nrl = 0;
    let mut saved_dcctc = false;

    if !rev.prepare_walk() {
        die!("revision walk setup failed");
    }

    // For --check and --exit-code, the exit code is based on CHECK_FAILED
    // and HAS_CHANGES being accumulated in rev.diffopt, so be careful to
    // retain that state information if replacing rev.diffopt in this loop
    while let Some(commit) = rev.get_revision() {
        if !rev.log_tree_commit(commit) && rev.max_count >= 0 {
            // We decremented max_count in get_revision,
            // but we didn't actually show the commit.
            rev.max_count += 1;
        }
        if rev.reflog_info.is_none() && !rev.remerge_diff {
            // We may show a given commit multiple times when
            // walking the reflogs. Therefore we still need it.
            //
            // Likewise, we potentially still need the parents
            // of already shown commits to determine merge
            // bases when showing remerge diffs.
            set_commit_buffer(commit, None);
            list_free(commit.parents());
            commit.set_parents(None);
        }
        saved_nrl = saved_nrl.max(rev.diffopt.needed_rename_limit);
        saved_dcctc |= rev.diffopt.degraded_cc_to_c;
    }
    rev.diffopt.degraded_cc_to_c = saved_dcctc;
    rev.diffopt.needed_rename_limit = saved_nrl;

    let result = rev_result_code(rev);
    if rev.diffopt.output_format & DIFF_FORMAT_CHECKDIFF != 0 && rev.diffopt.flags.check_failed {
        return 2;
    }
    result
}

fn cmd_log_walk(rev: &mut RevInfo) -> i32 {
    rev.diffopt.no_free = true;
    let retval = cmd_log_walk_no_free(rev);
    rev.diffopt.no_free = false;
    diff_free(&mut rev.diffopt);
    retval
}

fn git_log_config(var: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo, cfg: &mut LogConfig) -> i32 {
    match var {
        b"format.pretty" => return git_config_string(&mut cfg.fmt_pretty, var, value),
        b"format.subjectprefix" => return git_config_string(&mut cfg.fmt_patch_subject_prefix, var, value),
        b"format.filenamemaxlength" => cfg.fmt_patch_name_max = git_config_int(var, value, kvi),
        b"format.encodeemailheaders" => cfg.default_encode_email_headers = git_config_bool(var, value),
        b"log.abbrevcommit" => cfg.default_abbrev_commit = git_config_bool(var, value),
        b"log.date" => return git_config_string(&mut cfg.default_date_mode, var, value),
        // maybe warn about unknown styles?
        b"log.decorate" => cfg.decoration_style = parse_decoration_style(value).unwrap_or(0),
        b"log.diffmerges" => {
            let Some(value) = value else { return config_error_nonbool(var) };
            return if diff_merges_config(value) { 0 } else { -1 };
        }
        b"log.showroot" => cfg.default_show_root = git_config_bool(var, value),
        b"log.follow" => {
            cfg.default_follow = match (git_parse_maybe_bool(value), value) {
                (Some(true), _) => DefaultFollow::Yes,
                (Some(false), _) => DefaultFollow::No,
                (None, Some(b"merges")) => DefaultFollow::Merges,
                _ => return error!("invalid value for '{}': '{}'", b(var), b(value.unwrap_or_default())),
            }
        }
        b"log.mailmap" => cfg.use_mailmap_config = git_config_bool(var, value),
        b"log.showsignature" => cfg.default_show_signature = git_config_bool(var, value),
        _ => {
            if let Some(slot_name) = var.strip_prefix(b"color.decorate.") {
                return parse_decorate_color_config(var, slot_name, value);
            }
            return git_diff_ui_config(var, value, kvi);
        }
    }
    0
}

pub fn cmd_whatchanged(args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _: Option<&'static Repository>) -> i32 {
    let mut cfg = LogConfig::read();
    let mut rev = init_revisions(prefix);

    rev.diff = true;
    rev.simplify_history = false;
    let opt = SetupRevisionOpt { def: Some(b"HEAD".to_vec()), revarg_opt: REVARG_COMMITTISH, ..Default::default() };
    cmd_log_init(args, prefix, &mut rev, &opt, &mut cfg);

    if !cfg.i_still_use_this {
        you_still_use_that(
            "git whatchanged",
            Some(
                "\n\
                 hint: You can replace 'git whatchanged <opts>' with:\n\
                 hint:\tgit log <opts> --raw --no-merges\n\
                 hint: Or make an alias:\n\
                 hint:\tgit config set --global alias.whatchanged 'log --raw --no-merges'\n\
                 \n",
            ),
        );
    }

    if rev.diffopt.output_format == 0 {
        rev.diffopt.output_format = DIFF_FORMAT_RAW;
    }

    cmd_log_walk(&mut rev)
}

fn show_tagger(buf: &[u8], rev: &RevInfo) {
    let mut out = Vec::new();
    let mut pp = PrettyPrintContext { fmt: rev.commit_format, date_mode: rev.date_mode.clone(), ..Default::default() };
    pp_user_info(&mut pp, "Tagger", &mut out, buf, &get_log_output_encoding());
    rev.diffopt.out().write(&out);
}

fn show_blob_object(oid: &ObjectId, rev: &RevInfo, obj_name: &[u8]) -> i32 {
    let r = rev.repo;
    rev.diffopt.out().flush();
    if rev.diffopt.flags.textconv_set_via_cmdline && rev.diffopt.flags.allow_textconv {
        let Ok((oidc, obj_context)) = get_oid_with_context(r, obj_name, GET_OID_RECORD_PATH) else {
            die!("not a valid object name {}", b(obj_name));
        };
        if let Some(path) = &obj_context.path
            && let Some(buf) = textconv_object(r, path, obj_context.mode, &oidc, true)
        {
            write_or_die(1, &buf);
            return 0;
        }
    }
    r.objects().stream_blob_to_fd(1, oid, None, false)
}

fn show_tag_object(oid: &ObjectId, rev: &RevInfo) -> i32 {
    let Some((_, buf)) = rev.repo.objects().read_object(oid) else {
        return error!("could not read object {}", oid);
    };

    let mut rest = &buf[..];
    while !rest.is_empty() && rest[0] != b'\n' {
        if let Some(ident) = rest.strip_prefix(b"tagger ") {
            show_tagger(ident, rev);
        }
        rest = rest.iter().position(|&c| c == b'\n').map_or(b"", |eol| &rest[eol + 1..]);
    }

    rev.diffopt.out().write(rest);
    0
}

fn show_setup_revisions_tweak(rev: &mut RevInfo) {
    if rev.first_parent_only {
        diff_merges_default_to_first_parent(rev);
    } else {
        diff_merges_default_to_dense_combined(rev);
    }
    if rev.diffopt.output_format == 0 {
        rev.diffopt.output_format = DIFF_FORMAT_PATCH;
    }
}

/// The line that introduces an object that is not a commit
fn show_object_header(rev: &RevInfo, kind: &str, name: &[u8], end: &[u8]) {
    if rev.shown_one {
        stdio::stdout().putc(b'\n');
    }
    let (color, reset) = (rev.diffopt.color(ColorDiff::Commit), rev.diffopt.color(ColorDiff::Reset));
    rev.diffopt.out().write(&[color, kind.as_bytes(), b" ", name, reset, end].concat());
}

pub fn cmd_show(args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _: Option<&'static Repository>) -> i32 {
    let r = the_repository();
    let mut cfg = LogConfig::read();

    if r.has_git_dir() {
        r.settings_mut().command_requires_full_index = false;
    }

    let mut rev = init_revisions(prefix);

    rev.diff = true;
    rev.always_show_header = true;
    rev.no_walk = true;
    rev.diffopt.stat_width = -1; // Scale to real terminal size

    let opt =
        SetupRevisionOpt { def: Some(b"HEAD".to_vec()), tweak: Some(show_setup_revisions_tweak), ..Default::default() };
    cmd_log_init(args, prefix, &mut rev, &opt, &mut cfg);

    if !rev.no_walk {
        return cmd_log_walk(&mut rev);
    }

    rev.diffopt.no_free = true;
    let mut ret = 0;
    for entry in std::mem::take(&mut rev.pending) {
        let name = entry.name.as_deref().unwrap_or_default();
        let mut o = entry.item;
        while ret == 0 {
            match o.type_() {
                ObjectType::Blob => ret = show_blob_object(&o.oid, &rev, name),
                ObjectType::Tag => {
                    let t = o.as_tag().expect("checked");
                    let oid = t.tagged_oid();

                    show_object_header(&rev, "tag", t.tag().unwrap_or_default(), b"\n");
                    ret = show_tag_object(&o.oid, &rev);
                    rev.shown_one = true;
                    if ret != 0 {
                        break;
                    }
                    match r.parse_object(&oid) {
                        Some(tagged) => o = tagged,
                        None => ret = error!("could not read object {}", oid),
                    }
                    continue;
                }
                ObjectType::Tree => {
                    show_object_header(&rev, "tree", name, b"\n\n");
                    read_tree(r, o.as_tree().expect("checked"), &Pathspec::default(), &mut |_, _, path, mode| {
                        rev.diffopt.out().write(&[path, if s_isdir(mode) { b"/\n" } else { b"\n" }].concat());
                        ReadTree::Continue
                    });
                    rev.shown_one = true;
                }
                ObjectType::Commit => {
                    add_object_array(o, Some(name), &mut rev.pending);
                    ret = cmd_log_walk_no_free(&mut rev);
                    rev.pending.clear();
                }
                _ => ret = error!("unknown type: {}", o.type_() as i32),
            }
            break;
        }
        if ret != 0 {
            break;
        }
    }

    rev.diffopt.no_free = false;
    diff_free(&mut rev.diffopt);
    ret
}

/// This is equivalent to "git log -g --abbrev-commit --pretty=oneline"
pub fn cmd_log_reflog(args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _: Option<&'static Repository>) -> i32 {
    let mut cfg = LogConfig::read();
    let r = the_repository();
    let mut rev = RevInfo::new(r, prefix);
    rev.reflog_info = Some(Box::new(ReflogWalkInfo::default()));
    repo_config(Some(r), &mut |var, value, _| grep_config(var, value, &mut rev.grep_filter.params));

    rev.verbose_header = true;
    let opt = SetupRevisionOpt { def: Some(b"HEAD".to_vec()), ..Default::default() };
    cmd_log_init_defaults(&mut rev, &cfg);
    rev.abbrev_commit = true;
    rev.commit_format = CmitFmt::Oneline;
    rev.use_terminator = true;
    rev.always_show_header = true;
    cmd_log_init_finish(args, prefix, &mut rev, &opt, &mut cfg);

    cmd_log_walk(&mut rev)
}

fn log_setup_revisions_tweak(rev: &mut RevInfo) {
    // If --follow is not used, use the log.follow option.
    if rev.diffopt.flags.default_follow_renames
        && !rev.diffopt.flags.follow_renames
        && diff_check_follow_pathspec(&rev.prune_data, false)
    {
        rev.diffopt.flags.follow_renames = true;
        rev.diffopt.flags.follow_merges = rev.diffopt.flags.default_follow_merges;
    }

    if rev.first_parent_only {
        diff_merges_default_to_first_parent(rev);
    }
}

pub fn cmd_log(args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _: Option<&'static Repository>) -> i32 {
    let mut cfg = LogConfig::read();
    let mut rev = init_revisions(prefix);

    rev.always_show_header = true;
    let opt = SetupRevisionOpt {
        def: Some(b"HEAD".to_vec()),
        revarg_opt: REVARG_COMMITTISH,
        tweak: Some(log_setup_revisions_tweak),
        ..Default::default()
    };
    cmd_log_init(args, prefix, &mut rev, &opt, &mut cfg);

    cmd_log_walk(&mut rev)
}
