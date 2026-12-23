//! `git format-patch`

use super::cherry::get_patch_ids;
use super::{LogConfig, git_log_config};
use crate::abspath::{is_absolute_path, prefix_filename};
use crate::alloc::CommitRef;
use crate::branch::read_branch_desc;
use crate::color::GitColorbool;
use crate::commit::{lookup_commit_or_die, lookup_commit_reference_by_name, set_commit_buffer};
use crate::commit_reach::{repo_get_merge_bases, repo_get_merge_bases_many, repo_in_merge_bases};
use crate::config::{
    KeyValueInfo, config_error_nonbool, git_config_bool, git_config_pathname, git_config_string, repo_config,
};
use crate::cstdlib::strtol_i;
use crate::ctype::isspace;
use crate::date::DateModeType;
use crate::diff::*;
use crate::diff_lib::show_interdiff;
use crate::grep::grep_config;
use crate::hash::ObjectId;
use crate::ident::{IDENT_NO_DATE, IDENT_NO_NAME, IDENT_STRICT, git_committer_info, split_ident_line};
use crate::log_tree::{MIME_BOUNDARY_LEADER, fmt_output_commit, fmt_output_subject};
use crate::notes::{DisplayNotesOpt, load_display_notes};
use crate::object_name::repo_get_oid;
use crate::oid_array::OidArray;
use crate::pager::setup_pager;
use crate::parse::git_parse_maybe_bool;
use crate::parse_options::*;
use crate::parse_options_cb::{opt_quiet, opt_strvec, parse_opt_object_name};
use crate::patch_ids::commit_patch_id;
use crate::path::{ScldError, safe_create_leading_directories};
use crate::pretty::{
    CmitFmt, PrettyPrintContext, format_subject, has_non_ascii, pp_email_subject, pp_remainder, pp_user_info,
    repo_format_commit_message,
};
use crate::progress::start_delayed_progress;
use crate::range_diff::{
    CREATION_FACTOR_FOR_THE_SAME_SERIES, RANGE_DIFF_MAX_MEMORY_DEFAULT, RangeDiffOptions, is_range_diff_range,
    show_range_diff,
};
use crate::refs::{RESOLVE_REF_READING, get_main_ref_store, repo_dwim_ref};
use crate::remote::{branch_get, branch_get_upstream};
use crate::repository::{Repository, the_repository};
use crate::revision::*;
use crate::shortlog::{SHORTLOG_GROUP_AUTHOR, Shortlog};
use crate::stdio;
use crate::strbuf::read_file;
use crate::string_list::StringList;
use crate::tree_diff::diff_tree_oid;
use crate::usage::{b, die_message_fmt, errno};
use crate::version::GIT_VERSION;
use crate::wrapper::{fopen_for_writing, mkdir};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

const MAIL_DEFAULT_WRAP: i32 = 72;
const COVER_FROM_AUTO_MAX_SUBJECT_LEN: usize = 100;

const FORMAT_PATCH_USAGE: [&str; 1] = ["git format-patch [<options>] [<since> | <revision-range>]"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum CoverSetting {
    Unset,
    Off,
    On,
    Auto,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ThreadLevel {
    Unset,
    Shallow,
    Deep,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CoverFromDescription {
    None,
    Message,
    Subject,
    Auto,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AutoBaseSetting {
    Never,
    Always,
    WhenAble,
}

struct FormatConfig {
    log: LogConfig,
    thread: ThreadLevel,
    do_signoff: bool,
    auto_base: AutoBaseSetting,
    base_commit: Option<Vec<u8>>,
    from: Option<Vec<u8>>,
    signature: Option<Vec<u8>>,
    signature_file: Option<Vec<u8>>,
    config_cover_letter: CoverSetting,
    fmt_cover_letter_commit_list: Option<Vec<u8>>,
    config_output_directory: Option<Vec<u8>>,
    cover_from_description_mode: CoverFromDescription,
    show_notes: bool,
    notes_opt: DisplayNotesOpt,
    numbered_cmdline_opt: bool,
    numbered: bool,
    auto_number: bool,
    default_attach: Option<Vec<u8>>,
    extra_hdr: Vec<Vec<u8>>,
    extra_to: Vec<Vec<u8>>,
    extra_cc: Vec<Vec<u8>>,
    keep_subject: bool,
    subject_prefix: bool,
    sprefix: Vec<u8>,
    fmt_patch_suffix: Option<Vec<u8>>,
    force_in_body_from: bool,
    stdout_mboxrd: bool,
    format_no_prefix: bool,
}

impl FormatConfig {
    fn new() -> FormatConfig {
        FormatConfig {
            log: LogConfig::new(),
            thread: ThreadLevel::Unset,
            do_signoff: false,
            auto_base: AutoBaseSetting::Never,
            base_commit: None,
            from: None,
            signature: None,
            signature_file: None,
            config_cover_letter: CoverSetting::Unset,
            fmt_cover_letter_commit_list: None,
            config_output_directory: None,
            cover_from_description_mode: CoverFromDescription::Message,
            show_notes: false,
            notes_opt: DisplayNotesOpt::new(),
            numbered_cmdline_opt: false,
            numbered: false,
            auto_number: true,
            default_attach: None,
            extra_hdr: Vec::new(),
            extra_to: Vec::new(),
            extra_cc: Vec::new(),
            keep_subject: false,
            subject_prefix: false,
            sprefix: Vec::new(),
            fmt_patch_suffix: Some(b".patch".to_vec()),
            force_in_body_from: false,
            stdout_mboxrd: false,
            format_no_prefix: false,
        }
    }

    fn add_header(&mut self, value: &[u8]) {
        let len = value.iter().rposition(|&c| c != b'\n').map_or(0, |i| i + 1);
        let value = &value[..len];
        let has_prefix = |prefix: &[u8]| value.len() >= 4 && value[..4].eq_ignore_ascii_case(prefix);
        if has_prefix(b"to: ") {
            self.extra_to.push(value[4..].to_vec());
        } else if has_prefix(b"cc: ") {
            self.extra_cc.push(value[4..].to_vec());
        } else {
            self.extra_hdr.push(value.to_vec());
        }
    }
}

fn parse_cover_from_description(arg: Option<&[u8]>) -> CoverFromDescription {
    match arg {
        None | Some(b"default" | b"message") => CoverFromDescription::Message,
        Some(b"none") => CoverFromDescription::None,
        Some(b"subject") => CoverFromDescription::Subject,
        Some(b"auto") => CoverFromDescription::Auto,
        Some(arg) => die!("{}: invalid cover from description mode", b(arg)),
    }
}

fn git_format_config(var: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo, cfg: &mut FormatConfig) -> i32 {
    let is = |s: &[u8]| value.is_some_and(|value| value.eq_ignore_ascii_case(s));
    match var {
        b"format.headers" => match value {
            None => die!("format.headers without value"),
            Some(value) => cfg.add_header(value),
        },
        b"format.suffix" => return git_config_string(&mut cfg.fmt_patch_suffix, var, value),
        b"format.to" | b"format.cc" => {
            let Some(value) = value else { return config_error_nonbool(var) };
            let list = if var == b"format.to" { &mut cfg.extra_to } else { &mut cfg.extra_cc };
            list.push(value.to_vec());
        }
        b"diff.color" | b"color.diff" | b"color.ui" | b"diff.submodule" => {}
        b"format.numbered" => {
            if is(b"auto") {
                cfg.auto_number = true;
                return 0;
            }
            cfg.numbered = git_config_bool(var, value);
            cfg.auto_number = cfg.auto_number && cfg.numbered;
        }
        b"format.attach" => {
            cfg.default_attach = match value {
                Some(b"") => None,
                Some(value) => Some(value.to_vec()),
                None => Some(GIT_VERSION.into()),
            }
        }
        b"format.thread" => {
            cfg.thread = if is(b"deep") {
                ThreadLevel::Deep
            } else if is(b"shallow") || git_config_bool(var, value) {
                ThreadLevel::Shallow
            } else {
                ThreadLevel::Unset
            }
        }
        b"format.signoff" => cfg.do_signoff = git_config_bool(var, value),
        b"format.signature" => {
            cfg.signature = None;
            return git_config_string(&mut cfg.signature, var, value);
        }
        b"format.signaturefile" => {
            cfg.signature_file = None;
            return git_config_pathname(&mut cfg.signature_file, var, value);
        }
        b"format.coverletter" => {
            cfg.config_cover_letter = if is(b"auto") {
                CoverSetting::Auto
            } else if git_config_bool(var, value) {
                CoverSetting::On
            } else {
                CoverSetting::Off
            }
        }
        b"format.commitlistformat" => return git_config_string(&mut cfg.fmt_cover_letter_commit_list, var, value),
        b"format.outputdirectory" => return git_config_string(&mut cfg.config_output_directory, var, value),
        b"format.useautobase" => {
            cfg.auto_base = if is(b"whenAble") {
                AutoBaseSetting::WhenAble
            } else if git_config_bool(var, value) {
                AutoBaseSetting::Always
            } else {
                AutoBaseSetting::Never
            }
        }
        b"format.from" => {
            cfg.from = match git_parse_maybe_bool(value) {
                None => value.map(<[u8]>::to_vec),
                Some(true) => Some(git_committer_info(IDENT_NO_DATE)),
                Some(false) => None,
            }
        }
        b"format.forceinbodyfrom" => cfg.force_in_body_from = git_config_bool(var, value),
        b"format.notes" => match git_parse_maybe_bool(value) {
            None => cfg.notes_opt.enable_ref(&mut cfg.show_notes, value.unwrap_or_default()),
            Some(true) => cfg.notes_opt.enable_default(&mut cfg.show_notes),
            Some(false) => cfg.notes_opt.disable(&mut cfg.show_notes),
        },
        b"format.coverfromdescription" => cfg.cover_from_description_mode = parse_cover_from_description(value),
        b"format.mboxrd" => cfg.stdout_mboxrd = git_config_bool(var, value),
        b"format.noprefix" => {
            let Some(no_prefix) = git_parse_maybe_bool(value) else {
                let status = die_message_fmt(format_args!(
                    "bad boolean config value '{}' for '{}'",
                    b(value.unwrap_or_default()),
                    b(var)
                ));
                advise!(
                    "'{}' used to accept any value and treat that as 'true'.\n\
                     Now it only accepts boolean values, like what '{}' does.\n",
                    b(var),
                    "diff.noprefix"
                );
                stdio::exit(status);
            };
            cfg.format_no_prefix = no_prefix;
        }

        // ignore some porcelain config which would otherwise be parsed by
        // git_diff_ui_config(), via git_log_config(); we can't just avoid
        // diff_ui_config completely, because we do care about some ui options
        // like color.
        b"diff.noprefix" => {}
        _ => return git_log_config(var, value, kvi, &mut cfg.log),
    }
    0
}

/// Where the patches are written
struct Output {
    /// `None` for one stream
    directory: Option<Vec<u8>>,
    /// The part of the file names that is not shown
    offset: usize,
    quiet: bool,
}

impl Output {
    /// Makes the file for a commit or the cover letter the output of `rev`.
    /// Returns whether that worked.
    fn open_next_file(&self, commit: Option<CommitRef>, subject: &[u8], rev: &mut RevInfo) -> bool {
        let mut filename = self.directory.clone().unwrap_or_default();
        if filename.last().is_some_and(|&c| c != b'/') {
            filename.push(b'/');
        }

        if rev.numbered_files {
            addf!(filename, "{}", rev.nr);
        } else if let Some(commit) = commit {
            fmt_output_commit(&mut filename, commit, rev);
        } else {
            fmt_output_subject(&mut filename, subject, rev);
        }

        if !self.quiet {
            stdio::puts(&filename[self.offset..]);
        }

        let Some(file) = fopen_for_writing(&filename) else {
            error_errno!("cannot open patch file {}", b(&filename));
            return false;
        };
        rev.diffopt.file = DiffFile::Stream(Rc::new(RefCell::new(file)));
        true
    }

    /// `set_outdir()`
    fn set_directory(&mut self, prefix: Option<&'static [u8]>) {
        if self.directory.as_ref().is_some_and(|dir| is_absolute_path(dir)) {
            return;
        }
        let Some(prefix) = prefix.filter(|prefix| !prefix.is_empty()) else {
            if self.directory.is_none() {
                // The user did not explicitly ask for "./"
                self.offset = 2;
                self.directory = Some(b"./".to_vec());
            }
            return;
        };

        self.offset = prefix.len();
        self.directory = Some(match &self.directory {
            None => prefix.to_vec(),
            Some(dir) => prefix_filename(Some(prefix), dir),
        });
    }
}

fn gen_message_id(info: &mut RevInfo, base: &str) {
    let mut buf = Vec::new();
    // SAFETY: time() accepts a null pointer.
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    let committer = git_committer_info(IDENT_NO_NAME | IDENT_NO_DATE | IDENT_STRICT);
    addf!(buf, "{}.{}.git.{}", base, now, b(&committer));
    info.message_id = Some(buf);
}

fn print_signature(signature: Option<&[u8]>, rev: &RevInfo) {
    let Some(signature) = signature.filter(|signature| !signature.is_empty()) else { return };
    let mut file = rev.diffopt.out();
    file.write(b"-- \n");
    file.write(signature);
    if !signature.ends_with(b"\n") {
        file.putc(b'\n');
    }
    file.putc(b'\n');
}

fn find_branch_name(rev: &RevInfo) -> Option<Vec<u8>> {
    let mut interesting = rev.cmdline.iter().filter(|entry| entry.flags & UNINTERESTING == 0);
    let (Some(entry), None) = (interesting.next(), interesting.next()) else { return None };
    let (_, found) = repo_dwim_ref(the_repository(), &entry.name, false);
    let (branch_oid, full_ref) = found?;
    let branch = full_ref.strip_prefix(b"refs/heads/")?;
    entry.item.is_some_and(|item| item.oid == branch_oid).then(|| branch.to_vec())
}

fn show_diffstat(rev: &RevInfo, origin: CommitRef, head: CommitRef) {
    let mut opts = rev.diffopt.copy();
    opts.output_format = DIFF_FORMAT_SUMMARY | DIFF_FORMAT_DIFFSTAT;
    diff_setup_done(&mut opts);

    let r = the_repository();
    diff_tree_oid(origin.tree_oid(r).as_ref(), head.tree_oid(r).as_ref(), b"", &mut opts);
    diffcore_std(&mut opts);
    diff_flush(&mut opts);

    rev.diffopt.out().putc(b'\n');
}

fn prepare_cover_text(
    pp: &mut PrettyPrintContext<'_>,
    description_file: Option<&[u8]>,
    branch_name: Option<&[u8]>,
    sb: &mut Vec<u8>,
    encoding: &[u8],
    need_8bit_cte: i32,
    mode: CoverFromDescription,
) {
    let mut description = Vec::new();
    if mode != CoverFromDescription::None {
        if let Some(file) = description_file.filter(|file| !file.is_empty()) {
            if read_file(&mut description, file) < 0 {
                die_errno!("unable to read branch description file '{}'", b(file));
            }
        } else if let Some(name) = branch_name.filter(|name| !name.is_empty()) {
            description = read_branch_desc(name).unwrap_or_default();
        }
    }

    let mut subject: &[u8] = b"*** SUBJECT HERE ***";
    let mut body: &[u8] = b"*** BLURB HERE ***";
    let mut subject_sb = Vec::new();
    if !description.is_empty() {
        if matches!(mode, CoverFromDescription::Subject | CoverFromDescription::Auto) {
            body = format_subject(Some(&mut subject_sb), &description, b" ");
        }
        if mode == CoverFromDescription::Message
            || mode == CoverFromDescription::Auto && subject_sb.len() > COVER_FROM_AUTO_MAX_SUBJECT_LEN
        {
            body = &description;
        } else {
            subject = &subject_sb;
        }
    }

    pp_email_subject(pp, &mut subject, sb, encoding, need_8bit_cte);
    pp_remainder(pp, &mut body, sb, 0);
}

/// `notes` is what `--range-diff-notes` asks for, to override the notes
/// behavior of format-patch.
fn get_notes_args(notes: Option<&StringList>, rev: &mut RevInfo) {
    let refs = |list: &[Vec<u8>]| list.iter().map(|ref_| [b"--notes=", &ref_[..]].concat()).collect::<Vec<_>>();
    let extra = &rev.notes_opt.extra_notes_refs;
    let args = if let Some(notes) = notes {
        if notes.is_empty() { vec![b"--no-notes".to_vec()] } else { refs(&super::strings(notes)) }
    } else if !rev.show_notes {
        vec![b"--no-notes".to_vec()]
    } else if rev.notes_opt.use_default_notes == Some(true)
        || rev.notes_opt.use_default_notes.is_none() && extra.is_empty()
    {
        vec![b"--notes".to_vec()]
    } else {
        refs(&super::strings(extra))
    };
    rev.rdiff_log_arg.extend(args);
}

fn generate_shortlog_cover_letter(rev: &RevInfo, list: &[CommitRef]) {
    let mut log = Shortlog::new();
    log.wrap_lines = true;
    log.wrap = MAIL_DEFAULT_WRAP;
    log.in1 = 2;
    log.in2 = 4;
    log.groups = SHORTLOG_GROUP_AUTHOR;
    log.finish_setup();
    for &commit in list {
        log.add_commit(commit);
    }

    log.output(&rev.diffopt);
}

fn generate_commit_list_cover(cover: &RevInfo, format: &[u8], list: &[CommitRef]) {
    let mut rev = RevInfo::new(the_repository(), None);
    rev.total = list.len() as i32;
    for (i, &commit) in list.iter().rev().enumerate() {
        rev.nr = i as i32 + 1;
        let mut commit_line = Vec::new();
        let ctx = PrettyPrintContext { rev: Some(&rev), ..Default::default() };
        repo_format_commit_message(the_repository(), commit, format, &mut commit_line, &ctx);
        commit_line.push(b'\n');
        cover.diffopt.out().write(&commit_line);
    }
    cover.diffopt.out().putc(b'\n');
}

/// What describes the series in the cover letter
struct Cover<'a> {
    origin: Option<CommitRef>,
    description_file: Option<&'a [u8]>,
    branch_name: Option<&'a [u8]>,
    /// The format of the list of commits
    format: &'a [u8],
}

fn make_cover_letter(rev: &mut RevInfo, output: &Output, list: &[CommitRef], cfg: &FormatConfig, cover: &Cover<'_>) {
    let r = the_repository();
    let encoding = b"UTF-8";
    let head = list[0];

    if !rev.commit_format.is_mail() {
        die!("cover letter needs email format");
    }

    let from = cfg.from.clone().unwrap_or_else(|| git_committer_info(0));

    if output.directory.is_some() && !output.open_next_file(None, b"cover-letter", rev) {
        die!("failed to create cover-letter file");
    }

    let (after_subject, mut need_8bit_cte) = rev.log_write_email_headers(head, false);

    if need_8bit_cte == 0 && list.iter().any(|commit| has_non_ascii(&commit.buffer(r))) {
        need_8bit_cte = 1;
    }

    let found_name = if cover.branch_name.is_none() { find_branch_name(rev) } else { None };
    let branch_name = cover.branch_name.or(found_name.as_deref());

    let mut sb = Vec::new();
    let mut pp = PrettyPrintContext {
        fmt: CmitFmt::Email,
        after_subject,
        date_mode: DateModeType::Rfc2822.into(),
        rev: Some(rev),
        encode_email_headers: rev.encode_email_headers,
        ..Default::default()
    };
    pp_user_info(&mut pp, "", &mut sb, &from, encoding);
    prepare_cover_text(
        &mut pp,
        cover.description_file,
        branch_name,
        &mut sb,
        encoding,
        need_8bit_cte,
        cfg.cover_from_description_mode,
    );
    sb.push(b'\n');
    rev.diffopt.out().write(&sb);

    if let Some(format) = cover.format.strip_prefix(b"log:") {
        generate_commit_list_cover(rev, format, list);
    } else if cover.format == b"shortlog" {
        generate_shortlog_cover_letter(rev, list);
    } else if cover.format == b"modern" {
        generate_commit_list_cover(rev, b"%w(72)[%(count)/%(total)] %s", list);
    } else if cover.format.contains(&b'%') {
        generate_commit_list_cover(rev, cover.format, list);
    } else {
        die!("'{}' is not a valid format string", b(cover.format));
    }

    // We can only do diffstat with a unique reference point
    if let Some(origin) = cover.origin {
        show_diffstat(rev, origin, head);
    }

    if rev.idiff_oid1.is_some() {
        rev.diffopt.out().write(&[rev.idiff_title.as_deref().unwrap_or_default(), b"\n"].concat());
        show_interdiff(rev.idiff_oid1.as_ref(), rev.idiff_oid2.as_ref(), 0, &rev.diffopt);
    }

    if let (Some(rdiff1), Some(rdiff2)) = (&rev.rdiff1, &rev.rdiff2) {
        // Pass minimum required diff-options to range-diff; others
        // can be added later if deemed desirable.
        let mut opts = DiffOptions::new(r);
        opts.file = rev.diffopt.file.clone();
        opts.use_color = rev.diffopt.use_color;
        diff_setup_done(&mut opts);
        let range_diff_opts = RangeDiffOptions {
            creation_factor: rev.creation_factor,
            dual_color: true,
            left_only: false,
            right_only: false,
            include_merges: false,
            max_memory: RANGE_DIFF_MAX_MEMORY_DEFAULT,
            diffopt: Some(&opts),
            log_arg: &rev.rdiff_log_arg,
        };
        rev.diffopt.out().write(&[rev.rdiff_title.as_deref().unwrap_or_default(), b"\n"].concat());
        show_range_diff(rdiff1, rdiff2, &range_diff_opts);
    }
}

fn clean_message_id(msg_id: &[u8]) -> Vec<u8> {
    let start = msg_id.iter().take_while(|&&c| isspace(c) || c == b'<').count();
    match msg_id[start..].iter().rposition(|&c| !isspace(c) && c != b'>') {
        Some(last) => msg_id[start..=start + last].to_vec(),
        None => die!("insane in-reply-to: {}", b(msg_id)),
    }
}

fn get_base_commit(cfg: &FormatConfig, list: &[CommitRef]) -> Option<CommitRef> {
    let r = the_repository();
    if cfg.auto_base == AutoBaseSetting::Never && cfg.base_commit.is_none() {
        // no base information is requested
        return None;
    }
    let die_on_failure = cfg.auto_base != AutoBaseSetting::WhenAble;

    let base = if let Some(name) = &cfg.base_commit {
        if cfg.auto_base != AutoBaseSetting::Never {
            BUG!("requested automatic base selection but a commit was provided");
        }
        lookup_commit_reference_by_name(name).unwrap_or_else(|| die!("unknown commit {}", b(name)))
    } else {
        let Ok(upstream) = branch_get_upstream(branch_get(None)) else {
            if die_on_failure {
                die!(
                    "failed to get upstream, if you want to record base commit automatically,\n\
                     please use git branch --set-upstream-to to track a remote branch.\n\
                     Or you could specify base commit by --base=<base-commit-id> manually"
                );
            }
            return None;
        };
        let Some(oid) = repo_get_oid(r, &upstream) else {
            if die_on_failure {
                die!("failed to resolve '{}' as a valid ref", b(&upstream));
            }
            return None;
        };
        let commit = lookup_commit_or_die(&oid, b"upstream base");
        // There should be one and only one merge base.
        match repo_get_merge_bases_many(r, commit, list).as_deref() {
            Some([base]) => *base,
            _ if die_on_failure => die!("could not find exact merge base"),
            _ => return None,
        }
    };

    // Get merge base through pair-wise computations
    // and store it in rev[0].
    let mut rev = list.to_vec();
    while rev.len() > 1 {
        let mut next = Vec::with_capacity(rev.len().div_ceil(2));
        for pair in rev.chunks(2) {
            let [one, two] = pair else {
                next.push(pair[0]);
                break;
            };
            match repo_get_merge_bases(r, *one, *two).as_deref() {
                Some([merge_base]) => next.push(*merge_base),
                _ if die_on_failure => die!("failed to find exact merge base"),
                _ => return None,
            }
        }
        rev = next;
    }

    match repo_in_merge_bases(r, base, rev[0]) {
        None => stdio::exit(128),
        Some(true) => {}
        Some(false) if die_on_failure => die!("base commit should be the ancestor of revision list"),
        Some(false) => return None,
    }

    if list.contains(&base) {
        if die_on_failure {
            die!("base commit shouldn't be in revision list");
        }
        return None;
    }
    Some(base)
}

/// `struct base_tree_info`
struct Bases {
    base_commit: ObjectId,
    patch_ids: Vec<ObjectId>,
}

fn prepare_bases(base: CommitRef, list: &[CommitRef]) -> Bases {
    let r = the_repository();
    let mut diffopt = DiffOptions::new(r);
    diffopt.flags.recursive = true;
    diff_setup_done(&mut diffopt);

    let mut revs = RevInfo::new(r, None);
    revs.max_parents = 1;
    revs.topo_order = true;
    for commit in list {
        commit.object.clear_flags(UNINTERESTING);
        revs.add_pending_object(Some(commit.obj()), b"rev_list");
    }
    let in_list: HashSet<CommitRef> = list.iter().copied().collect();
    base.object.set_flags(UNINTERESTING);
    revs.add_pending_object(Some(base.obj()), b"base");

    if !revs.prepare_walk() {
        die!("revision walk setup failed");
    }
    // Traverse the commits list, get prerequisite patch ids
    // and stuff them in bases structure.
    let mut patch_ids = Vec::new();
    while let Some(commit) = revs.get_revision() {
        if in_list.contains(&commit) {
            continue;
        }
        let Some(patch_id) = commit_patch_id(commit, &mut diffopt, false) else {
            die!("cannot get patch id");
        };
        patch_ids.push(patch_id);
    }
    Bases { base_commit: base.object.oid, patch_ids }
}

/// Only does something once, either for the cover or for the first patch.
fn print_bases(bases: &mut Option<Bases>, rev: &RevInfo) {
    let Some(bases) = bases.take() else { return };
    let mut out = Vec::new();

    // Show the base commit
    addf!(out, "\nbase-commit: {}\n", bases.base_commit);

    // Show the prerequisite patches
    for patch_id in bases.patch_ids.iter().rev() {
        addf!(out, "prerequisite-patch-id: {}\n", patch_id);
    }
    rev.diffopt.out().write(&out);
}

fn diff_title(reroll_count: Option<&[u8]>, kind: &str) -> Vec<u8> {
    // RFC may be v0, so allow -v1 to diff against v0
    match reroll_count.and_then(strtol_i).filter(|&v| v >= 1) {
        Some(v) => format!("{kind} against v{}:", v - 1).into(),
        None => format!("{kind}:").into(),
    }
}

fn infer_range_diff_ranges(prev: &[u8], origin: Option<CommitRef>, head: CommitRef) -> (Vec<u8>, Vec<u8>) {
    let head_oid = head.object.oid.to_string();
    let range = |a: &[u8], b: &[u8]| [a, b"..", b].concat();
    let prev_is_range = is_range_diff_range(prev);

    let r1 = if prev_is_range { prev.to_vec() } else { range(head_oid.as_bytes(), prev) };
    let r2 = if let Some(origin) = origin {
        range(origin.object.oid.to_string().as_bytes(), head_oid.as_bytes())
    } else if prev_is_range {
        die!("failed to infer range-diff origin of current series");
    } else {
        warning!("using '{}' as range-diff origin of current series", b(prev));
        range(prev, head_oid.as_bytes())
    };
    (r1, r2)
}

/// Adds the addresses to the extra headers of the message.
fn add_address_header(buf: &mut Vec<u8>, name: &[u8], addresses: &[Vec<u8>]) {
    if addresses.is_empty() {
        return;
    }
    buf.extend_from_slice(name);
    buf.extend_from_slice(&addresses.join(&b",\n    "[..]));
    buf.push(b'\n');
}

fn boundary_of(arg: Option<&[u8]>, unset: bool) -> Option<Vec<u8>> {
    (!unset).then(|| arg.map_or_else(|| GIT_VERSION.into(), <[u8]>::to_vec))
}

pub fn cmd_format_patch(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _: Option<&'static Repository>) -> i32 {
    let r = the_repository();
    let mut config = FormatConfig::new();
    init_diff_ui_defaults();
    repo_config(Some(r), &mut |var, value, kvi| git_format_config(var, value, kvi, &mut config));
    let mut rev = RevInfo::new(r, prefix);
    repo_config(Some(r), &mut |var, value, _| grep_config(var, value, &mut rev.grep_filter.params));

    rev.show_notes = config.show_notes;
    rev.notes_opt = config.notes_opt.clone();
    rev.commit_format = CmitFmt::Email;
    rev.encode_email_headers = config.log.default_encode_email_headers;
    rev.expand_tabs_in_log_default = 0;
    rev.verbose_header = true;
    rev.diff = true;
    rev.max_parents = 1;
    rev.diffopt.flags.recursive = true;
    rev.diffopt.no_free = true;
    let s_r_opt = SetupRevisionOpt { def: Some(b"HEAD".to_vec()), revarg_opt: REVARG_COMMITTISH, ..Default::default() };

    config.sprefix = config.log.fmt_patch_subject_prefix.clone().unwrap_or_default();
    if config.format_no_prefix {
        diff_set_noprefix(&mut rev.diffopt);
    }

    if let Some(attach) = &config.default_attach {
        rev.mime_boundary = Some(attach.clone());
        rev.no_inline = true;
    }

    let use_stdout = Cell::new(false);
    let start_number = Cell::new(-1);
    let just_numbers = Cell::new(false);
    let ignore_if_in_upstream = Cell::new(false);
    let cover_letter = Cell::new(-1);
    let cover_letter_fmt = RefCell::new(None);
    let no_binary_diff = Cell::new(false);
    let zero_commit = Cell::new(false);
    let in_reply_to = RefCell::new(None);
    let use_patch_format = Cell::new(false);
    let quiet = Cell::new(0);
    let reroll_count = RefCell::new(None);
    let cover_from_description_arg = RefCell::new(None);
    let description_file = RefCell::new(None);
    let show_progress = Cell::new(false);
    let idiff_prev = RefCell::new(OidArray::default());
    let rdiff_prev = RefCell::new(None);
    let rdiff_notes: RefCell<Option<StringList>> = RefCell::new(None);
    let rfc: RefCell<Option<Vec<u8>>> = RefCell::new(None);
    let creation_factor = Cell::new(-1);
    // The default is told apart from the same text given by the user.
    let default_signature: OptString = Some(b"\0default".to_vec());
    let signature = RefCell::new(default_signature.clone());
    let signature_file_arg = RefCell::new(None);
    let fmt_patch_suffix = RefCell::new(None);
    let output_directory: RefCell<Option<Vec<u8>>> = RefCell::new(None);
    let do_signoff = Cell::new(config.do_signoff);
    let force_in_body_from = Cell::new(config.force_in_body_from);
    let patch_name_max = Cell::new(config.log.fmt_patch_name_max);
    let extra_to = RefCell::new(std::mem::take(&mut config.extra_to));
    let extra_cc = RefCell::new(std::mem::take(&mut config.extra_cc));
    let keep_total = Cell::new(false);
    /// `--attach` and `--inline`: the boundary and `no_inline`
    type Mime = Option<(Option<Vec<u8>>, bool)>;
    let mime: RefCell<Mime> = RefCell::new(None);
    let cfg = RefCell::new(config);

    let set_numbered = |unset: bool| {
        let mut cfg = cfg.borrow_mut();
        cfg.numbered = !unset;
        cfg.numbered_cmdline_opt = !unset;
        if unset {
            cfg.auto_number = false;
        }
        0
    };
    let options = [
        opt_callback(b'n', "numbered", "", "use [PATCH n/m] even with a single patch", |_, _, unset| {
            set_numbered(unset)
        })
        .flags(PARSE_OPT_NOARG),
        opt_callback(b'N', "no-numbered", "", "use [PATCH] even with multiple patches", |_, _, _| set_numbered(true))
            .flags(PARSE_OPT_NOARG | PARSE_OPT_NONEG),
        opt_bool(b's', "signoff", &do_signoff, "add a Signed-off-by trailer"),
        opt_bool(0, "stdout", &use_stdout, "print patches to standard out"),
        opt_bool(0, "cover-letter", &cover_letter, "generate a cover letter"),
        opt_string(
            0,
            "commit-list-format",
            &cover_letter_fmt,
            "format-spec",
            "format spec used for the commit list in the cover letter",
        ),
        opt_bool(0, "numbered-files", &just_numbers, "use simple number sequence for output file names"),
        opt_string(0, "suffix", &fmt_patch_suffix, "sfx", "use <sfx> instead of '.patch'"),
        opt_integer(0, "start-number", &start_number, "start numbering patches at <n> instead of 1"),
        opt_string(b'v', "reroll-count", &reroll_count, "reroll-count", "mark the series as Nth re-roll"),
        opt_integer(0, "filename-max-length", &patch_name_max, "max length of output filename"),
        opt_callback(0, "rfc", "rfc", "add <rfc> (default 'RFC') before 'PATCH'", |_, arg, unset| {
            *rfc.borrow_mut() = (!unset).then(|| arg.unwrap_or(b"RFC").to_vec());
            0
        })
        .flags(PARSE_OPT_OPTARG),
        opt_string(
            0,
            "cover-from-description",
            &cover_from_description_arg,
            "cover-from-description-mode",
            "generate parts of a cover letter based on a branch's description",
        ),
        opt_filename(0, "description-file", &description_file, "use branch description from file"),
        opt_callback(0, "subject-prefix", "prefix", "use [<prefix>] instead of [PATCH]", |_, arg, _| {
            let mut cfg = cfg.borrow_mut();
            cfg.subject_prefix = true;
            cfg.sprefix = arg.unwrap_or_default().to_vec();
            0
        })
        .flags(PARSE_OPT_NONEG),
        opt_callback(b'o', "output-directory", "dir", "store resulting files in <dir>", |_, arg, _| {
            if output_directory.replace(arg.map(<[u8]>::to_vec)).is_some() {
                die!("two output directories?");
            }
            0
        })
        .flags(PARSE_OPT_NONEG),
        opt_callback(b'k', "keep-subject", "", "don't strip/add [PATCH]", |_, _, _| {
            keep_total.set(true);
            cfg.borrow_mut().keep_subject = true;
            0
        })
        .flags(PARSE_OPT_NOARG | PARSE_OPT_NONEG),
        opt_bool(0, "no-binary", &no_binary_diff, "don't output binary diffs"),
        opt_bool(0, "zero-commit", &zero_commit, "output all-zero hash in From header"),
        opt_bool(
            0,
            "ignore-if-in-upstream",
            &ignore_if_in_upstream,
            "don't include a patch matching a commit upstream",
        ),
        opt_set_int(b'p', "no-stat", &use_patch_format, "show patch format instead of default (patch + stat)", true)
            .flags(PARSE_OPT_NONEG),
        opt_group("Messaging"),
        opt_callback(0, "add-header", "header", "add email header", |_, arg, unset| {
            let mut cfg = cfg.borrow_mut();
            if unset {
                cfg.extra_hdr.clear();
                extra_to.borrow_mut().clear();
                extra_cc.borrow_mut().clear();
            } else {
                cfg.add_header(arg.unwrap_or_default());
                extra_to.borrow_mut().append(&mut cfg.extra_to);
                extra_cc.borrow_mut().append(&mut cfg.extra_cc);
            }
            0
        }),
        opt_strvec(0, "to", &extra_to, "email", "add To: header"),
        opt_strvec(0, "cc", &extra_cc, "email", "add Cc: header"),
        opt_callback(
            0,
            "from",
            "ident",
            "set From address to <ident> (or committer ident if absent)",
            |_, arg, unset| {
                let from = || arg.map_or_else(|| git_committer_info(IDENT_NO_DATE), <[u8]>::to_vec);
                cfg.borrow_mut().from = (!unset).then(from);
                0
            },
        )
        .flags(PARSE_OPT_OPTARG),
        opt_string(0, "in-reply-to", &in_reply_to, "message-id", "make first mail a reply to <message-id>"),
        opt_callback(0, "attach", "boundary", "attach the patch", |_, arg, unset| {
            *mime.borrow_mut() = Some((boundary_of(arg, unset), !unset));
            0
        })
        .flags(PARSE_OPT_OPTARG),
        opt_callback(0, "inline", "boundary", "inline the patch", |_, arg, unset| {
            *mime.borrow_mut() = Some((boundary_of(arg, unset), false));
            0
        })
        .flags(PARSE_OPT_OPTARG | PARSE_OPT_NONEG),
        opt_callback(0, "thread", "style", "enable message threading, styles: shallow, deep", |_, arg, unset| {
            cfg.borrow_mut().thread = match arg {
                _ if unset => ThreadLevel::Unset,
                None | Some(b"shallow") => ThreadLevel::Shallow,
                Some(b"deep") => ThreadLevel::Deep,
                // Please update _git_formatpatch() in git-completion.bash
                // when you add new options.
                _ => return 1,
            };
            0
        })
        .flags(PARSE_OPT_OPTARG),
        opt_string(0, "signature", &signature, "signature", "add a signature"),
        opt_callback(0, "base", "base-commit", "add prerequisite tree info to the patch series", |_, arg, unset| {
            let mut cfg = cfg.borrow_mut();
            let is_auto = !unset && arg == Some(b"auto");
            cfg.auto_base = if is_auto { AutoBaseSetting::Always } else { AutoBaseSetting::Never };
            cfg.base_commit = arg.filter(|_| !unset && !is_auto).map(<[u8]>::to_vec);
            0
        }),
        opt_filename(0, "signature-file", &signature_file_arg, "add a signature from a file"),
        opt_quiet(&quiet, "don't print the patch filenames"),
        opt_bool(0, "progress", &show_progress, "show progress while generating patches"),
        opt_callback(
            0,
            "interdiff",
            "rev",
            "show changes against <rev> in cover letter or single patch",
            |_, arg, unset| parse_opt_object_name(&idiff_prev, arg, unset),
        ),
        opt_string(
            0,
            "range-diff",
            &rdiff_prev,
            "refspec",
            "show changes against <refspec> in cover letter or single patch",
        ),
        opt_callback(0, "range-diff-notes", "note", "override notes behavior for the range diff", |_, arg, unset| {
            let mut notes = rdiff_notes.borrow_mut();
            let notes = notes.get_or_insert_with(StringList::new);
            match arg {
                _ if unset => notes.clear(),
                Some(arg) => {
                    notes.append(arg);
                }
                None => return -1,
            }
            0
        }),
        opt_integer(0, "creation-factor", &creation_factor, "percentage by which creation is weighted"),
        opt_bool(
            0,
            "force-in-body-from",
            &force_in_body_from,
            "show in-body From: even if identical to the e-mail header",
        ),
    ];

    // Parse the arguments before setup_revisions(), or something
    // like "git format-patch -o a123 HEAD^.." may fail; a123 is
    // possibly a valid SHA1.
    parse_options(
        &mut args,
        prefix,
        &options,
        &FORMAT_PATCH_USAGE,
        PARSE_OPT_KEEP_ARGV0 | PARSE_OPT_KEEP_UNKNOWN_OPT | PARSE_OPT_KEEP_DASHDASH,
    );
    drop(options);
    let mut cfg = cfg.into_inner();
    let (extra_to, extra_cc) = (extra_to.into_inner(), extra_cc.into_inner());
    let reroll_count = reroll_count.into_inner();
    let mut output = Output { directory: output_directory.into_inner(), offset: 0, quiet: quiet.get() != 0 };
    if keep_total.get() {
        rev.total = -1;
    }
    if let Some((boundary, no_inline)) = mime.into_inner() {
        rev.mime_boundary = boundary;
        rev.no_inline = no_inline;
    }

    rev.force_in_body_from = force_in_body_from.get();

    let fmt_patch_suffix = fmt_patch_suffix.into_inner().or_else(|| cfg.fmt_patch_suffix.clone()).unwrap_or_default();

    // Make sure "0000-$sub.patch" gives non-negative length for $sub
    let patch_name_max = patch_name_max.get().max(("0000-".len() + fmt_patch_suffix.len()) as i32);

    if let Some(arg) = &*cover_from_description_arg.borrow() {
        cfg.cover_from_description_mode = parse_cover_from_description(Some(arg));
    }

    if let Some(rfc) = rfc.borrow().as_deref().filter(|rfc| !rfc.is_empty()) {
        cfg.subject_prefix = true;
        cfg.sprefix = match rfc.strip_prefix(b"-") {
            Some(suffix) => [&cfg.sprefix, &b" "[..], suffix].concat(),
            None => [rfc, b" ", &cfg.sprefix].concat(),
        };
    }

    if let Some(count) = &reroll_count {
        cfg.sprefix.extend_from_slice(b" v");
        cfg.sprefix.extend_from_slice(count);
        rev.reroll_count = Some(count.clone());
    }

    rev.subject_prefix = Some(cfg.sprefix.clone());

    let mut buf = Vec::new();
    for hdr in &cfg.extra_hdr {
        buf.extend_from_slice(hdr);
        buf.push(b'\n');
    }
    add_address_header(&mut buf, b"To: ", &extra_to);
    add_address_header(&mut buf, b"Cc: ", &extra_cc);
    rev.extra_headers = Some(buf);

    if let Some(from) = &cfg.from {
        let Some(ident) = split_ident_line(from) else {
            die!("invalid ident line: {}", b(from));
        };
        rev.from_ident = Some(FromIdent { name: ident.name.to_vec(), mail: ident.mail.to_vec() });
    }

    let mut start_number = start_number.get();
    if start_number < 0 {
        start_number = 1;
    }

    // If numbered is set solely due to format.numbered in config,
    // and it would conflict with --keep-subject (-k) from the
    // command line, reset "numbered".
    if cfg.numbered && cfg.keep_subject && !cfg.numbered_cmdline_opt {
        cfg.numbered = false;
    }

    if cfg.numbered && cfg.keep_subject {
        die!("options '{}' and '{}' cannot be used together", "-n", "-k");
    }
    if cfg.keep_subject && cfg.subject_prefix {
        die!("options '{}' and '{}' cannot be used together", "--subject-prefix/--rfc", "-k");
    }
    rev.preserve_subject = cfg.keep_subject;

    let args = setup_revisions(args, &mut rev, Some(&s_r_opt));
    if let Some(arg) = args.get(1) {
        die!("unrecognized argument: {}", b(arg));
    }

    if rev.diffopt.output_format & DIFF_FORMAT_NAME != 0 {
        die!("--name-only does not make sense");
    }
    if rev.diffopt.output_format & DIFF_FORMAT_NAME_STATUS != 0 {
        die!("--name-status does not make sense");
    }
    if rev.diffopt.output_format & DIFF_FORMAT_CHECKDIFF != 0 {
        die!("--check does not make sense");
    }
    if rev.remerge_diff {
        die!("--remerge-diff does not make sense");
    }

    if !use_patch_format.get() && (rev.diffopt.output_format == 0 || rev.diffopt.output_format == DIFF_FORMAT_PATCH) {
        rev.diffopt.output_format = DIFF_FORMAT_DIFFSTAT | DIFF_FORMAT_SUMMARY;
    }
    if rev.diffopt.stat_width == 0 {
        rev.diffopt.stat_width = MAIL_DEFAULT_WRAP;
    }

    // Always generate a patch
    rev.diffopt.output_format |= DIFF_FORMAT_PATCH;
    rev.always_show_header = true;

    rev.zero_commit = zero_commit.get();
    rev.patch_name_max = patch_name_max;

    if !rev.diffopt.flags.text && !no_binary_diff.get() {
        rev.diffopt.flags.binary = true;
    }

    if rev.show_notes {
        load_display_notes(Some(&rev.notes_opt));
    }

    let use_stdout = use_stdout.get();
    die_for_incompatible_opts(&[
        (use_stdout, "--stdout"),
        (rev.diffopt.close_file, "--output"),
        (output.directory.is_some(), "--output-directory"),
    ]);

    if use_stdout && cfg.stdout_mboxrd {
        rev.commit_format = CmitFmt::Mboxrd;
    }

    if use_stdout {
        setup_pager(r);
    } else if !rev.diffopt.close_file {
        if output.directory.is_none() {
            output.directory = cfg.config_output_directory.take();
        }
        output.set_directory(prefix);
        let directory = output.directory.as_deref().expect("just set");

        if rev.diffopt.use_color != GitColorbool::Always {
            rev.diffopt.use_color = GitColorbool::Never;
        }
        // We consider <outdir> as 'outside of gitdir', therefore avoid
        // applying the permissions of a shared repository.
        match safe_create_leading_directories(None, directory) {
            Ok(()) | Err(ScldError::Exists) => {}
            Err(_) => die!("could not create leading directories of '{}'", b(directory)),
        }
        if mkdir(directory, 0o777) < 0 && errno() != libc::EEXIST {
            die_errno!("could not create directory '{}'", b(directory));
        }
    }

    let mut branch_name = None;
    if rev.pending.len() == 1 {
        let mut check_head = false;

        if rev.max_count < 0 && !rev.show_root_diff {
            // This is traditional behaviour of "git format-patch
            // origin" that prepares what the origin side still
            // does not have.
            rev.pending[0].item.set_flags(UNINTERESTING);
            rev.add_head_to_pending();
            check_head = true;
        }
        // Otherwise, it is "format-patch -22 HEAD", and/or
        // "format-patch --root HEAD". The user wants
        // get_revision() to do the usual traversal.

        if rev.pending[0].name.as_deref() == Some(b"HEAD") {
            check_head = true;
        }

        if check_head {
            let head = get_main_ref_store(r).resolve_ref_unsafe(b"HEAD", RESOLVE_REF_READING);
            // Empty without a branch
            branch_name = Some(
                head.ok()
                    .and_then(|head| head.name.strip_prefix(b"refs/heads/").map(<[u8]>::to_vec))
                    .unwrap_or_default(),
            );
        }
    }

    // We cannot move this anywhere earlier because we do want to
    // know if --root was given explicitly from the command line.
    rev.show_root_diff = true;

    let mut ids = None;
    if ignore_if_in_upstream.get() {
        // Don't say anything if head and upstream are the same.
        if let [o1, o2] = &rev.pending[..]
            && o1.item.oid == o2.item.oid
        {
            return 0;
        }
        ids = Some(get_patch_ids(&rev));
    }

    if !rev.prepare_walk() {
        die!("revision walk setup failed");
    }
    rev.boundary = 1;
    let mut origin = None;
    let mut boundary_count = 0;
    let mut list = Vec::new();
    while let Some(commit) = rev.get_revision() {
        if commit.object.has(BOUNDARY) {
            boundary_count += 1;
            origin = (boundary_count == 1).then_some(commit);
            continue;
        }

        if ids.as_mut().is_some_and(|ids| ids.has(commit)) {
            continue;
        }

        list.push(commit);
    }
    if list.is_empty() {
        // nothing to do
        return 0;
    }
    let mut total = list.len() as i32;

    let mut cover_letter = cover_letter.get();
    let cover_letter_fmt = match cover_letter_fmt.into_inner() {
        None => cfg.fmt_cover_letter_commit_list.clone().unwrap_or_else(|| b"shortlog".to_vec()),
        Some(fmt) => {
            if cover_letter == -1 {
                cover_letter = 1;
            }
            fmt
        }
    };

    let idiff_prev = idiff_prev.into_inner();
    let rdiff_prev = rdiff_prev.into_inner();
    let cover_letter = if cover_letter != -1 {
        cover_letter != 0
    } else if cfg.config_cover_letter == CoverSetting::Auto {
        total > 1
    } else if (!idiff_prev.is_empty() || rdiff_prev.is_some()) && total > 1 {
        cfg.config_cover_letter != CoverSetting::Off
    } else {
        cfg.config_cover_letter == CoverSetting::On
    };
    if !cfg.keep_subject && cfg.auto_number && (total > 1 || cover_letter) {
        cfg.numbered = true;
    }
    if cfg.numbered {
        rev.total = total + start_number - 1;
    }

    if let Some(prev) = idiff_prev.oid.last() {
        if !cover_letter && total != 1 {
            die!("--interdiff requires --cover-letter or single patch");
        }
        rev.idiff_oid1 = Some(*prev);
        rev.idiff_oid2 = list[0].tree_oid(r);
        rev.idiff_title = Some(diff_title(reroll_count.as_deref(), "Interdiff"));
    }

    let mut creation_factor = creation_factor.get();
    if creation_factor < 0 {
        creation_factor = CREATION_FACTOR_FOR_THE_SAME_SERIES;
    } else if rdiff_prev.is_none() {
        die!("the option '{}' requires '{}'", "--creation-factor", "--range-diff");
    }

    if let Some(prev) = &rdiff_prev {
        if !cover_letter && total != 1 {
            die!("--range-diff requires --cover-letter or single patch");
        }

        let (rdiff1, rdiff2) = infer_range_diff_ranges(prev, origin, list[0]);
        rev.rdiff1 = Some(rdiff1);
        rev.rdiff2 = Some(rdiff2);
        rev.creation_factor = creation_factor;
        rev.rdiff_title = Some(diff_title(reroll_count.as_deref(), "Range-diff"));
        get_notes_args(rdiff_notes.borrow().as_ref(), &mut rev);
    }

    // The order of precedence is:
    //
    //   1. The `--signature` and `--no-signature` options.
    //   2. The `--signature-file` option.
    //   3. The `format.signature` config.
    //   4. The `format.signatureFile` config.
    //   5. Default `git_version_string`.
    let mut signature = signature.into_inner();
    if signature == default_signature {
        let signature_file =
            signature_file_arg.into_inner().or_else(|| cfg.signature_file.take().filter(|_| cfg.signature.is_none()));
        signature = if let Some(file) = signature_file {
            let mut buf = Vec::new();
            if read_file(&mut buf, &file) < 0 {
                die_errno!("unable to read signature file '{}'", b(&file));
            }
            Some(buf)
        } else {
            cfg.signature.take().or_else(|| Some(GIT_VERSION.into()))
        };
    }

    let mut bases = get_base_commit(&cfg, &list).map(|base| {
        reset_revision_walk();
        r.parsed_objects.clear_flags(UNINTERESTING);
        prepare_bases(base, &list)
    });

    let in_reply_to = in_reply_to.into_inner();
    let threaded = cfg.thread != ThreadLevel::Unset;
    if in_reply_to.is_some() || threaded || cover_letter {
        let mut ids = StringList::new();
        if let Some(msg_id) = &in_reply_to {
            ids.append(clean_message_id(msg_id));
        }
        rev.ref_message_ids = Some(ids);
    }
    rev.numbered_files = just_numbers.get();
    rev.patch_suffix = Some(fmt_patch_suffix);

    if cover_letter {
        if threaded {
            gen_message_id(&mut rev, "cover");
        }
        let description_file = description_file.into_inner();
        let cover = Cover {
            origin,
            description_file: description_file.as_deref(),
            branch_name: branch_name.as_deref(),
            format: &cover_letter_fmt,
        };
        make_cover_letter(&mut rev, &output, &list, &cfg, &cover);
        print_bases(&mut bases, &rev);
        print_signature(signature.as_deref(), &rev);
        total += 1;
        start_number -= 1;
        // interdiff/range-diff in cover-letter; omit from patches
        rev.idiff_oid1 = None;
        rev.rdiff1 = None;
    }
    rev.add_signoff = do_signoff.get();

    let mut progress = show_progress.get().then(|| start_delayed_progress(r, "Generating patches", total as u64));
    while let Some(commit) = list.pop() {
        let nr = total - list.len() as i32;
        if let Some(progress) = &mut progress {
            progress.display(nr as u64);
        }
        rev.nr = nr + (start_number - 1);

        // Make the second and subsequent mails replies to the first
        if threaded {
            // Have we already had a message ID?
            if let Some(message_id) = rev.message_id.take() {
                // For deep threading: make every mail
                // a reply to the previous one, no
                // matter what other options are set.
                //
                // For shallow threading:
                //
                // Without --cover-letter and
                // --in-reply-to, make every mail a
                // reply to the one before.
                //
                // With --in-reply-to but no
                // --cover-letter, make every mail a
                // reply to the <reply-to>.
                //
                // With --cover-letter, make every
                // mail but the cover letter a reply
                // to the cover letter. The cover
                // letter is a reply to the
                // --in-reply-to, if specified.
                let ids = rev.ref_message_ids.as_mut().expect("set for threads");
                if !(cfg.thread == ThreadLevel::Shallow && !ids.is_empty() && (!cover_letter || rev.nr > 1)) {
                    ids.append(message_id);
                }
            }
            gen_message_id(&mut rev, &commit.object.oid.to_string());
        }

        if output.directory.is_some() && !output.open_next_file(Some(commit), b"", &mut rev) {
            die!("failed to create output files");
        }
        let shown = rev.log_tree_commit(commit);
        set_commit_buffer(commit, None);

        // We put one extra blank line between formatted
        // patches and this flag is used by log-tree code
        // to see if it needs to emit a LF before showing
        // the log; when using one file per patch, we do
        // not want the extra blank line.
        if output.directory.is_some() {
            rev.shown_one = false;
        }
        if shown {
            print_bases(&mut bases, &rev);
            if let Some(boundary) = &rev.mime_boundary {
                let end = xstrfmt!("\n--{}{}--\n\n\n", MIME_BOUNDARY_LEADER, b(boundary));
                rev.diffopt.out().write(&end);
            } else {
                print_signature(signature.as_deref(), &rev);
            }
        }
        if output.directory.is_some() {
            // Closes the file.
            rev.diffopt.file = DiffFile::None;
        }
    }
    if let Some(progress) = progress {
        progress.stop();
    }
    0
}
