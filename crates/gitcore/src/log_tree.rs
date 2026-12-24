//! Showing commits together with their diffs, and decorations. Ported from
//! log-tree.c.

use crate::alloc::{CommitRef, ObjectRef};
use crate::color::{
    GIT_COLOR_BOLD_BLUE, GIT_COLOR_BOLD_CYAN, GIT_COLOR_BOLD_GREEN, GIT_COLOR_BOLD_MAGENTA, GIT_COLOR_BOLD_RED,
    GIT_COLOR_BOLD_YELLOW, GIT_COLOR_RESET, GitColorbool, color_parse,
};
use crate::combine_diff::diff_tree_combined_merge;
use crate::commit::{
    CommitExtraHeader, for_each_commit_graft, for_each_mergetag, list_iter, lookup_commit, parse_signed_commit,
};
use crate::commit_reach::repo_get_merge_bases;
use crate::commit_slab::CommitSlab;
use crate::config::config_error_nonbool;
use crate::cstdlib::StrCase;
use crate::diff::{
    ColorDiff, DIFF_FORMAT_DIFFSTAT, DIFF_FORMAT_NO_OUTPUT, DIFF_FORMAT_PATCH, DiffFile, DiffOptions, diff_flush,
    diff_free, diff_get_color, diff_queue_is_empty, diff_setup_done, diffcore_std, want_color,
};
use crate::diff_lib::show_interdiff;
use crate::dir::match_pathspec;
use crate::environment::{DEFAULT_ABBREV, get_log_output_encoding};
use crate::gpg_interface::{PayloadType, SignatureCheck, parse_signature};
use crate::hash::ObjectId;
use crate::ident::{WantIdent, fmt_name};
use crate::line_log::line_log_queue_pairs;
use crate::merge_ort::{MergeOptions, MergeResult, merge_finalize, merge_incore_recursive};
use crate::notes::format_display_notes;
use crate::object::ObjectType;
use crate::object_file::hash_object_file;
use crate::object_name::repo_find_unique_abbrev;
use crate::pager::decimal_width;
use crate::pathspec::{PATHSPEC_ALL_MAGIC, PATHSPEC_LITERAL, PATHSPEC_LITERAL_PATH, Pathspec, parse_pathspec};
use crate::pretty::{
    CmitFmt, PrettyPrintContext, format_sanitized_subject, has_non_ascii, pretty_print_commit,
    repo_format_commit_message,
};
use crate::refs::{
    DecorationType, REF_ISSYMREF, RefNamespace, Reference, get_main_ref_store, normalize_glob_ref, prettify_refname,
    ref_namespace, ref_namespaces,
};
use crate::replace_object::replace_refs_enabled;
use crate::repository::the_repository;
use crate::revision::{DECORATE_SHORT_REFS, RevInfo, put_revision_mark};
use crate::sequencer::{APPEND_SIGNOFF_DEDUP, append_signoff};
use crate::stdio;
use crate::string_list::StringList;
use crate::strmap::StrMap;
use crate::tag::lookup_tag;
use crate::tmp_objdir;
use crate::tree_diff::{diff_root_tree_oid, diff_tree_oid};
use crate::usage::b;
use crate::wildmatch::wildmatch;
use crate::write_or_die::{flush_or_die, maybe_flush_stdout_or_die};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

/// `struct log_info`
#[derive(Clone, Copy)]
pub struct LogInfo {
    pub commit: CommitRef,
    pub parent: Option<CommitRef>,
}

/// `struct decoration_filter`: patterns for the names of references.
#[derive(Clone, Default)]
pub struct DecorationFilter {
    pub include_ref_pattern: Vec<Vec<u8>>,
    pub exclude_ref_pattern: Vec<Vec<u8>>,
    pub exclude_ref_config_pattern: Vec<Vec<u8>>,
}

/// `struct decoration_options`; `None` is the default.
#[derive(Clone, Default)]
pub struct DecorationOptions {
    pub prefix: Option<Vec<u8>>,
    pub suffix: Option<Vec<u8>>,
    pub separator: Option<Vec<u8>>,
    pub pointer: Option<Vec<u8>>,
    pub tag: Option<Vec<u8>>,
}

/// `struct name_decoration`
#[derive(Clone)]
pub struct NameDecoration {
    pub decoration_type: DecorationType,
    pub name: Vec<u8>,
}

/// Leads the boundary in the body of a message; `mime_boundary_leader`.
pub const MIME_BOUNDARY_LEADER: &str = "------------";

thread_local! {
    /// The most recently added decoration of an object is its last one.
    static NAME_DECORATION: RefCell<HashMap<ObjectRef, Vec<NameDecoration>>> = RefCell::default();
    static DECORATION_LOADED: Cell<bool> = const { Cell::new(false) };
    static DECORATION_FLAGS: Cell<i32> = const { Cell::new(0) };
    /// By [`DecorationType`]
    static DECORATION_COLORS: RefCell<[Vec<u8>; 7]> = RefCell::new([
        GIT_COLOR_RESET.to_vec(),
        GIT_COLOR_BOLD_GREEN.to_vec(),
        GIT_COLOR_BOLD_RED.to_vec(),
        GIT_COLOR_BOLD_YELLOW.to_vec(),
        GIT_COLOR_BOLD_MAGENTA.to_vec(),
        GIT_COLOR_BOLD_CYAN.to_vec(),
        GIT_COLOR_BOLD_BLUE.to_vec(),
    ]);
}

/// The names of the colors in the configuration, by [`DecorationType`].
pub const COLOR_DECORATE_SLOTS: [Option<&str>; 7] =
    [None, Some("branch"), Some("remoteBranch"), Some("tag"), Some("stash"), Some("HEAD"), Some("grafted")];

fn decorate_get_color(decorate_use_color: GitColorbool, ix: DecorationType) -> Vec<u8> {
    if want_color(decorate_use_color) {
        DECORATION_COLORS.with_borrow(|colors| colors[ix as usize].clone())
    } else {
        Vec::new()
    }
}

/// `parse_decorate_color_config()`
pub fn parse_decorate_color_config(var: &[u8], slot_name: &[u8], value: Option<&[u8]>) -> i32 {
    let Some(slot) =
        COLOR_DECORATE_SLOTS.iter().position(|slot| slot.is_some_and(|slot| slot.as_bytes().strcaseeq(slot_name)))
    else {
        return 0;
    };
    let Some(value) = value else { return config_error_nonbool(var) };
    let Some(color) = color_parse(value) else { return -1 };
    DECORATION_COLORS.with_borrow_mut(|colors| colors[slot] = color);
    0
}

pub fn add_name_decoration(decoration_type: DecorationType, name: &[u8], obj: ObjectRef) {
    NAME_DECORATION.with_borrow_mut(|decorations| {
        decorations.entry(obj).or_default().push(NameDecoration { decoration_type, name: name.to_vec() });
    });
}

/// `get_name_decoration()`: the decorations of an object, the most recently added
/// one first.
pub fn get_name_decoration(obj: ObjectRef) -> Vec<NameDecoration> {
    load_ref_decorations(None, DECORATE_SHORT_REFS);
    let mut list = NAME_DECORATION.with_borrow(|decorations| decorations.get(&obj).cloned().unwrap_or_default());
    list.reverse();
    list
}

pub fn has_name_decoration(obj: ObjectRef) -> bool {
    load_ref_decorations(None, DECORATE_SHORT_REFS);
    NAME_DECORATION.with_borrow(|decorations| decorations.contains_key(&obj))
}

/// A normalized pattern, and whether it is a plain prefix.
type RefPattern = (Vec<u8>, bool);

fn match_ref_pattern(refname: &[u8], (pattern, is_prefix): &RefPattern) -> bool {
    if !is_prefix {
        return wildmatch(pattern, refname, 0);
    }
    refname.strip_prefix(&pattern[..]).is_some_and(|rest| rest.is_empty() || rest.starts_with(b"/"))
}

/// The patterns of a [`DecorationFilter`], normalized
#[derive(Default)]
struct RefFilter {
    include: Vec<RefPattern>,
    exclude: Vec<RefPattern>,
    exclude_config: Vec<RefPattern>,
}

fn ref_filter_match(refname: &[u8], filter: &RefFilter) -> bool {
    let matches = |patterns: &[RefPattern]| patterns.iter().any(|item| match_ref_pattern(refname, item));
    if matches(&filter.exclude) {
        return false;
    }
    if !filter.include.is_empty() {
        return matches(&filter.include);
    }
    !matches(&filter.exclude_config)
}

fn add_ref_decoration(r: &Reference<'_>, filter: Option<&RefFilter>) -> i32 {
    let repo = the_repository();
    if filter.is_some_and(|filter| !ref_filter_match(r.name, filter)) {
        return 0;
    }

    if let Some(hex) = r.name.strip_prefix(ref_namespace(RefNamespace::Replace).ref_) {
        if !replace_refs_enabled(repo) {
            return 0;
        }
        let Some(original_oid) = crate::hex::get_oid_hex(hex, repo.hash_algo()) else {
            warning!("invalid replace ref {}", b(r.name));
            return 0;
        };
        if let Some(obj) = repo.parse_object(&original_oid) {
            add_name_decoration(DecorationType::Grafted, b"replaced", obj);
        }
        return 0;
    }

    let Some(objtype) = repo.objects().object_type(&r.oid) else { return 0 };
    let Some(mut obj) = repo.lookup_object_by_type(&r.oid, objtype) else { return 0 };

    let info = ref_namespaces().into_iter().find(|info| {
        info.decoration != DecorationType::None
            && if info.exact { r.name == info.ref_ } else { r.name.starts_with(info.ref_) }
    });
    add_name_decoration(info.map_or(DecorationType::None, |info| info.decoration), r.name, obj);
    while let Some(tag) = obj.as_tag() {
        if !obj.parsed() {
            repo.parse_object(&obj.oid);
        }
        let Some(tagged) = tag.tagged() else { break };
        obj = tagged;
        add_name_decoration(DecorationType::RefTag, r.name, obj);
    }
    0
}

/// `load_ref_decorations()`: does nothing if they have been loaded.
pub fn load_ref_decorations(filter: Option<&DecorationFilter>, flags: i32) {
    if DECORATION_LOADED.replace(true) {
        return;
    }
    DECORATION_FLAGS.set(flags);

    let repo = the_repository();
    let normalize = |patterns: &[Vec<u8>]| patterns.iter().map(|p| normalize_glob_ref(None, p)).collect();
    let filter = filter.map(|filter| RefFilter {
        include: normalize(&filter.include_ref_pattern),
        exclude: normalize(&filter.exclude_ref_pattern),
        exclude_config: normalize(&filter.exclude_ref_config_pattern),
    });
    let refs = get_main_ref_store(repo);
    refs.for_each_ref(&mut |r| add_ref_decoration(r, filter.as_ref()));
    refs.head_ref(&mut |r| add_ref_decoration(r, filter.as_ref()));
    for_each_commit_graft(repo, &mut |graft| {
        if let Some(commit) = lookup_commit(repo, &graft.oid) {
            add_name_decoration(DecorationType::Grafted, b"grafted", commit.obj());
        }
        0
    });
}

/// `load_branch_decorations()`
pub fn load_branch_decorations() {
    let filter = DecorationFilter { include_ref_pattern: vec![b"refs/heads/".to_vec()], ..Default::default() };
    load_ref_decorations(Some(&filter), 0);
}

/// Do we have HEAD in the output, and also the branch it points at?
/// If so, find that decoration entry for that current branch.
fn current_pointed_by_head(decorations: &[NameDecoration]) -> Option<usize> {
    // First find HEAD
    if !decorations.iter().any(|item| item.decoration_type == DecorationType::RefHead) {
        return None;
    }

    // Now resolve and find the matching current branch
    let resolved = get_main_ref_store(the_repository()).resolve_ref_unsafe(b"HEAD", 0).ok()?;
    if resolved.flags & REF_ISSYMREF == 0 || !resolved.name.starts_with(b"refs/") {
        return None;
    }

    // OK, do we have that ref in the list?
    decorations.iter().position(|item| item.decoration_type == DecorationType::RefLocal && item.name == resolved.name)
}

fn show_name(sb: &mut Vec<u8>, decoration: &NameDecoration) {
    let name = &decoration.name;
    let short = DECORATION_FLAGS.get() == DECORATE_SHORT_REFS;
    sb.extend_from_slice(if short { prettify_refname(name) } else { name });
}

/// `format_decorations()`.
///
/// The caller makes sure there is no funny color before calling.
/// This function ensures the same after return.
pub fn format_decorations(sb: &mut Vec<u8>, commit: CommitRef, use_color: GitColorbool, opts: &DecorationOptions) {
    let decorations = get_name_decoration(commit.obj());
    if decorations.is_empty() {
        return;
    }

    let mut prefix = opts.prefix.as_deref().unwrap_or(b" (");
    let suffix = opts.suffix.as_deref().unwrap_or(b")");
    let separator = opts.separator.as_deref().unwrap_or(b", ");
    let pointer = opts.pointer.as_deref().unwrap_or(b" -> ");
    let tag = opts.tag.as_deref().unwrap_or(b"tag: ");

    let color_commit = diff_get_color(use_color, ColorDiff::Commit);
    let color_reset = decorate_get_color(use_color, DecorationType::None);

    let current_and_head = current_pointed_by_head(&decorations);
    let mut add = |parts: &[&[u8]]| parts.iter().for_each(|part| sb.extend_from_slice(part));
    let shown_name = |decoration: &NameDecoration| {
        let mut name = Vec::new();
        show_name(&mut name, decoration);
        name
    };
    for (i, decoration) in decorations.iter().enumerate() {
        // When both current and HEAD are there, only
        // show HEAD->current where HEAD would have
        // appeared, skipping the entry for current.
        if Some(i) == current_and_head {
            continue;
        }
        let color = decorate_get_color(use_color, decoration.decoration_type);

        if !prefix.is_empty() {
            add(&[color_commit, prefix, &color_reset]);
        }

        if !tag.is_empty() && decoration.decoration_type == DecorationType::RefTag {
            add(&[&color, tag, &color_reset]);
        }

        add(&[&color, &shown_name(decoration), &color_reset]);

        if let Some(current) = current_and_head.map(|i| &decorations[i])
            && decoration.decoration_type == DecorationType::RefHead
        {
            add(&[color_commit, pointer, &color_reset]);
            let color = decorate_get_color(use_color, current.decoration_type);
            add(&[&color, &shown_name(current), &color_reset]);
        }

        prefix = separator;
    }
    if !suffix.is_empty() {
        add(&[color_commit, suffix, &color_reset]);
    }
}

/// `fmt_output_subject()`: adds the name of a patch file.
pub fn fmt_output_subject(filename: &mut Vec<u8>, subject: &[u8], info: &RevInfo) {
    let suffix = info.patch_suffix.as_deref().unwrap_or_default();
    // Everything is counted from the start of the buffer, as the length may be
    // negative.
    let max_len = filename.len() as i64 + i64::from(info.patch_name_max) - (suffix.len() as i64 + 1);

    if let Some(reroll_count) = &info.reroll_count {
        format_sanitized_subject(filename, &[b"v", &reroll_count[..]].concat());
        filename.push(b'-');
    }
    addf!(*filename, "{:04}-{}", info.nr, b(subject));

    if max_len < filename.len() as i64 {
        filename.truncate(usize::try_from(max_len).unwrap_or(0));
    }
    filename.extend_from_slice(suffix);
}

/// `fmt_output_commit()`
pub fn fmt_output_commit(filename: &mut Vec<u8>, commit: CommitRef, info: &RevInfo) {
    let mut subject = Vec::new();
    repo_format_commit_message(the_repository(), commit, b"%f", &mut subject, &PrettyPrintContext::default());
    fmt_output_subject(filename, &subject, info);
}

/// `fmt_output_email_subject()`: adds the start of the subject header.
pub fn output_email_subject(sb: &mut Vec<u8>, opt: Option<&RevInfo>) {
    let total = opt.map_or(0, |opt| opt.total);
    let prefix = opt.and_then(|opt| opt.subject_prefix.as_deref()).unwrap_or_default();
    if let Some(opt) = opt
        && total > 0
    {
        addf!(
            *sb,
            "Subject: [{}{}{:0width$}/{}] ",
            b(prefix),
            if prefix.is_empty() { "" } else { " " },
            opt.nr,
            total,
            width = decimal_width(total as u64)
        );
    } else if total == 0 && !prefix.is_empty() {
        addf!(*sb, "Subject: [{}] ", b(prefix));
    } else {
        sb.extend_from_slice(b"Subject: ");
    }
}

fn which_parent(oid: &ObjectId, commit: CommitRef) -> Option<usize> {
    list_iter(commit.parents()).position(|parent| parent.object.oid == *oid)
}

fn pathspec_single_path(ps: &Pathspec) -> Option<&[u8]> {
    match &ps.items[..] {
        [item] => Some(&item.match_),
        _ => None,
    }
}

fn set_pathspec_to_single_path(ps: &mut Pathspec, path: &[u8]) {
    *ps = parse_pathspec(PATHSPEC_ALL_MAGIC & !PATHSPEC_LITERAL, PATHSPEC_LITERAL_PATH, Some(b""), &[path]);
}

impl RevInfo {
    fn putc(&self, c: u8) {
        self.diffopt.out().write(&[c]);
    }

    fn puts(&self, s: &[u8]) {
        self.diffopt.out().write(s);
    }

    fn show_parents(&self, commit: CommitRef, abbrev: i32) {
        for parent in list_iter(commit.parents()) {
            self.put_abbrev(" ", parent, abbrev);
        }
    }

    fn show_children(&self, commit: CommitRef, abbrev: i32) {
        let Some(children) = &self.children else { return };
        for child in list_iter(children.get(&commit).copied().flatten()) {
            self.put_abbrev(" ", child, abbrev);
        }
    }

    fn put_abbrev(&self, before: &str, commit: CommitRef, abbrev: i32) {
        let hex = repo_find_unique_abbrev(the_repository(), &commit.object.oid, abbrev);
        self.puts(format!("{before}{hex}").as_bytes());
    }

    /// `show_decorations()`
    pub fn show_decorations_of(&self, commit: CommitRef) {
        if let Some(name) = self.sources.as_ref().and_then(|sources| sources.peek(commit)?.as_ref()) {
            self.puts(&[b"\t", &name[..]].concat());
        }
        if !self.show_decorations {
            return;
        }
        let mut sb = Vec::new();
        format_decorations(&mut sb, commit, self.diffopt.use_color, &DecorationOptions::default());
        self.puts(&sb);
    }

    /// `log_write_email_headers()`: returns the headers to add after the subject
    /// and the initial `need_8bit_cte`.
    pub fn log_write_email_headers(&mut self, commit: CommitRef, maybe_multipart: bool) -> (Option<Vec<u8>>, i32) {
        let mut need_8bit_cte = 0; // unknown
        let name = if self.zero_commit { the_repository().hash_algo().null_oid() } else { commit.object.oid };
        let mut headers = self.extra_headers.clone().unwrap_or_default();

        self.puts(format!("From {name} Mon Sep 17 00:00:00 2001\n").as_bytes());
        self.graph_show_oneline();
        if let Some(message_id) = &self.message_id {
            self.puts(&[b"Message-ID: <", &message_id[..], b">\n"].concat());
            self.graph_show_oneline();
        }
        if let Some(ids) = self.ref_message_ids.as_ref().filter(|ids| !ids.is_empty()) {
            let last = &ids.items[ids.items.len() - 1].string;
            self.puts(&[b"In-Reply-To: <", &last[..], b">\n"].concat());
            for (i, id) in ids.items.iter().enumerate() {
                let before: &[u8] = if i > 0 { b"\t" } else { b"References: " };
                self.puts(&[before, b"<", &id.string, b">\n"].concat());
            }
            self.graph_show_oneline();
        }
        if let Some(boundary) = self.mime_boundary.as_deref().filter(|_| maybe_multipart) {
            need_8bit_cte = -1; // NEVER

            let boundary = b(boundary);
            addf!(
                headers,
                "MIME-Version: 1.0\n\
                 Content-Type: multipart/mixed; boundary=\"{MIME_BOUNDARY_LEADER}{boundary}\"\n\
                 \n\
                 This is a multi-part message in MIME format.\n\
                 --{MIME_BOUNDARY_LEADER}{boundary}\n\
                 Content-Type: text/plain; charset=UTF-8; format=fixed\n\
                 Content-Transfer-Encoding: 8bit\n\n"
            );

            let mut filename = Vec::new();
            if self.numbered_files {
                addf!(filename, "{}", self.nr);
            } else {
                fmt_output_commit(&mut filename, commit, self);
            }
            let mut buffer = Vec::new();
            addf!(
                buffer,
                "\n--{MIME_BOUNDARY_LEADER}{boundary}\n\
                 Content-Type: text/x-patch; name=\"{}\"\n\
                 Content-Transfer-Encoding: 8bit\n\
                 Content-Disposition: {}; filename=\"{}\"\n\n",
                b(&filename),
                if self.no_inline { "attachment" } else { "inline" },
                b(&filename)
            );
            self.diffopt.stat_sep = Some(buffer);
        }
        ((!headers.is_empty()).then_some(headers), need_8bit_cte)
    }

    fn show_sig_lines(&self, bad: bool, text: &[u8]) {
        let color = self.diffopt.color(if bad { ColorDiff::Whitespace } else { ColorDiff::Fraginfo });
        let reset = self.diffopt.color(ColorDiff::Reset);
        for line in text.split_inclusive(|&c| c == b'\n') {
            let (bol, eol) = line.strip_suffix(b"\n").map_or((line, &b""[..]), |bol| (bol, b"\n"));
            self.puts(&[color, bol, reset, eol].concat());
            self.graph_show_oneline();
        }
    }

    fn show_signature_of(&self, commit: CommitRef) {
        let Some((payload, signature)) = parse_signed_commit(commit, the_repository().hash_algo()) else { return };
        let mut sigc = SignatureCheck { payload, payload_type: PayloadType::Commit, ..SignatureCheck::default() };
        let good = sigc.check(&signature);
        match &sigc.output {
            None if !good => self.show_sig_lines(true, b"No signature\n"),
            output => self.show_sig_lines(!good, output.as_deref().unwrap_or_default()),
        }
    }

    fn show_one_mergetag(&self, commit: CommitRef, extra: &CommitExtraHeader) -> i32 {
        let repo = the_repository();
        let oid = hash_object_file(repo.hash_algo(), &extra.value, ObjectType::Tag);
        let Some(tag) = lookup_tag(repo, &oid) else {
            return -1; // error message already given
        };

        let mut verify_message = Vec::new();
        if tag.parse_buffer(repo, &extra.value) != 0 {
            verify_message.extend_from_slice(b"malformed mergetag\n");
        } else {
            let tagged = tag.tagged_oid();
            let name = b(tag.tag().unwrap_or_default());
            let parents: Vec<_> = list_iter(commit.parents()).collect();
            if parents.len() == 2 && tagged == parents[1].object.oid {
                addf!(verify_message, "merged tag '{name}'\n");
            } else if let Some(nth) = which_parent(&tagged, commit) {
                addf!(verify_message, "parent #{}, tagged '{name}'\n", nth + 1);
            } else {
                addf!(verify_message, "tag {name} names a non-parent {tagged}\n");
            }
        }

        let mut good = false;
        if let Some((payload, signature)) = parse_signature(&extra.value) {
            // could have a good signature
            let mut sigc = SignatureCheck { payload, payload_type: PayloadType::Tag, ..SignatureCheck::default() };
            good = sigc.check(signature);
            verify_message.extend_from_slice(sigc.output.as_deref().unwrap_or(b"No signature\n"));
            // otherwise we couldn't verify, which is shown as bad
        }

        self.show_sig_lines(!good, &verify_message);
        0
    }

    /// `next_commentary_block()`: what to print before it.
    pub fn next_commentary_block(&mut self) -> &'static [u8] {
        if std::mem::replace(&mut self.shown_dashes, true) { b"\n" } else { b"---\n" }
    }

    fn show_diff_of_diff(&mut self) {
        if !self.commit_format.is_mail() {
            return;
        }

        if let (Some(oid1), Some(oid2)) = (self.idiff_oid1, self.idiff_oid2) {
            self.puts(&[b"\n", self.idiff_title.as_deref().unwrap_or_default(), b"\n"].concat());
            show_interdiff(Some(&oid1), Some(&oid2), 2, &self.diffopt);
        }

        if self.rdiff1.is_some() {
            self.putc(b'\n');
            self.show_range_diff();
        }
    }

    /// `show_log()`: shows the commit of `loginfo`, which becomes `None`.
    pub fn show_log(&mut self) {
        let Some(LogInfo { commit, parent }) = self.loginfo.take() else { BUG!("no commit to show") };
        let abbrev_commit = if self.abbrev_commit { self.abbrev } else { the_repository().hash_algo().hexsz() as i32 };

        if !self.verbose_header {
            self.graph_show_commit();

            if self.graph.is_none() {
                put_revision_mark(Some(self), commit);
            }
            self.put_abbrev("", commit, abbrev_commit);
            if self.print_parents {
                self.show_parents(commit, abbrev_commit);
            }
            self.show_children(commit, abbrev_commit);
            self.show_decorations_of(commit);
            if self.graph.as_ref().is_some_and(|graph| !graph.borrow().is_commit_finished()) {
                self.putc(b'\n');
                self.graph_show_remainder();
            }
            self.putc(self.diffopt.line_termination);
            return;
        }

        // If use_terminator is set, we already handled any record termination
        // at the end of the last record.
        // Otherwise, add a diffopt.line_termination character before all
        // entries but the first.  (IOW, as a separator between entries)
        if self.shown_one && !self.use_terminator {
            // If entries are separated by a newline, the output
            // should look human-readable.  If the last entry ended
            // with a newline, print the graph output before this
            // newline.  Otherwise it will end up as a completely blank
            // line and will look like a gap in the graph.
            //
            // If the entry separator is not a newline, the output is
            // primarily intended for programmatic consumption, and we
            // never want the extra graph output before the entry
            // separator.
            if self.diffopt.line_termination == b'\n' && !self.missing_newline {
                self.graph_show_padding();
            }
            self.putc(self.diffopt.line_termination);
        }
        self.shown_one = true;

        // If the history graph was requested,
        // print the graph, up to this commit's line
        self.graph_show_commit();

        // Print header line of header..
        let oneline = self.commit_format == CmitFmt::Oneline;
        let (mut after_subject, mut need_8bit_cte) = (None, 0);
        if self.commit_format.is_mail() {
            (after_subject, need_8bit_cte) = self.log_write_email_headers(commit, true);
        } else if self.commit_format != CmitFmt::Userformat {
            self.puts(self.diffopt.color(ColorDiff::Commit));
            if !oneline {
                self.puts(b"commit ");
            }

            if self.graph.is_none() {
                put_revision_mark(Some(self), commit);
            }
            self.put_abbrev("", commit, abbrev_commit);
            if self.print_parents {
                self.show_parents(commit, abbrev_commit);
            }
            self.show_children(commit, abbrev_commit);
            if let Some(parent) = parent {
                self.put_abbrev(" (from ", parent, abbrev_commit);
                self.putc(b')');
            }
            self.puts(self.diffopt.color(ColorDiff::Reset));
            self.show_decorations_of(commit);
            if oneline {
                self.putc(b' ');
            } else {
                self.putc(b'\n');
                self.graph_show_oneline();
            }
            if let Some(info) = &self.reflog_info {
                // setup_revisions() ensures that opt->reflog_info
                // and opt->graph cannot both be set,
                // so we don't need to worry about printing the
                // graph info here.
                info.show_message(oneline, &self.date_mode, self.date_mode_explicit);
                if oneline {
                    return;
                }
            }
        }

        if self.show_signature {
            self.show_signature_of(commit);
            for_each_mergetag(the_repository(), commit, &mut |commit, extra| self.show_one_mergetag(commit, extra));
        }

        let notes_message = self.show_notes.then(|| {
            let raw = self.commit_format == CmitFmt::Userformat;
            let mut notebuf = Vec::new();
            format_display_notes(&commit.object.oid, &mut notebuf, &get_log_output_encoding(), raw);
            notebuf
        });

        // And then the pretty-printed message itself
        if need_8bit_cte >= 0 && self.add_signoff {
            need_8bit_cte = i32::from(has_non_ascii(&fmt_name(WantIdent::Committer)));
        }
        let mut ctx = PrettyPrintContext {
            fmt: self.commit_format,
            abbrev: self.diffopt.abbrev,
            after_subject,
            preserve_subject: self.preserve_subject,
            date_mode: self.date_mode.clone(),
            date_mode_explicit: self.date_mode_explicit,
            expand_tabs_in_log: self.expand_tabs_in_log,
            need_8bit_cte,
            notes_message,
            reflog_info: self.reflog_info.as_deref(),
            rev: Some(self),
            output_encoding: Some(get_log_output_encoding()),
            mailmap: self.mailmap.as_deref(),
            color: self.diffopt.use_color,
            from_ident: self.from_ident.as_ref().map(|ident| ident.split()),
            encode_email_headers: self.encode_email_headers,
            describe_max_invocations: None,
            in_body_headers: Vec::new(),
            graph_width: self.graph.as_ref().map_or(0, |graph| graph.borrow().width()),
        };
        let mut msgbuf = Vec::new();
        pretty_print_commit(&mut ctx, commit, &mut msgbuf);
        let notes_message = ctx.notes_message.take();

        if self.add_signoff {
            append_signoff(&mut msgbuf, 0, APPEND_SIGNOFF_DEDUP);
        }

        if self.commit_format != CmitFmt::Userformat
            && let Some(notes) = notes_message.filter(|notes| !notes.is_empty())
        {
            if self.commit_format.is_mail() {
                msgbuf.extend_from_slice(self.next_commentary_block());
            }
            msgbuf.extend_from_slice(&notes);
        }

        if self.show_log_size {
            self.puts(format!("log size {}\n", msgbuf.len()).as_bytes());
            self.graph_show_oneline();
        }

        // Set opt->missing_newline if msgbuf doesn't
        // end in a newline (including if it is empty)
        self.missing_newline = msgbuf.last() != Some(&b'\n');

        self.graph_show_commit_msg(&msgbuf);
        if self.use_terminator && !self.commit_format.is_empty() {
            if !self.missing_newline {
                self.graph_show_padding();
            }
            self.putc(self.diffopt.line_termination);
        }
    }

    /// `log_tree_diff_flush()`: returns whether there was a diff to show.
    pub fn log_tree_diff_flush(&mut self) -> bool {
        self.shown_dashes = false;
        diffcore_std(&mut self.diffopt);

        if diff_queue_is_empty(&self.diffopt) {
            let saved_fmt = std::mem::replace(&mut self.diffopt.output_format, DIFF_FORMAT_NO_OUTPUT);
            diff_flush(&mut self.diffopt);
            self.diffopt.output_format = saved_fmt;
            return false;
        }

        if self.loginfo.is_some() && !self.no_commit_id {
            self.show_log();
            if self.diffopt.output_format & !DIFF_FORMAT_NO_OUTPUT != 0
                && self.verbose_header
                && self.commit_format != CmitFmt::Oneline
                && !self.commit_format.is_empty()
            {
                // When showing a verbose header (i.e. log message),
                // and not in --pretty=oneline format, we would want
                // an extra newline between the end of log and the
                // diff/diffstat output for readability.
                let pch = DIFF_FORMAT_DIFFSTAT | DIFF_FORMAT_PATCH;
                let prefix = self.diffopt.prefix();
                self.puts(&prefix);

                // We may have shown three-dashes line early
                // between generated commentary (notes, etc.)
                // and the log message, in which case we only
                // want a blank line after the commentary
                // without (an extra) three-dashes line.
                // Otherwise, we show the three-dashes line if
                // we are showing the patch with diffstat, but
                // in that case, there is no extra blank line
                // after the three-dashes line.
                if !self.shown_dashes && pch & self.diffopt.output_format == pch {
                    self.puts(b"---");
                }
                self.putc(b'\n');
            }
        }
        diff_flush(&mut self.diffopt);
        true
    }

    fn remember_follow_pathspec(&mut self, c: CommitRef, path: Option<Vec<u8>>) {
        if path.is_some() {
            *self.follow_pathspec_slab.get_or_insert_with(CommitSlab::new).at(c) = path;
        }
    }

    fn recall_follow_pathspec(&self, c: CommitRef) -> Option<Vec<u8>> {
        self.follow_pathspec_slab.as_ref()?.peek(c)?.clone()
    }

    /// Compute a path to follow in parent, if there is one
    fn propagate_follow_pathspec_to_parent(&mut self, commit: CommitRef, parent: CommitRef) {
        parent.parse_or_die();
        let repo = self.diffopt.repo;
        let mut diff_opts = DiffOptions::new(repo);
        diff_opts.pathspec = self.diffopt.pathspec.clone();
        diff_opts.flags.recursive = true;
        diff_opts.flags.follow_renames = true;
        diff_opts.output_format = DIFF_FORMAT_NO_OUTPUT;
        diff_setup_done(&mut diff_opts);
        diff_tree_oid(parent.tree_oid(repo).as_ref(), commit.tree_oid(repo).as_ref(), b"", &mut diff_opts);

        self.remember_follow_pathspec(parent, pathspec_single_path(&diff_opts.pathspec).map(<[u8]>::to_vec));

        diff_opts.queue.clear();
        diff_free(&mut diff_opts);
    }

    /// Makes `additional_path_headers` contain the subset of `all_headers` that
    /// matches the pathspec. If there aren't any that match, it is `None`.
    fn setup_additional_headers(&mut self, all_headers: Option<Rc<StrMap<StringList>>>) {
        let o = &mut self.diffopt;
        o.additional_path_headers = all_headers;
        if o.pathspec.items.is_empty() {
            return;
        }
        let index = &the_repository().index();
        let matching = |path: &[u8]| match_pathspec(Some(index), &o.pathspec, path, 0, None, false) != 0;
        let mut headers = StrMap::new();
        for (path, messages) in o.additional_path_headers.iter().flat_map(|all| all.iter()) {
            if matching(path) {
                headers.put(path, messages.clone());
            }
        }
        o.additional_path_headers = (!headers.is_empty()).then(|| Rc::new(headers));
    }

    /// Shows what the commit with the tree `oid` changed after an automatic merge
    /// of its parents. Returns true if we printed any log info messages.
    fn do_remerge_diff(&mut self, parent1: CommitRef, parent2: CommitRef, oid: Option<&ObjectId>) -> bool {
        let repo = the_repository();

        // Lazily prepare a temporary object directory and rotate it
        // into the alternative object store list as the primary.
        if self.remerge_objdir.is_none() {
            self.remerge_objdir = tmp_objdir::create(repo, "remerge-diff", true);
            if self.remerge_objdir.is_none() {
                error!("unable to create temporary object directory");
                return true;
            }
        }

        // Setup merge options
        let mut o = MergeOptions::new_ui(repo);
        o.show_rename_progress = false;
        o.record_conflict_msgs_as_headers = true;
        o.msg_header_prefix = Some(b"remerge".to_vec());

        let ctx = PrettyPrintContext { abbrev: DEFAULT_ABBREV.get(), ..Default::default() };
        repo_format_commit_message(repo, parent1, b"%h (%s)", &mut o.branch1, &ctx);
        repo_format_commit_message(repo, parent2, b"%h (%s)", &mut o.branch2, &ctx);

        // Parse the relevant commits and get the merge bases
        parent1.parse_or_die();
        parent2.parse_or_die();
        let Some(bases) = repo_get_merge_bases(repo, parent1, parent2) else { stdio::exit(128) };

        // Re-merge the parents
        let mut res = MergeResult::default();
        merge_incore_recursive(&mut o, &bases, parent1, parent2, &mut res);

        // Show the diff
        self.setup_additional_headers(res.path_messages.clone());
        let Some(tree) = res.tree else { BUG!("no tree after the merge") };
        diff_tree_oid(Some(&tree.object.oid), oid, b"", &mut self.diffopt);
        self.log_tree_diff_flush();

        // Cleanup
        self.diffopt.additional_path_headers = None;
        merge_finalize(&o, &mut res);

        // Clean up the contents of the temporary object directory
        if let Some(objdir) = &self.remerge_objdir {
            objdir.discard_objects();
        }

        self.loginfo.is_none()
    }

    /// Show the diff of a commit.
    ///
    /// Return true if we printed any log info messages
    fn log_tree_diff(&mut self, commit: CommitRef) -> bool {
        let all_need_diff = self.diff || self.diffopt.flags.exit_with_status;

        if !all_need_diff && !self.merges_need_diff {
            return false;
        }

        if self.line_level_traverse {
            line_log_queue_pairs(self, commit);
            self.log_tree_diff_flush();
            return self.loginfo.is_none();
        }

        commit.parse_or_die();
        let repo = the_repository();
        let oid = commit.tree_oid(repo);

        let parents: Vec<CommitRef> = list_iter(self.get_saved_parents(commit)).collect();
        let is_merge = parents.len() > 1;
        if !is_merge && !all_need_diff {
            return false;
        }

        // Root commit?
        if parents.is_empty() {
            if self.show_root_diff {
                let Some(oid) = &oid else { die!("unable to read tree of commit {}", commit.object.oid) };
                diff_root_tree_oid(oid, b"", &mut self.diffopt);
                self.log_tree_diff_flush();
            }
            return self.loginfo.is_none();
        }

        if is_merge {
            if self.remerge_diff {
                if parents.len() > 2 {
                    self.show_log();
                    self.puts(b"diff: warning: Skipping remerge-diff for octopus merges.\n");
                    return true;
                }
                return self.do_remerge_diff(parents[0], parents[1], oid.as_ref());
            }
            if self.combine_merges {
                diff_tree_combined_merge(commit, self);
                return self.loginfo.is_none();
            }
            if !self.separate_merges {
                return false;
            }
            if !self.first_parent_merges {
                // Show parent info for multiple diffs
                self.loginfo = Some(LogInfo { commit, parent: Some(parents[0]) });
            }
        }

        let mut showed_log = false;
        for (i, parent) in parents.iter().enumerate() {
            if i > 0 {
                // Set up the log info for the next parent, if any..
                if self.first_parent_merges {
                    break;
                }
                self.loginfo = Some(LogInfo { commit, parent: Some(*parent) });
            }
            parent.parse_or_die();
            diff_tree_oid(parent.tree_oid(repo).as_ref(), oid.as_ref(), b"", &mut self.diffopt);
            self.log_tree_diff_flush();

            showed_log |= self.loginfo.is_none();
        }
        showed_log
    }

    fn put_break_bar(&self) {
        self.puts(&[b"\n", self.break_bar.as_deref().unwrap_or_default(), b"\n"].concat());
    }

    /// `log_tree_commit()`: shows the commit with its diff. Returns whether
    /// anything was shown.
    pub fn log_tree_commit(&mut self, commit: CommitRef) -> bool {
        self.loginfo = Some(LogInfo { commit, parent: None });
        // maybe called by e.g. cmd_log_walk(), maybe stand-alone
        let no_free = std::mem::replace(&mut self.diffopt.no_free, true);
        let follow_merges = self.diffopt.flags.follow_renames && self.diffopt.flags.follow_merges;

        // Any recorded path for this commit? If so, restore it
        if follow_merges
            && let Some(stored) = self.recall_follow_pathspec(commit)
            && pathspec_single_path(&self.diffopt.pathspec) != Some(&stored[..])
        {
            set_pathspec_to_single_path(&mut self.diffopt.pathspec, &stored);
        }

        if self.track_linear && !self.linear && !self.reverse_output_stage {
            self.put_break_bar();
        }
        let mut shown = self.log_tree_diff(commit);
        if !shown && self.loginfo.is_some() && self.always_show_header {
            self.loginfo = Some(LogInfo { commit, parent: None });
            self.show_log();
            shown = true;
        }
        if self.track_linear && !self.linear && self.reverse_output_stage {
            self.put_break_bar();
        }
        if shown {
            self.show_diff_of_diff();
        }

        // Record what path each parent of this commit should use
        if follow_merges {
            let parents: Vec<CommitRef> = list_iter(self.get_saved_parents(commit)).collect();
            match &parents[..] {
                [] => {}
                [parent] => {
                    let path = pathspec_single_path(&self.diffopt.pathspec).map(<[u8]>::to_vec);
                    self.remember_follow_pathspec(*parent, path);
                }
                _ => parents.iter().for_each(|p| self.propagate_follow_pathspec_to_parent(commit, *p)),
            }
        }

        self.loginfo = None;
        self.maybe_flush();
        self.diffopt.no_free = no_free;

        diff_free(&mut self.diffopt);
        shown
    }

    /// `maybe_flush_or_die(opt->diffopt.file, "stdout")`
    fn maybe_flush(&self) {
        match &self.diffopt.file {
            DiffFile::Stdout => maybe_flush_stdout_or_die("stdout"),
            DiffFile::Stream(stream) => flush_or_die(&mut stream.borrow_mut(), b"stdout"),
            DiffFile::None => {}
        }
    }
}
