//! `git name-rev` and `git format-rev`. Ported from builtin/name-rev.c.

use crate::alloc::{CommitRef, ObjectRef};
use crate::color::GitColorbool;
use crate::commit::{GENERATION_NUMBER_INFINITY, list_iter};
use crate::commit_graph::commit_graph_generation;
use crate::commit_slab::CommitSlab;
use crate::config::repo_config;
use crate::credential::TIME_MAX;
use crate::cstdlib::c_str;
use crate::environment::{DEFAULT_ABBREV, get_log_output_encoding, git_default_config};
use crate::hash::ObjectId;
use crate::hash_lookup::oid_pos;
use crate::notes::{DisplayNotesOpt, format_display_notes, load_display_notes};
use crate::object::{ObjectArray, ObjectType, add_object_array};
use crate::object_name::{repo_find_unique_abbrev, repo_get_oid};
use crate::parse_options::*;
use crate::parse_options_cb::opt_string_list;
use crate::pretty::{
    CmitFmt, PrettyPrintContext, UserformatWant, get_commit_format, pretty_print_commit, userformat_find_requirements,
};
use crate::qsort::qsort_by_key;
use crate::refs::{Reference, get_main_ref_store};
use crate::repository::{Repository, the_repository};
use crate::revision::RevInfo;
use crate::stdio;
use crate::strbuf;
use crate::string_list::StringList;
use crate::tag::deref_tag;
use crate::usage::b;
use crate::wildmatch::wildmatch;
use crate::write_or_die::maybe_flush_stdout_or_die;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// One day.  See the 'name a rev shortly after epoch' test in t6120 when
/// changing this value
const CUTOFF_DATE_SLOP: u64 = 86400;

/// How many generations are maximally preferred over _one_ merge traversal?
const MERGE_TRAVERSAL_WEIGHT: i32 = 65535;

#[derive(Clone, Default)]
struct RevName {
    /// Absent if the commit has no name.
    tip_name: Option<Rc<[u8]>>,
    taggerdate: u64,
    generation: i32,
    distance: i32,
    from_tag: bool,
}

fn effective_distance(distance: i32, generation: i32) -> i32 {
    distance.wrapping_add(if generation > 0 { MERGE_TRAVERSAL_WEIGHT } else { 0 })
}

impl RevName {
    fn is_better_name(&self, new: &RevName) -> bool {
        let name_distance = effective_distance(self.distance, self.generation);
        let new_distance = effective_distance(new.distance, new.generation);
        // If both are tags, we prefer the nearer one.
        if new.from_tag && self.from_tag {
            return name_distance > new_distance;
        }
        // Favor a tag over a non-tag.
        if self.from_tag != new.from_tag {
            return new.from_tag;
        }
        // We are now looking at two non-tags.  Tiebreak to favor
        // shorter hops.
        if name_distance != new_distance {
            return name_distance > new_distance;
        }
        // ... or tiebreak to favor older date; keep the current one if we cannot decide
        self.taggerdate > new.taggerdate
    }

    fn parent_name(&self, parent_number: usize) -> Rc<[u8]> {
        let tip_name = self.tip_name.as_deref().unwrap_or_default();
        let tip_name = tip_name.strip_suffix(b"^0").unwrap_or(tip_name);
        if self.generation > 0 {
            xstrfmt!("{}~{}^{}", b(tip_name), self.generation, parent_number).into()
        } else {
            xstrfmt!("{}^{}", b(tip_name), parent_number).into()
        }
    }
}

struct TipTableEntry {
    oid: ObjectId,
    refname: Vec<u8>,
    commit: Option<CommitRef>,
    taggerdate: u64,
    from_tag: bool,
    deref: bool,
}

/// The static variables of upstream.
struct Names {
    generation_cutoff: u64,
    cutoff: u64,
    rev_names: CommitSlab<RevName>,
    tip_table: Vec<TipTableEntry>,
    tip_table_sorted: bool,
}

struct NameRefData {
    tags_only: bool,
    name_only: bool,
    ref_filters: StringList,
    exclude_filters: StringList,
}

/// Where the filter matches from the start or after a slash.
fn subpath_matches(path: &[u8], filter: &[u8]) -> Option<usize> {
    let mut pos = 0;
    loop {
        if wildmatch(filter, &path[pos..], 0) {
            return Some(pos);
        }
        pos += path[pos..].iter().position(|&c| c == b'/')? + 1;
    }
}

impl Names {
    /// Disables the cutoff checks entirely.
    fn disable_cutoff(&mut self) {
        self.generation_cutoff = 0;
        self.cutoff = 0;
    }

    /// Cutoff searching any commits older than this one
    fn set_commit_cutoff(&mut self, commit: CommitRef) {
        self.cutoff = self.cutoff.min(commit.date());
        if self.generation_cutoff != 0 {
            self.generation_cutoff = self.generation_cutoff.min(commit_graph_generation(commit));
        }
    }

    /// Adjusts the commit date cutoff with a slop to allow for slightly incorrect
    /// commit timestamps in case of clock skew.
    fn adjust_cutoff_timestamp_for_slop(&mut self) {
        self.cutoff = self.cutoff.saturating_sub(CUTOFF_DATE_SLOP);
    }

    /// Prioritizes generation numbers first, but uses the commit timestamp if we
    /// lack generation data.
    fn commit_is_before_cutoff(&self, commit: CommitRef) -> bool {
        if self.generation_cutoff < GENERATION_NUMBER_INFINITY {
            return self.generation_cutoff != 0 && commit_graph_generation(commit) < self.generation_cutoff;
        }
        commit.date() < self.cutoff
    }

    fn get_commit_rev_name(&self, commit: CommitRef) -> Option<&RevName> {
        self.rev_names.peek(commit).filter(|name| name.tip_name.is_some())
    }

    /// `create_or_update_name()`: sets the name unless the commit has a better one.
    fn update_name(&mut self, commit: CommitRef, new: RevName, tip_name: impl FnOnce() -> Rc<[u8]>) -> bool {
        let name = self.rev_names.at(commit);
        if name.tip_name.is_some() && !name.is_better_name(&new) {
            return false;
        }
        *name = RevName { tip_name: Some(tip_name()), ..new };
        true
    }

    fn name_rev(&mut self, start_commit: CommitRef, tip_name: &[u8], taggerdate: u64, from_tag: bool, deref: bool) {
        let r = the_repository();
        start_commit.parse(r);
        if self.commit_is_before_cutoff(start_commit) {
            return;
        }
        let start = RevName { tip_name: None, taggerdate, generation: 0, distance: 0, from_tag };
        let suffix = if deref { &b"^0"[..] } else { b"" };
        if !self.update_name(start_commit, start, || [tip_name, suffix].concat().into()) {
            return;
        }

        let mut stack = vec![start_commit];
        let mut parents_to_queue = Vec::new();
        while let Some(commit) = stack.pop() {
            let name = self.get_commit_rev_name(commit).cloned().unwrap_or_else(|| BUG!("a queued commit has no name"));
            for (parent, parent_number) in list_iter(commit.parents()).zip(1..) {
                parent.parse(r);
                if self.commit_is_before_cutoff(parent) {
                    continue;
                }
                let (generation, distance) = if parent_number > 1 {
                    (0, name.distance.wrapping_add(MERGE_TRAVERSAL_WEIGHT))
                } else {
                    (name.generation + 1, name.distance.wrapping_add(1))
                };
                let new = RevName { tip_name: None, taggerdate, generation, distance, from_tag };
                let updated = self.update_name(parent, new, || {
                    if parent_number > 1 { name.parent_name(parent_number) } else { name.tip_name.clone().unwrap() }
                });
                if updated {
                    parents_to_queue.push(parent);
                }
            }
            // The first parent must come out first from the stack
            stack.extend(parents_to_queue.drain(..).rev());
        }
    }

    fn add_to_tip_table(&mut self, mut entry: TipTableEntry, shorten_unambiguous: bool) {
        let refname = &entry.refname[..];
        entry.refname = if shorten_unambiguous {
            get_main_ref_store(the_repository()).shorten_unambiguous_ref(refname, false)
        } else {
            refname.strip_prefix(b"refs/heads/").or(refname.strip_prefix(b"refs/")).unwrap_or(refname).to_vec()
        };
        self.tip_table.push(entry);
        self.tip_table_sorted = false;
    }

    fn name_ref(&mut self, ref_: &Reference<'_>, data: &NameRefData) -> i32 {
        let r = the_repository();
        let mut o = r.parse_object(&ref_.oid);
        let mut can_abbreviate_output = data.tags_only && data.name_only;
        let is_tag = ref_.name.starts_with(b"refs/tags/");
        if data.tags_only && !is_tag
            || data.exclude_filters.strings().any(|filter| subpath_matches(ref_.name, filter).is_some())
        {
            return 0;
        }
        if !data.ref_filters.is_empty() {
            // Check all patterns even after finding a match, so
            // that we can see if a match with a subpath exists.
            // When a user asked for 'refs/tags/v*' and 'v1.*',
            // both of which match, the user is showing her
            // willingness to accept a shortened output by having
            // the 'v1.*' in the acceptable refnames, so we
            // shouldn't stop when seeing 'refs/tags/v1.4' matches
            // 'refs/tags/v*'.  We should show it as 'v1.4'.
            let mut matched = false;
            for pos in data.ref_filters.strings().filter_map(|filter| subpath_matches(ref_.name, filter)) {
                matched = true;
                can_abbreviate_output |= pos > 0;
            }
            // If none of the patterns matched, stop now
            if !matched {
                return 0;
            }
        }

        let (mut deref, mut taggerdate) = (false, TIME_MAX);
        while let Some(t) = o.and_then(ObjectRef::as_tag) {
            let Some(tagged) = t.tagged() else { break }; // broken repository
            o = r.parse_object(&tagged.oid);
            deref = true;
            taggerdate = t.date();
        }
        let commit = o.and_then(ObjectRef::as_commit);
        if let Some(commit) = commit
            && taggerdate == TIME_MAX
        {
            taggerdate = commit.date();
        }
        let from_tag = commit.is_some() && is_tag;
        let refname = ref_.name.to_vec();
        self.add_to_tip_table(
            TipTableEntry { oid: ref_.oid, refname, commit, taggerdate, from_tag, deref },
            can_abbreviate_output,
        );
        0
    }

    fn name_tips(&mut self) {
        // Try to set better names first, so that worse ones spread
        // less: prefer tags, and older is better.
        let mut tip_table = std::mem::take(&mut self.tip_table);
        qsort_by_key(&mut tip_table, |e| (!e.from_tag, e.taggerdate));
        for e in &tip_table {
            if let Some(commit) = e.commit {
                self.name_rev(commit, &e.refname, e.taggerdate, e.from_tag, e.deref);
            }
        }
        self.tip_table = tip_table;
    }

    fn get_exact_ref_match(&mut self, o: ObjectRef) -> Option<Vec<u8>> {
        if !self.tip_table_sorted {
            qsort_by_key(&mut self.tip_table, |e| e.oid);
            self.tip_table_sorted = true;
        }
        let table = &self.tip_table;
        oid_pos(&o.oid, table.len(), |i| table[i].oid).ok().map(|found| table[found].refname.clone())
    }

    fn get_rev_name(&mut self, o: ObjectRef) -> Option<Vec<u8>> {
        let Some(c) = o.as_commit() else { return self.get_exact_ref_match(o) };
        let n = self.get_commit_rev_name(c)?;
        let tip_name = n.tip_name.as_deref()?;
        if n.generation == 0 {
            return Some(tip_name.to_vec());
        }
        Some(xstrfmt!("{}~{}", b(tip_name.strip_suffix(b"^0").unwrap_or(tip_name)), n.generation))
    }

    fn show_name(
        &mut self,
        obj: ObjectRef,
        caller_name: Option<&[u8]>,
        always: bool,
        allow_undefined: bool,
        name_only: bool,
    ) {
        if !name_only {
            match caller_name {
                Some(name) => printf!("{} ", b(name)),
                None => printf!("{} ", obj.oid),
            }
        }
        if let Some(name) = self.get_rev_name(obj) {
            printf!("{}\n", b(&name));
        } else if allow_undefined {
            printf!("undefined\n");
        } else if always {
            printf!("{}\n", repo_find_unique_abbrev(the_repository(), &obj.oid, DEFAULT_ABBREV.get()));
        } else {
            die!("cannot describe '{}'", obj.oid);
        }
    }
}

/// The union in `struct command`
enum Command<'a> {
    NameRev { names: Names, name_only: bool },
    FormatRev(PrettyFormat<'a>),
}

struct PrettyFormat<'a> {
    ctx: PrettyPrintContext<'a>,
    want: UserformatWant,
}

impl PrettyFormat<'_> {
    /// `get_format_rev()`: what is printed as a C string.
    fn get(&mut self, c: CommitRef) -> Vec<u8> {
        if self.want.notes {
            let mut notes = Vec::new();
            let raw = self.ctx.fmt == CmitFmt::Userformat;
            format_display_notes(&c.object.oid, &mut notes, &get_log_output_encoding(), raw);
            self.ctx.notes_message = Some(notes);
        }
        let mut buf = Vec::new();
        pretty_print_commit(&mut self.ctx, c, &mut buf);
        self.ctx.notes_message = None;
        buf.truncate(c_str(&buf).len());
        buf
    }
}

/// Prints `line` up to its first NUL with names for the objects in it.
fn name_rev_line(line: &[u8], cmd: &mut Command<'_>) {
    let r = the_repository();
    let line = c_str(line);
    let hexsz = r.hash_algo().hexsz();
    let is_hex = |c: &u8| matches!(c, b'0'..=b'9' | b'a'..=b'f');
    let (mut counter, mut start) = (0, 0);
    for (i, c) in line.iter().enumerate() {
        if !is_hex(c) {
            counter = 0;
            continue;
        }
        counter += 1;
        if counter != hexsz || line.get(i + 1).is_some_and(is_hex) {
            continue;
        }
        counter = 0;
        let hex = i + 1 - hexsz;
        let oid = repo_get_oid(r, &line[hex..=i]);
        let (name, name_only) = match cmd {
            Command::NameRev { names, name_only } => {
                let object = oid.and_then(|oid| r.lookup_object(&oid));
                (object.and_then(|o| names.get_rev_name(o)), *name_only)
            }
            Command::FormatRev(format) => {
                let commit = oid.and_then(|oid| r.parse_object(&oid)).and_then(ObjectRef::as_commit);
                (commit.map(|c| format.get(c)), true)
            }
        };
        let Some(name) = name else { continue };
        if name_only {
            printf!("{}{}", b(&line[start..hex]), b(&name));
        } else {
            printf!("{} ({})", b(&line[start..=i]), b(&name));
        }
        start = i + 1;
    }
    // flush
    stdio::stdout().write(&line[start..]);
}

const NAME_REV_USAGE: &[&str] = &[
    "git name-rev [<options>] <commit>...",
    "git name-rev [<options>] --all",
    "git name-rev [<options>] --annotate-stdin",
];

pub fn cmd_name_rev(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let r = the_repository();
    let mut names = Names {
        generation_cutoff: GENERATION_NUMBER_INFINITY,
        cutoff: TIME_MAX,
        rev_names: CommitSlab::new(),
        tip_table: Vec::new(),
        tip_table_sorted: false,
    };
    let mut revs = ObjectArray::new();
    let flag = |value| Cell::new(value);
    let (transform_stdin, all, annotate_stdin) = (flag(false), flag(false), flag(false));
    let (allow_undefined, always, peel_tag) = (flag(true), flag(false), flag(false));
    let (name_only, tags_only) = (flag(false), flag(false));
    let (ref_filters, exclude_filters) = (RefCell::new(StringList::new()), RefCell::new(StringList::new()));
    let opts = [
        opt_bool(0, "name-only", &name_only, "print only ref-based names (no object names)"),
        opt_bool(0, "tags", &tags_only, "only use tags to name the commits"),
        opt_string_list(0, "refs", &ref_filters, "pattern", "only use refs matching <pattern>"),
        opt_string_list(0, "exclude", &exclude_filters, "pattern", "ignore refs matching <pattern>"),
        opt_group(""),
        opt_bool(0, "all", &all, "list all commits reachable from all refs"),
        opt_hidden_bool(0, "stdin", &transform_stdin, "deprecated: use --annotate-stdin instead"),
        opt_bool(0, "annotate-stdin", &annotate_stdin, "annotate text from stdin"),
        opt_bool(0, "undefined", &allow_undefined, "allow to print `undefined` names (default)"),
        opt_bool(0, "always", &always, "show abbreviated commit object as fallback"),
        opt_hidden_bool(0, "peel-tag", &peel_tag, "dereference tags in the input (internal use)"),
    ];
    repo_config(Some(r), &mut |var, value, kvi| git_default_config(var, value, kvi));
    let argc = parse_options(&mut args, prefix, &opts, NAME_REV_USAGE, 0);

    if transform_stdin.get() {
        warning!(
            "--stdin is deprecated. Please use --annotate-stdin instead, which is functionally equivalent.\nThis option will be removed in a future release."
        );
        annotate_stdin.set(true);
    }
    let (all, annotate_stdin) = (all.get(), annotate_stdin.get());
    if i32::from(all) + i32::from(annotate_stdin) + i32::from(argc > 0) > 1 {
        error!("Specify either a list, or --all, not both!");
        usage_with_options(NAME_REV_USAGE, &opts);
    }
    if all || annotate_stdin {
        names.disable_cutoff();
    }

    for arg in &args {
        let Some(oid) = repo_get_oid(r, arg) else {
            eprintf!("Could not get sha1 for {}. Skipping.\n", b(arg));
            continue;
        };
        let object = r.parse_object(&oid);
        let commit = object.and_then(|_| deref_tag(r, object, Some(arg))).and_then(ObjectRef::as_commit);
        let Some(mut object) = object else {
            eprintf!("Could not get object for {}. Skipping.\n", b(arg));
            continue;
        };
        if let Some(commit) = commit {
            names.set_commit_cutoff(commit);
        }
        if peel_tag.get() {
            let Some(commit) = commit else {
                eprintf!("Could not get commit for {}. Skipping.\n", b(arg));
                continue;
            };
            object = commit.obj();
        }
        add_object_array(object, Some(arg), &mut revs);
    }

    names.adjust_cutoff_timestamp_for_slop();
    let data = NameRefData {
        tags_only: tags_only.get(),
        name_only: name_only.get(),
        ref_filters: ref_filters.take(),
        exclude_filters: exclude_filters.take(),
    };
    get_main_ref_store(r).for_each_ref(&mut |ref_| names.name_ref(ref_, &data));
    names.name_tips();

    let (always, allow_undefined) = (always.get(), allow_undefined.get());
    if annotate_stdin {
        let mut cmd = Command::NameRev { names, name_only: data.name_only };
        let mut sb = Vec::new();
        while strbuf::getline(&mut sb, &mut stdio::stdin()) {
            sb.push(b'\n');
            name_rev_line(&sb, &mut cmd);
        }
    } else if all {
        for i in 0..r.parsed_objects.max_index() {
            if let Some(obj) = r.parsed_objects.indexed(i).filter(|obj| obj.type_() == ObjectType::Commit) {
                names.show_name(obj, None, always, allow_undefined, data.name_only);
            }
        }
    } else {
        for rev in &revs {
            names.show_name(rev.item, rev.name.as_deref(), always, allow_undefined, data.name_only);
        }
    }
    0
}

const FORMAT_REV_USAGE: &[&str] = &[
    "(EXPERIMENTAL!) git format-rev --stdin-mode=<mode> --format=<pretty> [--[no-]notes=<ref>] [-z] [--[no-]null-output] [--[no-]null-input]",
];

pub fn cmd_format_rev(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let (format, stdin_mode) = (RefCell::new(None), RefCell::new(None));
    let notes = RefCell::new(StringList::<()>::new());
    let (nul_input, nul_output) = (Cell::new(false), Cell::new(false));
    let opts = [
        opt_string(0, "format", &format, "format", "pretty format to use"),
        opt_string(0, "stdin-mode", &stdin_mode, "stdin-mode", "how revs are processed"),
        opt_string_list(0, "notes", &notes, "notes", "display notes for pretty format"),
        opt_callback(b'z', "null", "z", "Use NUL for input and output termination", |_, _, _| {
            nul_input.set(true);
            nul_output.set(true);
            0
        })
        .flags(PARSE_OPT_NOARG | PARSE_OPT_NONEG),
        opt_bool(0, "null-input", &nul_input, "Use NUL for input termination"),
        opt_bool(0, "null-output", &nul_output, "Use NUL for output termination"),
    ];
    if parse_options(&mut args, prefix, &opts, FORMAT_REV_USAGE, 0) > 0 {
        error!("too many arguments");
        usage_with_options(FORMAT_REV_USAGE, &opts);
    }
    drop(opts);
    let Some(format) = format.into_inner() else { die!("'{}' is required", "--format") };
    let Some(stdin_mode) = stdin_mode.into_inner() else { die!("'{}' is required", "--stdin-mode") };
    let input_terminator = if nul_input.get() { 0 } else { b'\n' };
    let output_terminator = if nul_output.get() { 0 } else { b'\n' };
    let revs = match &stdin_mode[..] {
        b"text" => false,
        b"revs" | b"rev" => true,
        _ => die!("'{}' needs to be either text, revs, or rev", "--stdin-mode"),
    };

    let r = the_repository();
    let mut format_rev = RevInfo::new(r, None);
    get_commit_format(Some(&format), &mut format_rev);
    let mut format_pp = PrettyFormat {
        ctx: PrettyPrintContext {
            rev: Some(&format_rev),
            fmt: format_rev.commit_format,
            abbrev: format_rev.abbrev,
            date_mode_explicit: format_rev.date_mode_explicit,
            date_mode: format_rev.date_mode.clone(),
            color: GitColorbool::Auto,
            ..Default::default()
        },
        want: UserformatWant::default(),
    };
    userformat_find_requirements(Some(&format), &mut format_pp.want);
    if format_pp.want.notes {
        let mut format_notes_opt = DisplayNotesOpt::new();
        for ref_ in notes.borrow().strings() {
            format_notes_opt.enable_ref(&mut false, ref_);
        }
        load_display_notes(Some(&format_notes_opt));
    }

    let mut buf = Vec::new();
    let print_terminator = || {
        stdio::stdout().putc(output_terminator);
        maybe_flush_stdout_or_die("stdout");
    };
    if !revs {
        let mut cmd = Command::FormatRev(format_pp);
        while strbuf::getdelim(&mut buf, &mut stdio::stdin(), input_terminator) {
            // We do not pass on the terminator to name_rev_line,
            // unlike name-rev.
            name_rev_line(&buf, &mut cmd);
            print_terminator();
        }
        return 0;
    }
    while strbuf::getdelim(&mut buf, &mut stdio::stdin(), input_terminator) {
        let name = c_str(&buf);
        let Some(oid) = repo_get_oid(r, name) else {
            eprintf!("Could not get object name for {}. Skipping.\n", b(name));
            continue;
        };
        let Some(object) = r.parse_object(&oid) else {
            eprintf!("Could not get object for {}. Skipping.\n", b(name));
            continue;
        };
        let Some(commit) = deref_tag(r, Some(object), Some(name)).and_then(ObjectRef::as_commit) else {
            eprintf!("Could not get commit for {}. Skipping.\n", b(name));
            continue;
        };
        stdio::stdout().write(&format_pp.get(commit));
        print_terminator();
    }
    0
}
