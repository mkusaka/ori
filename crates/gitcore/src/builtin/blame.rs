//! `git blame` and `git annotate`. Ported from builtin/blame.c and
//! builtin/annotate.c.
//
// Copyright (c) 2006, 2014 by its authors
// Copyright (C) 2006 Ryan Anderson
// See COPYING for licensing conditions

use crate::alloc::CommitRef;
use crate::blame::{
    BlameEntry, BlameOrigin, BlameScoreboard, PICKAXE_BLAME_COPY, PICKAXE_BLAME_COPY_HARDER,
    PICKAXE_BLAME_COPY_HARDEST, PICKAXE_BLAME_MOVE,
};
use crate::color::{GIT_COLOR_CYAN, GIT_COLOR_RESET, color_parse};
use crate::commit::{find_commit_subject, lookup_commit_reference_gently, read_graft_line, register_commit_graft};
use crate::config::{KeyValueInfo, config_error_nonbool, git_config_bool, git_config_pathname, repo_config};
use crate::cstdlib::{atoi, strtoumax};
use crate::date::{DateMode, DateModeType, TIME_MAX, Timestamp, approxidate, parse_date_format, show_date};
use crate::diff::{git_diff_heuristic_config, parse_algorithm_value};
use crate::diffcore::RangeSet;
use crate::environment::{DEFAULT_ABBREV, MINIMUM_ABBREV, get_log_output_encoding, git_default_config};
use crate::hash::{MAX_HEXSZ, ObjectId};
use crate::ident::split_ident_line;
use crate::line_range::{LineRangeFile, parse_range_arg};
use crate::mailmap::Mailmap;
use crate::object::ObjectType;
use crate::object_name::{
    GET_OID_QUIETLY, get_oid_with_context, repo_find_unique_abbrev, repo_get_oid, repo_get_oid_committish,
};
use crate::odb::{OBJECT_INFO_LOOKUP_REPLACE, OBJECT_INFO_QUICK, OBJECT_INFO_SKIP_FETCH_OBJECT, ObjectInfo, WANT_TYPE};
use crate::oidset::{self, OidSet};
use crate::pager::{decimal_width, isatty, pager_in_use, setup_pager};
use crate::parse_options::*;
use crate::path::repo_worktree_path;
use crate::pretty::repo_logmsg_reencode;
use crate::progress::{Progress, start_delayed_progress};
use crate::quote::write_name_quoted;
use crate::refs::{RESOLVE_REF_READING, get_main_ref_store};
use crate::repository::{Repository, the_repository};
use crate::revision::{RevInfo, UNINTERESTING, setup_revisions};
use crate::setup::prefix_path;
use crate::stdio;
use crate::strbuf;
use crate::string_list::StringList;
use crate::usage::b;
use crate::userdiff::userdiff_config;
use crate::utf8::utf8_strwidth;
use crate::wrapper::{close, fopen_or_warn, fstat, lstat, open_nofollow, read_in_full};
use crate::write_or_die::maybe_flush_stdout_or_die;
use crate::xdiff::{XDF_DIFF_ALGORITHM_MASK, XDF_IGNORE_WHITESPACE, XDF_INDENT_HEURISTIC, XDF_NEED_MINIMAL};
use std::cell::{Cell, RefCell};

const BLAME_USAGE: [&str; 3] =
    ["git blame [<options>] [<rev-opts>] [<rev>] [--] <file>", "", "<rev-opts> are documented in git-rev-list(1)"];

const ANNOTATE_USAGE: [&str; 3] =
    ["git annotate [<options>] [<rev-opts>] [<rev>] [--] <file>", "", "<rev-opts> are documented in git-rev-list(1)"];

// Remember to update object flag allocation in object.rs
const METAINFO_SHOWN: u32 = 1 << 12;
const MORE_THAN_ONE_PATH: u32 = 1 << 13;

const OUTPUT_ANNOTATE_COMPAT: u32 = 1 << 0;
const OUTPUT_LONG_OBJECT_NAME: u32 = 1 << 1;
const OUTPUT_RAW_TIMESTAMP: u32 = 1 << 2;
const OUTPUT_PORCELAIN: u32 = 1 << 3;
const OUTPUT_SHOW_NAME: u32 = 1 << 4;
const OUTPUT_SHOW_NUMBER: u32 = 1 << 5;
const OUTPUT_SHOW_SCORE: u32 = 1 << 6;
const OUTPUT_NO_AUTHOR: u32 = 1 << 7;
const OUTPUT_SHOW_EMAIL: u32 = 1 << 8;
const OUTPUT_LINE_PORCELAIN: u32 = 1 << 9;
const OUTPUT_COLOR_LINE: u32 = 1 << 10;
const OUTPUT_SHOW_AGE_WITH_COLOR: u32 = 1 << 11;

/// Lines older than `hop` have this color.
struct ColorField {
    hop: Timestamp,
    col: Vec<u8>,
}

fn parse_color_fields(s: &[u8]) -> Vec<ColorField> {
    let mut fields = Vec::new();
    // The color whose date has not been read yet.
    let mut pending = None;
    for item in s.split(|&c| c == b',') {
        match pending.take() {
            Some(col) => fields.push(ColorField { hop: approxidate(item), col }),
            None => match color_parse(item) {
                Some(col) => pending = Some(col),
                None => die!("expecting a color: {}", b(item)),
            },
        }
    }
    let Some(col) = pending else { die!("must end with a color") };
    fields.push(ColorField { hop: TIME_MAX, col });
    fields
}

/// The settings for the output, which come from the configuration, the command
/// line and the lines to be shown.
struct Output {
    /// `OUTPUT_*`
    options: u32,
    show_root: bool,
    blank_boundary: bool,
    mark_unblamable_lines: bool,
    mark_ignored_lines: bool,
    date_mode: DateMode,
    date_width: usize,
    repeated_meta_color: Vec<u8>,
    /// `OUTPUT_COLOR_LINE` and `OUTPUT_SHOW_AGE_WITH_COLOR` from the configuration
    coloring_mode: u32,
    color_fields: Vec<ColorField>,
    xdl_opts: u64,
    /// The default file at the project root has a `util`; see
    /// [`build_ignorelist`].
    ignore_revs_files: StringList,
    mailmap: Mailmap,

    abbrev: i32,
    longest_file: usize,
    longest_author: i32,
    max_orig_digits: usize,
    max_digits: usize,
    max_score_digits: usize,
}

/// Information on commits, used for output.
struct CommitInfo {
    author: Person,
    committer: Person,
    summary: Vec<u8>,
}

struct Person {
    name: Vec<u8>,
    mail: Vec<u8>,
    time: Timestamp,
    tz: Vec<u8>,
}

/// Appends the text and fills it with spaces to the width in bytes on the left.
fn add_right_aligned(out: &mut Vec<u8>, text: &[u8], width: usize) {
    out.resize(out.len() + width.saturating_sub(text.len()), b' ');
    out.extend_from_slice(text);
}

/// Write out any suspect information which depends on the path. This must be
/// handled separately from `emit_one_suspect_detail()`, because a given commit
/// may have changes in multiple paths. So this needs to appear each time
/// we mention a new group.
///
/// To allow LF and other nonportable characters in pathnames,
/// they are c-style quoted as needed.
fn write_filename_info(sb: &BlameScoreboard, suspect: &BlameOrigin) {
    if let Some(prev) = suspect.previous {
        let prev = sb.origin(prev);
        printf!("previous {} ", prev.commit.object.oid);
        write_name_quoted(&prev.path, &mut stdio::stdout(), b'\n');
    }
    printf!("filename ");
    write_name_quoted(&suspect.path, &mut stdio::stdout(), b'\n');
}

impl Output {
    fn has(&self, options: u32) -> bool {
        self.options & options != 0
    }

    /// `git_blame_config()`
    fn config(&mut self, var: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
        match var {
            b"blame.showroot" => self.show_root = git_config_bool(var, value),
            b"blame.blankboundary" => self.blank_boundary = git_config_bool(var, value),
            b"blame.showemail" => {
                if git_config_bool(var, value) {
                    self.options |= OUTPUT_SHOW_EMAIL;
                } else {
                    self.options &= !OUTPUT_SHOW_EMAIL;
                }
            }
            b"blame.date" => {
                let Some(value) = value else { return config_error_nonbool(var) };
                self.date_mode = parse_date_format(value, pager_in_use);
            }
            b"blame.ignorerevsfile" => {
                let mut path = None;
                let ret = git_config_pathname(&mut path, var, value);
                if ret != 0 {
                    return ret;
                }
                if let Some(path) = path {
                    self.ignore_revs_files.append(path);
                }
            }
            b"blame.markunblamablelines" => self.mark_unblamable_lines = git_config_bool(var, value),
            b"blame.markignoredlines" => self.mark_ignored_lines = git_config_bool(var, value),
            b"color.blame.repeatedlines" => match value {
                None => warning!("missing value for '{}'", "color.blame.repeatedLines"),
                Some(value) => match color_parse(value) {
                    Some(color) => self.repeated_meta_color = color,
                    None => warning!("invalid value for '{}': '{}'", "color.blame.repeatedLines", b(value)),
                },
            },
            b"color.blame.highlightrecent" => {
                let Some(value) = value else { return config_error_nonbool(var) };
                self.color_fields = parse_color_fields(value);
            }
            b"diff.algorithm" => {
                let Some(value) = value else { return config_error_nonbool(var) };
                let Some(algorithm) = parse_algorithm_value(value) else {
                    return error!("unknown value for config '{}': {}", b(var), b(value));
                };
                self.xdl_opts = self.xdl_opts & !XDF_DIFF_ALGORITHM_MASK | algorithm;
            }
            _ => {
                if var == b"blame.coloring" {
                    let Some(value) = value else { return config_error_nonbool(var) };
                    match value {
                        b"repeatedLines" => self.coloring_mode |= OUTPUT_COLOR_LINE,
                        b"highlightRecent" => self.coloring_mode |= OUTPUT_SHOW_AGE_WITH_COLOR,
                        b"none" => self.coloring_mode &= !(OUTPUT_COLOR_LINE | OUTPUT_SHOW_AGE_WITH_COLOR),
                        _ => {
                            warning!("invalid value for '{}': '{}'", "blame.coloring", b(value));
                            return 0;
                        }
                    }
                }
                if git_diff_heuristic_config(var, value) < 0 || userdiff_config(var, value) < 0 {
                    return -1;
                }
                return git_default_config(var, value, kvi);
            }
        }
        0
    }

    /// `get_ac_line()`: parse author/committer line in the commit object buffer
    fn person(&self, message: &[u8], what: &[u8]) -> Person {
        let line = message.windows(what.len()).position(|w| w == what).map(|pos| {
            let line = &message[pos + what.len()..];
            &line[..line.iter().position(|&c| c == b'\n').unwrap_or(line.len())]
        });
        let Some(ident) = line.and_then(split_ident_line) else {
            // Ugh
            let unknown = || b"(unknown)".to_vec();
            return Person { name: unknown(), mail: unknown(), time: 0, tz: unknown() };
        };
        let (time, tz) = match ident.date {
            Some((date, tz)) => (strtoumax(date).0, tz.to_vec()),
            None => (0, b"(unknown)".to_vec()),
        };

        // Now, convert both name and e-mail using mailmap
        let (mut mail, mut name) = (ident.mail, ident.name);
        self.mailmap.map_user(&mut mail, &mut name);
        Person { name: name.to_vec(), mail: xstrfmt!("<{}>", b(mail)), time, tz }
    }

    fn commit_info(&self, commit: CommitRef) -> CommitInfo {
        let encoding = get_log_output_encoding();
        let (message, _) = repo_logmsg_reencode(the_repository(), commit, Some(&encoding));
        let message = &message[..message.iter().position(|&c| c == 0).unwrap_or(message.len())];
        let (subject, len) = find_commit_subject(message);
        CommitInfo {
            author: self.person(message, b"\nauthor "),
            committer: self.person(message, b"\ncommitter "),
            summary: if len > 0 { subject[..len].to_vec() } else { xstrfmt!("({})", commit.object.oid) },
        }
    }

    /// Porcelain/Incremental format wants to show a lot of details per
    /// commit.  Instead of repeating this every line, emit it only once,
    /// the first time each commit appears in the output (unless the
    /// user has specifically asked for us to repeat).
    fn emit_one_suspect_detail(&self, suspect: &BlameOrigin, repeat: bool) -> bool {
        let commit = suspect.commit;
        if !repeat && commit.object.has(METAINFO_SHOWN) {
            return false;
        }

        commit.object.set_flags(METAINFO_SHOWN);
        let ci = self.commit_info(commit);
        for (what, who) in [("author", &ci.author), ("committer", &ci.committer)] {
            printf!("{what} {}\n{what}-mail {}\n", b(&who.name), b(&who.mail));
            printf!("{what}-time {}\n{what}-tz {}\n", who.time, b(&who.tz));
        }
        printf!("summary {}\n", b(&ci.summary));
        if commit.object.has(UNINTERESTING) {
            printf!("boundary\n");
        }
        true
    }

    /// The blame_entry is found to be guilty for the range.
    /// Show it in incremental output.
    fn found_guilty_entry(&self, sb: &BlameScoreboard, ent: &BlameEntry) {
        let suspect = sb.origin(ent.suspect);
        printf!("{} {} {} {}\n", suspect.commit.object.oid, ent.s_lno + 1, ent.lno + 1, ent.num_lines);
        self.emit_one_suspect_detail(suspect, false);
        write_filename_info(sb, suspect);
        maybe_flush_stdout_or_die("stdout");
    }

    fn format_time(&self, who: &Person) -> Vec<u8> {
        if self.has(OUTPUT_RAW_TIMESTAMP) {
            return xstrfmt!("{} {}", who.time, b(&who.tz));
        }
        let mut time = show_date(who.time, atoi(&who.tz), &self.date_mode);
        // Add space paddings to display a fixed width string.
        let padding = self.date_width.saturating_sub(utf8_strwidth(&time) as usize);
        time.resize(time.len() + padding, b' ');
        time
    }

    fn name<'a>(&self, who: &'a Person) -> &'a [u8] {
        if self.has(OUTPUT_SHOW_EMAIL) { &who.mail } else { &who.name }
    }

    fn emit_porcelain_details(&self, sb: &BlameScoreboard, suspect: &BlameOrigin, repeat: bool) {
        if self.emit_one_suspect_detail(suspect, repeat) || suspect.commit.object.has(MORE_THAN_ONE_PATH) {
            write_filename_info(sb, suspect);
        }
    }

    /// Information which needs to be printed per-line goes here. Any
    /// information which can be clubbed on a commit/file level, should
    /// be printed via `emit_one_suspect_detail()`.
    fn emit_porcelain_per_line_details(&self, ent: &BlameEntry) {
        if self.mark_unblamable_lines && ent.unblamable {
            printf!("unblamable\n");
        }
        if self.mark_ignored_lines && ent.ignored {
            printf!("ignored\n");
        }
    }

    fn emit_porcelain(&self, sb: &BlameScoreboard, ent: &BlameEntry) {
        let repeat = self.has(OUTPUT_LINE_PORCELAIN);
        let suspect = sb.origin(ent.suspect);
        let oid = suspect.commit.object.oid;
        for cnt in 0..ent.num_lines {
            let (s_lno, lno) = (ent.s_lno + 1 + cnt, ent.lno + 1 + cnt);
            if cnt == 0 {
                printf!("{} {} {} {}\n", oid, s_lno, lno, ent.num_lines);
                self.emit_porcelain_details(sb, suspect, repeat);
            } else {
                printf!("{} {} {}\n", oid, s_lno, lno);
                if repeat {
                    self.emit_porcelain_details(sb, suspect, true);
                }
            }
            self.emit_porcelain_per_line_details(ent);
            printf!("\t{}", b(line(sb, ent.lno + cnt)));
        }
        end_last_line(sb, ent);
    }

    fn line_heat(&self, author: &Person) -> &[u8] {
        let field = self.color_fields.iter().find(|field| author.time <= field.hop);
        &field.expect("the last one has no limit").col
    }

    fn marks(&self, sb: &BlameScoreboard, ent: &BlameEntry) -> Vec<u8> {
        let boundary = sb.origin(ent.suspect).commit.object.has(UNINTERESTING);
        let mut marks = Vec::new();
        if boundary && !self.blank_boundary && !self.has(OUTPUT_ANNOTATE_COMPAT) {
            marks.push(b'^');
        }
        if self.mark_unblamable_lines && ent.unblamable {
            marks.push(b'*');
        }
        if self.mark_ignored_lines && ent.ignored {
            marks.push(b'?');
        }
        marks
    }

    fn emit_other(&self, sb: &BlameScoreboard, ent: &BlameEntry, prev_ent: Option<&BlameEntry>) {
        let suspect = sb.origin(ent.suspect);
        let commit = suspect.commit;
        let ci = self.commit_info(commit);

        let default_color = self.has(OUTPUT_SHOW_AGE_WITH_COLOR).then(|| self.line_heat(&ci.author));

        let minimum = MINIMUM_ABBREV.get();
        if self.abbrev < minimum {
            BUG!("abbreviation is smaller than minimum length: {} < {}", self.abbrev, minimum);
        }

        let mut hex = commit.object.oid.to_string();
        if commit.object.has(UNINTERESTING) && self.blank_boundary {
            hex = " ".repeat(hex.len());
        }
        let marks = self.marks(sb, ent);
        let length = if self.has(OUTPUT_LONG_OBJECT_NAME) { hex.len() } else { self.abbrev as usize };
        let length = length.wrapping_sub(marks.len()).min(MAX_HEXSZ).min(hex.len());
        let (name, time) = (self.name(&ci.author), self.format_time(&ci.author));

        let mut out = Vec::new();
        for cnt in 0..ent.num_lines {
            let mut color = default_color;
            if self.has(OUTPUT_COLOR_LINE)
                && (cnt > 0 || prev_ent.is_some_and(|prev| sb.origin(prev.suspect).commit == commit))
            {
                color = Some(&self.repeated_meta_color);
            }
            out.extend_from_slice(color.unwrap_or_default());

            out.extend_from_slice(&marks);
            out.extend_from_slice(&hex.as_bytes()[..length]);
            let lno = ent.lno + 1 + cnt;
            if self.has(OUTPUT_ANNOTATE_COMPAT) {
                out.extend_from_slice(b"\t(");
                add_right_aligned(&mut out, name, 10);
                out.push(b'\t');
                add_right_aligned(&mut out, &time, 10);
                addf!(&mut out, "\t{lno})");
            } else {
                if self.has(OUTPUT_SHOW_SCORE) {
                    addf!(&mut out, " {:1$} {2:02}", ent.score, self.max_score_digits, suspect.refcnt);
                }
                if self.has(OUTPUT_SHOW_NAME) {
                    out.push(b' ');
                    out.extend_from_slice(&suspect.path);
                    out.resize(out.len() + self.longest_file - suspect.path.len(), b' ');
                }
                if self.has(OUTPUT_SHOW_NUMBER) {
                    addf!(&mut out, " {:1$}", ent.s_lno + 1 + cnt, self.max_orig_digits);
                }
                if !self.has(OUTPUT_NO_AUTHOR) {
                    out.extend_from_slice(b" (");
                    out.extend_from_slice(name);
                    // A negative width fills the other side, as printf() does.
                    let pad = (self.longest_author - utf8_strwidth(name)).unsigned_abs();
                    out.resize(out.len() + pad as usize + 1, b' ');
                    add_right_aligned(&mut out, &time, 10);
                }
                addf!(&mut out, " {:1$}) ", lno, self.max_digits);
            }
            if color.is_some() {
                out.extend_from_slice(GIT_COLOR_RESET);
            }
            out.extend_from_slice(line(sb, ent.lno + cnt));
            stdio::stdout().write(&out);
            out.clear();
        }
        end_last_line(sb, ent);
    }

    /// `output()`
    fn show(&self, sb: &BlameScoreboard) {
        if self.has(OUTPUT_PORCELAIN) {
            for ent in &sb.ent {
                let commit = sb.origin(ent.suspect).commit;
                if sb.blame_suspects(commit).iter().filter(|&&o| sb.origin(o).guilty).nth(1).is_some() {
                    commit.object.set_flags(MORE_THAN_ONE_PATH);
                }
            }
            for ent in &sb.ent {
                self.emit_porcelain(sb, ent);
            }
        } else {
            let mut prev_ent = None;
            for ent in &sb.ent {
                self.emit_other(sb, ent, prev_ent);
                prev_ent = Some(ent);
            }
        }
    }

    /// How many columns do we need to show line numbers, authors,
    /// and filenames?
    fn find_alignment(&mut self, sb: &mut BlameScoreboard) {
        let r = the_repository();
        let (mut longest_src_lines, mut longest_dst_lines, mut largest_score) = (0, 0, 0);
        let compute_auto_abbrev = self.abbrev < 0;
        let mut auto_abbrev = DEFAULT_ABBREV.get();
        let mut max_marks_count = 0;

        let mut entries = std::mem::take(&mut sb.ent);
        for e in &mut entries {
            max_marks_count = max_marks_count.max(self.marks(sb, e).len());
            let suspect = sb.origin(e.suspect);
            let commit = suspect.commit;
            if compute_auto_abbrev {
                let uniq = repo_find_unique_abbrev(r, &commit.object.oid, auto_abbrev);
                auto_abbrev = auto_abbrev.max(uniq.len() as i32);
            }
            if *suspect.path != *sb.path {
                self.options |= OUTPUT_SHOW_NAME;
            }
            self.longest_file = self.longest_file.max(suspect.path.len());
            if !commit.object.has(METAINFO_SHOWN) {
                commit.object.set_flags(METAINFO_SHOWN);
                let ci = self.commit_info(commit);
                self.longest_author = self.longest_author.max(utf8_strwidth(self.name(&ci.author)));
            }
            longest_src_lines = longest_src_lines.max(e.s_lno + e.num_lines);
            longest_dst_lines = longest_dst_lines.max(e.lno + e.num_lines);
            largest_score = largest_score.max(sb.entry_score(e));
        }
        sb.ent = entries;
        self.max_orig_digits = decimal_width(longest_src_lines as u64);
        self.max_digits = decimal_width(longest_dst_lines as u64);
        self.max_score_digits = decimal_width(largest_score.into());

        if compute_auto_abbrev {
            self.abbrev = auto_abbrev;
        }
        let hexsz = r.hash_algo().hexsz() as i32;
        if self.abbrev < hexsz {
            self.abbrev = hexsz.min(self.abbrev + max_marks_count as i32);
        }
    }

    /// The maximum width used to show the dates
    fn find_date_width(&mut self) {
        use DateModeType::*;
        let example = match self.date_mode.mode_type {
            Rfc2822 => "Thu, 19 Oct 2006 16:00:04 -0700",
            Iso8601Strict => "2006-10-19T16:00:04-07:00",
            Iso8601 => "2006-10-19 16:00:04 -0700",
            Raw => "1161298804 -0700",
            Unix => "1161298804",
            Short => "2006-10-19",
            // "4 years, 11 months ago", which takes 22 places, is the longest
            // among various forms of relative timestamps.
            Relative => {
                self.date_width = utf8_strwidth(&tr!("4 years, 11 months ago").0) as usize;
                return;
            }
            // If the year is shown, no time is shown
            Human => "Thu Oct 19 16:00",
            Normal => "Thu Oct 19 16:00:04 2006 -0700",
            Strftime => {
                self.date_width = show_date(0, 0, &self.date_mode).len();
                return;
            }
        };
        self.date_width = example.len();
    }
}

fn line(sb: &BlameScoreboard, lno: i32) -> &[u8] {
    &sb.final_buf[sb.nth_line(lno)..sb.nth_line(lno + 1)]
}

fn end_last_line(sb: &BlameScoreboard, ent: &BlameEntry) {
    if !line(sb, ent.lno + ent.num_lines - 1).ends_with(b"\n") {
        printf!("\n");
    }
}

/// Add phony grafts for use with -S; this is primarily to
/// support git's cvsserver that wants to give a linear history
/// to its clients.
fn read_ancestry(graft_file: &[u8]) -> bool {
    let r = the_repository();
    let Some(mut fp) = fopen_or_warn(graft_file) else { return false };
    let mut buf = Vec::new();
    while strbuf::getwholeline(&mut buf, &mut fp, b'\n') {
        // The format is just "Commit Parent1 Parent2 ...\n"
        if let Some(graft) = read_graft_line(&mut buf, r.hash_algo()) {
            register_commit_graft(r, graft, false);
        }
    }
    true
}

fn parse_score(arg: &[u8]) -> u32 {
    let (score, len) = strtoumax(arg);
    if len < arg.len() { 0 } else { score as u32 }
}

fn is_a_rev(name: &[u8]) -> bool {
    let r = the_repository();
    repo_get_oid(r, name).is_some_and(|oid| r.objects().object_type(&oid).is_some())
}

fn peel_to_commit_oid(r: &'static Repository, mut oid: ObjectId) -> Option<ObjectId> {
    let flags = OBJECT_INFO_LOOKUP_REPLACE | OBJECT_INFO_SKIP_FETCH_OBJECT | OBJECT_INFO_QUICK;
    let mut expected_type = None;
    loop {
        let mut oi = ObjectInfo::new(WANT_TYPE);
        r.objects().read_object_info(&oid, Some(&mut oi), flags).ok()?;
        if expected_type.is_some_and(|expected| expected != oi.type_) {
            return None;
        }
        match oi.type_ {
            ObjectType::Commit => return Some(oid),
            ObjectType::Tag => {
                let tagged = r.parse_object(&oid)?.as_tag()?.tagged()?;
                (expected_type, oid) = (Some(tagged.type_()), tagged.oid);
            }
            _ => return None,
        }
    }
}

fn is_regular(mode: u32) -> bool {
    mode & u32::from(libc::S_IFMT) == u32::from(libc::S_IFREG)
}

const IGNORE_REVS_MAX_FILE_SIZE: usize = 100 * 1024 * 1024;

fn default_ignore_revs_blob(r: &'static Repository, path: &[u8]) -> Option<Vec<u8>> {
    let name = xstrfmt!("HEAD:{}", b(path));
    let (oid, oc) = get_oid_with_context(r, &name, GET_OID_QUIETLY).ok()?;
    if !is_regular(oc.mode) {
        return None;
    }
    let (ObjectType::Blob, size) = r.objects().object_info(&oid)? else { return None };
    if size >= IGNORE_REVS_MAX_FILE_SIZE {
        warning!("ignoring overly large ignore-revs blob '{}'", b(&name));
        return None;
    }
    match r.objects().read_object(&oid)? {
        (ObjectType::Blob, buf) => Some(buf),
        _ => None,
    }
}

fn default_ignore_revs_file(r: &'static Repository, name: &[u8]) -> Option<Vec<u8>> {
    let path = repo_worktree_path(r, name)?;
    lstat(&path).filter(|st| is_regular(st.st_mode.into()))?;
    let fd = open_nofollow(&path, libc::O_RDONLY);
    if fd < 0 {
        return None;
    }
    let buf = fstat(fd).filter(|st| is_regular(st.st_mode.into())).and_then(|st| {
        let size = st.st_size as usize;
        if size >= IGNORE_REVS_MAX_FILE_SIZE {
            warning!("ignoring overly large ignore-revs file '{}'", b(name));
            return None;
        }
        let mut buf = vec![0; size];
        (read_in_full(fd, &mut buf) == size as isize).then_some(buf)
    });
    close(fd);
    buf
}

fn build_ignorelist(r: &'static Repository, files: &StringList, revs: &StringList) -> OidSet {
    let mut ignore_list = OidSet::default();
    let peel = |oid: &mut ObjectId| peel_to_commit_oid(r, *oid).map(|peeled| *oid = peeled).is_some();
    // An empty name clears the list of the files before it.
    let start = files.iter().rposition(|file| file.string.is_empty()).map_or(0, |i| i + 1);
    for file in &files.items[start..] {
        let name = &file.string;
        if file.util.is_none() {
            oidset::parse_file(&mut ignore_list, name, r.hash_algo(), peel);
            continue;
        }
        let buf =
            if r.work_tree().is_some() { default_ignore_revs_file(r, name) } else { default_ignore_revs_blob(r, name) };
        if let Some(buf) = buf {
            oidset::parse_buffer(&mut ignore_list, &buf, r.hash_algo(), peel);
        }
    }
    for rev in revs.strings() {
        let Some(oid) = repo_get_oid_committish(r, rev).and_then(|oid| peel_to_commit_oid(r, oid)) else {
            die!("cannot find revision {} to ignore", b(rev));
        };
        ignore_list.insert(oid);
    }
    ignore_list
}

pub fn cmd_blame(args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _: Option<&'static Repository>) -> i32 {
    let r = the_repository();
    let is_annotate = args[0] == b"annotate";
    let usage = if is_annotate { &ANNOTATE_USAGE } else { &BLAME_USAGE };

    let mut output = Output {
        options: 0,
        show_root: false,
        blank_boundary: false,
        mark_unblamable_lines: false,
        mark_ignored_lines: false,
        date_mode: DateModeType::Iso8601.into(),
        date_width: 0,
        repeated_meta_color: Vec::new(),
        coloring_mode: 0,
        color_fields: parse_color_fields(b"blue,12 month ago,white,1 month ago,red"),
        xdl_opts: 0,
        ignore_revs_files: StringList::new(),
        mailmap: Mailmap::default(),
        abbrev: -1,
        longest_file: 0,
        longest_author: 0,
        max_orig_digits: 0,
        max_digits: 0,
        max_score_digits: 0,
    };
    output.ignore_revs_files.append(".git-blame-ignore-revs").util = Some(());
    repo_config(Some(r), &mut |var, value, kvi| output.config(var, value, kvi));

    let mut revs = RevInfo::new(r, None);
    revs.date_mode = output.date_mode.clone();
    revs.diffopt.flags.allow_textconv = true;
    revs.diffopt.flags.follow_renames = true;

    let incremental = Cell::new(false);
    let blank_boundary = Cell::new(output.blank_boundary);
    let show_root = Cell::new(output.show_root);
    let show_stats = Cell::new(false);
    let show_progress = Cell::new(-1);
    let output_option = Cell::new(output.options);
    let xdl_opts = Cell::new(output.xdl_opts);
    let ignore_revs = RefCell::new(StringList::new());
    let ignore_revs_files = RefCell::new(std::mem::take(&mut output.ignore_revs_files));
    let revs_file = RefCell::new(None);
    let contents_from = RefCell::new(None);
    let opt = Cell::new(0);
    let copy_score = Cell::new(0);
    let move_score = Cell::new(0);
    let ranges = RefCell::new(StringList::<()>::new());
    let abbrev = Cell::new(-1);
    let options = [
        opt_bool(0, "incremental", &incremental, "show blame entries as we find them, incrementally"),
        opt_bool(b'b', "", &blank_boundary, "do not show object names of boundary commits (Default: off)"),
        opt_bool(0, "root", &show_root, "do not treat root commits as boundaries (Default: off)"),
        opt_bool(0, "show-stats", &show_stats, "show work cost statistics"),
        opt_bool(0, "progress", &show_progress, "force progress reporting"),
        opt_bit(0, "score-debug", &output_option, "show output score for blame entries", OUTPUT_SHOW_SCORE),
        opt_bit(b'f', "show-name", &output_option, "show original filename (Default: auto)", OUTPUT_SHOW_NAME),
        opt_bit(b'n', "show-number", &output_option, "show original linenumber (Default: off)", OUTPUT_SHOW_NUMBER),
        opt_bit(
            b'p',
            "porcelain",
            &output_option,
            "show in a format designed for machine consumption",
            OUTPUT_PORCELAIN,
        ),
        opt_bit(
            0,
            "line-porcelain",
            &output_option,
            "show porcelain format with per-line commit information",
            OUTPUT_PORCELAIN | OUTPUT_LINE_PORCELAIN,
        ),
        opt_bit(
            b'c',
            "",
            &output_option,
            "use the same output mode as git-annotate (Default: off)",
            OUTPUT_ANNOTATE_COMPAT,
        ),
        opt_bit(b't', "", &output_option, "show raw timestamp (Default: off)", OUTPUT_RAW_TIMESTAMP),
        opt_bit(b'l', "", &output_option, "show long commit SHA1 (Default: off)", OUTPUT_LONG_OBJECT_NAME),
        opt_bit(b's', "", &output_option, "suppress author name and timestamp (Default: off)", OUTPUT_NO_AUTHOR),
        opt_bit(
            b'e',
            "show-email",
            &output_option,
            "show author email instead of name (Default: off)",
            OUTPUT_SHOW_EMAIL,
        ),
        opt_bit(b'w', "", &xdl_opts, "ignore whitespace differences", XDF_IGNORE_WHITESPACE),
        opt_callback(0, "diff-algorithm", "<algorithm>", "choose a diff algorithm", |_, arg, _| {
            let Some(value) = parse_algorithm_value(arg.unwrap_or_default()) else {
                return error!("option diff-algorithm accepts \"myers\", \"minimal\", \"patience\" and \"histogram\"");
            };
            xdl_opts.set(xdl_opts.get() & !XDF_DIFF_ALGORITHM_MASK | value);
            0
        })
        .flags(PARSE_OPT_NONEG),
        opt_string_list(0, "ignore-rev", &ignore_revs, "rev", "ignore <rev> when blaming"),
        opt_string_list(0, "ignore-revs-file", &ignore_revs_files, "file", "ignore revisions from <file>"),
        opt_bit(
            0,
            "color-lines",
            &output_option,
            "color redundant metadata from previous line differently",
            OUTPUT_COLOR_LINE,
        ),
        opt_bit(0, "color-by-age", &output_option, "color lines by age", OUTPUT_SHOW_AGE_WITH_COLOR),
        opt_callback(0, "minimal", "", "spend extra cycles to find a better match", |_, _, unset| {
            let minimal = if unset { 0 } else { XDF_NEED_MINIMAL };
            xdl_opts.set(xdl_opts.get() & !XDF_DIFF_ALGORITHM_MASK | minimal);
            0
        })
        .flags(PARSE_OPT_NOARG | PARSE_OPT_HIDDEN),
        opt_string(b'S', "", &revs_file, "file", "use revisions from <file> instead of calling git-rev-list"),
        opt_string(0, "contents", &contents_from, "file", "use <file>'s contents as the final image"),
        opt_callback(b'C', "", "score", "find line copies within and across files", |_, arg, _| {
            // -C enables copy from removed files;
            // -C -C enables copy from existing files, but only
            //       when blaming a new file;
            // -C -C -C enables copy from existing files for
            //          everybody
            let mut bits = PICKAXE_BLAME_COPY | PICKAXE_BLAME_MOVE;
            if opt.get() & PICKAXE_BLAME_COPY_HARDER != 0 {
                bits |= PICKAXE_BLAME_COPY_HARDEST;
            }
            if opt.get() & PICKAXE_BLAME_COPY != 0 {
                bits |= PICKAXE_BLAME_COPY_HARDER;
            }
            opt.set(opt.get() | bits);
            if let Some(arg) = arg {
                copy_score.set(parse_score(arg));
            }
            0
        })
        .flags(PARSE_OPT_OPTARG),
        opt_callback(b'M', "", "score", "find line movements within and across files", |_, arg, _| {
            opt.set(opt.get() | PICKAXE_BLAME_MOVE);
            if let Some(arg) = arg {
                move_score.set(parse_score(arg));
            }
            0
        })
        .flags(PARSE_OPT_OPTARG),
        opt_string_list(b'L', "", &ranges, "range", "process only line range <start>,<end> or function :<funcname>"),
        opt_abbrev(&abbrev, || DEFAULT_ABBREV.get()),
    ];

    let mut reverse = false;
    let mut dashdash_pos = 0;
    let mut ctx = parse_options_start(args, prefix, &options, PARSE_OPT_KEEP_DASHDASH | PARSE_OPT_KEEP_ARGV0);
    loop {
        match parse_options_step(&mut ctx, &options, usage) {
            ParseOptResult::NonOption | ParseOptResult::Unknown => {}
            ParseOptResult::Help | ParseOptResult::Complete => stdio::exit(0),
            ParseOptResult::HelpError | ParseOptResult::Error | ParseOptResult::Subcommand => stdio::exit(129),
            ParseOptResult::Done => {
                if !ctx.args().is_empty() {
                    dashdash_pos = ctx.out.len();
                }
                break;
            }
        }
        let arg = &mut ctx.args_mut()[0];
        if arg == b"--reverse" {
            *arg = b"--children".to_vec();
            reverse = true;
        }
        revs.parse_revision_opt(&mut ctx, &options, usage);
    }
    revs.revision_opts_finish();
    let no_whole_file_rename = !revs.diffopt.flags.follow_renames;
    let xdl_opts_used = xdl_opts.get() | revs.diffopt.xdl_opts & XDF_INDENT_HEURISTIC;
    revs.diffopt.flags.follow_renames = false;
    let mut args = parse_options_end(ctx);

    r.settings_mut().command_requires_full_index = false;

    output.options = output_option.get();
    output.blank_boundary = blank_boundary.get();
    let incremental = incremental.get();
    let show_progress = if incremental || output.has(OUTPUT_PORCELAIN) {
        if show_progress.get() > 0 {
            die!("--progress can't be used with --incremental or porcelain formats");
        }
        false
    } else if show_progress.get() < 0 {
        isatty(2)
    } else {
        show_progress.get() > 0
    };

    output.abbrev = if abbrev.get() == 0 { r.hash_algo().hexsz() as i32 } else { abbrev.get() };

    if let Some(revs_file) = revs_file.borrow().as_deref()
        && !read_ancestry(revs_file)
    {
        die_errno!("reading graft file '{}' failed", b(revs_file));
    }

    if is_annotate {
        output.options |= OUTPUT_ANNOTATE_COMPAT;
        output.date_mode.mode_type = DateModeType::Iso8601;
    } else {
        output.date_mode = revs.date_mode.clone();
    }
    output.find_date_width();

    let mut opt_used = opt.get();
    if revs.diffopt.flags.find_copies_harder {
        opt_used |= PICKAXE_BLAME_COPY | PICKAXE_BLAME_MOVE | PICKAXE_BLAME_COPY_HARDER;
    }

    // We have collected options unknown to us in args[1..unk]
    // which are to be passed to revision machinery if we are
    // going to do the "bottom" processing.
    //
    // The remaining are:
    //
    // (1) if dashdash_pos != 0, it is either
    //     "blame [revisions] -- <path>" or
    //     "blame -- <path> <rev>"
    //
    // (2) otherwise, it is one of the two:
    //     "blame [revisions] <path>"
    //     "blame <path> <rev>"
    //
    // Note that we must strip out <path> from the arguments: we do not
    // want the path pruning but we may want "bottom" processing.
    let add_prefix = |path: &[u8]| prefix_path(r, prefix, path);
    let path;
    if dashdash_pos != 0 {
        match args.len() - dashdash_pos - 1 {
            1 => {} // (1a)
            // (1b): reorder for the new way: <rev> -- <path>
            2 if args.len() == 4 => args[1..].rotate_right(1),
            _ => usage_with_options(usage, &options),
        }
        path = add_prefix(&args.pop().expect("checked"));
    } else {
        let argc = args.len();
        if argc < 2 {
            usage_with_options(usage, &options);
        }
        if argc == 3 && is_a_rev(&args[2]) {
            // (2b)
            path = add_prefix(&args[1]);
            args.swap(1, 2);
        } else {
            // (2a)
            if argc == 2 && is_a_rev(&args[1]) && r.work_tree().is_none() {
                die!("missing <path> to blame");
            }
            path = add_prefix(&args[argc - 1]);
        }
        args[argc - 1] = b"--".to_vec();
    }
    drop(options);

    revs.disable_stdin = true;
    setup_revisions(args, &mut revs, None);
    if revs.pending.is_empty() && r.is_bare() {
        let head = get_main_ref_store(r).resolve_ref_unsafe(b"HEAD", RESOLVE_REF_READING).ok();
        let Some(head_commit) = head.and_then(|head| lookup_commit_reference_gently(r, &head.oid, true)) else {
            die!("no such ref: HEAD");
        };
        revs.add_pending_object(Some(head_commit.obj()), b"HEAD");
    }

    let mut sb = BlameScoreboard::new(r, revs, path);
    sb.contents_from = contents_from.into_inner();
    sb.reverse = reverse;
    sb.ignore_list = build_ignorelist(r, &ignore_revs_files.into_inner(), &ignore_revs.into_inner());
    let o = sb.setup();

    // Changed-path Bloom filters are disabled when looking
    // for copies.
    if opt_used & PICKAXE_BLAME_COPY == 0 {
        sb.setup_bloom_data();
    }

    let ranges = find_ranges(&sb, ranges.into_inner(), usage[0]);
    let num_lines: i64 = ranges.ranges.iter().map(|r| r.end - r.start).sum();
    let num_lines = if num_lines == 0 { sb.num_lines.into() } else { num_lines };
    sb.suspect_ranges(o, ranges.ranges.iter().map(|r| (r.start as i32, r.end as i32)));

    if move_score.get() != 0 {
        sb.move_score = move_score.get();
    }
    if copy_score.get() != 0 {
        sb.copy_score = copy_score.get();
    }
    sb.show_root = show_root.get();
    sb.xdl_opts = xdl_opts_used;
    sb.no_whole_file_rename = no_whole_file_rename;

    output.mailmap.read(r);

    let mut progress: Option<Progress> =
        show_progress.then(|| start_delayed_progress(r, tr!("Blaming lines"), num_lines as u64));
    let mut blamed_lines = 0;
    sb.assign_blame(opt_used, &mut |sb, ent| {
        if incremental {
            output.found_guilty_entry(sb, ent);
        }
        blamed_lines += ent.num_lines as u64;
        if let Some(progress) = &mut progress {
            progress.display(blamed_lines);
        }
    });
    if let Some(progress) = progress {
        progress.stop();
    }

    if !incremental {
        setup_pager(r);

        sb.sort_final();
        sb.coalesce();

        if !output.has(OUTPUT_COLOR_LINE | OUTPUT_SHOW_AGE_WITH_COLOR) {
            output.options |= output.coloring_mode;
        }
        if !output.has(OUTPUT_PORCELAIN) {
            output.find_alignment(&mut sb);
            if output.repeated_meta_color.is_empty() && output.has(OUTPUT_COLOR_LINE) {
                output.repeated_meta_color = GIT_COLOR_CYAN.to_vec();
            }
        }
        if output.has(OUTPUT_ANNOTATE_COMPAT) {
            output.options &= !(OUTPUT_COLOR_LINE | OUTPUT_SHOW_AGE_WITH_COLOR);
        }

        output.show(&sb);

        if show_stats.get() {
            printf!("num read blob: {}\n", sb.num_read_blob);
            printf!("num get patch: {}\n", sb.num_get_patch);
            printf!("num commits: {}\n", sb.num_commits);
        }
    }
    sb.cleanup();
    0
}

/// The lines to be blamed, counted from 0.
fn find_ranges(sb: &BlameScoreboard, mut args: StringList, usage: &str) -> RangeSet {
    let r = the_repository();
    let lno = i64::from(sb.num_lines);
    if lno != 0 && args.is_empty() {
        args.append("1");
    }

    let nth_line = |lno: i64| sb.nth_line(lno as i32);
    let file = LineRangeFile { data: &sb.final_buf, nth_line: &nth_line, lines: lno };
    let mut anchor = 1;
    let mut ranges = RangeSet::default();
    for arg in args.strings() {
        let Some((bottom, top)) = parse_range_arg(arg, &file, anchor, &sb.path, Some(&r.index())) else {
            usagef!("{}", usage);
        };
        if lno == 0 && (top != 0 || bottom != 0) || lno < bottom {
            let path = b(&sb.path);
            die!(Q_(lno as u64, "file {} has only {} line", "file {} has only {} lines"), path, lno);
        }
        let bottom = bottom.max(1);
        let top = if top < 1 || lno < top { lno } else { top };
        ranges.append_unsafe(bottom - 1, top);
        anchor = top + 1;
    }
    ranges.sort_and_merge();
    ranges
}
