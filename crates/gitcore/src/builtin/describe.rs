//! `git describe`. Ported from builtin/describe.c.

use crate::alloc::{CommitRef, ObjectRef, TagRef};
use crate::builtin::name_rev::cmd_name_rev;
use crate::commit::{
    SAVE_COMMIT_BUFFER, clear_commit_marks, compare_commits_by_commit_date, list_free, list_iter,
    lookup_commit_reference_gently,
};
use crate::commit_slab::CommitSlab;
use crate::config::repo_config;
use crate::diff::diff_result_code;
use crate::diff_lib::run_diff_index;
use crate::environment::{DEFAULT_ABBREV, git_default_config};
use crate::gettext::translated;
use crate::hash::ObjectId;
use crate::list_objects::{ShowObjects, traverse_commit_list};
use crate::lockfile::LockFile;
use crate::object::{FLAG_BITS, ObjectType};
use crate::object_name::{repo_find_unique_abbrev, repo_get_oid};
use crate::oidmap::OidMap;
use crate::oidset::OidSet;
use crate::parse_options::*;
use crate::parse_options_cb::{opt_abbrev, opt_string_list};
use crate::prio_queue::PrioQueue;
use crate::read_cache::{REFRESH_QUIET, REFRESH_UNMERGED};
use crate::refs::{REFS_FOR_EACH_INCLUDE_BROKEN, Reference, RefsForEachRefOptions, get_main_ref_store};
use crate::repository::{Repository, the_repository};
use crate::revision::{RevInfo, SEEN, reset_revision_walk, setup_revisions};
use crate::run_command::{ChildProcess, run_command};
use crate::setup::setup_work_tree;
use crate::stdio::puts;
use crate::string_list::StringList;
use crate::tag::lookup_tag;
use crate::usage::b;
use crate::wildmatch::wildmatch;
use std::cell::{Cell, RefCell};
use std::sync::atomic::Ordering::Relaxed;

const MAX_TAGS: i32 = FLAG_BITS as i32 - 1;
const DEFAULT_CANDIDATES: i32 = 10;

const DESCRIBE_USAGE: &[&str] = &[
    "git describe [--all] [--tags] [--contains] [--abbrev=<n>] [<commit-ish>...]",
    "git describe [--all] [--tags] [--contains] [--abbrev=<n>] --dirty[=<mark>]",
    "git describe <blob>",
];

/// diff-index command arguments to check if working tree is dirty.
const DIFF_INDEX_ARGS: [&str; 4] = ["diff-index", "--quiet", "HEAD", "--"];
const UPDATE_INDEX_ARGS: [&str; 4] = ["update-index", "--unmerged", "-q", "--refresh"];

struct CommitName {
    tag: Option<TagRef>,
    /// annotated tag = 2, tag = 1, head = 0
    prio: usize,
    name_checked: bool,
    misnamed: bool,
    oid: ObjectId,
    path: Vec<u8>,
}

const PRIO_NAMES: [&str; 3] = ["head", "lightweight", "annotated"];

#[derive(Clone, Copy)]
struct PossibleTag {
    /// Index into the names.
    name: usize,
    depth: i32,
    found_order: usize,
    flag_within: u32,
}

struct Describer {
    /// Display lots of verbose info
    debug: bool,
    /// Any valid ref can be used
    all: bool,
    /// Allow lightweight tags
    tags: bool,
    longformat: bool,
    first_parent: bool,
    abbrev: i32,
    max_candidates: i32,
    always: bool,
    patterns: StringList,
    exclude_patterns: StringList,
    suffix: Option<Vec<u8>>,
    names: Vec<CommitName>,
    /// The names by the commits they are for.
    by_peeled: OidMap<usize>,
    commit_names: Option<CommitSlab<Option<usize>>>,
}

fn finish_depth_computation(queue: &mut PrioQueue<'_, CommitRef>, best: &mut PossibleTag) -> u64 {
    let mut seen_commits = 0;
    let within = best.flag_within;
    let mut unflagged: OidSet = queue.iter().filter(|c| !c.object.has(within)).map(|c| c.object.oid).collect();

    while let Some(c) = queue.get() {
        seen_commits += 1;
        if c.object.has(within) {
            if unflagged.is_empty() {
                break;
            }
        } else {
            unflagged.remove(&c.object.oid);
            best.depth += 1;
        }
        for p in list_iter(c.parents()) {
            p.parse(the_repository());
            let seen = p.object.has(SEEN);
            if !seen {
                queue.put(p);
            }
            let flag_before = p.object.has(within);
            p.object.set_flags(c.object.flags());
            let flag_after = p.object.has(within);
            if !seen && !flag_after {
                unflagged.insert(p.object.oid);
            }
            if seen && !flag_before && flag_after {
                unflagged.remove(&p.object.oid);
            }
        }
    }
    seen_commits
}

impl Describer {
    /// Whether the name `e` is to be replaced, and the new tag if it was needed.
    fn replace_name(&mut self, e: Option<usize>, prio: usize, oid: &ObjectId) -> (bool, Option<TagRef>) {
        let Some(e) = e.map(|e| &mut self.names[e]).filter(|e| e.prio >= prio) else { return (true, None) };
        if e.prio == 2 && prio == 2 {
            // Multiple annotated tags point to the same commit.
            // Select one to keep based upon their tagger date.
            let parsed = |oid| lookup_tag(the_repository(), oid).filter(|t| t.parse(the_repository()) == 0);
            if e.tag.is_none() {
                e.tag = parsed(&e.oid);
            }
            let Some(old) = e.tag else { return (true, None) };
            let Some(t) = parsed(oid) else { return (false, None) };
            return (old.date() < t.date(), Some(t));
        }
        (false, None)
    }

    fn add_to_known_names(&mut self, path: &[u8], peeled: ObjectId, prio: usize, oid: ObjectId) {
        let e = self.by_peeled.get(&peeled).copied();
        let (true, tag) = self.replace_name(e, prio, &oid) else { return };
        let name = CommitName { tag, prio, name_checked: false, misnamed: false, oid, path: path.to_vec() };
        match e {
            Some(e) => self.names[e] = name,
            None => {
                self.by_peeled.put(peeled, self.names.len());
                self.names.push(name);
            }
        }
    }

    fn get_name(&mut self, ref_: &Reference<'_>) {
        let tag_name = ref_.name.strip_prefix(b"refs/tags/");
        let filtered = !self.exclude_patterns.is_empty() || !self.patterns.is_empty();
        let path_to_match = match tag_name {
            Some(name) => name,
            None if self.all => {
                let known = [&b"refs/heads/"[..], b"refs/remotes/"].iter().find_map(|p| ref_.name.strip_prefix(*p));
                match known {
                    Some(name) => name,
                    // Only accept reference of known type if there are match/exclude patterns
                    None if filtered => return,
                    None => b"",
                }
            }
            // Reject anything outside refs/tags/ unless --all
            None => return,
        };

        // If we're given exclude patterns, first exclude any tag which match
        // any of the exclude pattern.
        if self.exclude_patterns.strings().any(|p| wildmatch(p, path_to_match, 0)) {
            return;
        }
        // If we're given patterns, accept only tags which match at least one
        // pattern.
        if !self.patterns.is_empty() && !self.patterns.strings().any(|p| wildmatch(p, path_to_match, 0)) {
            return;
        }

        // Is it annotated?
        let peeled = ref_.get_peeled_oid(the_repository()).unwrap_or(ref_.oid);

        // By default, we only use annotated tags, but with --tags
        // we fall back to lightweight ones (even without --tags,
        // we still remember lightweight ones, only to give hints
        // in an error message).  --all allows any refs to be used.
        let prio = if peeled != ref_.oid { 2 } else { tag_name.is_some().into() };
        self.add_to_known_names(&ref_.name[if self.all { 5 } else { 10 }..], peeled, prio, ref_.oid);
    }

    fn append_name(&mut self, n: usize, dst: &mut Vec<u8>) {
        let all = self.all;
        let n = &mut self.names[n];
        if n.prio == 2 && n.tag.is_none() {
            n.tag = lookup_tag(the_repository(), &n.oid);
            if n.tag.is_none_or(|t| t.parse(the_repository()) != 0) {
                die!("annotated tag {} not available", b(&n.path));
            }
        }
        let Some(tag) = n.tag else {
            dst.extend_from_slice(&n.path);
            return;
        };
        let tag_name = tag.tag().unwrap_or_default();
        if !n.name_checked {
            if tag_name != &n.path[if all { 5 } else { 0 }..] {
                warning!("tag '{}' is externally known as '{}'", b(&n.path), b(tag_name));
                n.misnamed = true;
            }
            n.name_checked = true;
        }
        if all {
            dst.extend_from_slice(b"tags/");
        }
        dst.extend_from_slice(tag_name);
    }

    fn append_suffix(&self, depth: i32, oid: &ObjectId, dst: &mut Vec<u8>) {
        let abbrev = repo_find_unique_abbrev(the_repository(), oid, self.abbrev);
        dst.extend_from_slice(format!("-{depth}-g{abbrev}").as_bytes());
    }

    fn describe_commit(&mut self, cmit: CommitRef, dst: &mut Vec<u8>) {
        let r = the_repository();
        let oid = &cmit.object.oid;
        if let Some(&n) = self.by_peeled.get(oid)
            && (self.tags || self.all || self.names[n].prio == 2)
        {
            // Exact match to an existing ref.
            self.append_name(n, dst);
            let name = &self.names[n];
            if name.misnamed || self.longformat {
                self.append_suffix(0, &name.tag.map_or(*oid, TagRef::tagged_oid), dst);
            }
            dst.extend(self.suffix.iter().flatten());
            return;
        }

        if self.max_candidates == 0 {
            die!("no tag exactly matches '{}'", oid);
        }
        if self.debug {
            eprintf!(_("No exact match on refs or tags, searching to describe\n"));
        }

        let (names, by_peeled) = (&self.names, &self.by_peeled);
        let commit_names = self.commit_names.get_or_insert_with(|| {
            let mut slab = CommitSlab::new();
            for (peeled, &i) in by_peeled.iter() {
                if let Some(c) = lookup_commit_reference_gently(r, peeled, true) {
                    *slab.at(c) = Some(i);
                }
            }
            slab
        });

        let max_candidates = self.max_candidates as usize;
        let mut all_matches: Vec<PossibleTag> = Vec::new();
        let mut annotated_cnt = 0;
        let mut unannotated_cnt = 0;
        let mut seen_commits = 0;
        let mut gave_up_on = None;
        let mut queue = PrioQueue::new(|a: &CommitRef, b: &CommitRef| compare_commits_by_commit_date(*a, *b));
        cmit.object.replace_flags(SEEN);
        queue.put(cmit);
        while let Some(c) = queue.get() {
            seen_commits += 1;

            if all_matches.len() == max_candidates || all_matches.len() == names.len() {
                gave_up_on = Some(c);
                break;
            }

            if let Some(n) = commit_names.peek(c).copied().flatten() {
                if !self.tags && !self.all && names[n].prio < 2 {
                    unannotated_cnt += 1;
                } else {
                    let found_order = all_matches.len() + 1;
                    let flag_within = 1 << found_order;
                    all_matches.push(PossibleTag {
                        name: n,
                        depth: (seen_commits - 1) as i32,
                        found_order,
                        flag_within,
                    });
                    c.object.set_flags(flag_within);
                    if names[n].prio == 2 {
                        annotated_cnt += 1;
                    }
                }
            }
            for t in &mut all_matches {
                if !c.object.has(t.flag_within) {
                    t.depth += 1;
                }
            }
            // Stop if last remaining path already covered by best candidate(s)
            if annotated_cnt > 0 && queue.is_empty() {
                let best_depth = all_matches.iter().map(|t| t.depth).min();
                let best_within =
                    all_matches.iter().filter(|t| Some(t.depth) == best_depth).fold(0, |m, t| m | t.flag_within);
                if c.object.flags() & best_within == best_within {
                    if self.debug {
                        eprintf!(_("finished search at {}\n"), c.object.oid);
                    }
                    break;
                }
            }
            for p in list_iter(c.parents()) {
                p.parse(r);
                if !p.object.has(SEEN) {
                    queue.put(p);
                }
                p.object.set_flags(c.object.flags());
                if self.first_parent {
                    break;
                }
            }
        }

        if all_matches.is_empty() {
            if self.always {
                dst.extend_from_slice(repo_find_unique_abbrev(r, oid, self.abbrev).as_bytes());
                dst.extend(self.suffix.iter().flatten());
                return;
            }
            if unannotated_cnt > 0 {
                die!("No annotated tags can describe '{}'.\nHowever, there were unannotated tags: try --tags.", oid);
            }
            die!("No tags can describe '{}'.\nTry --always, or create some tags.", oid);
        }

        all_matches.sort_by_key(|t| (t.depth, t.found_order));

        if let Some(c) = gave_up_on {
            queue.put(c);
            seen_commits -= 1;
        }
        seen_commits += finish_depth_computation(&mut queue, &mut all_matches[0]);

        if self.debug {
            let labels = PRIO_NAMES.map(|name| translated(name).0);
            let label_width = labels.iter().map(Vec::len).max().unwrap_or(0);
            for t in &all_matches {
                let name = &names[t.name];
                eprintf!(" {:<label_width$} {:8} {}\n", b(&labels[name.prio]), t.depth, b(&name.path));
            }
            eprintf!(_("traversed {} commits\n"), seen_commits);
            if let Some(c) = gave_up_on {
                eprintf!(_("found {} tags; gave up search at {}\n"), max_candidates, c.object.oid);
            }
        }

        let best = all_matches[0];
        self.append_name(best.name, dst);
        if self.names[best.name].misnamed || self.abbrev != 0 {
            self.append_suffix(best.depth, oid, dst);
        }
        dst.extend(self.suffix.iter().flatten());
    }

    fn describe_blob(&mut self, oid: ObjectId, dst: &mut Vec<u8>) {
        let r = the_repository();
        let Some(head_oid) = repo_get_oid(r, b"HEAD") else {
            die!("cannot search for blob '{}' on an unborn branch", oid);
        };
        let args = [
            "internal: The first arg is not parsed",
            "--objects",
            "--in-commit-order",
            "--reverse",
            &head_oid.to_string(),
        ];
        let mut revs = RevInfo::new(r, None);
        if setup_revisions(args.map(|a| a.as_bytes().to_vec()).to_vec(), &mut revs, None).len() > 1 {
            BUG!("setup_revisions could not handle all args?");
        }
        if !revs.prepare_walk() {
            die!(raw "revision walk setup failed");
        }
        traverse_commit_list(
            &mut revs,
            &mut ProcessCommitData { current_commit: None, looking_for: oid, dst, describer: self },
        );
        reset_revision_walk();
        if dst.is_empty() {
            die!("blob '{}' not reachable from HEAD", oid);
        }
    }

    fn describe(&mut self, arg: &[u8], last_one: bool) {
        let r = the_repository();
        if self.debug {
            eprintf!(_("describe {}\n"), b(arg));
        }
        let Some(oid) = repo_get_oid(r, arg) else { die!("Not a valid object name {}", b(arg)) };
        let mut sb = Vec::new();
        let cmit = lookup_commit_reference_gently(r, &oid, true);
        if let Some(cmit) = cmit {
            self.describe_commit(cmit, &mut sb);
        } else if r.objects().object_type(&oid) == Some(ObjectType::Blob) {
            self.describe_blob(oid, &mut sb);
        } else {
            die!("{} is neither a commit nor blob", b(arg));
        }
        puts(&sb);
        if !last_one && let Some(cmit) = cmit {
            clear_commit_marks(cmit, u32::MAX);
        }
    }
}

struct ProcessCommitData<'a> {
    current_commit: Option<CommitRef>,
    looking_for: ObjectId,
    dst: &'a mut Vec<u8>,
    describer: &'a mut Describer,
}

impl ShowObjects for ProcessCommitData<'_> {
    fn show_commit(&mut self, _: &mut RevInfo, commit: CommitRef) {
        self.current_commit = Some(commit);
    }

    fn show_object(&mut self, revs: &mut RevInfo, obj: ObjectRef, path: &[u8]) {
        if self.looking_for == obj.oid && self.dst.is_empty() {
            reset_revision_walk();
            if let Some(commit) = self.current_commit {
                self.describer.describe_commit(commit, self.dst);
                self.dst.push(b':');
                self.dst.extend_from_slice(path);
            }
            list_free(revs.commits.take());
        }
    }
}

/// Whether the work tree differs from `HEAD`.
fn is_dirty(r: &'static Repository, prefix: Option<&[u8]>) -> bool {
    setup_work_tree(r);
    r.settings_mut().command_requires_full_index = false;
    r.read_index();
    r.index().refresh(REFRESH_QUIET | REFRESH_UNMERGED, None, None, None);
    let mut index_lock = LockFile::new();
    if r.hold_locked_index(&mut index_lock, 0) >= 0 {
        r.update_index_if_able(&mut index_lock);
    }

    let mut revs = RevInfo::new(r, prefix);
    let args = DIFF_INDEX_ARGS.map(|a| a.as_bytes().to_vec()).to_vec();
    if setup_revisions(args, &mut revs, None).len() != 1 {
        BUG!("malformed internal diff-index command line");
    }
    run_diff_index(&mut revs, 0);
    diff_result_code(&revs.diffopt) != 0
}

fn run_quietly(args: &[&str]) -> i32 {
    let mut cp = ChildProcess::new();
    cp.args.extend(args.iter().map(|a| a.as_bytes().to_vec()));
    cp.git_cmd = true;
    cp.no_stdin = true;
    cp.no_stdout = true;
    run_command(&mut cp)
}

pub fn cmd_describe(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let r = the_repository();
    let contains = Cell::new(false);
    let (debug, all, tags) = (Cell::new(false), Cell::new(false), Cell::new(false));
    let (longformat, first_parent, always) = (Cell::new(false), Cell::new(false), Cell::new(false));
    let abbrev = Cell::new(-1); // unspecified
    let max_candidates = Cell::new(DEFAULT_CANDIDATES);
    let (patterns, exclude_patterns) = (RefCell::new(StringList::new()), RefCell::new(StringList::new()));
    let (dirty, broken) = (RefCell::new(None), RefCell::new(None));
    let options = [
        opt_bool(0, "contains", &contains, "find the tag that comes after the commit"),
        opt_bool(0, "debug", &debug, "debug search strategy on stderr"),
        opt_bool(0, "all", &all, "use any ref"),
        opt_bool(0, "tags", &tags, "use any tag, even unannotated"),
        opt_bool(0, "long", &longformat, "always use long format"),
        opt_bool(0, "first-parent", &first_parent, "only follow first parent"),
        opt_abbrev(&abbrev, || DEFAULT_ABBREV.get()),
        opt_callback(0, "exact-match", "", "only output exact matches", |_, arg, unset| {
            bug_on_opt_arg(arg);
            max_candidates.set(if unset { DEFAULT_CANDIDATES } else { 0 });
            0
        })
        .flags(PARSE_OPT_NOARG),
        opt_integer(0, "candidates", &max_candidates, "consider <n> most recent tags (default: 10)"),
        opt_string_list(0, "match", &patterns, "pattern", "only consider tags matching <pattern>"),
        opt_string_list(0, "exclude", &exclude_patterns, "pattern", "do not consider tags matching <pattern>"),
        opt_bool(0, "always", &always, "show abbreviated commit object as fallback"),
        opt_string(0, "dirty", &dirty, "mark", "append <mark> on dirty working tree (default: \"-dirty\")")
            .flags(PARSE_OPT_OPTARG)
            .defval("-dirty"),
        opt_string(0, "broken", &broken, "mark", "append <mark> on broken working tree (default: \"-broken\")")
            .flags(PARSE_OPT_OPTARG)
            .defval("-broken"),
    ];
    repo_config(Some(r), &mut |var, value, kvi| git_default_config(var, value, kvi));
    parse_options(&mut args, prefix, &options, DESCRIBE_USAGE, 0);
    drop(options);

    SAVE_COMMIT_BUFFER.store(false, Relaxed);

    let mut d = Describer {
        debug: debug.get(),
        all: all.get(),
        tags: tags.get(),
        longformat: longformat.get(),
        first_parent: first_parent.get(),
        abbrev: if abbrev.get() < 0 { DEFAULT_ABBREV.get() } else { abbrev.get() },
        max_candidates: max_candidates.get().clamp(0, MAX_TAGS),
        always: always.get(),
        patterns: patterns.take(),
        exclude_patterns: exclude_patterns.take(),
        suffix: None,
        names: Vec::new(),
        by_peeled: OidMap::default(),
        commit_names: None,
    };
    if d.longformat && d.abbrev == 0 {
        die!("options '{}' and '{}' cannot be used together", "--long", "--abbrev=0");
    }

    if contains.get() {
        let mut argv =
            ["name-rev", "--peel-tag", "--name-only", "--no-undefined"].map(|a| a.as_bytes().to_vec()).to_vec();
        if d.always {
            argv.push(b"--always".to_vec());
        }
        if !d.all {
            argv.push(b"--tags".to_vec());
        }
        let namespaces: &[&str] = if d.all { &["tags", "heads", "remotes"] } else { &["tags"] };
        for ns in namespaces {
            argv.extend(d.patterns.strings().map(|p| xstrfmt!("--refs=refs/{}/{}", ns, b(p))));
            argv.extend(d.exclude_patterns.strings().map(|p| xstrfmt!("--exclude=refs/{}/{}", ns, b(p))));
        }
        if args.is_empty() {
            argv.push(b"HEAD".to_vec());
        }
        argv.append(&mut args);
        return cmd_name_rev(argv, prefix, Some(r));
    }

    let opts = RefsForEachRefOptions {
        prefix: (!d.all).then_some(b"refs/tags/"),
        flags: REFS_FOR_EACH_INCLUDE_BROKEN,
        ..Default::default()
    };
    get_main_ref_store(r).for_each_ref_ext(&opts, &mut |ref_| {
        d.get_name(ref_);
        0
    });
    if d.names.is_empty() && !d.always {
        die!("No names found, cannot describe anything.");
    }

    let (dirty, broken) = (dirty.take(), broken.take());
    if args.is_empty() {
        if broken.is_some() {
            run_quietly(&UPDATE_INDEX_ARGS);
            d.suffix = match run_quietly(&DIFF_INDEX_ARGS) {
                0 => None,
                1 => dirty.or_else(|| Some(b"-dirty".to_vec())),
                // diff-index aborted abnormally
                _ => broken,
            };
        } else if dirty.is_some() && is_dirty(r, prefix) {
            d.suffix = dirty;
        }
        d.describe(b"HEAD", true);
    } else if dirty.is_some() {
        die!("option '{}' and commit-ishes cannot be used together", "--dirty");
    } else if broken.is_some() {
        die!("option '{}' and commit-ishes cannot be used together", "--broken");
    } else {
        for (i, arg) in args.iter().enumerate() {
            d.describe(arg, i + 1 == args.len());
        }
    }
    0
}
