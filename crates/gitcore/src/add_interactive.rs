//! Ported from add-interactive.c.

use crate::add_patch::{AddPMode, InteractiveConfig, InteractiveOptions, run_add_p};
use crate::color::{GIT_COLOR_RESET, color_fprintf, color_fprintf_ln};
use crate::cstdlib::strtoumax;
use crate::diff::{DIFF_FORMAT_CALLBACK, DiffOptions, compute_diffstat, diff_flush, diffcore_std, want_color};
use crate::diff_lib::{DIFF_INDEX_CACHED, do_diff_cache, run_diff_files, run_diff_index};
use crate::dir::{DirStruct, EXC_CMDL, fill_directory};
use crate::gettext::Translated;
use crate::hash::ObjectId;
use crate::lockfile::{LOCK_REPORT_ON_ERROR, LockFile};
use crate::pathspec::{
    PATHSPEC_ALL_MAGIC, PATHSPEC_LITERAL, PATHSPEC_LITERAL_PATH, PATHSPEC_PREFER_FULL, Pathspec, parse_pathspec,
};
use crate::prompt::git_read_line_interactively;
use crate::read_cache::{ADD_CACHE_OK_TO_ADD, ADD_CACHE_OK_TO_REPLACE, COMMIT_LOCK, IndexState, REFRESH_QUIET};
use crate::refs::{RESOLVE_REF_READING, get_main_ref_store};
use crate::repository::Repository;
use crate::revision::{RevInfo, SetupRevisionOpt, setup_revisions};
use crate::run_command::{ChildProcess, run_command};
use crate::stdio::{flush_stdout, stdout};
use crate::tree::parse_tree_indirect;
use crate::usage::{b, errno};
use crate::wrapper::{is_missing_file_error, lstat};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;

struct AddIState {
    r: &'static Repository,
    cfg: InteractiveConfig,
}

struct PrefixItem<T> {
    string: Vec<u8>,
    /// Zero if there is no valid, unique prefix.
    prefix_length: usize,
    util: T,
}

/// A "prefix item list" is a list of items that are identified by a string, and
/// a unique prefix (if any) is determined for each item by
/// `find_unique_prefixes()`.
struct PrefixItemList<T> {
    items: Vec<PrefixItem<T>>,
    /// The indices of the items in the order of their names.
    sorted: Vec<usize>,
    /// for multi-selections
    selected: Vec<bool>,
}

const MIN_PREFIX_LENGTH: usize = 1;
const MAX_PREFIX_LENGTH: usize = 4;

impl<T> PrefixItem<T> {
    fn extend_prefix_length(&mut self, other: &[u8]) {
        let len = &mut self.prefix_length;
        if *len == 0 || !other.starts_with(&self.string[..*len]) {
            return;
        }
        loop {
            // Is this a strict prefix of `other`? Or have we exhausted the
            // maximal length of the prefix? Or is the current character a
            // multi-byte UTF-8 one? If so, there is no valid, unique
            // prefix.
            let c = self.string.get(*len).copied();
            *len += 1;
            if *len > MAX_PREFIX_LENGTH || !c.is_some_and(|c| c.is_ascii()) {
                *len = 0;
                break;
            }
            if c != other.get(*len - 1).copied() {
                break;
            }
        }
    }

    /// The name with the unique prefix highlighted.
    fn highlighted(&self, colors: &HighlightColors) -> Vec<u8> {
        if !is_valid_prefix(&self.string, self.prefix_length) {
            return self.string.clone();
        }
        let (prefix, rest) = self.string.split_at(self.prefix_length);
        [&colors.color, prefix, &colors.reset, rest].concat()
    }
}

/// filters out prefixes which have special meaning to `list_and_choose()`
fn is_valid_prefix(string: &[u8], prefix_len: usize) -> bool {
    let prefix = &string[..prefix_len];
    let Some(first) = prefix.first() else { return false };
    !prefix.iter().any(|&c| is_separator(c))
        && *first != b'-' // deselection
        && !first.is_ascii_digit() // selection
        && prefix != b"*" // "all" wildcard
        && prefix != b"?" // prompt help
}

fn is_separator(c: u8) -> bool {
    b" \t\r\n,".contains(&c)
}

impl<T> PrefixItemList<T> {
    fn new(items: impl IntoIterator<Item = (Vec<u8>, T)>) -> PrefixItemList<T> {
        let items = items.into_iter().map(|(string, util)| PrefixItem { string, prefix_length: 0, util });
        PrefixItemList { items: items.collect(), sorted: Vec::new(), selected: Vec::new() }
    }

    fn find_unique_prefixes(&mut self) {
        let PrefixItemList { items, sorted, .. } = self;
        if sorted.len() == items.len() {
            return;
        }
        *sorted = (0..items.len()).collect();
        sorted.sort_by(|&a, &b| items[a].string.cmp(&items[b].string));

        for (i, &index) in sorted.iter().enumerate() {
            let neighbours = [i.checked_sub(1), Some(i + 1)]
                .map(|i| i.and_then(|i| sorted.get(i)).map(|&index| items[index].string.clone()));
            let item = &mut items[index];
            let is_ascii = item.string.get(..MIN_PREFIX_LENGTH).is_some_and(<[u8]>::is_ascii);
            item.prefix_length = if is_ascii { MIN_PREFIX_LENGTH } else { 0 };
            neighbours.into_iter().flatten().for_each(|other| item.extend_prefix_length(&other));
        }
    }

    fn find_unique(&self, string: &[u8]) -> Option<usize> {
        if self.items.len() != self.sorted.len() {
            BUG!("prefix_item_list in inconsistent state ({} vs {})", self.items.len(), self.sorted.len());
        }
        let name = |i: usize| self.items[self.sorted[i]].string.as_slice();
        let matches = |i: usize| i < self.sorted.len() && name(i).starts_with(string);
        match self.sorted.binary_search_by(|&i| self.items[i].string.as_slice().cmp(string)) {
            Ok(i) => Some(self.sorted[i]),
            Err(i) if i > 0 && matches(i - 1) || matches(i + 1) => None,
            Err(i) => matches(i).then(|| self.sorted[i]),
        }
    }

    /// The names of the selected items.
    fn selection(&self) -> impl Iterator<Item = &[u8]> {
        self.items.iter().zip(&self.selected).filter(|(_, selected)| **selected).map(|(item, _)| item.string.as_slice())
    }
}

struct ListAndChooseOptions<'a, T> {
    columns: usize,
    header: Option<Vec<u8>>,
    /// Gets the index and whether the item is selected.
    print_item: &'a dyn Fn(usize, bool, &PrefixItem<T>),
    /// Returns the index of the one selected item instead of the number.
    singleton: bool,
    print_help: fn(&AddIState),
}

impl<T> PrefixItemList<T> {
    fn list(&self, s: &AddIState, selected: &[bool], opts: &ListAndChooseOptions<'_, T>) {
        if self.items.is_empty() {
            return;
        }

        if let Some(header) = &opts.header {
            color_fprintf_ln(&mut stdout(), &s.cfg.header_color, format_args!("{}", b(header)));
        }

        let mut last_lf = false;
        for (i, item) in self.items.iter().enumerate() {
            (opts.print_item)(i, selected.get(i).copied().unwrap_or(false), item);
            last_lf = opts.columns == 0 || (i + 1) % opts.columns == 0;
            printf!("{}", if last_lf { '\n' } else { '\t' });
        }

        if !last_lf {
            printf!("\n");
        }
    }

    /// Returns the selected index in singleton mode, the number of selected items
    /// otherwise. Without `immediate`, more can be selected until the user enters
    /// nothing.
    fn list_and_choose(
        &mut self,
        s: &AddIState,
        opts: &ListAndChooseOptions<'_, T>,
        prompt: &str,
        immediate: bool,
    ) -> Choice {
        let singleton = opts.singleton;
        let nr = self.items.len();
        let mut res = if singleton { Choice::Error } else { Choice::Some(0) };
        if singleton && !immediate {
            BUG!("singleton requires immediate");
        }
        if !singleton {
            self.selected = vec![false; nr];
        }

        self.find_unique_prefixes();

        let mut input = Vec::new();
        loop {
            self.list(s, &self.selected, opts);

            color_fprintf(&mut stdout(), &s.cfg.prompt_color, format_args!("{prompt}"));
            printf!("{}", if singleton { "> " } else { ">> " });
            flush_stdout();

            if !git_read_line_interactively(&mut input) {
                printf!("\n");
                if immediate {
                    res = Choice::Quit;
                }
                break;
            }

            if input.is_empty() {
                break;
            }
            input.truncate(input.iter().position(|&c| c == 0).unwrap_or(input.len()));

            if input == b"?" {
                (opts.print_help)(s);
                continue;
            }

            for word in input.split(|&c| is_separator(c)).filter(|word| !word.is_empty()) {
                // Input that begins with '-'; de-select
                let (choose, word) = match word.strip_prefix(b"-") {
                    Some(word) => (false, word),
                    None => (true, word),
                };
                let range = self.parse_range(word).or_else(|| self.find_unique(word).map(|i| (i, Some(i + 1))));
                let Some((from, to)) = range.filter(|&(from, to)| from < nr && !(singleton && to != Some(from + 1)))
                else {
                    color_eprintf_ln(&s.cfg.error_color, fmt!(_("Huh ({})?"), b(word)));
                    break;
                };
                if singleton {
                    res = Choice::Some(from);
                    break;
                }

                let to = to.unwrap_or(nr).clamp(from, nr);
                self.selected[from..to].fill(choose);
                res = Choice::Some(self.selected.iter().filter(|&&selected| selected).count());
            }

            // The first word is meant: upstream has cut the input after it.
            let first_word = input.split(|&c| is_separator(c)).next();
            if immediate && !matches!(res, Choice::Error) || first_word == Some(b"*") {
                break;
            }
        }
        res
    }

    /// `from` is inclusive and 0-based, `to` is exclusive; see below for `None`.
    fn parse_range(&self, word: &[u8]) -> Option<(usize, Option<usize>)> {
        if word == b"*" {
            return Some((0, Some(self.items.len())));
        }
        if !word.first()?.is_ascii_digit() {
            return None;
        }
        // A range can be specified like 5-7 or 5-.
        //
        // Note: `from` is 0-based while the user input
        // is 1-based, hence we have to decrement by
        // one. We do not have to decrement `to` even
        // if it is 0-based because it is an exclusive
        // boundary.
        let number = |word: &[u8]| {
            let (value, len) = strtoumax(word);
            (usize::try_from(value).unwrap_or(usize::MAX), len)
        };
        let (from, len) = number(word);
        let from = from.checked_sub(1).filter(|&from| isize::try_from(from).is_ok())?;
        match &word[len..] {
            [] => Some((from, Some(from + 1))),
            [b'-'] => Some((from, Some(self.items.len()))),
            [b'-', rest @ ..] => {
                let (to, len) = if rest[0].is_ascii_digit() { number(rest) } else { (0, 0) };
                // extra characters after the range?
                (len == rest.len()).then_some((from, Some(to)))
            }
            // Upstream takes extra characters after a number for an open range,
            // but not in singleton mode.
            _ => Some((from, None)),
        }
    }
}

#[derive(Clone, Copy)]
enum Choice {
    /// `LIST_AND_CHOOSE_ERROR`
    Error,
    /// `LIST_AND_CHOOSE_QUIT`: the end of the input
    Quit,
    Some(usize),
}

impl Choice {
    /// The number of selected items.
    fn count(self) -> usize {
        if let Choice::Some(count) = self { count } else { 0 }
    }
}

#[derive(Clone, Copy, Default)]
struct AddDel {
    add: u64,
    del: u64,
    seen: bool,
    unmerged: bool,
    binary: bool,
}

#[derive(Clone, Copy, Default)]
struct FileItem {
    index: AddDel,
    worktree: AddDel,
}

type Files = PrefixItemList<FileItem>;

#[derive(Default)]
struct CollectionStatus {
    from_index: bool,
    skip_unseen: bool,
    unmerged_count: usize,
    binary_count: usize,
    files: Vec<(Vec<u8>, FileItem)>,
    file_map: HashMap<Vec<u8>, usize>,
}

impl CollectionStatus {
    /// `collect_changes_cb()`
    fn collect_changes(&mut self, options: &mut DiffOptions) {
        for file in compute_diffstat(options) {
            let i = match self.file_map.get(&file.name) {
                Some(&i) => i,
                None if self.skip_unseen => continue,
                None => {
                    self.files.push((file.name.clone(), FileItem::default()));
                    self.file_map.insert(file.name, self.files.len() - 1);
                    self.files.len() - 1
                }
            };

            let FileItem { index, worktree } = &mut self.files[i].1;
            let (adddel, other_adddel) = if self.from_index { (index, worktree) } else { (worktree, index) };
            adddel.seen = true;
            adddel.add = file.added;
            adddel.del = file.deleted;
            if file.is_binary {
                self.binary_count += usize::from(!other_adddel.binary);
                adddel.binary = true;
            }
            if file.is_unmerged {
                self.unmerged_count += usize::from(!other_adddel.unmerged);
                adddel.unmerged = true;
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    None,
    WorktreeOnly,
    IndexOnly,
}

fn resolve_head(r: &'static Repository) -> Option<ObjectId> {
    get_main_ref_store(r).resolve_ref_unsafe(b"HEAD", RESOLVE_REF_READING).ok().map(|head| head.oid)
}

/// Also returns the numbers of unmerged and of binary files.
fn get_modified_files(r: &'static Repository, filter: Filter, ps: &Pathspec) -> (Files, usize, usize) {
    let head = resolve_head(r).unwrap_or_else(|| *r.hash_algo().empty_tree()).to_string();

    r.index().discard();
    r.read_index_preload(Some(ps), 0);

    let status = Rc::new(RefCell::new(CollectionStatus::default()));
    for first in [true, false] {
        let from_index = (filter == Filter::IndexOnly) == first;
        {
            let mut s = status.borrow_mut();
            s.from_index = from_index;
            s.skip_unseen = filter != Filter::None && !first;
        }

        let opt = SetupRevisionOpt { def: Some(head.clone().into_bytes()), ..SetupRevisionOpt::default() };
        let mut rev = RevInfo::new(r, None);
        setup_revisions(Vec::new(), &mut rev, Some(&opt));

        rev.diffopt.output_format = DIFF_FORMAT_CALLBACK;
        let callback_status = status.clone();
        rev.diffopt.format_callback =
            Some(Rc::new(move |_, options| callback_status.borrow_mut().collect_changes(options)));

        rev.prune_data = ps.clone();

        if from_index {
            run_diff_index(&mut rev, DIFF_INDEX_CACHED);
        } else {
            rev.diffopt.flags.ignore_dirty_submodules = true;
            run_diff_files(&mut rev, 0);
        }
    }

    let CollectionStatus { mut files, unmerged_count, binary_count, .. } = status.take();
    // While the diffs are ordered already, we ran *two* diffs...
    files.sort_by(|a, b| a.0.cmp(&b.0));
    (PrefixItemList::new(files), unmerged_count, binary_count)
}

impl AddDel {
    /// `render_adddel()`
    fn render(&self, no_changes: Translated) -> Vec<u8> {
        if self.binary {
            tr!("binary").0
        } else if self.seen {
            xstrfmt!("+{}/-{}", self.add, self.del)
        } else {
            no_changes.0
        }
    }
}

struct HighlightColors {
    color: Vec<u8>,
    reset: Vec<u8>,
}

type FileOptions<'a> = ListAndChooseOptions<'a, FileItem>;

fn run_status(s: &AddIState, ps: &Pathspec, opts: &FileOptions<'_>) -> i32 {
    let (files, ..) = get_modified_files(s.r, Filter::None, ps);
    files.list(s, &[], opts);
    printf!("\n");
    0
}

/// Locks the index, or returns `None` after an error.
fn lock_index(r: &'static Repository) -> Option<LockFile> {
    let mut lock = LockFile::new();
    (r.hold_locked_index(&mut lock, LOCK_REPORT_ON_ERROR) >= 0).then_some(lock)
}

fn run_update(s: &AddIState, ps: &Pathspec, opts: &FileOptions<'_>) -> i32 {
    let (mut files, ..) = get_modified_files(s.r, Filter::WorktreeOnly, ps);
    let count = if files.items.is_empty() { 0 } else { files.list_and_choose(s, opts, "Update", false).count() };
    if count == 0 {
        printf!("\n");
        return 0;
    }

    let Some(mut index_lock) = lock_index(s.r) else {
        printf!("\n");
        return -1;
    };

    let index = s.r.index();
    let mut res = 0;
    for name in files.selection() {
        if lstat(name).is_none() && is_missing_file_error(errno()) {
            index.remove_file(name);
        } else if !index.add_file_to_index(name, 0) {
            res = error!("could not stage '{}'", b(name));
            break;
        }
    }

    if res == 0 && !index.write_locked(&mut index_lock, COMMIT_LOCK) {
        res = error!("could not write index");
    }

    if res == 0 {
        printf!("{}", trn!(count as u64, "updated {} path\n", "updated {} paths\n", count));
    }

    printf!("\n");
    res
}

fn revert_from_diff(index: &IndexState, options: &DiffOptions) {
    for p in &options.queue {
        let one = &p.one;
        let path = one.path.borrow();
        if one.mode.get() == 0 || one.oid.get().is_null() {
            index.remove_file(&path);
            printf!(_("note: {} is untracked now.\n"), b(&**path));
        } else {
            let Some(ce) = index.make_entry(one.mode.get(), &one.oid.get(), &path, 0, 0) else {
                die!("make_cache_entry failed for path '{}'", b(&**path));
            };
            index.add_entry(ce, ADD_CACHE_OK_TO_ADD | ADD_CACHE_OK_TO_REPLACE);
        }
    }
}

fn revert_selected(r: &'static Repository, head: Option<ObjectId>, files: &Files, count: usize) -> i32 {
    let Some(mut index_lock) = lock_index(r) else { return -1 };

    let oid = match head {
        None => *r.hash_algo().empty_tree(),
        Some(oid) => match parse_tree_indirect(r, &oid) {
            Some(tree) => tree.object.oid,
            None => return error!("Could not parse HEAD^{{tree}}"),
        },
    };

    let paths: Vec<_> = files.selection().map(<[u8]>::to_vec).collect();
    let mut diffopt = DiffOptions::new(r);
    // C starts with zeros here instead of repo_diff_setup(): pairs are broken, which may fetch their blobs
    diffopt.break_opt = 0;
    diffopt.pathspec = parse_pathspec(0, PATHSPEC_PREFER_FULL | PATHSPEC_LITERAL_PATH, None, &paths);

    diffopt.output_format = DIFF_FORMAT_CALLBACK;
    let index = r.index();
    diffopt.format_callback = Some(Rc::new(move |_, options| revert_from_diff(&index, options)));
    diffopt.flags.override_submodule_config = true;

    do_diff_cache(&oid, &mut diffopt);
    diffcore_std(&mut diffopt);
    diff_flush(&mut diffopt);

    let res = if r.index().write_locked(&mut index_lock, COMMIT_LOCK) {
        r.refresh_and_write_index(REFRESH_QUIET, 0, true, None, None, None)
    } else {
        -1
    };

    if res == 0 {
        printf!("{}", trn!(count as u64, "reverted {} path\n", "reverted {} paths\n", count));
    }
    res
}

fn run_revert(s: &AddIState, ps: &Pathspec, opts: &FileOptions<'_>) -> i32 {
    let head = resolve_head(s.r);
    let (mut files, ..) = get_modified_files(s.r, Filter::IndexOnly, ps);
    let mut res = 0;
    if !files.items.is_empty() {
        let count = files.list_and_choose(s, opts, "Revert", false).count();
        if count != 0 {
            res = revert_selected(s.r, head, &files, count);
        }
    }
    printf!("\n");
    res
}

fn get_untracked_files(r: &'static Repository, ps: &Pathspec) -> Files {
    r.read_index();
    let index = r.index();
    let mut dir = DirStruct::default();
    dir.setup_standard_excludes();
    dir.add_pattern_list(EXC_CMDL, Some(b"--exclude option"));
    fill_directory(&mut dir, &index, ps);
    let names = dir.entries.into_iter().filter(|name| index.name_is_other(name));
    PrefixItemList::new(names.map(|name| (name, FileItem::default())))
}

fn add_selected(r: &'static Repository, files: &Files, count: usize) -> i32 {
    let Some(mut index_lock) = lock_index(r) else { return -1 };
    let index = r.index();
    if let Some(name) = files.selection().find(|name| !index.add_file_to_index(name, 0)) {
        return error!("could not stage '{}'", b(name));
    }
    if !index.write_locked(&mut index_lock, COMMIT_LOCK) {
        return error!("could not write index");
    }
    printf!("{}", trn!(count as u64, "added {} path\n", "added {} paths\n", count));
    0
}

fn run_add_untracked(s: &AddIState, ps: &Pathspec, opts: &FileOptions<'_>, only_names: &Cell<bool>) -> i32 {
    let mut files = get_untracked_files(s.r, ps);
    let mut res = 0;
    if files.items.is_empty() {
        printf!(_("No untracked files.\n"));
    } else {
        only_names.set(true);
        let count = files.list_and_choose(s, opts, "Add untracked", false).count();
        only_names.set(false);
        if count != 0 {
            res = add_selected(s.r, &files, count);
        }
    }
    printf!("\n");
    res
}

fn run_patch(s: &AddIState, ps: &Pathspec, opts: &FileOptions<'_>) -> i32 {
    let (mut files, _, binary_count) = get_modified_files(s.r, Filter::WorktreeOnly, ps);
    files.items.retain(|item| {
        let FileItem { index, worktree } = &item.util;
        if index.binary || worktree.binary {
            return false;
        }
        let unmerged = index.unmerged || worktree.unmerged;
        if unmerged {
            let name = b(&item.string);
            color_eprintf_ln(&s.cfg.error_color, fmt!(_("ignoring unmerged: {name}")));
        }
        !unmerged
    });

    if files.items.is_empty() {
        if binary_count != 0 {
            eprintf!(_("Only binary files changed.\n"));
        } else {
            eprintf!(_("No changes.\n"));
        }
        return 0;
    }

    if files.list_and_choose(s, opts, "Patch update", false).count() == 0 {
        return 0;
    }
    let opts = InteractiveOptions {
        context: s.cfg.context,
        interhunkcontext: s.cfg.interhunkcontext,
        auto_advance: s.cfg.auto_advance,
    };
    let args: Vec<_> = files.selection().map(<[u8]>::to_vec).collect();
    let ps_selected = parse_pathspec(PATHSPEC_ALL_MAGIC & !PATHSPEC_LITERAL, PATHSPEC_LITERAL_PATH, Some(b""), &args);
    run_add_p(s.r, AddPMode::Add, &opts, None, &ps_selected, 0)
}

fn run_diff(s: &AddIState, ps: &Pathspec, opts: &FileOptions<'_>) -> i32 {
    let head = resolve_head(s.r);
    let (mut files, ..) = get_modified_files(s.r, Filter::IndexOnly, ps);
    let mut res = 0;
    if !files.items.is_empty() && files.list_and_choose(s, opts, "Review diff", true).count() != 0 {
        let mut cmd = ChildProcess::new();
        cmd.args(["git", "diff", "-p", "--cached"]);
        if s.cfg.context != -1 {
            cmd.arg(format!("--unified={}", s.cfg.context));
        }
        if s.cfg.interhunkcontext != -1 {
            cmd.arg(format!("--inter-hunk-context={}", s.cfg.interhunkcontext));
        }
        cmd.arg(head.unwrap_or_else(|| *s.r.hash_algo().empty_tree()).to_string());
        cmd.arg("--");
        cmd.args(files.selection());
        res = run_command(&mut cmd);
    }
    printf!("\n");
    res
}

/// Prints lines in the color for help.
fn print_help(s: &AddIState, lines: &[(&str, Translated)]) {
    for (item, help) in lines {
        color_fprintf_ln(&mut stdout(), &s.cfg.help_color, format_args!("{item}{help}"));
    }
}

fn run_help(s: &AddIState) -> i32 {
    print_help(
        s,
        &[
            ("status        - ", tr!("show paths with changes")),
            ("update        - ", tr!("add working tree state to the staged set of changes")),
            ("revert        - ", tr!("revert staged set of changes back to the HEAD version")),
            ("patch         - ", tr!("pick hunks and update selectively")),
            ("diff          - ", tr!("view diff between HEAD and index")),
            ("add untracked - ", tr!("add contents of untracked files to the staged set of changes")),
        ],
    );
    0
}

fn choose_prompt_help(s: &AddIState) {
    print_help(
        s,
        &[
            ("", tr!("Prompt help:")),
            ("1          - ", tr!("select a single item")),
            ("3-5        - ", tr!("select a range of items")),
            ("2-3,6-9    - ", tr!("select multiple ranges")),
            ("foo        - ", tr!("select item based on unique prefix")),
            ("-...       - ", tr!("unselect specified items")),
            ("*          - ", tr!("choose all items")),
            ("           - ", tr!("(empty) finish selecting")),
        ],
    );
}

fn command_prompt_help(s: &AddIState) {
    print_help(
        s,
        &[
            ("", tr!("Prompt help:")),
            ("1          - ", tr!("select a numbered item")),
            ("foo        - ", tr!("select item based on unique prefix")),
            ("           - ", tr!("(empty) select nothing")),
        ],
    );
}

#[derive(Clone, Copy)]
enum Command {
    Status,
    Update,
    Revert,
    AddUntracked,
    Patch,
    Diff,
    Quit,
    Help,
}

/// `color_fprintf_ln(stderr, ...)`
fn color_eprintf_ln(color: &[u8], args: fmt::Arguments<'_>) {
    eprintf!("{}{}{}\n", b(color), args, b(if color.is_empty() { &b""[..] } else { GIT_COLOR_RESET }));
}

/// Lets the user choose what to do with the changes of the paths.
pub fn run_add_i(r: &'static Repository, ps: &Pathspec, interactive_opts: &InteractiveOptions) -> i32 {
    let s = AddIState { r, cfg: InteractiveConfig::new(r, interactive_opts) };
    let command_list = [
        ("status", Command::Status),
        ("update", Command::Update),
        ("revert", Command::Revert),
        ("add untracked", Command::AddUntracked),
        ("patch", Command::Patch),
        ("diff", Command::Diff),
        ("quit", Command::Quit),
        ("help", Command::Help),
    ];
    let mut commands = PrefixItemList::new(command_list.map(|(name, command)| (name.into(), command)));

    // When color was asked for, use the prompt color for
    // highlighting, otherwise use square brackets.
    let colors = if want_color(s.cfg.use_color_interactive) {
        HighlightColors { color: s.cfg.prompt_color.clone(), reset: s.cfg.reset_color_interactive.to_vec() }
    } else {
        HighlightColors { color: b"[".to_vec(), reset: b"]".to_vec() }
    };
    let main_loop_opts = ListAndChooseOptions {
        columns: 4,
        header: Some(b"*** Commands ***".to_vec()),
        print_item: &|i, _, item: &PrefixItem<Command>| printf!(" {:2}: {}", i + 1, b(&item.highlighted(&colors))),
        singleton: true,
        print_help: command_prompt_help,
    };

    let only_names = Cell::new(false);
    let print_file_item = |i, selected, item: &PrefixItem<FileItem>| {
        let name = item.highlighted(&colors);
        printf!("{}{:2}: ", if selected { '*' } else { ' ' }, i + 1);
        if !only_names.get() {
            let FileItem { index, worktree } = &item.util;
            let (index, worktree) = (index.render(tr!("unchanged")), worktree.render(tr!("nothing")));
            printf!("{:>12} {:>12} ", b(&index), b(&worktree));
        }
        printf!("{}", b(&name));
    };
    let opts = ListAndChooseOptions {
        columns: 0,
        header: Some(xstrfmt!("     {:>12} {:>12} {}", tr!("staged"), tr!("unstaged"), tr!("path"))),
        print_item: &print_file_item,
        singleton: false,
        print_help: choose_prompt_help,
    };

    r.index().discard();
    r.read_index();
    if r.refresh_and_write_index(REFRESH_QUIET, 0, true, None, None, None) < 0 {
        warning!("could not refresh index");
    }

    run_status(&s, ps, &opts);

    loop {
        let command = match commands.list_and_choose(&s, &main_loop_opts, "What now", true) {
            Choice::Quit => Command::Quit,
            Choice::Some(i) => commands.items[i].util,
            Choice::Error => continue,
        };
        match command {
            Command::Status => run_status(&s, ps, &opts),
            Command::Update => run_update(&s, ps, &opts),
            Command::Revert => run_revert(&s, ps, &opts),
            Command::AddUntracked => run_add_untracked(&s, ps, &opts, &only_names),
            Command::Patch => run_patch(&s, ps, &opts),
            Command::Diff => run_diff(&s, ps, &opts),
            Command::Help => run_help(&s),
            Command::Quit => {
                printf!(_("Bye.\n"));
                return 0;
            }
        };
    }
}
