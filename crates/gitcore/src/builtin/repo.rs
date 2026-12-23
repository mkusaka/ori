//! `git repo`. Ported from builtin/repo.c.

use crate::commit::{list_count, lookup_commit};
use crate::gettext::Translated;
use crate::hash::{HashAlgo, ObjectId};
use crate::object::ObjectType;
use crate::odb::{
    OBJECT_INFO_QUICK, OBJECT_INFO_SKIP_FETCH_OBJECT, ObjectInfo, WANT_CONTENT, WANT_DISK_SIZE, WANT_SIZE,
};
use crate::pager::isatty;
use crate::parse_options::*;
use crate::path::PathFormat::{self, Canonical, Relative};
use crate::path::format_path;
use crate::path_walk::{PathWalkInfo, walk_objects_by_path};
use crate::progress::start_delayed_progress;
use crate::quote::quote_c_style;
use crate::ref_filter::{
    FILTER_REFS_BRANCHES, FILTER_REFS_OTHERS, FILTER_REFS_REMOTES, FILTER_REFS_TAGS, ref_kind_from_refname,
};
use crate::refs::get_main_ref_store;
use crate::repository::{Repository, the_repository};
use crate::revision::RevInfo;
use crate::shallow::is_repository_shallow;
use crate::stdio::stdout;
use crate::strbuf::{HUMANISE_COMPACT, humanise_bytes, humanise_count};
use crate::submodule::get_superproject_working_tree;
use crate::tree_walk::TreeDesc;
use crate::usage::b;
use crate::utf8::{Align, utf8_align, utf8_strwidth};
use std::cell::Cell;

const INFO_USAGE: [&str; 2] = [
    "git repo info [--format=(lines|nul) | -z] [--all | <key>...]",
    "git repo info --keys [--format=(lines|nul) | -z]",
];
const STRUCTURE_USAGE: &str = "git repo structure [--format=(table|lines|nul) | -z]";

#[derive(Clone, Copy, PartialEq, Eq)]
enum OutputFormat {
    Table,
    NewlineTerminated,
    NulTerminated,
}

type GetValueFn = fn(&'static Repository) -> Vec<u8>;

fn bool_value(value: bool) -> Vec<u8> {
    if value { b"true".to_vec() } else { b"false".to_vec() }
}

fn get_object_storage_format(repo: &'static Repository) -> Vec<u8> {
    let mut value = repo.object_storage_format.get().name().as_bytes().to_vec();
    if let Some(payload) = repo.object_storage_payload.get() {
        value.extend([b"://", payload].concat());
    }
    value
}

fn superproject_path(repo: &'static Repository, format: PathFormat) -> Vec<u8> {
    get_superproject_working_tree(repo).map_or_else(Vec::new, |path| format_path(&path, repo.prefix.get(), format))
}

fn work_tree_path(repo: &'static Repository, format: PathFormat) -> Vec<u8> {
    repo.work_tree().map_or_else(Vec::new, |path| format_path(path, repo.prefix.get(), format))
}

/// The keys must be in lexicographical order.
const FIELDS: &[(&str, GetValueFn)] = &[
    ("layout.bare", |_| bool_value(the_repository().is_bare())),
    ("layout.shallow", |repo| bool_value(is_repository_shallow(repo))),
    ("object.format", |repo| repo.hash_algo().name().into()),
    ("objects.storageFormat", get_object_storage_format),
    ("path.commondir.absolute", |repo| format_path(repo.common_dir(), repo.prefix.get(), Canonical)),
    ("path.commondir.relative", |repo| format_path(repo.common_dir(), repo.prefix.get(), Relative)),
    ("path.gitdir.absolute", |repo| format_path(repo.git_dir(), repo.prefix.get(), Canonical)),
    ("path.gitdir.relative", |repo| format_path(repo.git_dir(), repo.prefix.get(), Relative)),
    ("path.index.absolute", |repo| format_path(repo.index_file(), repo.prefix.get(), Canonical)),
    ("path.index.relative", |repo| format_path(repo.index_file(), repo.prefix.get(), Relative)),
    // Empty when the current working directory is the worktree root.
    ("path.prefix", |repo| repo.prefix.get().unwrap_or_default().to_vec()),
    ("path.superprojectworkingtree.absolute", |repo| superproject_path(repo, Canonical)),
    ("path.superprojectworkingtree.relative", |repo| superproject_path(repo, Relative)),
    ("path.workingtree.absolute", |repo| work_tree_path(repo, Canonical)),
    ("path.workingtree.relative", |repo| work_tree_path(repo, Relative)),
    ("references.storageFormat", |repo| repo.ref_storage_format.get().name().into()),
];

fn print_field(format: OutputFormat, key: &str, value: &[u8]) {
    let mut line = key.as_bytes().to_vec();
    if format == OutputFormat::NewlineTerminated {
        line.push(b'=');
        quote_c_style(value, &mut line, 0);
        line.push(b'\n');
    } else {
        line.extend([b"\n", value, b"\0"].concat());
    }
    stdout().write(&line);
}

fn print_keys(format: OutputFormat) -> i32 {
    let sep = match format {
        OutputFormat::NewlineTerminated => '\n',
        OutputFormat::NulTerminated => '\0',
        OutputFormat::Table => die!("--keys can only be used with --format=lines or --format=nul"),
    };
    for (key, _) in FIELDS {
        printf!("{}{}", key, sep);
    }
    0
}

fn format_options(format: &Cell<OutputFormat>) -> [Opt<'_>; 2] {
    [
        opt_callback(0, "format", "format", "output format", |_, arg, _| {
            format.set(match arg.unwrap_or_default() {
                b"nul" => OutputFormat::NulTerminated,
                b"lines" => OutputFormat::NewlineTerminated,
                b"table" => OutputFormat::Table,
                arg => die!("invalid format '{}'", b(arg)),
            });
            0
        })
        .flags(PARSE_OPT_NONEG),
        opt_callback(b'z', "", "", "synonym for --format=nul", |_, _, _| {
            format.set(OutputFormat::NulTerminated);
            0
        })
        .flags(PARSE_OPT_NONEG | PARSE_OPT_NOARG),
    ]
}

fn cmd_repo_info(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: &'static Repository) -> i32 {
    let format = Cell::new(OutputFormat::NewlineTerminated);
    let all_keys = Cell::new(false);
    let show_keys = Cell::new(false);
    let [format_option, z] = format_options(&format);
    let options = [
        format_option,
        z,
        opt_bool(0, "all", &all_keys, "print all keys/values"),
        opt_bool(0, "keys", &show_keys, "show keys"),
    ];
    parse_options(&mut args, prefix, &options, &INFO_USAGE, 0);

    if show_keys.get() {
        if all_keys.get() || !args.is_empty() {
            die!("--keys cannot be used with a <key> or --all");
        }
        return print_keys(format.get());
    }
    if format.get() == OutputFormat::Table {
        die!("unsupported output format");
    }
    if all_keys.get() {
        if !args.is_empty() {
            die!("--all and <key> cannot be used together");
        }
        for (key, get_value) in FIELDS {
            print_field(format.get(), key, &get_value(repo));
        }
        return 0;
    }

    let mut ret = 0;
    for key in &args {
        match FIELDS.binary_search_by(|(name, _)| name.as_bytes().cmp(key)) {
            Ok(i) => print_field(format.get(), FIELDS[i].0, &FIELDS[i].1(repo)),
            Err(_) => ret = error!("key '{}' not found", b(key)),
        }
    }
    ret
}

#[derive(Clone, Copy)]
struct ObjectData {
    oid: ObjectId,
    value: usize,
}

struct LargestObjects {
    tag_size: ObjectData,
    commit_size: ObjectData,
    tree_size: ObjectData,
    blob_size: ObjectData,

    parent_count: ObjectData,
    tree_entries: ObjectData,
}

#[derive(Default)]
struct RefStats {
    branches: usize,
    remotes: usize,
    tags: usize,
    others: usize,
}

impl RefStats {
    fn total(&self) -> usize {
        self.branches + self.remotes + self.tags + self.others
    }
}

#[derive(Default)]
struct ObjectValues {
    tags: usize,
    commits: usize,
    trees: usize,
    blobs: usize,
}

impl ObjectValues {
    fn total(&self) -> usize {
        self.tags.wrapping_add(self.commits).wrapping_add(self.trees).wrapping_add(self.blobs)
    }
}

struct ObjectStats {
    type_counts: ObjectValues,
    inflated_sizes: ObjectValues,
    disk_sizes: ObjectValues,
    largest: LargestObjects,
}

impl ObjectStats {
    fn new(algo: HashAlgo) -> ObjectStats {
        let none = ObjectData { oid: algo.null_oid(), value: 0 };
        ObjectStats {
            type_counts: ObjectValues::default(),
            inflated_sizes: ObjectValues::default(),
            disk_sizes: ObjectValues::default(),
            largest: LargestObjects {
                tag_size: none,
                commit_size: none,
                tree_size: none,
                blob_size: none,
                parent_count: none,
                tree_entries: none,
            },
        }
    }
}

struct Row {
    name: Vec<u8>,
    value: Vec<u8>,
    unit: Vec<u8>,
    /// The number of the annotation, if there is one.
    index: Option<usize>,
}

#[derive(Default)]
struct StatsTable {
    rows: Vec<Row>,
    annotations: Vec<String>,
}

impl StatsTable {
    fn add(&mut self, item: &str, name: Translated) {
        self.add_entry(item, name, (Translated(Vec::new()), Translated(Vec::new())), None);
    }

    fn count(&mut self, item: &str, name: Translated, value: usize) {
        self.add_entry(item, name, humanise_count(value), None);
    }

    fn size(&mut self, item: &str, name: Translated, value: usize) {
        self.add_entry(item, name, humanise_bytes(value as i64, HUMANISE_COMPACT), None);
    }

    fn object_count(&mut self, item: &str, name: Translated, data: &ObjectData) {
        self.add_entry(item, name, humanise_count(data.value), Some(&data.oid));
    }

    fn object_size(&mut self, item: &str, name: Translated, data: &ObjectData) {
        self.add_entry(item, name, humanise_bytes(data.value as i64, HUMANISE_COMPACT), Some(&data.oid));
    }

    fn add_entry(
        &mut self,
        item: &str,
        name: Translated,
        (value, unit): (Translated, Translated),
        oid: Option<&ObjectId>,
    ) {
        // A null name should not have a table annotation.
        let index = oid.filter(|oid| !oid.is_null()).map(|oid| {
            let index = self.annotations.len() + 1;
            self.annotations.push(format!("[{index}] {oid}"));
            index
        });
        self.rows.push(Row { name: [item.as_bytes(), &name.0].concat(), value: value.0, unit: unit.0, index });
    }

    fn setup_structure(&mut self, refs: &RefStats, objects: &ObjectStats) {
        self.add("* ", tr!("References"));
        self.count("  * ", tr!("Count"), refs.total());
        self.count("    * ", tr!("Branches"), refs.branches);
        self.count("    * ", tr!("Tags"), refs.tags);
        self.count("    * ", tr!("Remotes"), refs.remotes);
        self.count("    * ", tr!("Others"), refs.others);

        let values = &objects.type_counts;
        self.add("", Translated(Vec::new()));
        self.add("* ", tr!("Reachable objects"));
        self.count("  * ", tr!("Count"), values.total());
        self.count("    * ", tr!("Commits"), values.commits);
        self.count("    * ", tr!("Trees"), values.trees);
        self.count("    * ", tr!("Blobs"), values.blobs);
        self.count("    * ", tr!("Tags"), values.tags);

        for (title, values) in
            [(tr!("Inflated size"), &objects.inflated_sizes), (tr!("Disk size"), &objects.disk_sizes)]
        {
            self.size("  * ", title, values.total());
            self.size("    * ", tr!("Commits"), values.commits);
            self.size("    * ", tr!("Trees"), values.trees);
            self.size("    * ", tr!("Blobs"), values.blobs);
            self.size("    * ", tr!("Tags"), values.tags);
        }

        let largest = &objects.largest;
        self.add("", Translated(Vec::new()));
        self.add("* ", tr!("Largest objects"));
        self.add("  * ", tr!("Commits"));
        self.object_size("    * ", tr!("Maximum size"), &largest.commit_size);
        self.object_count("    * ", tr!("Maximum parents"), &largest.parent_count);
        self.add("  * ", tr!("Trees"));
        self.object_size("    * ", tr!("Maximum size"), &largest.tree_size);
        self.object_count("    * ", tr!("Maximum entries"), &largest.tree_entries);
        self.add("  * ", tr!("Blobs"));
        self.object_size("    * ", tr!("Maximum size"), &largest.blob_size);
        self.add("  * ", tr!("Tags"));
        self.object_size("    * ", tr!("Maximum size"), &largest.tag_size);
    }

    fn print_structure(&self) {
        const INDEX_WIDTH: usize = 4;
        let (name_title, value_title) = (tr!("Repository structure").0, tr!("Value").0);
        let width = |s: &[u8]| utf8_strwidth(s) as usize;
        let max = |of: &dyn Fn(&Row) -> usize| self.rows.iter().map(of).max().unwrap_or(0);
        let name_width = max(&|row| width(&row.name)).max(width(&name_title));
        let unit_width = max(&|row| width(&row.unit));
        let mut value_width = max(&|row| width(&row.value));
        if width(&value_title) > value_width + unit_width + 1 {
            value_width = width(&value_title) - unit_width;
        }

        let align = |buf: &mut Vec<u8>, position, width: usize, s: &[u8]| {
            utf8_align(buf, position, width as u32, s);
        };
        let mut buf = b"| ".to_vec();
        align(&mut buf, Align::Left, name_width + INDEX_WIDTH, &name_title);
        buf.extend(b" | ");
        align(&mut buf, Align::Left, value_width + unit_width + 1, &value_title);
        addf!(&mut buf, " |\n| {:-<1$} | ", "", name_width + INDEX_WIDTH);
        addf!(&mut buf, "{:-<1$} |\n", "", value_width + unit_width + 1);

        for row in &self.rows {
            buf.extend(b"| ");
            align(&mut buf, Align::Left, name_width, &row.name);
            match row.index {
                Some(index) => addf!(&mut buf, " [{}]", index),
                None => buf.extend([b' '; INDEX_WIDTH]),
            }
            buf.extend(b" | ");
            align(&mut buf, Align::Right, value_width, &row.value);
            buf.push(b' ');
            align(&mut buf, Align::Left, unit_width, &row.unit);
            buf.extend(b" |\n");
        }
        if !self.annotations.is_empty() {
            buf.push(b'\n');
            for annotation in &self.annotations {
                addf!(&mut buf, "{}\n", annotation);
            }
        }
        stdout().write(&buf);
    }
}

fn structure_keyvalue_print(refs: &RefStats, objects: &ObjectStats, key_delim: char, value_delim: char) {
    let print = |key: &str, value: usize| printf!("{}{}{}{}", key, key_delim, value, value_delim);
    print("references.branches.count", refs.branches);
    print("references.tags.count", refs.tags);
    print("references.remotes.count", refs.remotes);
    print("references.others.count", refs.others);

    for (name, values) in [
        ("count", &objects.type_counts),
        ("inflated_size", &objects.inflated_sizes),
        ("disk_size", &objects.disk_sizes),
    ] {
        print(&format!("objects.commits.{name}"), values.commits);
        print(&format!("objects.trees.{name}"), values.trees);
        print(&format!("objects.blobs.{name}"), values.blobs);
        print(&format!("objects.tags.{name}"), values.tags);
    }

    let largest = &objects.largest;
    for (key, data) in [
        ("objects.commits.max_size", &largest.commit_size),
        ("objects.trees.max_size", &largest.tree_size),
        ("objects.blobs.max_size", &largest.blob_size),
        ("objects.tags.max_size", &largest.tag_size),
        ("objects.commits.max_parents", &largest.parent_count),
        ("objects.trees.max_entries", &largest.tree_entries),
    ] {
        print(key, data.value);
        printf!("{}_oid{}{}{}", key, key_delim, data.oid, value_delim);
    }
    stdout().flush();
}

fn structure_count_references(revs: &mut RevInfo, repo: &'static Repository, show_progress: bool) -> RefStats {
    let mut stats = RefStats::default();
    let mut progress = show_progress.then(|| start_delayed_progress(repo, tr!("Counting references"), 0));
    get_main_ref_store(repo).for_each_ref(&mut |ref_| {
        match ref_kind_from_refname(ref_.name) {
            FILTER_REFS_BRANCHES => stats.branches += 1,
            FILTER_REFS_REMOTES => stats.remotes += 1,
            FILTER_REFS_TAGS => stats.tags += 1,
            FILTER_REFS_OTHERS => stats.others += 1,
            _ => BUG!("unexpected reference type"),
        }

        // While iterating through references for counting, also add their
        // names in preparation for the path walk.
        revs.add_pending_oid(b"", &ref_.oid, 0);

        if let Some(progress) = &mut progress {
            progress.display(stats.total() as u64);
        }
        0
    });
    if let Some(progress) = progress {
        progress.stop();
    }
    stats
}

fn check_largest(data: &mut ObjectData, oid: &ObjectId, value: usize) {
    if value > data.value || data.oid.is_null() {
        *data = ObjectData { oid: *oid, value };
    }
}

fn count_object(repo: &'static Repository, stats: &mut ObjectStats, oid: &ObjectId, type_: ObjectType) {
    let want = WANT_SIZE | WANT_DISK_SIZE | if type_ == ObjectType::Tree { WANT_CONTENT } else { 0 };
    let mut oi = ObjectInfo::new(want);
    if repo.objects().read_object_info(oid, Some(&mut oi), OBJECT_INFO_SKIP_FETCH_OBJECT | OBJECT_INFO_QUICK).is_err() {
        return;
    }

    let largest = &mut stats.largest;
    let (size, of): (_, fn(&mut ObjectValues) -> &mut usize) = match type_ {
        ObjectType::Tag => (&mut largest.tag_size, |v| &mut v.tags),
        ObjectType::Commit => {
            // Commits should already have been parsed by the revision walk, so
            // in theory we do not need to read their contents again.
            let Some(commit) = lookup_commit(repo, oid).filter(|commit| commit.parse(repo) == 0) else { return };
            check_largest(&mut largest.parent_count, oid, list_count(commit.parents()));
            (&mut largest.commit_size, |v| &mut v.commits)
        }
        ObjectType::Tree => {
            let mut desc = TreeDesc::new(repo.hash_algo(), oi.content.as_deref().unwrap_or_default());
            let entries = std::iter::from_fn(|| desc.next_entry().map(drop)).count();
            check_largest(&mut largest.tree_entries, oid, entries);
            (&mut largest.tree_size, |v| &mut v.trees)
        }
        ObjectType::Blob => (&mut largest.blob_size, |v| &mut v.blobs),
        _ => BUG!("invalid object type"),
    };
    check_largest(size, oid, oi.size);
    *of(&mut stats.type_counts) += 1;
    *of(&mut stats.inflated_sizes) += oi.size;
    let disk = of(&mut stats.disk_sizes);
    *disk = disk.wrapping_add(oi.disk_size as usize);
}

fn structure_count_objects(revs: &mut RevInfo, repo: &'static Repository, show_progress: bool) -> ObjectStats {
    let mut stats = ObjectStats::new(repo.hash_algo());
    let mut progress = show_progress.then(|| start_delayed_progress(repo, tr!("Counting objects"), 0));
    walk_objects_by_path(&mut PathWalkInfo::new(revs, |_, oids, type_| {
        for oid in oids {
            count_object(repo, &mut stats, oid, type_);
        }
        if let Some(progress) = &mut progress {
            progress.display(stats.type_counts.total() as u64);
        }
        0
    }));
    if let Some(progress) = progress {
        progress.stop();
    }
    stats
}

fn cmd_repo_structure(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: &'static Repository) -> i32 {
    let format = Cell::new(OutputFormat::Table);
    let show_progress = Cell::new(None);
    let [format_option, z] = format_options(&format);
    let options = [format_option, z, opt_bool(0, "progress", &show_progress, "show progress")];
    parse_options(&mut args, prefix, &options, &[STRUCTURE_USAGE], 0);
    if !args.is_empty() {
        usagef!("too many arguments");
    }

    let mut revs = RevInfo::new(repo, prefix);
    let show_progress = show_progress.get().unwrap_or_else(|| isatty(2));
    let refs = structure_count_references(&mut revs, repo, show_progress);
    let objects = structure_count_objects(&mut revs, repo, show_progress);

    match format.get() {
        OutputFormat::Table => {
            let mut table = StatsTable::default();
            table.setup_structure(&refs, &objects);
            table.print_structure();
        }
        OutputFormat::NewlineTerminated => structure_keyvalue_print(&refs, &objects, '=', '\n'),
        OutputFormat::NulTerminated => structure_keyvalue_print(&refs, &objects, '\n', '\0'),
    }
    0
}

pub fn cmd_repo(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    type Subcommand = fn(Vec<Vec<u8>>, Option<&'static [u8]>, &'static Repository) -> i32;
    let subcommand = Cell::new(None);
    let options = [
        opt_subcommand("info", &subcommand, cmd_repo_info as Subcommand),
        opt_subcommand("structure", &subcommand, cmd_repo_structure),
    ];
    parse_options(&mut args, prefix, &options, &[INFO_USAGE[0], INFO_USAGE[1], STRUCTURE_USAGE], 0);
    let subcommand = subcommand.get().unwrap_or_else(|| BUG!("parse_options() needs a subcommand"));
    subcommand(args, prefix, the_repository())
}
