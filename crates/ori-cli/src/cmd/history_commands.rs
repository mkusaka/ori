use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use ori_core::config::{Config, is_true};
use ori_core::date::{Date, format_date_with_tz};
use ori_core::object::typed::Commit;
use ori_core::repo::Repository;
use ori_core::{Error, ObjectId, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs, ParsedToken};

pub(super) const REV_LIST_USAGE: &str =
    "usage: git rev-list [<options>] <commit>... [--] [<path>...]";
pub(super) const LOG_USAGE: &str = "usage: git log [<options>] [<revision range>] [[--] <path>...]";

const WALK_OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(None, "all", false, "show all commits"),
    Opt::boolean(
        None,
        "first-parent",
        false,
        "follow only the first parent commit",
    ),
    Opt::boolean(None, "reverse", false, "output commits in reverse order"),
    Opt::boolean(None, "graph", false, "draw a text-based graph of commits"),
    Opt::boolean(
        None,
        "topo-order",
        false,
        "show commits in topological order",
    ),
    Opt::boolean(None, "date-order", false, "show commits in date order"),
    Opt::boolean(
        None,
        "author-date-order",
        false,
        "show commits in author date order",
    ),
    Opt::boolean(None, "parents", false, "show parent commits"),
    Opt::boolean(None, "children", false, "show children commits"),
    Opt::optional(
        None,
        "ancestry-path",
        "commit",
        false,
        "show only commits on the ancestry path",
    ),
    Opt::boolean(None, "full-history", false, "do not prune history"),
    Opt::boolean(
        None,
        "simplify-merges",
        false,
        "simplify the history by removing needless merges",
    ),
    Opt::boolean(None, "show-pulls", false, "show merges that pulled changes"),
    Opt::boolean(
        None,
        "follow",
        true,
        "continue listing history beyond renames",
    ),
    Opt::boolean(
        None,
        "source",
        false,
        "show the ref name used to reach each commit",
    ),
    Opt::boolean(
        None,
        "all-match",
        false,
        "require all grep patterns to match",
    ),
    Opt::boolean(
        None,
        "invert-grep",
        false,
        "show commits whose messages do not match",
    ),
    Opt::boolean(
        None,
        "pickaxe-regex",
        false,
        "treat -S as an extended regular expression",
    ),
    Opt::boolean(
        None,
        "pickaxe-all",
        false,
        "show all changes in commits selected by -S or -G",
    ),
    Opt::boolean(
        None,
        "mailmap",
        true,
        "use mailmap to map author and committer identities",
    ),
    Opt::boolean(
        None,
        "use-mailmap",
        true,
        "use mailmap to map author and committer identities",
    ),
    Opt::boolean(None, "log-size", false, "include the commit message size"),
    Opt::boolean(
        None,
        "i-still-use-this",
        false,
        "acknowledge legacy whatchanged behavior",
    )
    .hidden(),
    Opt::string_list(
        Some('L'),
        "line-range",
        "range:file",
        false,
        "trace line history",
    ),
    Opt::boolean(
        None,
        "full-diff",
        false,
        "show the full diff for line history",
    ),
    Opt::boolean(None, "boundary", false, "show boundary commits"),
    Opt::boolean(None, "count", false, "print a count of commits"),
    Opt::boolean(
        None,
        "use-bitmap-index",
        true,
        "use bitmap index if available",
    ),
    Opt::boolean(None, "test-bitmap", false, "test bitmap index consistency"),
    Opt::boolean(
        None,
        "objects",
        false,
        "show objects touched by the revision",
    ),
    Opt::boolean(None, "no-object-names", false, "do not show object names"),
    Opt::optional(None, "branches", "branch", false, "show branch commits"),
    Opt::optional(None, "tags", "tag", false, "show tag commits"),
    Opt::optional(
        None,
        "remotes",
        "remote",
        false,
        "show remote-tracking commits",
    ),
    Opt::string_list(
        None,
        "exclude",
        "glob",
        false,
        "do not include refs matching the pattern",
    ),
    Opt::string(
        None,
        "glob",
        "glob-pattern",
        false,
        "show commits from refs matching the glob",
    ),
    Opt::string(
        None,
        "min-parents",
        "number",
        false,
        "show only commits with at least this many parents",
    ),
    Opt::string(
        None,
        "max-parents",
        "number",
        false,
        "show only commits with at most this many parents",
    ),
    Opt::boolean(
        None,
        "left-right",
        false,
        "mark commits reachable from only one side",
    ),
    Opt::optional(None, "decorate", "style", true, "print ref names"),
    Opt::string_list(
        None,
        "decorate-refs",
        "pattern",
        false,
        "decorate refs matching pattern",
    ),
    Opt::string_list(
        None,
        "decorate-refs-exclude",
        "pattern",
        false,
        "exclude refs from decorations",
    ),
    Opt::boolean(None, "clear-decorations", false, "clear decoration filters"),
    Opt::boolean(None, "abbrev-commit", false, "show abbreviated commit ids"),
    Opt::boolean(None, "merges", false, "show merge commits"),
    Opt::boolean(None, "no-merges", false, "do not show merge commits"),
    Opt::boolean(None, "oneline", false, "show each commit on one line"),
    Opt::boolean(
        Some('i'),
        "regexp-ignore-case",
        false,
        "match regular expressions case-insensitively",
    ),
    Opt::boolean(
        Some('E'),
        "extended-regexp",
        false,
        "use extended regular expressions",
    ),
    Opt::boolean(
        Some('F'),
        "fixed-strings",
        false,
        "consider the pattern a fixed string",
    ),
    Opt::boolean(None, "basic-regexp", false, "use basic regular expressions"),
    Opt::string_list(
        None,
        "author",
        "pattern",
        false,
        "limit commits to matching author",
    ),
    Opt::string_list(
        None,
        "committer",
        "pattern",
        false,
        "limit commits to matching committer",
    ),
    Opt::string_list(
        None,
        "grep",
        "pattern",
        false,
        "limit commits to matching messages",
    ),
    Opt::string(
        None,
        "since",
        "date",
        false,
        "show commits more recent than date",
    ),
    Opt::string(
        None,
        "after",
        "date",
        false,
        "show commits more recent than date",
    ),
    Opt::string(None, "until", "date", false, "show commits older than date"),
    Opt::string(
        None,
        "before",
        "date",
        false,
        "show commits older than date",
    ),
    Opt::string(
        Some('n'),
        "max-count",
        "number",
        false,
        "limit the number of commits",
    ),
    Opt::string(
        None,
        "skip",
        "number",
        false,
        "skip the specified number of commits",
    ),
    Opt::optional(None, "pretty", "format", false, "pretty-print the contents"),
    Opt::string(None, "format", "format", false, "pretty-print the contents"),
    Opt::number(number_option, "limit the number of commits"),
    Opt::boolean(None, "cherry-mark", false, "mark equivalent commits"),
    Opt::boolean(
        None,
        "cherry-pick",
        false,
        "omit commits equivalent to the other side",
    ),
    Opt::optional(
        None,
        "no-walk",
        "mode",
        false,
        "only show the given commits",
    ),
    Opt::string(
        Some('S'),
        "pickaxe-s",
        "string",
        false,
        "show commits changing the number of occurrences",
    ),
    Opt::string(
        Some('G'),
        "pickaxe-g",
        "regex",
        false,
        "show commits changing matching lines",
    ),
    Opt::boolean(None, "do-walk", false, "override a previous --no-walk"),
    Opt::boolean(None, "no-patch", false, "suppress diff output"),
    Opt::boolean(Some('s'), "no-patch-short", false, "suppress diff output"),
    Opt::optional(None, "stat", "width", false, "show diffstat"),
    Opt::boolean(None, "name-status", false, "show names and status"),
    Opt::boolean(None, "name-only", false, "show only names"),
    Opt::boolean(None, "raw", false, "show raw diff"),
    Opt::boolean(None, "numstat", false, "show numeric diffstat"),
    Opt::boolean(
        None,
        "shortstat",
        false,
        "show only summary line of diffstat",
    ),
    Opt::boolean(None, "summary", false, "show condensed summary"),
    Opt::boolean(Some('p'), "patch", false, "generate patch"),
    Opt::boolean(Some('R'), "reverse-diff", false, "reverse the diff"),
    Opt::optional(
        Some('U'),
        "unified",
        "n",
        false,
        "generate diffs with <n> lines context",
    ),
    Opt::optional(Some('M'), "find-renames", "n", false, "detect renames"),
    Opt::optional(Some('C'), "find-copies", "n", false, "detect copies"),
    Opt::optional(
        Some('B'),
        "break-rewrites",
        "n",
        false,
        "break complete rewrite changes into pairs",
    ),
    Opt::boolean(
        None,
        "find-copies-harder",
        false,
        "use unmodified files as source to find copies",
    ),
    Opt::boolean(None, "no-renames", false, "disable rename detection"),
    Opt::boolean(None, "full-index", false, "show full object names"),
    Opt::string(
        None,
        "diff-filter",
        "types",
        false,
        "select files by diff type",
    ),
    Opt::string(
        None,
        "src-prefix",
        "prefix",
        false,
        "show the given source prefix",
    ),
    Opt::string(
        None,
        "dst-prefix",
        "prefix",
        false,
        "show the given destination prefix",
    ),
    Opt::boolean(
        None,
        "no-prefix",
        false,
        "do not show any source or destination prefix",
    ),
    Opt::boolean(None, "patch-with-stat", false, "synonym for -p --stat"),
    Opt::boolean(None, "patch-with-raw", false, "synonym for -p --raw"),
    Opt::boolean(Some('m'), "separate", false, "show diffs for each parent"),
    Opt::boolean(Some('c'), "combined", false, "show combined diff"),
    Opt::boolean(None, "cc", false, "show dense combined diff"),
    Opt::boolean(None, "dd", false, "show first-parent diff"),
    Opt::optional(
        None,
        "diff-merges",
        "format",
        false,
        "choose merge diff format",
    ),
    Opt::boolean(
        None,
        "combined-all-paths",
        false,
        "show paths for all parents",
    ),
    Opt::optional(None, "word-diff", "mode", false, "show word diff"),
    Opt::string(
        None,
        "word-diff-regex",
        "regex",
        false,
        "use regex to define words",
    ),
    Opt::optional(None, "color-words", "regex", false, "show color word diff"),
    Opt::optional(None, "color", "when", false, "show colored diff"),
    Opt::boolean(None, "no-color", false, "turn off colored diff"),
    Opt::optional(None, "color-moved", "mode", false, "color moved lines"),
    Opt::string(
        None,
        "color-moved-ws",
        "mode",
        false,
        "ignore whitespace in moved lines",
    ),
    Opt::boolean(
        None,
        "function-context",
        false,
        "show whole function context",
    ),
    Opt::boolean(None, "ext-diff", false, "allow external diff helpers"),
    Opt::boolean(None, "no-ext-diff", false, "disallow external diff helpers"),
    Opt::boolean(None, "textconv", false, "allow text conversion filters"),
    Opt::boolean(
        None,
        "no-textconv",
        false,
        "disallow text conversion filters",
    ),
    Opt::optional(
        None,
        "relative",
        "path",
        false,
        "show paths relative to subdirectory",
    ),
    Opt::string(
        None,
        "line-prefix",
        "prefix",
        false,
        "prepend a prefix to every line",
    ),
    Opt::string(
        None,
        "rotate-to",
        "path",
        false,
        "show the change for path first",
    ),
    Opt::string(None, "skip-to", "path", false, "skip output until path"),
    Opt::string(
        Some('O'),
        "order-file",
        "file",
        false,
        "control the order of files",
    ),
    Opt::string(
        None,
        "stat-width",
        "width",
        false,
        "generate diffstat with given width",
    ),
    Opt::string(
        None,
        "stat-name-width",
        "width",
        false,
        "generate diffstat with given name width",
    ),
    Opt::string(None, "stat-count", "count", false, "limit diffstat lines"),
    Opt::string(None, "output", "file", false, "output to a specific file"),
    Opt::optional(
        None,
        "dirstat",
        "params",
        false,
        "show directory statistics",
    ),
    Opt::integer(
        None,
        "stat-graph-width",
        "width",
        false,
        "set diffstat graph width",
    ),
    Opt::optional(
        None,
        "date",
        "format",
        false,
        "show dates in the specified format",
    ),
];

fn number_option(_: &mut ParsedArgs, _: &super::options::ParsedOption) -> Result<()> {
    Ok(())
}

pub(super) const REV_LIST_OPTIONS: &[Opt] = WALK_OPTIONS;
pub(super) const LOG_OPTIONS: &[Opt] = WALK_OPTIONS;

pub(super) const MERGE_BASE_USAGE: &str =
    "usage: git merge-base [-a | --octopus] [-q | --quiet] <commit>...";
pub(super) const MERGE_BASE_OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(None, "all", false, "output all merge bases"),
    Opt::boolean(None, "octopus", false, "find ancestors for a n-way merge"),
    Opt::boolean(
        None,
        "independent",
        false,
        "list commits not reachable from any other",
    ),
    Opt::boolean(
        None,
        "is-ancestor",
        false,
        "determine whether one commit is an ancestor of another",
    ),
    Opt::boolean(
        None,
        "fork-point",
        false,
        "find the branch point using reflogs",
    ),
];

fn usage(message: impl Into<String>) -> Error {
    Error::Usage(format!("error: {}", message.into()))
}

fn resolve_commit(repo: &Repository, expression: &str) -> Result<ObjectId> {
    ori_core::revision::resolve(repo, &format!("{expression}^{{commit}}"))
}

pub fn merge_base(parsed: ParsedArgs) -> Result<()> {
    let all = parsed.is_set("all");
    let octopus = parsed.is_set("octopus");
    let independent = parsed.is_set("independent");
    let is_ancestor = parsed.is_set("is-ancestor");
    let fork_point = parsed.is_set("fork-point");
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{MERGE_BASE_USAGE}\n")));
    }
    let revisions = parsed
        .arguments
        .iter()
        .map(|arg| {
            arg.to_str()
                .map(str::to_owned)
                .ok_or_else(|| usage("non-UTF-8 revision"))
        })
        .collect::<Result<Vec<_>>>()?;
    let repo = Repository::discover()?;
    if fork_point {
        if !(1..=2).contains(&revisions.len()) {
            return Err(usage("--fork-point requires one or two commits"));
        }
        let target = resolve_commit(
            &repo,
            revisions.get(1).map(String::as_str).unwrap_or("HEAD"),
        )?;
        let result = fork_point_for(&repo, &revisions[0], target)?;
        return if let Some(oid) = result {
            println!("{oid}");
            Ok(())
        } else {
            Err(Error::Exit(1, String::new()))
        };
    }
    if is_ancestor {
        if revisions.len() != 2 {
            return Err(usage("--is-ancestor requires two commits"));
        }
        let ancestor = resolve_commit(&repo, &revisions[0])?;
        let descendant = resolve_commit(&repo, &revisions[1])?;
        let reachable = ori_core::revision::reachable_commits(&repo, &[descendant], false)?;
        return if reachable.contains_key(&ancestor) {
            Err(Error::Exit(0, String::new()))
        } else {
            Err(Error::Exit(1, String::new()))
        };
    }
    if revisions.len() < 2 {
        return Err(usage("merge-base requires at least two commits"));
    }
    let tips = revisions
        .iter()
        .map(|name| resolve_commit(&repo, name))
        .collect::<Result<Vec<_>>>()?;
    if independent {
        let mut independent_tips = Vec::new();
        for tip in &tips {
            let is_ancestor = tips.iter().filter(|other| *other != tip).any(|other| {
                ori_core::revision::reachable_commits(&repo, &[*other], false)
                    .is_ok_and(|set| set.contains_key(tip))
            });
            if !is_ancestor {
                independent_tips.push(*tip);
            }
        }
        for oid in independent_tips {
            println!("{oid}");
        }
        return Ok(());
    }
    let bases = if octopus {
        ori_core::revision::merge_bases(&repo, &tips)?
    } else if tips.len() > 2 {
        ori_core::revision::merge_base_virtual(&repo, &tips)?
    } else {
        ori_core::revision::merge_bases(&repo, &tips[..2])?
    };
    if bases.is_empty() {
        return Err(Error::Exit(1, String::new()));
    }
    if all || octopus {
        for oid in bases {
            println!("{oid}");
        }
    } else {
        println!("{}", bases[0]);
    }
    Ok(())
}

fn fork_point_for(
    repo: &Repository,
    reference: &str,
    target: ObjectId,
) -> Result<Option<ObjectId>> {
    let refs = repo.enumerate_refs()?;
    let full_name = if reference.starts_with("refs/") {
        reference.to_owned()
    } else if refs.contains_key(&format!("refs/heads/{reference}")) {
        format!("refs/heads/{reference}")
    } else if refs.contains_key(&format!("refs/remotes/{reference}")) {
        format!("refs/remotes/{reference}")
    } else {
        format!("refs/tags/{reference}")
    };
    let reflog = repo.common_dir.join("logs").join(full_name);
    let contents = match std::fs::read_to_string(reflog) {
        Ok(contents) => contents,
        Err(_) => return Ok(None),
    };
    let ancestors = ori_core::revision::reachable_commits(repo, &[target], false)?;
    for line in contents.lines().rev() {
        let Some(new_oid) = line.split_whitespace().nth(1) else {
            continue;
        };
        let Ok(oid) = ObjectId::from_hex(repo.hash, new_oid) else {
            continue;
        };
        if ancestors.contains_key(&oid) {
            return Ok(Some(oid));
        }
    }
    Ok(None)
}

type CommitMap = BTreeMap<ObjectId, Commit>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum GrepPatternType {
    Basic,
    Extended,
    Fixed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MergeDiffMode {
    Off,
    Separate,
    FirstParent,
    Combined,
    DenseCombined,
}

#[derive(Default)]
struct WalkOptions {
    all: bool,
    first_parent: bool,
    reverse: bool,
    topo_order: bool,
    graph: bool,
    no_walk: Option<bool>,
    parents: bool,
    full_history: bool,
    simplify_merges: bool,
    show_pulls: bool,
    source: bool,
    follow: bool,
    line_ranges: Vec<String>,
    pickaxe: Option<(bool, String)>,
    pickaxe_regex: bool,
    pickaxe_all: bool,
    use_mailmap: Option<bool>,
    all_match: bool,
    invert_grep: bool,
    grep_pattern_type: Option<GrepPatternType>,
    date_format: Option<String>,
    color: Option<String>,
    decorate_style: Option<String>,
    decorate_refs: Vec<String>,
    decorate_excludes: Vec<String>,
    decorate_all_refs: bool,
    children: bool,
    count: bool,
    objects: bool,
    use_bitmap_index: bool,
    no_object_names: bool,
    max_count: Option<usize>,
    skip: usize,
    includes: Vec<String>,
    excludes: Vec<String>,
    pretty: Option<String>,
    abbrev_commit: bool,
    decorate: bool,
    no_decorate: bool,
    left_right: bool,
    author: Vec<String>,
    committer: Vec<String>,
    grep: Vec<String>,
    grep_ignore_case: bool,
    since: Option<i64>,
    until: Option<i64>,
    merges: Option<bool>,
    diff_merges: Option<MergeDiffMode>,
    paths: Vec<String>,
    ref_filters: Vec<String>,
    ref_excludes: Vec<String>,
    min_parents: Option<usize>,
    max_parents: Option<usize>,
    ancestry_path: bool,
    boundary: bool,
    range_anchors: Vec<String>,
    ancestry_anchors: Vec<String>,
}

fn parse_walk_arguments(
    parsed: &ParsedArgs,
    log_mode: bool,
    repo: Option<&Repository>,
) -> Result<WalkOptions> {
    let mut options = WalkOptions::default();
    let mut end = false;
    for token in &parsed.ordered {
        let option_value = |option: &super::options::ParsedOption| {
            option
                .value
                .as_deref()
                .map(|value| value.to_string_lossy().into_owned())
        };
        match token {
            ParsedToken::Option(option) => {
                let value = option_value(option);
                match option.name.as_str() {
                    "graph" => options.graph = !option.negated,
                    "all" => options.all = !option.negated,
                    "full-history" => options.full_history = !option.negated,
                    "simplify-merges" => options.simplify_merges = !option.negated,
                    "show-pulls" => options.show_pulls = !option.negated,
                    "follow" => options.follow = !option.negated,
                    "source" => options.source = !option.negated,
                    "line-range" => {
                        if let Some(value) = value {
                            options.line_ranges.push(value);
                        }
                    }
                    "pickaxe-s" => options.pickaxe = value.map(|v| (false, v)),
                    "pickaxe-g" => options.pickaxe = value.map(|v| (true, v)),
                    "pickaxe-regex" => options.pickaxe_regex = !option.negated,
                    "pickaxe-all" => options.pickaxe_all = !option.negated,
                    "mailmap" | "use-mailmap" => options.use_mailmap = Some(!option.negated),
                    "all-match" => options.all_match = !option.negated,
                    "invert-grep" => options.invert_grep = !option.negated,
                    "extended-regexp" => {
                        options.grep_pattern_type = Some(GrepPatternType::Extended)
                    }
                    "fixed-strings" => options.grep_pattern_type = Some(GrepPatternType::Fixed),
                    "basic-regexp" => options.grep_pattern_type = Some(GrepPatternType::Basic),
                    "first-parent" => options.first_parent = !option.negated,
                    "separate" => options.diff_merges = Some(MergeDiffMode::Separate),
                    "combined" => options.diff_merges = Some(MergeDiffMode::Combined),
                    "cc" => options.diff_merges = Some(MergeDiffMode::DenseCombined),
                    "dd" => options.diff_merges = Some(MergeDiffMode::FirstParent),
                    "diff-merges" => {
                        options.diff_merges = Some(if option.negated {
                            MergeDiffMode::Off
                        } else {
                            match value.as_deref().unwrap_or("on") {
                                "off" | "none" => MergeDiffMode::Off,
                                "on" | "m" => MergeDiffMode::Separate,
                                "separate" => MergeDiffMode::Separate,
                                "first-parent" | "1" => MergeDiffMode::FirstParent,
                                "combined" | "c" => MergeDiffMode::Combined,
                                "dense-combined" | "cc" => MergeDiffMode::DenseCombined,
                                other => {
                                    return Err(usage(format!(
                                        "invalid diff-merges mode: {other}"
                                    )));
                                }
                            }
                        });
                    }
                    "reverse" => options.reverse = !option.negated,
                    "topo-order" => options.topo_order = !option.negated,
                    "date-order" | "author-date-order" => {}
                    "parents" => options.parents = !option.negated,
                    "children" => options.children = !option.negated,
                    "ancestry-path" => {
                        options.ancestry_path = !option.negated;
                        if let Some(anchor) = value {
                            options.ancestry_anchors.push(anchor);
                        }
                    }
                    "boundary" => options.boundary = !option.negated,
                    "count" => options.count = !option.negated,
                    "objects" => options.objects = !option.negated,
                    "use-bitmap-index" => options.use_bitmap_index = !option.negated,
                    "no-object-names" => options.no_object_names = !option.negated,
                    "branches" => {
                        options.ref_filters.push(value.map_or_else(
                            || "refs/heads/*".into(),
                            |v| ref_pattern("refs/heads/", &v),
                        ))
                    }
                    "tags" => {
                        options.ref_filters.push(value.map_or_else(
                            || "refs/tags/*".into(),
                            |v| ref_pattern("refs/tags/", &v),
                        ))
                    }
                    "remotes" => options.ref_filters.push(value.map_or_else(
                        || "refs/remotes/*".into(),
                        |v| ref_pattern("refs/remotes/", &v),
                    )),
                    "exclude" => {
                        if let Some(value) = value {
                            options.ref_excludes.push(value);
                        }
                    }
                    "glob" => {
                        if let Some(value) = value {
                            options.ref_filters.push(ref_pattern("refs/", &value));
                        }
                    }
                    "min-parents" => {
                        options.min_parents = value.as_deref().and_then(|v| v.parse().ok())
                    }
                    "max-parents" => {
                        options.max_parents = value.as_deref().and_then(|v| v.parse().ok())
                    }
                    "left-right" => options.left_right = !option.negated,
                    "decorate" => {
                        options.decorate = !option.negated;
                        options.no_decorate = option.negated;
                        options.decorate_style =
                            value.or_else(|| (!option.negated).then(|| "short".into()));
                    }
                    "decorate-refs" => {
                        if let Some(value) = value {
                            options.decorate_refs.push(value);
                        }
                    }
                    "decorate-refs-exclude" => {
                        if let Some(value) = value {
                            options.decorate_excludes.push(value);
                        }
                    }
                    "clear-decorations" => {
                        options.decorate_refs.clear();
                        options.decorate_excludes.clear();
                        options.decorate_all_refs = true;
                    }
                    "abbrev-commit" => options.abbrev_commit = !option.negated,
                    "merges" => options.merges = Some(true),
                    "no-merges" => options.merges = Some(false),
                    "oneline" => {
                        options.pretty = Some("oneline".into());
                        options.abbrev_commit = true;
                    }
                    "regexp-ignore-case" => options.grep_ignore_case = !option.negated,
                    "author" => {
                        if let Some(value) = value {
                            options.author.push(value);
                        }
                    }
                    "committer" => {
                        if let Some(value) = value {
                            options.committer.push(value);
                        }
                    }
                    "grep" => {
                        if let Some(value) = value {
                            options.grep.push(value);
                        }
                    }
                    "since" | "after" => {
                        if let Some(value) = value {
                            options.since = Some(parse_date(&value)?);
                        }
                    }
                    "until" | "before" => {
                        if let Some(value) = value {
                            options.until = Some(parse_date(&value)?);
                        }
                    }
                    "max-count" => {
                        if let Some(value) = value {
                            options.max_count =
                                Some(value.parse().map_err(|_| usage("invalid -n value"))?);
                        }
                    }
                    "skip" => {
                        if let Some(value) = value {
                            options.skip = value.parse().map_err(|_| usage("invalid --skip"))?;
                        }
                    }
                    "number" => {
                        if let Some(value) = value {
                            options.max_count = Some(
                                value
                                    .trim_start_matches('-')
                                    .parse()
                                    .map_err(|_| usage("invalid -n value"))?,
                            );
                        }
                    }
                    "pretty" => options.pretty = Some(value.unwrap_or_else(|| "medium".into())),
                    "do-walk" => options.no_walk = None,
                    "no-walk" => options.no_walk = Some(value.as_deref() == Some("unsorted")),
                    "date" => options.date_format = value,
                    "color" => options.color = Some(value.unwrap_or_else(|| "auto".into())),
                    "no-color" => options.color = Some("never".into()),
                    "format" => {
                        if let Some(value) = value {
                            options.pretty = Some(
                                if matches!(
                                    value.as_str(),
                                    "oneline"
                                        | "short"
                                        | "medium"
                                        | "full"
                                        | "fuller"
                                        | "reference"
                                        | "email"
                                        | "raw"
                                ) || value.starts_with("format:")
                                    || value.starts_with("tformat:")
                                {
                                    value
                                } else {
                                    format!("tformat:{value}")
                                },
                            );
                        }
                    }
                    "cherry-mark" | "cherry-pick" | "log-size" | "no-patch" | "no-patch-short"
                    | "stat" | "name-status" | "name-only" | "raw" | "numstat" | "shortstat"
                    | "summary" | "patch" | "reverse-diff" | "unified" | "find-renames"
                    | "find-copies" | "break-rewrites" | "find-copies-harder" | "no-renames"
                    | "full-index" | "diff-filter" | "src-prefix" | "dst-prefix" | "no-prefix"
                    | "patch-with-stat" | "patch-with-raw" => {}
                    "help" => {
                        return Err(Error::UsageHelp(format!(
                            "{}\n",
                            if log_mode { LOG_USAGE } else { REV_LIST_USAGE }
                        )));
                    }
                    _ => {}
                }
            }
            ParsedToken::Argument(arg) => {
                let text = arg.to_string_lossy();
                if text == "--" {
                    end = true;
                    continue;
                }
                if text == "--end-of-options" {
                    continue;
                }
                if end {
                    options.paths.push(text.into_owned());
                } else if !log_mode && text == "--merges" {
                    options.includes.push(text.into_owned());
                } else if log_mode
                    && !text.contains("..")
                    && !text.starts_with('^')
                    && !text.ends_with("^@")
                    && !text.ends_with("^!")
                    && !text.contains("^-")
                    && repo.is_some_and(|repo| resolve_commit(repo, &text).is_err())
                {
                    options.paths.push(text.into_owned());
                } else {
                    add_revision(&mut options, &text)?;
                }
            }
        }
    }
    Ok(options)
}

fn ref_pattern(prefix: &str, value: &str) -> String {
    if prefix == "refs/" && value.starts_with("refs/") {
        value.to_owned()
    } else {
        format!("{prefix}{value}")
    }
}

fn ref_name_matches(pattern: &str, name: &str) -> bool {
    let short = name.strip_prefix("refs/").unwrap_or(name);
    if ori_core::wildmatch::wildmatch_str(pattern, name, 0)
        || ori_core::wildmatch::wildmatch_str(pattern, short, 0)
    {
        return true;
    }
    if pattern.chars().any(|ch| matches!(ch, '*' | '?' | '[')) {
        return false;
    }
    let pattern = pattern.trim_end_matches("/*");
    name == pattern
        || name
            .strip_prefix(pattern)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

fn parse_date(value: &str) -> Result<i64> {
    let now = now_timestamp();
    Ok(ori_core::date::approxidate(value, now)?.timestamp)
}

fn regex_match(pattern: &str, text: &str, extended: bool, ignore_case: bool) -> Result<bool> {
    use std::ffi::CString;
    use std::mem::MaybeUninit;

    let pattern = CString::new(pattern).map_err(|_| Error::fatal("invalid regular expression"))?;
    let mut raw = MaybeUninit::<libc::regex_t>::zeroed();
    let mut flags = libc::REG_NOSUB;
    if extended {
        flags |= libc::REG_EXTENDED;
    }
    if ignore_case {
        flags |= libc::REG_ICASE;
    }
    // POSIX regex objects are initialized by regcomp and freed exactly once.
    let status = unsafe { libc::regcomp(raw.as_mut_ptr(), pattern.as_ptr(), flags) };
    if status != 0 {
        return Err(Error::fatal("invalid regular expression"));
    }
    let mut regex = unsafe { raw.assume_init() };
    let mut found = false;
    for line in text.lines().chain(std::iter::once("")) {
        let Ok(line) = CString::new(line) else {
            continue;
        };
        if unsafe { libc::regexec(&regex, line.as_ptr(), 0, std::ptr::null_mut(), 0) } == 0 {
            found = true;
            break;
        }
    }
    unsafe { libc::regfree(&mut regex) };
    Ok(found)
}

fn pattern_matches(
    pattern: &str,
    text: &str,
    kind: GrepPatternType,
    ignore_case: bool,
) -> Result<bool> {
    if kind == GrepPatternType::Fixed {
        if ignore_case {
            return Ok(text.to_lowercase().contains(&pattern.to_lowercase()));
        }
        return Ok(text.contains(pattern));
    }
    regex_match(
        pattern,
        text,
        kind == GrepPatternType::Extended,
        ignore_case,
    )
}

fn patterns_match(
    patterns: &[String],
    text: &str,
    kind: GrepPatternType,
    ignore_case: bool,
    require_all: bool,
) -> Result<bool> {
    if patterns.is_empty() {
        return Ok(true);
    }
    let mut found = Vec::with_capacity(patterns.len());
    for pattern in patterns {
        found.push(pattern_matches(pattern, text, kind, ignore_case)?);
    }
    Ok(if require_all {
        found.into_iter().all(|v| v)
    } else {
        found.into_iter().any(|v| v)
    })
}

fn add_revision(options: &mut WalkOptions, expression: &str) -> Result<()> {
    if expression == "--" {
        return Ok(());
    }
    if let Some(revision) = expression.strip_suffix("^@") {
        options.includes.push(format!("@parents:{revision}"));
        return Ok(());
    }
    if let Some(revision) = expression.strip_suffix("^!") {
        options.includes.push(revision.to_owned());
        options.excludes.push(format!("@parents:{revision}"));
        return Ok(());
    }
    if let Some((revision, parent)) = expression.rsplit_once("^-") {
        let parent = if parent.is_empty() { "1" } else { parent };
        options.includes.push(revision.to_owned());
        options
            .excludes
            .push(format!("@parent:{revision}:{parent}"));
        return Ok(());
    }
    if let Some(remainder) = expression.strip_prefix('^') {
        options.excludes.push(remainder.to_owned());
        return Ok(());
    }
    if let Some((left, right)) = expression.split_once("...") {
        let left = if left.is_empty() { "HEAD" } else { left };
        let right = if right.is_empty() { "HEAD" } else { right };
        // Resolved after repository discovery by retaining an internal marker.
        options.includes.push(format!("@symdiff:{left}:{right}"));
        return Ok(());
    }
    if let Some((left, right)) = expression.split_once("..") {
        let left = if left.is_empty() { "HEAD" } else { left };
        let right = if right.is_empty() { "HEAD" } else { right };
        options.excludes.push(left.to_owned());
        options.includes.push(right.to_owned());
        options.range_anchors.push(left.to_owned());
        return Ok(());
    }
    options.includes.push(expression.to_owned());
    Ok(())
}

fn tip_names(repo: &Repository, options: &WalkOptions) -> Result<Vec<String>> {
    let mut include_names = options.includes.clone();
    if options.all || !options.ref_filters.is_empty() {
        include_names.extend(repo.enumerate_refs()?.into_keys().filter(|name| {
            let included = options.all
                || options
                    .ref_filters
                    .iter()
                    .any(|pattern| ref_name_matches(pattern, name));
            included
                && !options
                    .ref_excludes
                    .iter()
                    .any(|pattern| ref_name_matches(pattern, name))
        }));
        if options.all {
            include_names.push("HEAD".into());
        }
    }
    if include_names.is_empty() {
        include_names.push("HEAD".into());
    }
    Ok(include_names)
}

/// Tags, trees and blobs named as tips, which `--objects` lists after the
/// commits and before the commits' trees.
fn non_commit_tips(repo: &Repository, options: &WalkOptions) -> Result<Vec<ObjectId>> {
    let mut tips = Vec::new();
    for name in tip_names(repo, options)? {
        if name.starts_with('@') {
            continue;
        }
        let oid = ori_core::revision::resolve(repo, &name)?;
        if repo.read_object(&oid)?.kind != ori_core::object::ObjectKind::Commit {
            tips.push(oid);
        }
    }
    Ok(tips)
}

fn walk(repo: &Repository, options: &WalkOptions) -> Result<Vec<(ObjectId, Commit)>> {
    let include_names = tip_names(repo, options)?;
    let exclude_names = options.excludes.clone();
    let mut includes = Vec::new();
    let mut symmetric_common = BTreeSet::new();
    for name in include_names {
        if let Some(revision) = name.strip_prefix("@parents:") {
            let commit = ori_core::revision::read_commit(repo, resolve_commit(repo, revision)?)?;
            includes.extend(commit.parents);
        } else if let Some(rest) = name.strip_prefix("@symdiff:") {
            let (left, right) = rest
                .split_once(':')
                .ok_or_else(|| usage("invalid symmetric range"))?;
            let left_oid = resolve_commit(repo, left)?;
            let right_oid = resolve_commit(repo, right)?;
            let left_set = ori_core::revision::reachable_commits(repo, &[left_oid], false)?;
            let right_set = ori_core::revision::reachable_commits(repo, &[right_oid], false)?;
            let bases = ori_core::revision::merge_bases(repo, &[left_oid, right_oid])?;
            let common = if let Some(base) = bases.first() {
                ori_core::revision::reachable_commits(repo, &[*base], false)?
            } else {
                BTreeMap::new()
            };
            includes.extend(
                left_set
                    .keys()
                    .filter(|oid| !common.contains_key(oid))
                    .copied(),
            );
            includes.extend(
                right_set
                    .keys()
                    .filter(|oid| !common.contains_key(oid))
                    .copied(),
            );
            symmetric_common.extend(common.into_keys());
        } else if let Some(commit) =
            super::pack_support::bitmap_commit_tip(repo, ori_core::revision::resolve(repo, &name)?)?
        {
            includes.push(commit);
        }
    }
    let mut excluded = symmetric_common;
    for name in &exclude_names {
        if let Some(revision) = name.strip_prefix("@parents:") {
            let commit = ori_core::revision::read_commit(repo, resolve_commit(repo, revision)?)?;
            for parent in commit.parents {
                excluded.extend(
                    ori_core::revision::reachable_commits(repo, &[parent], false)?.into_keys(),
                );
            }
        } else if let Some(rest) = name.strip_prefix("@parent:") {
            let (revision, parent) = rest
                .rsplit_once(':')
                .ok_or_else(|| usage("invalid parent range"))?;
            let parent = parent
                .parse::<usize>()
                .map_err(|_| usage("invalid parent number"))?;
            let commit = ori_core::revision::read_commit(repo, resolve_commit(repo, revision)?)?;
            let oid = *commit
                .parents
                .get(parent.saturating_sub(1))
                .ok_or_else(|| Error::fatal(format!("no such parent: {parent}")))?;
            excluded
                .extend(ori_core::revision::reachable_commits(repo, &[oid], false)?.into_keys());
        } else {
            excluded.extend(
                ori_core::revision::reachable_commits(repo, &[resolve_commit(repo, name)?], false)?
                    .into_keys(),
            );
        }
    }
    let no_walk_active = options.no_walk.is_some()
        && exclude_names.is_empty()
        && !options
            .includes
            .iter()
            .any(|name| name.starts_with("@symdiff:") || name.contains(".."));
    if no_walk_active && options.graph {
        return Err(Error::fatal("cannot combine --graph and --no-walk"));
    }
    let no_walk_order = includes.clone();
    let mut commits = if no_walk_active {
        let mut direct = BTreeMap::new();
        for oid in &includes {
            direct
                .entry(*oid)
                .or_insert(ori_core::revision::read_commit(repo, *oid)?);
        }
        direct
    } else {
        ori_core::revision::reachable_commits(repo, &includes, options.first_parent)?
    };
    commits.retain(|oid, _| !excluded.contains(oid));
    if options.ancestry_path
        && (!options.range_anchors.is_empty() || !options.ancestry_anchors.is_empty())
    {
        let range_anchors = options
            .range_anchors
            .iter()
            .map(|name| resolve_commit(repo, name))
            .collect::<Result<Vec<_>>>()?;
        let ancestry_anchors = options
            .ancestry_anchors
            .iter()
            .map(|name| resolve_commit(repo, name))
            .collect::<Result<Vec<_>>>()?;
        let ancestry_sets = ancestry_anchors
            .iter()
            .map(|anchor| {
                ori_core::revision::reachable_commits(repo, &[*anchor], options.first_parent)
            })
            .collect::<Result<Vec<_>>>()?;
        let mut on_path = BTreeSet::new();
        for oid in commits.keys() {
            let ancestors =
                ori_core::revision::reachable_commits(repo, &[*oid], options.first_parent)?;
            let in_range = range_anchors
                .iter()
                .all(|anchor| ancestors.contains_key(anchor));
            let related_to_anchor =
                ancestry_anchors
                    .iter()
                    .zip(&ancestry_sets)
                    .all(|(anchor, descendants)| {
                        ancestors.contains_key(anchor) || descendants.contains_key(oid)
                    });
            if in_range && related_to_anchor {
                on_path.insert(*oid);
            }
        }
        commits.retain(|oid, _| on_path.contains(oid));
    }
    let children = child_map(&commits);
    let mut values: Vec<_> = if no_walk_active && options.no_walk == Some(true) {
        no_walk_order
            .iter()
            .filter_map(|oid| commits.get(oid).cloned().map(|commit| (*oid, commit)))
            .collect()
    } else {
        commits.into_iter().collect()
    };
    if no_walk_active && options.no_walk == Some(false) {
        values.sort_by_key(|(_, commit)| std::cmp::Reverse(commit.committer.date.timestamp));
    } else if !no_walk_active {
        if options.topo_order || options.graph {
            topo_sort(
                &mut values,
                &children,
                options.all || !options.ref_filters.is_empty(),
                !options.graph,
            );
        } else {
            date_sort(&mut values, &includes, options.first_parent);
        }
    }
    if let Some((left, right)) = left_right_sets(repo, options)? {
        values.sort_by_key(|(oid, _)| {
            if left.contains_key(oid) {
                0
            } else if right.contains_key(oid) {
                1
            } else {
                2
            }
        });
    }
    if !options.paths.is_empty() {
        let paths = normalize_paths(repo, &options.paths);
        if options.follow && paths.len() == 1 {
            let mut followed_path = paths[0].as_bytes().to_vec();
            let mut changed = BTreeSet::new();
            let limit = options
                .max_count
                .filter(|_| {
                    options.pickaxe.is_none()
                        && options.author.is_empty()
                        && options.committer.is_empty()
                        && options.grep.is_empty()
                        && options.since.is_none()
                        && options.until.is_none()
                        && options.merges.is_none()
                        && options.min_parents.is_none()
                        && options.max_parents.is_none()
                })
                .map(|count| count.saturating_add(options.skip));
            for (oid, commit) in &values {
                if limit.is_some_and(|limit| changed.len() >= limit) {
                    break;
                }
                if commit.parents.len() > 1 {
                    continue;
                }
                let mut changes = commit_tree_changes(repo, *oid, commit)?;
                ori_core::tree_diff::detect_renames(&mut changes, 50, false, false, 0);
                let touched = changes.iter().any(|change| {
                    change.path() == followed_path
                        || change
                            .old
                            .as_ref()
                            .is_some_and(|entry| entry.path == followed_path)
                });
                if touched {
                    changed.insert(*oid);
                    if let Some(rename) = changes.iter().find(|change| {
                        change.kind == ori_core::tree_diff::ChangeKind::Renamed
                            && change
                                .new
                                .as_ref()
                                .is_some_and(|entry| entry.path == followed_path)
                    }) && let Some(old) = &rename.old
                    {
                        followed_path = old.path.clone();
                    }
                }
            }
            values.retain(|(oid, _)| changed.contains(oid));
        } else {
            let mut changed = BTreeSet::new();
            for (oid, commit) in &values {
                if commit_changes_path_mode(repo, *oid, commit, &paths, options)? {
                    changed.insert(*oid);
                }
            }
            values.retain(|(oid, _)| changed.contains(oid));
        }
    }
    if let Some((regex, needle)) = &options.pickaxe {
        let mut selected = BTreeSet::new();
        for (oid, commit) in &values {
            if pickaxe_matches(
                repo,
                *oid,
                commit,
                *regex,
                needle,
                options.pickaxe_regex,
                options.first_parent,
            )? {
                selected.insert(*oid);
            }
        }
        values.retain(|(oid, _)| selected.contains(oid));
    }
    if options.reverse {
        values.reverse();
    }
    if options.left_right && !values.is_empty() && options.includes.len() >= 2 {
        // Marker assignment is determined by reachability from the first root.
        let left = ori_core::revision::reachable_commits(
            repo,
            &[resolve_commit(repo, &options.includes[0])?],
            false,
        )?;
        for (oid, _) in &mut values {
            if left.contains_key(oid) { /* assigned when formatting */ }
        }
    }
    let config = Config::read_all(Some(repo))?;
    let pattern_type = options.grep_pattern_type.unwrap_or_else(|| {
        match config.value("grep.patterntype").unwrap_or("basic") {
            "fixed" => GrepPatternType::Fixed,
            "extended" => GrepPatternType::Extended,
            _ => GrepPatternType::Basic,
        }
    });
    let mut filtered = Vec::with_capacity(values.len());
    for (oid, commit) in values {
        let author = String::from_utf8_lossy(&commit.author.to_bytes()).into_owned();
        let committer = String::from_utf8_lossy(&commit.committer.to_bytes()).into_owned();
        let message = String::from_utf8_lossy(&commit.message);
        let author_matches = patterns_match(&options.author, &author, pattern_type, true, false)?;
        let committer_matches =
            patterns_match(&options.committer, &committer, pattern_type, true, false)?;
        let grep_matches = patterns_match(
            &options.grep,
            &message,
            pattern_type,
            options.grep_ignore_case,
            options.all_match,
        )?;
        if author_matches
            && committer_matches
            && (options.grep.is_empty() || (grep_matches != options.invert_grep))
            && options
                .since
                .is_none_or(|since| commit.committer.date.timestamp >= since)
            && options
                .until
                .is_none_or(|until| commit.committer.date.timestamp <= until)
            && options
                .merges
                .is_none_or(|merges| (commit.parents.len() > 1) == merges)
            && options
                .min_parents
                .is_none_or(|minimum| commit.parents.len() >= minimum)
            && options
                .max_parents
                .is_none_or(|maximum| commit.parents.len() <= maximum)
        {
            filtered.push((oid, commit));
        }
    }
    values = filtered;
    let skip = options.skip.min(values.len());
    values.drain(..skip);
    if let Some(max) = options.max_count {
        values.truncate(max);
    }
    if options.all && options.max_parents == Some(0) {
        values.sort_by_key(|value| std::cmp::Reverse(value.0));
    }
    Ok(values)
}

fn normalize_paths(repo: &Repository, paths: &[String]) -> Vec<String> {
    let prefix = repo
        .worktree
        .as_ref()
        .and_then(|root| {
            std::env::current_dir()
                .ok()?
                .strip_prefix(root)
                .ok()
                .map(|path| path.to_string_lossy().replace('\\', "/"))
        })
        .unwrap_or_default();
    paths
        .iter()
        .map(|path| {
            let path = path.trim_start_matches("./");
            let path = if path == "." || path.is_empty() {
                String::new()
            } else {
                path.to_owned()
            };
            if prefix.is_empty() {
                path
            } else if path.is_empty() {
                prefix.clone()
            } else {
                format!("{prefix}/{path}")
            }
        })
        .collect()
}

fn commit_tree_changes(
    repo: &Repository,
    oid: ObjectId,
    commit: &Commit,
) -> Result<Vec<ori_core::tree_diff::DiffChange>> {
    if let Some(parent) = commit.parents.first() {
        let (previous, current) =
            ori_core::tree_diff::tree_snapshot_pair(repo, &parent.to_hex(), &oid.to_hex())?;
        Ok(ori_core::tree_diff::compare(&previous, &current))
    } else {
        let current = ori_core::tree_diff::tree_snapshot(repo, &oid.to_hex())?;
        Ok(ori_core::tree_diff::compare(&BTreeMap::new(), &current))
    }
}

fn pickaxe_matches(
    repo: &Repository,
    oid: ObjectId,
    commit: &Commit,
    regex: bool,
    needle: &str,
    pickaxe_regex: bool,
    first_parent: bool,
) -> Result<bool> {
    if commit.parents.len() > 1 && !first_parent {
        return Ok(false);
    }
    Ok(!pickaxe_matching_paths(
        repo,
        oid,
        commit,
        regex,
        needle,
        pickaxe_regex,
        first_parent,
    )?
    .is_empty())
}

fn pickaxe_matching_paths(
    repo: &Repository,
    oid: ObjectId,
    commit: &Commit,
    regex: bool,
    needle: &str,
    pickaxe_regex: bool,
    first_parent: bool,
) -> Result<BTreeSet<Vec<u8>>> {
    if commit.parents.len() > 1 && !first_parent {
        return Ok(BTreeSet::new());
    }
    let mut changes = commit_tree_changes(repo, oid, commit)?;
    ori_core::tree_diff::detect_renames(&mut changes, 50, false, false, 0);
    let mut paths = BTreeSet::new();
    for change in changes {
        let old = change
            .old
            .as_ref()
            .map_or(&[][..], |entry| entry.data.as_slice());
        let new = change
            .new
            .as_ref()
            .map_or(&[][..], |entry| entry.data.as_slice());
        let matched = if !regex {
            if pickaxe_regex {
                let old_text = String::from_utf8_lossy(old);
                let new_text = String::from_utf8_lossy(new);
                let mut old_count = 0;
                let mut new_count = 0;
                for line in old_text.lines() {
                    old_count += usize::from(regex_match(needle, line, true, false)?);
                }
                for line in new_text.lines() {
                    new_count += usize::from(regex_match(needle, line, true, false)?);
                }
                old_count != new_count
            } else {
                count_bytes(old, needle.as_bytes()) != count_bytes(new, needle.as_bytes())
            }
        } else {
            let old_lines = String::from_utf8_lossy(old)
                .lines()
                .map(str::to_owned)
                .collect::<BTreeSet<_>>();
            let new_lines = String::from_utf8_lossy(new)
                .lines()
                .map(str::to_owned)
                .collect::<BTreeSet<_>>();
            let mut matched = false;
            for line in old_lines.symmetric_difference(&new_lines) {
                if regex_match(needle, line, true, false)? {
                    matched = true;
                    break;
                }
            }
            matched
        };
        if matched {
            paths.insert(change.path().to_vec());
        }
    }
    Ok(paths)
}

fn count_bytes(haystack: &[u8], needle: &[u8]) -> usize {
    if needle.is_empty() {
        return 0;
    }
    haystack
        .windows(needle.len())
        .filter(|window| *window == needle)
        .count()
}

fn commit_changes_path_mode(
    repo: &Repository,
    oid: ObjectId,
    commit: &Commit,
    paths: &[String],
    options: &WalkOptions,
) -> Result<bool> {
    if commit.parents.len() <= 1
        || options.full_history && !options.show_pulls && !options.simplify_merges
    {
        return commit_changes_path(repo, oid, commit, paths);
    }
    let mut changed = Vec::new();
    for path in paths {
        let current = path_at_revision(repo, oid, &commit.tree, path);
        for parent in &commit.parents {
            let parent_commit = ori_core::revision::read_commit(repo, *parent)?;
            changed.push(current != path_at_revision(repo, *parent, &parent_commit.tree, path));
        }
    }
    if options.simplify_merges {
        Ok(!changed.iter().skip(1).any(|changed| !*changed))
    } else if options.show_pulls {
        Ok(changed.iter().all(|changed| *changed)
            || changed.first() == Some(&true) && changed.iter().skip(1).any(|changed| !*changed))
    } else {
        Ok(!changed.is_empty() && changed.iter().all(|changed| *changed))
    }
}

fn path_at_revision(
    repo: &Repository,
    oid: ObjectId,
    tree: &ObjectId,
    path: &str,
) -> Option<ObjectId> {
    if path.is_empty() {
        Some(*tree)
    } else {
        ori_core::revision::resolve(repo, &format!("{}:{path}", oid.to_hex())).ok()
    }
}

fn commit_changes_path(
    repo: &Repository,
    oid: ObjectId,
    commit: &Commit,
    paths: &[String],
) -> Result<bool> {
    for path in paths {
        let current = if path.is_empty() {
            Some(commit.tree)
        } else {
            ori_core::revision::resolve(repo, &format!("{}:{path}", oid.to_hex())).ok()
        };
        if commit.parents.is_empty() {
            if current.is_some() {
                return Ok(true);
            }
            continue;
        }
        for parent in &commit.parents {
            let parent_commit = ori_core::revision::read_commit(repo, *parent)?;
            let previous = if path.is_empty() {
                Some(parent_commit.tree)
            } else {
                ori_core::revision::resolve(repo, &format!("{}:{path}", parent.to_hex())).ok()
            };
            if current != previous {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn left_right_sets(
    repo: &Repository,
    options: &WalkOptions,
) -> Result<Option<(CommitMap, CommitMap)>> {
    if !options.left_right {
        return Ok(None);
    }
    let Some(range) = options
        .includes
        .iter()
        .find_map(|value| value.strip_prefix("@symdiff:"))
    else {
        return Ok(None);
    };
    let (left, right) = range
        .split_once(':')
        .ok_or_else(|| usage("invalid symmetric difference"))?;
    let left = ori_core::revision::reachable_commits(repo, &[resolve_commit(repo, left)?], false)?;
    let right =
        ori_core::revision::reachable_commits(repo, &[resolve_commit(repo, right)?], false)?;
    Ok(Some((left, right)))
}

fn child_map(commits: &BTreeMap<ObjectId, Commit>) -> BTreeMap<ObjectId, Vec<ObjectId>> {
    let mut children = BTreeMap::<ObjectId, Vec<ObjectId>>::new();
    for (child, commit) in commits {
        for parent in &commit.parents {
            if commits.contains_key(parent) {
                children.entry(*parent).or_default().push(*child);
            }
        }
    }
    children
}

fn commit_date(commit: Option<&Commit>) -> i64 {
    commit.map_or(i64::MIN, |commit| commit.committer.date.timestamp)
}

fn date_sort(values: &mut [(ObjectId, Commit)], roots: &[ObjectId], first_parent: bool) {
    let by_id = values.iter().cloned().collect::<BTreeMap<_, _>>();
    let mut queue = BinaryHeap::new();
    let mut sequence = 0u64;
    for root in roots {
        if let Some(commit) = by_id.get(root) {
            queue.push((
                commit.committer.date.timestamp,
                Reverse(sequence),
                Reverse(*root),
            ));
            sequence += 1;
        }
    }

    let mut seen = BTreeSet::new();
    let mut ordered = Vec::with_capacity(values.len());
    while let Some((_, _, Reverse(oid))) = queue.pop() {
        if !seen.insert(oid) {
            continue;
        }
        let Some(commit) = by_id.get(&oid) else {
            continue;
        };
        ordered.push(oid);
        let parents = if first_parent {
            &commit.parents[..commit.parents.len().min(1)]
        } else {
            &commit.parents
        };
        for parent in parents {
            if let Some(parent_commit) = by_id.get(parent) {
                queue.push((
                    parent_commit.committer.date.timestamp,
                    Reverse(sequence),
                    Reverse(*parent),
                ));
                sequence += 1;
            }
        }
    }
    if ordered.len() != values.len() {
        let mut remainder = values
            .iter()
            .filter(|(oid, _)| !seen.contains(oid))
            .map(|(oid, commit)| (*oid, commit.committer.date.timestamp))
            .collect::<Vec<_>>();
        remainder.sort_by_key(|(oid, date)| (Reverse(*date), *oid));
        ordered.extend(remainder.into_iter().map(|(oid, _)| oid));
    }
    for (index, oid) in ordered.into_iter().enumerate() {
        if let Some(commit) = by_id.get(&oid) {
            values[index] = (oid, commit.clone());
        }
    }
}

fn topo_sort(
    values: &mut [(ObjectId, Commit)],
    children: &BTreeMap<ObjectId, Vec<ObjectId>>,
    prefer_ascending_ties: bool,
    preserve_pending_lanes: bool,
) {
    // Stable Kahn order: commits with no selected children are emitted first.
    let mut remaining: BTreeMap<ObjectId, usize> = values
        .iter()
        .map(|(oid, _)| (*oid, children.get(oid).map_or(0, Vec::len)))
        .collect();
    let by_id: BTreeMap<ObjectId, Commit> = values.iter().cloned().collect();
    let mut ready: BTreeSet<ObjectId> = remaining
        .iter()
        .filter_map(|(oid, count)| (*count == 0).then_some(*oid))
        .collect();
    let mut preferred_parents = Vec::new();
    let mut ordered = Vec::with_capacity(values.len());
    let mut previous = None;
    while !ready.is_empty() {
        let previous_parent = previous.and_then(|child| {
            by_id.get(&child).and_then(|commit| {
                commit
                    .parents
                    .iter()
                    .rev()
                    .find(|parent| ready.contains(parent))
                    .copied()
            })
        });
        let preferred = previous_parent.or_else(|| {
            if preserve_pending_lanes {
                preferred_parents
                    .iter()
                    .find(|oid| ready.contains(oid))
                    .copied()
            } else {
                preferred_parents
                    .iter()
                    .enumerate()
                    .filter(|(_, oid)| ready.contains(oid))
                    .max_by(|(left_index, left), (right_index, right)| {
                        commit_date(by_id.get(left))
                            .cmp(&commit_date(by_id.get(right)))
                            .then_with(|| {
                                if prefer_ascending_ties {
                                    right_index.cmp(left_index)
                                } else {
                                    left_index.cmp(right_index)
                                }
                            })
                    })
                    .map(|(_, oid)| *oid)
            }
        });
        let oid = preferred.unwrap_or_else(|| {
            *ready
                .iter()
                .max_by(|left, right| {
                    commit_date(by_id.get(left))
                        .cmp(&commit_date(by_id.get(right)))
                        .then_with(|| {
                            if prefer_ascending_ties {
                                right.cmp(left)
                            } else {
                                left.cmp(right)
                            }
                        })
                })
                .expect("ready set is not empty")
        });
        ready.remove(&oid);
        if remaining.remove(&oid).is_none() {
            continue;
        }
        ordered.push(oid);
        previous = Some(oid);
        if let Some(commit) = by_id.get(&oid) {
            if preserve_pending_lanes {
                preferred_parents.retain(|parent| *parent != oid);
                for parent in commit.parents.iter().rev() {
                    if !preferred_parents.contains(parent) {
                        preferred_parents.insert(0, *parent);
                    }
                }
            } else if prefer_ascending_ties {
                preferred_parents.retain(|parent| *parent != oid);
                for parent in commit.parents.iter().rev() {
                    if !preferred_parents.contains(parent) {
                        preferred_parents.push(*parent);
                    }
                }
            } else {
                preferred_parents.clear();
                preferred_parents.extend(commit.parents.iter().copied());
            }
            for parent in &commit.parents {
                if let Some(count) = remaining.get_mut(parent) {
                    *count -= 1;
                    if *count == 0 {
                        ready.insert(*parent);
                    }
                }
            }
        }
    }
    for oid in remaining.keys() {
        ordered.push(*oid);
    }
    let map: BTreeMap<_, _> = values.iter().cloned().collect();
    for (index, oid) in ordered.into_iter().enumerate() {
        if let Some(commit) = map.get(&oid) {
            values[index] = (oid, commit.clone());
        }
    }
}

pub fn rev_list(parsed: ParsedArgs) -> Result<()> {
    let repo = Repository::discover()?;
    let options = parse_walk_arguments(&parsed, false, Some(&repo))?;
    if parsed.is_set("test-bitmap") {
        let expression = options.includes.first().ok_or_else(|| {
            Error::Usage(format!(
                "error: --test-bitmap requires a commit\n{REV_LIST_USAGE}"
            ))
        })?;
        let output = super::pack_support::test_bitmap(&repo, expression)?;
        print!("{output}");
        return Ok(());
    }
    let values = walk(&repo, &options)?;
    let bitmap_objects = if options.use_bitmap_index
        && options.excludes.is_empty()
        && options.paths.is_empty()
        && options.max_count.is_none()
        && options.since.is_none()
        && options.until.is_none()
    {
        let roots = if options.all || !options.ref_filters.is_empty() {
            repo.enumerate_refs()?.into_values().collect::<Vec<_>>()
        } else {
            options
                .includes
                .iter()
                .map(|name| resolve_commit(&repo, name))
                .collect::<Result<Vec<_>>>()
                .unwrap_or_default()
        };
        let mut objects = BTreeSet::new();
        let mut complete = !roots.is_empty();
        for root in roots {
            if let Some(bitmap) = super::pack_support::bitmap_objects_for_oid(&repo, root)? {
                objects.extend(bitmap);
            } else {
                complete = false;
                break;
            }
        }
        complete.then_some(objects)
    } else {
        None
    };
    if options.count {
        if options.objects {
            if let Some(objects) = &bitmap_objects {
                println!("{}", objects.len());
            } else {
                let mut roots = values.iter().map(|(oid, _)| *oid).collect::<Vec<_>>();
                roots.extend(non_commit_tips(&repo, &options)?);
                let objects = super::pack_support::collect_objects(&repo, &roots, true)?;
                println!("{}", objects.len());
            }
        } else {
            println!("{}", values.len());
        }
        return Ok(());
    }
    let boundaries = if options.boundary {
        boundary_commits(&repo, &options, &values)?
    } else {
        Vec::new()
    };
    let children = child_map(&values.iter().cloned().collect());
    let sides = left_right_sets(&repo, &options)?;
    let mut seen = BTreeSet::new();
    for (oid, commit) in &values {
        let marker = sides.as_ref().map_or("", |(left, right)| {
            if left.contains_key(oid) {
                "<"
            } else if right.contains_key(oid) {
                ">"
            } else {
                ""
            }
        });
        let mut line = format!("{marker}{}", oid.to_hex());
        seen.insert(*oid);
        if options.parents {
            for parent in &commit.parents {
                line.push(' ');
                line.push_str(&parent.to_hex());
            }
        }
        if options.children
            && let Some(children) = children.get(oid)
        {
            for child in children {
                line.push(' ');
                line.push_str(&child.to_hex());
            }
        }
        println!("{line}");
    }
    for oid in boundaries {
        let mut line = format!("-{oid}");
        if options.parents {
            let commit = ori_core::revision::read_commit(&repo, oid)?;
            for parent in commit.parents {
                line.push(' ');
                line.push_str(&parent.to_hex());
            }
        }
        println!("{line}");
    }
    if options.objects {
        if let Some(objects) = &bitmap_objects {
            for oid in objects {
                if seen.insert(*oid) {
                    println!("{oid}");
                }
            }
        } else {
            let max_depth = ori_core::config::max_tree_depth(&Config::read_all(Some(&repo))?);
            for mut oid in non_commit_tips(&repo, &options)? {
                loop {
                    let object = repo.read_object(&oid)?;
                    match object.kind {
                        ori_core::object::ObjectKind::Tag => {
                            let tag = ori_core::object::typed::Tag::parse(&object.data, repo.hash)?;
                            if seen.insert(oid) {
                                if options.no_object_names {
                                    println!("{oid}");
                                } else {
                                    println!("{oid} {}", String::from_utf8_lossy(&tag.name));
                                }
                            }
                            oid = tag.object;
                        }
                        ori_core::object::ObjectKind::Tree => {
                            append_tree_objects(
                                &repo,
                                oid,
                                "",
                                options.no_object_names,
                                max_depth,
                                &mut seen,
                            )?;
                            break;
                        }
                        ori_core::object::ObjectKind::Blob => {
                            if seen.insert(oid) {
                                if options.no_object_names {
                                    println!("{oid}");
                                } else {
                                    println!("{oid} ");
                                }
                            }
                            break;
                        }
                        ori_core::object::ObjectKind::Commit => break,
                    }
                }
            }
            for (_, commit) in &values {
                append_tree_objects(
                    &repo,
                    commit.tree,
                    "",
                    options.no_object_names,
                    max_depth,
                    &mut seen,
                )?;
            }
        }
    }
    Ok(())
}

fn boundary_commits(
    repo: &Repository,
    options: &WalkOptions,
    values: &[(ObjectId, Commit)],
) -> Result<Vec<ObjectId>> {
    let mut excluded = BTreeSet::new();
    for name in &options.excludes {
        if let Some(revision) = name.strip_prefix("@parents:") {
            let commit = ori_core::revision::read_commit(repo, resolve_commit(repo, revision)?)?;
            for parent in commit.parents {
                excluded.extend(
                    ori_core::revision::reachable_commits(repo, &[parent], false)?.into_keys(),
                );
            }
        } else if let Some(rest) = name.strip_prefix("@parent:") {
            let (revision, parent) = rest
                .rsplit_once(':')
                .ok_or_else(|| usage("invalid parent range"))?;
            let parent = parent
                .parse::<usize>()
                .map_err(|_| usage("invalid parent number"))?;
            let commit = ori_core::revision::read_commit(repo, resolve_commit(repo, revision)?)?;
            let oid = *commit
                .parents
                .get(parent.saturating_sub(1))
                .ok_or_else(|| Error::fatal("no such parent"))?;
            excluded
                .extend(ori_core::revision::reachable_commits(repo, &[oid], false)?.into_keys());
        } else {
            excluded.extend(
                ori_core::revision::reachable_commits(repo, &[resolve_commit(repo, name)?], false)?
                    .into_keys(),
            );
        }
    }
    let mut boundary = BTreeSet::new();
    for (_, commit) in values {
        boundary.extend(
            commit
                .parents
                .iter()
                .filter(|parent| excluded.contains(parent))
                .copied(),
        );
    }
    Ok(boundary.into_iter().collect())
}

fn append_tree_objects(
    repo: &Repository,
    tree_oid: ObjectId,
    path: &str,
    no_object_names: bool,
    max_depth: usize,
    seen: &mut BTreeSet<ObjectId>,
) -> Result<()> {
    if seen.insert(tree_oid) {
        if no_object_names {
            println!("{tree_oid}");
        } else {
            println!("{tree_oid} {path}");
        }
    }
    let tree = ori_core::object::typed::Tree::parse(&repo.read_object(&tree_oid)?.data, repo.hash)?;
    for entry in tree.entries {
        let name = String::from_utf8_lossy(&entry.name);
        let entry_path = if path.is_empty() {
            name.into_owned()
        } else {
            format!("{path}/{name}")
        };
        if entry.mode & 0o170000 == 0o040000 {
            if entry_path.matches('/').count() >= max_depth {
                return Err(Error::fatal("exceeded maximum allowed tree depth"));
            }
            append_tree_objects(
                repo,
                entry.oid,
                &entry_path,
                no_object_names,
                max_depth,
                seen,
            )?;
        } else if entry.mode & 0o170000 != 0o160000 && seen.insert(entry.oid) {
            if no_object_names {
                println!("{}", entry.oid);
            } else {
                println!("{} {entry_path}", entry.oid);
            }
        }
    }
    Ok(())
}

#[derive(Clone)]
struct MailmapRule {
    canonical_name: Option<String>,
    canonical_email: Option<String>,
    old_name: Option<String>,
    old_email: String,
}

fn load_mailmap(repo: &Repository, config: &Config) -> Result<Vec<MailmapRule>> {
    let mut contents = Vec::new();
    if let Some(root) = &repo.worktree {
        let path = root.join(".mailmap");
        if std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_file()) {
            contents.extend(std::fs::read(path)?);
            contents.push(b'\n');
        }
    }
    if let Some(file) = config.value("mailmap.file") {
        let path = PathBuf::from(file);
        let path = if path.is_absolute() {
            path
        } else {
            repo.worktree
                .as_deref()
                .unwrap_or(&repo.common_dir)
                .join(path)
        };
        if let Ok(data) = std::fs::read(path) {
            contents.extend(data);
            contents.push(b'\n');
        }
    }
    if let Some(blob) = config.value("mailmap.blob") {
        let oid = ori_core::revision::resolve(repo, blob)?;
        let object = repo.read_object(&oid)?;
        if object.kind != ori_core::object::ObjectKind::Blob {
            return Err(Error::fatal("mailmap.blob must name a blob"));
        }
        contents.extend(object.data);
        contents.push(b'\n');
    }
    let text = String::from_utf8_lossy(&contents);
    Ok(text.lines().filter_map(parse_mailmap_rule).collect())
}

fn parse_mailmap_rule(line: &str) -> Option<MailmapRule> {
    let line = line.split('#').next()?.trim();
    if line.is_empty() {
        return None;
    }
    let mut addresses = Vec::<(usize, usize, String)>::new();
    let mut start = 0;
    while let Some(open) = line[start..].find('<') {
        let open = start + open;
        let close = line[open + 1..].find('>')? + open + 1;
        addresses.push((open, close + 1, line[open + 1..close].trim().to_owned()));
        start = close + 1;
    }
    match addresses.as_slice() {
        [(open, _, old_email)] => Some(MailmapRule {
            canonical_name: nonempty(line[..*open].trim()),
            canonical_email: None,
            old_name: None,
            old_email: old_email.clone(),
        }),
        [
            (first_open, first_end, canonical_email),
            (second_open, _, old_email),
        ] => Some(MailmapRule {
            canonical_name: nonempty(line[..*first_open].trim()),
            canonical_email: nonempty(canonical_email),
            old_name: nonempty(line[*first_end..*second_open].trim()),
            old_email: old_email.clone(),
        }),
        _ => None,
    }
}

fn nonempty(value: &str) -> Option<String> {
    (!value.is_empty()).then(|| value.to_owned())
}

fn map_mailmap(rules: &[MailmapRule], name: &str, email: &str) -> (String, String) {
    for rule in rules.iter().rev() {
        if !rule.old_email.eq_ignore_ascii_case(email)
            || rule
                .old_name
                .as_ref()
                .is_some_and(|old| !old.eq_ignore_ascii_case(name))
        {
            continue;
        }
        return (
            rule.canonical_name
                .clone()
                .unwrap_or_else(|| name.to_owned()),
            rule.canonical_email
                .clone()
                .unwrap_or_else(|| email.to_owned()),
        );
    }
    (name.to_owned(), email.to_owned())
}

fn decorations_for(
    repo: &Repository,
    oid: ObjectId,
    refs: &BTreeMap<String, ObjectId>,
    style: &str,
) -> Result<Vec<String>> {
    let short = style != "full";
    let branch = ori_core::commit::head_branch(repo);
    let head = repo.resolve_ref("HEAD").ok() == Some(oid);
    let mut values = Vec::new();
    if head && !refs.is_empty() {
        if let Some(branch) = branch.as_deref() {
            let full = format!("refs/heads/{branch}");
            if refs.get(&full) == Some(&oid) {
                values.push(format!("HEAD -> {}", branch));
            } else {
                values.push("HEAD".into());
            }
        } else {
            values.push("HEAD".into());
        }
    }
    for name in refs
        .iter()
        .filter_map(|(name, target)| (*target == oid).then_some(name))
    {
        if head
            && branch
                .as_deref()
                .is_some_and(|branch| name == &format!("refs/heads/{branch}"))
        {
            continue;
        }
        let value = if name.starts_with("refs/tags/") {
            format!(
                "tag: {}",
                if short {
                    name.trim_start_matches("refs/tags/")
                } else {
                    name
                }
            )
        } else if short {
            name.strip_prefix("refs/heads/")
                .or_else(|| name.strip_prefix("refs/remotes/"))
                .unwrap_or(name)
                .to_owned()
        } else {
            name.clone()
        };
        values.push(value);
    }
    Ok(values)
}

fn graph_prefix(
    lanes: &[ObjectId],
    target: usize,
    width: usize,
    first: bool,
    pending_slashes: &BTreeSet<usize>,
    spread_pending: bool,
) -> Vec<u8> {
    let mut prefix = Vec::with_capacity(width * 2);
    for index in 0..width {
        if first && index == target {
            prefix.extend_from_slice(b"* ");
        } else if index < lanes.len() {
            prefix.extend_from_slice(b"| ");
        } else {
            prefix.extend_from_slice(b"  ");
        }
    }
    for &start in pending_slashes {
        let end = if spread_pending {
            lanes.len()
        } else {
            start + 1
        };
        for lane in start..end {
            if lane < width && lane != target {
                prefix[lane * 2] = if lane > target { b'\\' } else { b'/' };
            }
        }
    }
    prefix
}

fn graph_edge_transition(edge: &mut [u8], from: usize, to: usize) {
    let width = edge.len() / 2;
    if from >= width || to >= width {
        return;
    }
    if from == to {
        edge[from * 2] = b'|';
    }
    if to > from {
        for column in from..to {
            edge[column * 2 + 1] = b'\\';
        }
    } else if to < from {
        for column in to..from {
            edge[column * 2 + 1] = b'/';
        }
    }
}

fn write_colored_graph_line(output: &mut Vec<u8>, line: &[u8], colors: &[String]) {
    if colors.is_empty() {
        output.extend_from_slice(line);
        return;
    }
    for (index, byte) in line.iter().copied().enumerate() {
        if byte == b' ' || byte == b'*' {
            output.push(byte);
            continue;
        }
        let lane = if matches!(byte, b'-' | b'.') {
            index.div_ceil(2) + 1
        } else {
            index.div_ceil(2)
        };
        if let Some(sequence) = color_sequence(&colors[lane % colors.len()]) {
            output.extend_from_slice(sequence.as_bytes());
            output.push(byte);
            output.extend_from_slice(b"\x1b[m");
        } else {
            output.push(byte);
        }
    }
}

struct GraphRenderContext<'a> {
    visible: &'a BTreeSet<ObjectId>,
    include_unshown_parents: bool,
    pending_slashes: &'a mut BTreeSet<usize>,
    colors: Option<&'a [String]>,
}

fn render_graph_commit(
    output: &mut Vec<u8>,
    lanes: &mut Vec<ObjectId>,
    oid: ObjectId,
    commit: &Commit,
    rendered: &[u8],
    context: GraphRenderContext<'_>,
) {
    let GraphRenderContext {
        visible,
        include_unshown_parents,
        pending_slashes,
        colors,
    } = context;
    let parents = commit
        .parents
        .iter()
        .filter(|parent| visible.contains(parent))
        .copied()
        .collect::<Vec<_>>();
    let lane = lanes
        .iter()
        .position(|item| *item == oid)
        .unwrap_or_else(|| {
            lanes.push(oid);
            lanes.len() - 1
        });
    let width = if include_unshown_parents {
        lanes
            .len()
            .saturating_add(usize::from(commit.parents.len() > 1))
            .max(commit.parents.len() + lane)
            .max(lane + 1)
            .max(
                pending_slashes
                    .iter()
                    .filter(|slash_lane| **slash_lane != lane)
                    .map(|lane| lane + 2)
                    .max()
                    .unwrap_or(0),
            )
    } else {
        lanes.len().max(parents.len()).max(lane + 1)
    };
    let previous_slashes = if include_unshown_parents {
        std::mem::take(pending_slashes)
    } else {
        BTreeSet::new()
    };
    let mut first_line = true;
    for line in rendered.split_inclusive(|byte| *byte == b'\n') {
        let mut prefix = graph_prefix(
            lanes,
            lane,
            width,
            first_line,
            &previous_slashes,
            include_unshown_parents && commit.parents.len() > 1,
        );
        if first_line
            && lane == 0
            && parents.len() == 1
            && lanes.iter().position(|item| *item == parents[0]) == Some(1)
        {
            prefix[2] = b'/';
        }
        if first_line && parents.len() > 2 {
            let marker = lane * 2;
            let dashes = if parents.len() == 3 {
                1
            } else {
                parents.len() - 1
            };
            let last = marker + dashes + 1;
            if last < prefix.len() {
                prefix[marker + 1..last].fill(b'-');
                prefix[last] = b'.';
            }
        }
        if let Some(colors) = colors {
            write_colored_graph_line(output, &prefix, colors);
        } else {
            output.extend_from_slice(&prefix);
        }
        output.extend_from_slice(line);
        first_line = false;
    }
    if !rendered.is_empty() && !rendered.ends_with(b"\n") {
        output.push(b'\n');
    }
    if rendered.is_empty() {
        return;
    }
    let old_lanes = lanes.clone();
    let mut next = lanes.clone();
    if lane < next.len() {
        next.remove(lane);
    }
    let lane_parents = if include_unshown_parents {
        &commit.parents
    } else {
        &parents
    };
    for (offset, parent) in lane_parents.iter().enumerate() {
        if !next.contains(parent) {
            next.insert((lane + offset).min(next.len()), *parent);
        }
    }
    let joined = parents.len() <= 1
        && parents
            .first()
            .and_then(|parent| old_lanes.iter().position(|item| item == parent))
            .is_some_and(|parent_lane| parent_lane != lane);
    let is_merge = if include_unshown_parents {
        commit.parents.len() > 1
    } else {
        parents.len() > 1
    };
    let mut pending_after_commit = Vec::new();
    if is_merge || joined {
        let parent_count = if include_unshown_parents {
            commit.parents.len()
        } else {
            parents.len()
        };
        let edge_width = old_lanes
            .len()
            .max(next.len())
            .max(parent_count + lane)
            .max(lane + 1);
        let mut edge = vec![b' '; edge_width * 2];
        for col in 0..edge_width {
            if col < lane {
                edge[col * 2] = b'|';
            }
        }
        if is_merge && include_unshown_parents {
            for (source, old_oid) in old_lanes.iter().enumerate() {
                if *old_oid == oid {
                    for (parent_index, parent) in commit.parents.iter().enumerate() {
                        let existing_lane = next.iter().position(|item| item == parent);
                        let destination = existing_lane
                            .filter(|parent_lane| parent_index == 0 || *parent_lane > lane)
                            .unwrap_or(lane + parent_index);
                        graph_edge_transition(&mut edge, source, destination);
                        if parent_index > 0 {
                            pending_after_commit.push(destination);
                        }
                    }
                } else if let Some(destination) = next.iter().position(|item| item == old_oid) {
                    graph_edge_transition(&mut edge, source, destination);
                }
            }
        } else if is_merge {
            edge[lane * 2] = b'|';
            if let Some(first_parent) = parents.first()
                && let Some(parent_lane) = next.iter().position(|item| item == first_parent)
                && parent_lane != lane
            {
                let connector = lane * 2 + 1;
                if connector < edge.len() {
                    edge[connector] = if parent_lane > lane { b'\\' } else { b'/' };
                }
            }
            for parent in parents.iter().skip(1) {
                if let Some(col) = next.iter().position(|item| item == parent) {
                    let index = if col > lane { col * 2 - 1 } else { col * 2 };
                    edge[index] = if col > lane { b'\\' } else { b'/' };
                }
            }
        } else if let Some(parent) = parents.first()
            && let Some(parent_lane) = next.iter().position(|item| item == parent)
        {
            edge[parent_lane * 2] = b'|';
            let old_parent_lane = old_lanes
                .iter()
                .position(|item| item == parent)
                .unwrap_or(parent_lane);
            let connector = if old_parent_lane > lane {
                lane * 2 + 1
            } else {
                lane * 2 - 1
            };
            if connector < edge.len() {
                edge[connector] = b'/';
            }
        }
        if let Some(colors) = colors {
            write_colored_graph_line(output, &edge, colors);
            output.push(b'\n');
        } else {
            output.extend_from_slice(&edge);
            output.push(b'\n');
        }
    }
    if include_unshown_parents {
        pending_slashes.extend(pending_after_commit);
    }
    *lanes = next;
}

pub fn log(mut parsed: ParsedArgs, show: bool) -> Result<()> {
    let repo = Repository::discover()?;
    if parsed.is_set("dd") && !parsed.is_set("patch") && !parsed.is_set("no-patch") {
        let patch = super::options::ParsedOption {
            name: "patch".into(),
            value: None,
            negated: false,
        };
        parsed.options.push(patch.clone());
        parsed.ordered.push(ParsedToken::Option(patch));
    }
    let tag_header = if show {
        show_tag_header(&repo, &parsed)?
    } else {
        Vec::new()
    };
    if show && let Some(bytes) = show_non_commit_objects(&repo, &parsed)? {
        io::stdout().write_all(&bytes)?;
        return Ok(());
    }
    let mut options = parse_walk_arguments(&parsed, true, Some(&repo))?;
    let config = Config::read_all(Some(&repo))?;
    options.follow = parsed.boolean("follow").unwrap_or_else(|| {
        config
            .value("log.follow")
            .is_some_and(ori_core::config::is_true)
    });
    if !options.line_ranges.is_empty() {
        if !options.paths.is_empty() {
            return Err(Error::fatal("cannot be used with pathspec"));
        }
        if options.follow {
            return Err(Error::fatal("-L and --follow are incompatible"));
        }
        if let Some(name) = ["stat", "numstat", "shortstat", "dirstat"]
            .into_iter()
            .find(|name| parsed.is_set(name))
        {
            return Err(Error::fatal(format!("{name} does not yet support -L")));
        }
        if parsed.is_set("full-diff") {
            return Err(Error::fatal("--full-diff does not yet support -L"));
        }
        if options
            .line_ranges
            .iter()
            .any(|range| range.starts_with("--"))
        {
            return Err(Error::fatal("invalid -L range"));
        }
        options.paths = options
            .line_ranges
            .iter()
            .map(|spec| line_range_path(spec).map(str::to_owned))
            .collect::<Result<Vec<_>>>()?;
        options.paths.sort();
        options.paths.dedup();
        if !parsed.is_set("no-patch") && !parsed.is_set("no-patch-short") && !parsed.is_set("patch")
        {
            let patch = super::options::ParsedOption {
                name: "patch".into(),
                value: None,
                negated: false,
            };
            parsed.options.push(patch.clone());
            parsed.ordered.push(ParsedToken::Option(patch));
        }
    }
    if show && options.excludes.is_empty() {
        options.no_walk = Some(true);
    }
    if options.date_format.is_none() {
        options.date_format = config.value("log.date").map(str::to_owned);
    }
    if !options.abbrev_commit {
        options.abbrev_commit = config
            .value("log.abbrevcommit")
            .is_some_and(ori_core::config::is_true);
    }
    if options.use_mailmap.is_none() {
        options.use_mailmap = Some(
            config
                .value("log.mailmap")
                .is_some_and(ori_core::config::is_true),
        );
    }
    if parsed.boolean("decorate").is_none() {
        options.decorate_style = config
            .value("log.decorate")
            .map(str::to_owned)
            .or(Some("auto".into()));
        options.decorate = options
            .decorate_style
            .as_deref()
            .is_some_and(|style| !matches!(style, "no" | "false" | "off" | "auto"));
    } else if options
        .decorate_style
        .as_deref()
        .is_some_and(|style| matches!(style, "no" | "false" | "off" | "auto"))
    {
        options.decorate = false;
    }
    if options.color.is_none() {
        options.color = config
            .value("color.log")
            .or_else(|| config.value("color.ui"))
            .map(str::to_owned);
    }
    if config.value("log.initialdecorationset") == Some("all") {
        options.decorate_all_refs = true;
    }
    if let Some(pretty) = options.pretty.as_deref() {
        options.pretty = Some(resolve_pretty_format(&repo, pretty)?);
    }
    let mut values = walk(&repo, &options)?;
    let mut line_ranges_by_commit = BTreeMap::new();
    if !options.line_ranges.is_empty() {
        let (filtered, ranges) = line_log_filter(&repo, values, &options.line_ranges)?;
        values = filtered;
        line_ranges_by_commit = ranges;
    }
    let sides = left_right_sets(&repo, &options)?;
    let all_refs = if options.decorate && !options.no_decorate {
        repo.enumerate_refs()?
    } else {
        BTreeMap::new()
    };
    let mut refs = BTreeMap::new();
    let config_excludes = config
        .get_all("log.excludeDecoration")
        .into_iter()
        .map(|entry| entry.value_or_true().to_owned())
        .collect::<Vec<_>>();
    for (name, oid) in all_refs {
        let in_default_set = options.decorate_all_refs
            || name.starts_with("refs/heads/")
            || name.starts_with("refs/remotes/")
            || name.starts_with("refs/tags/")
            || name.starts_with("refs/stash");
        let requested = options.decorate_refs.is_empty()
            || options
                .decorate_refs
                .iter()
                .any(|pattern| ref_name_matches(pattern, &name));
        let config_excluded = if options.decorate_refs.is_empty() {
            config_excludes
                .iter()
                .any(|pattern| ref_name_matches(pattern, &name))
        } else {
            false
        };
        let excluded = options
            .decorate_excludes
            .iter()
            .any(|pattern| ref_name_matches(pattern, &name));
        if (in_default_set && requested || !options.decorate_refs.is_empty() && requested)
            && !config_excluded
            && !excluded
        {
            refs.insert(name, oid);
        }
    }
    let now = now_timestamp();
    let default_abbreviation = repo.abbreviation_length()?;
    let abbreviation = options.abbrev_commit.then_some(default_abbreviation);
    let mut diff_options = crate::cmd::diff::log_render_options(&parsed, show)?;
    if let Some(diff_options) = &mut diff_options {
        diff_options.set_default_abbreviation(default_abbreviation);
    }
    let numeric_line_ranges = !options.line_ranges.is_empty()
        && options.line_ranges.iter().all(|spec| {
            let Some((range, _)) = spec.rsplit_once(':') else {
                return false;
            };
            range.split(',').all(|part| {
                part.is_empty()
                    || part
                        .trim_start_matches(['+', '-'])
                        .chars()
                        .all(|digit| digit.is_ascii_digit())
            })
        });
    if numeric_line_ranges
        && !parsed.is_set("unified")
        && let Some(diff_options) = &mut diff_options
    {
        diff_options.set_context(0);
    }
    let mut output = tag_header;
    let mut source_by_commit = BTreeMap::<ObjectId, String>::new();
    if options.source {
        let roots = if options.all {
            let mut roots = repo.enumerate_refs()?.into_iter().collect::<Vec<_>>();
            roots.push(("HEAD".to_owned(), resolve_commit(&repo, "HEAD")?));
            roots
        } else if options.includes.is_empty() {
            vec![("HEAD".to_owned(), resolve_commit(&repo, "HEAD")?)]
        } else {
            options
                .includes
                .iter()
                .filter_map(|name| {
                    resolve_commit(&repo, name)
                        .ok()
                        .map(|oid| (name.clone(), oid))
                })
                .collect()
        };
        for (name, root) in roots {
            for oid in ori_core::revision::reachable_commits(&repo, &[root], options.first_parent)?
                .into_keys()
            {
                source_by_commit.entry(oid).or_insert_with(|| name.clone());
            }
        }
    }
    let mailmap = load_mailmap(&repo, &config)?;
    let pretty = options.pretty.as_deref().unwrap_or("medium");
    let empty_format = ["format", "pretty"].into_iter().any(|name| {
        parsed
            .value(name)
            .is_some_and(|value| value.to_str() == Some(""))
    });
    let mut graph_lanes = Vec::<ObjectId>::new();
    let mut graph_pending_slashes = BTreeSet::<usize>::new();
    let visible_commits = values.iter().map(|(oid, _)| *oid).collect::<BTreeSet<_>>();
    let mut children_by_parent = BTreeMap::<ObjectId, Vec<ObjectId>>::new();
    for (child, commit) in &values {
        for parent in &commit.parents {
            if visible_commits.contains(parent) {
                children_by_parent.entry(*parent).or_default().push(*child);
            }
        }
    }
    for children in children_by_parent.values_mut() {
        children.sort();
    }
    for (commit_index, (oid, commit)) in values.iter().enumerate() {
        if commit_index > 0 && !options.graph {
            if pretty.is_empty() || pretty.starts_with("format:") || pretty.starts_with("tformat:")
            {
                if !output.ends_with(b"\n") {
                    output.push(b'\n');
                }
            } else if pretty != "oneline" && pretty != "reference" && !output.ends_with(b"\n\n") {
                if output.ends_with(b"\n") {
                    output.push(b'\n');
                } else {
                    output.extend_from_slice(b"\n\n");
                }
            }
        }
        let marker = sides.as_ref().map_or("", |(left, right)| {
            if left.contains_key(oid) {
                "<"
            } else if right.contains_key(oid) {
                ">"
            } else {
                ""
            }
        });
        let merge_mode = options.diff_merges.unwrap_or_else(|| {
            if options.first_parent || (show && parsed.is_set("stat")) {
                MergeDiffMode::FirstParent
            } else {
                MergeDiffMode::Off
            }
        });
        let merge_parent = (commit.parents.len() > 1 && merge_mode == MergeDiffMode::Separate)
            .then(|| commit.parents[0]);
        let decorations = decorations_for(
            &repo,
            *oid,
            &refs,
            options.decorate_style.as_deref().unwrap_or("short"),
        )?;
        let graph_palette = config.value("log.graphcolors").map(|value| {
            value
                .split(',')
                .map(|color| color.trim().to_owned())
                .collect::<Vec<_>>()
        });
        let graph_colors = (options.color.as_deref() == Some("always"))
            .then_some(graph_palette.as_deref())
            .flatten();
        let mut rendered = Vec::new();
        let source = source_by_commit.get(oid).map(String::as_str).unwrap_or("");
        render_commit(
            &mut rendered,
            &repo,
            *oid,
            commit,
            pretty,
            abbreviation,
            default_abbreviation,
            merge_parent,
            decorations.clone(),
            now,
            &options,
            &mailmap,
            source,
            &children_by_parent,
        )?;
        if empty_format {
            rendered.clear();
        }
        if options.graph {
            // A limited, unfiltered walk still needs lanes for parents just
            // beyond the output boundary so continuation rows stay aligned.
            let include_unshown_parents = options.paths.is_empty()
                && options.excludes.is_empty()
                && options.max_count.is_some();
            render_graph_commit(
                &mut output,
                &mut graph_lanes,
                *oid,
                commit,
                &rendered,
                GraphRenderContext {
                    visible: &visible_commits,
                    include_unshown_parents,
                    pending_slashes: &mut graph_pending_slashes,
                    colors: graph_colors,
                },
            );
        } else {
            output.extend_from_slice(marker.as_bytes());
            output.extend_from_slice(&rendered);
        }
        if !options.graph
            && !empty_format
            && (pretty.starts_with("tformat:")
                || (!pretty.starts_with("format:") && !output.ends_with(b"\n")))
        {
            output.push(b'\n');
        }
        let mut commit_output_start = output.len().saturating_sub(rendered.len());
        if let Some(diff_options) = &diff_options {
            let mut paths = options
                .paths
                .iter()
                .map(|path| path.as_bytes().to_vec())
                .collect::<Vec<_>>();
            if paths.is_empty()
                && !options.pickaxe_all
                && let Some((regex, needle)) = &options.pickaxe
            {
                paths = pickaxe_matching_paths(
                    &repo,
                    *oid,
                    commit,
                    *regex,
                    needle,
                    options.pickaxe_regex,
                    options.first_parent,
                )?
                .into_iter()
                .collect();
            }
            let mut render_options = diff_options.clone();
            let merge_mode = if !render_options.is_patch_format()
                && matches!(
                    merge_mode,
                    MergeDiffMode::Combined | MergeDiffMode::DenseCombined
                ) {
                MergeDiffMode::FirstParent
            } else {
                merge_mode
            };
            match merge_mode {
                MergeDiffMode::Combined => render_options.set_combined(false),
                MergeDiffMode::DenseCombined => render_options.set_combined(true),
                _ => {}
            }
            if commit.parents.len() > 1 && merge_mode == MergeDiffMode::Separate {
                for parent_index in 0..commit.parents.len() {
                    if parent_index > 0 {
                        if !output.ends_with(b"\n\n") {
                            output.push(b'\n');
                        }
                        let mut repeated = Vec::new();
                        render_commit(
                            &mut repeated,
                            &repo,
                            *oid,
                            commit,
                            pretty,
                            abbreviation,
                            default_abbreviation,
                            Some(commit.parents[parent_index]),
                            decorations.clone(),
                            now,
                            &options,
                            &mailmap,
                            source,
                            &children_by_parent,
                        )?;
                        output.extend_from_slice(&repeated);
                        if !output.ends_with(b"\n") {
                            output.push(b'\n');
                        }
                        commit_output_start = output.len().saturating_sub(repeated.len());
                    }
                    let mut diff = crate::cmd::diff::render_commit_diff_parent(
                        &repo,
                        commit,
                        &render_options,
                        &paths,
                        parent_index,
                    )?;
                    if diff_options.patch
                        && let Some(ranges) = line_ranges_by_commit.get(oid)
                    {
                        diff = filter_line_log_patch(&diff, ranges);
                    }
                    if !diff.is_empty() {
                        if output.len() > commit_output_start && !output.ends_with(b"\n\n") {
                            output.push(b'\n');
                        }
                        output.extend_from_slice(&diff);
                    }
                }
                continue;
            }
            let mut diff = Vec::new();
            if commit.parents.len() > 1 && merge_mode == MergeDiffMode::Off {
                // Git does not show merge diffs in ordinary log output.
            } else if commit.parents.len() > 1
                && matches!(
                    merge_mode,
                    MergeDiffMode::Combined | MergeDiffMode::DenseCombined
                )
            {
                diff =
                    crate::cmd::diff::render_commit_diff(&repo, commit, &render_options, &paths)?;
            } else if commit.parents.len() > 1 && merge_mode == MergeDiffMode::Separate {
                for parent_index in 0..commit.parents.len() {
                    diff.extend(crate::cmd::diff::render_commit_diff_parent(
                        &repo,
                        commit,
                        &render_options,
                        &paths,
                        parent_index,
                    )?);
                }
            } else {
                diff =
                    crate::cmd::diff::render_commit_diff(&repo, commit, &render_options, &paths)?;
            }
            if (empty_format || pretty.is_empty() || pretty == "format:" || pretty == "tformat:")
                && diff.starts_with(b"\n")
            {
                diff.remove(0);
            }
            if diff_options.patch
                && let Some(ranges) = line_ranges_by_commit.get(oid)
            {
                diff = filter_line_log_patch(&diff, ranges);
            }
            if !diff.is_empty() {
                if output.len() > commit_output_start
                    && !output.ends_with(b"\n\n")
                    && (diff_options.patch || diff.starts_with(b":") || pretty != "oneline")
                {
                    output.push(b'\n');
                }
                output.extend_from_slice(&diff);
            }
        }
        if show
            && commit.parents.len() > 1
            && merge_mode == MergeDiffMode::Off
            && !empty_format
            && pretty != "oneline"
            && !pretty.starts_with("format:")
            && !pretty.starts_with("tformat:")
        {
            while output.ends_with(b"\n\n\n") {
                output.pop();
            }
            if output.ends_with(b"\n") && !output.ends_with(b"\n\n") {
                output.push(b'\n');
            }
        }
    }
    if options.graph && pretty.starts_with("format:") && output.ends_with(b"\n") {
        output.pop();
    }
    if log_color_enabled(&parsed, &repo)? {
        output = colorize_log_headers(output);
    }
    if let Some(path) = diff_options
        .as_ref()
        .and_then(|options| options.output.as_ref())
    {
        ori_core::config::write_lockfile(path, &output)?;
    } else {
        io::stdout().write_all(&output)?;
    }
    Ok(())
}

#[derive(Clone)]
struct LineTrack {
    path: String,
    start: usize,
    end: usize,
}

fn line_range_path(spec: &str) -> Result<&str> {
    spec.rsplit_once(':')
        .map(|(_, path)| path)
        .filter(|path| !path.is_empty())
        .ok_or_else(|| Error::fatal("argument not .start,end:file"))
}

fn file_at_commit(repo: &Repository, oid: ObjectId, path: &str) -> Result<Option<Vec<u8>>> {
    let Ok(blob) = ori_core::revision::resolve(repo, &format!("{}:{path}", oid.to_hex())) else {
        return Ok(None);
    };
    let object = repo.read_object(&blob)?;
    Ok((object.kind == ori_core::object::ObjectKind::Blob).then_some(object.data))
}

fn split_file_lines(data: &[u8]) -> Vec<Vec<u8>> {
    if data.is_empty() {
        return Vec::new();
    }
    let mut lines = data
        .split(|byte| *byte == b'\n')
        .map(<[u8]>::to_vec)
        .collect::<Vec<_>>();
    if data.ends_with(b"\n") {
        lines.pop();
    }
    lines
}

fn find_range_line(lines: &[Vec<u8>], token: &str, from: usize) -> Result<usize> {
    let pattern = token.strip_prefix('^').unwrap_or(token);
    let pattern = pattern
        .strip_prefix('/')
        .and_then(|value| value.strip_suffix('/'))
        .unwrap_or(pattern);
    for (index, line) in lines.iter().enumerate().skip(from) {
        let text = String::from_utf8_lossy(line);
        if regex_match(pattern, &text, false, false)? {
            return Ok(index);
        }
    }
    Err(Error::fatal(format!(
        "no match for {:?} in line range",
        token
    )))
}

fn initial_line_track(repo: &Repository, oid: ObjectId, spec: &str) -> Result<LineTrack> {
    let (range, path) = spec
        .rsplit_once(':')
        .ok_or_else(|| Error::fatal("argument not .start,end:file"))?;
    if path.is_empty() || range.is_empty() {
        return Err(Error::fatal("argument not .start,end:file"));
    }
    let data = file_at_commit(repo, oid, path)?
        .ok_or_else(|| Error::fatal(format!("There is no path {path} in the commit")))?;
    let lines = split_file_lines(&data);
    let (start, end) = if let Some(function) = range.strip_prefix(':') {
        let start = find_range_line(&lines, function, 0)?;
        let end = lines
            .iter()
            .enumerate()
            .skip(start + 1)
            .find_map(|(index, line)| {
                let text = String::from_utf8_lossy(line);
                (text.contains('(') && !text.trim_start().starts_with('#')).then_some(index)
            })
            .unwrap_or(lines.len());
        (start, end.max(start + 1))
    } else {
        let (start_text, end_text) = range.split_once(',').unwrap_or((range, ""));
        let start = if start_text.is_empty() {
            0
        } else if start_text.starts_with('/') || start_text.starts_with("^/") {
            find_range_line(&lines, start_text, 0)?
        } else {
            let line = start_text
                .parse::<usize>()
                .map_err(|_| Error::fatal("argument not .start,end:file"))?;
            if line == 0 || line > lines.len() {
                return Err(Error::fatal(format!(
                    "file {path} has only {} lines",
                    lines.len()
                )));
            }
            line - 1
        };
        let end = if end_text.is_empty() {
            lines.len()
        } else if end_text.starts_with('+') || end_text.starts_with('-') {
            let offset = end_text
                .parse::<isize>()
                .map_err(|_| Error::fatal("argument not .start,end:file"))?;
            (start as isize + offset + 1).clamp(0, lines.len() as isize) as usize
        } else if end_text.starts_with('/') || end_text.starts_with("^/") {
            find_range_line(&lines, end_text, start)?.saturating_add(1)
        } else {
            let line = end_text
                .parse::<usize>()
                .map_err(|_| Error::fatal("argument not .start,end:file"))?;
            if line == 0 {
                return Err(Error::fatal("argument not .start,end:file"));
            }
            line.min(lines.len())
        };
        (start, end.max(start + 1).min(lines.len().max(start + 1)))
    };
    Ok(LineTrack {
        path: path.to_owned(),
        start,
        end,
    })
}

#[derive(Clone, Copy)]
struct LineHunk {
    old_start: usize,
    old_end: usize,
    new_start: usize,
    new_end: usize,
}

fn line_diff_hunks(old: &[Vec<u8>], new: &[Vec<u8>]) -> Vec<LineHunk> {
    let (n, m) = (old.len(), new.len());
    if n.saturating_mul(m) > 25_000_000 {
        let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
        let suffix = old[prefix..]
            .iter()
            .rev()
            .zip(new[prefix..].iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        return (prefix != n || prefix != m)
            .then_some(LineHunk {
                old_start: prefix,
                old_end: n - suffix,
                new_start: prefix,
                new_end: m - suffix,
            })
            .into_iter()
            .collect();
    }
    let width = m + 1;
    let mut lcs = vec![0u32; (n + 1) * width];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i * width + j] = if old[i] == new[j] {
                1 + lcs[(i + 1) * width + j + 1]
            } else {
                lcs[(i + 1) * width + j].max(lcs[i * width + j + 1])
            };
        }
    }
    let mut matches = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if old[i] == new[j] {
            matches.push((i, j));
            i += 1;
            j += 1;
        } else if lcs[(i + 1) * width + j] >= lcs[i * width + j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    matches.push((n, m));
    let (mut old_start, mut new_start) = (0, 0);
    let mut hunks = Vec::new();
    for (old_match, new_match) in matches {
        if old_start != old_match || new_start != new_match {
            hunks.push(LineHunk {
                old_start,
                old_end: old_match,
                new_start,
                new_end: new_match,
            });
        }
        old_start = old_match + 1;
        new_start = new_match + 1;
    }
    hunks
}

fn map_line_position(position: usize, is_end: bool, hunks: &[LineHunk]) -> usize {
    let mut shift = 0isize;
    for hunk in hunks {
        if position < hunk.new_start {
            break;
        }
        if position == hunk.new_start {
            return hunk.old_start;
        }
        if position < hunk.new_end {
            return if is_end { hunk.old_end } else { hunk.old_start };
        }
        if position == hunk.new_end {
            return hunk.old_end;
        }
        shift +=
            (hunk.old_end - hunk.old_start) as isize - (hunk.new_end - hunk.new_start) as isize;
    }
    (position as isize + shift).max(0) as usize
}

type LineLogResult = (Vec<(ObjectId, Commit)>, BTreeMap<ObjectId, Vec<LineTrack>>);

fn line_log_filter(
    repo: &Repository,
    values: Vec<(ObjectId, Commit)>,
    specs: &[String],
) -> Result<LineLogResult> {
    if values.is_empty() {
        return Ok((values, BTreeMap::new()));
    }
    let mut tracks = specs
        .iter()
        .map(|spec| initial_line_track(repo, values[0].0, spec))
        .collect::<Result<Vec<_>>>()?;
    let paths = tracks
        .iter()
        .map(|track| track.path.clone())
        .collect::<BTreeSet<_>>();
    let mut selected = BTreeSet::new();
    let mut ranges_by_commit = BTreeMap::<ObjectId, Vec<LineTrack>>::new();
    for (oid, commit) in &values {
        let mut changes = BTreeMap::new();
        for path in &paths {
            let Some(new_data) = file_at_commit(repo, *oid, path)? else {
                continue;
            };
            let old_data = if let Some(parent) = commit.parents.first() {
                file_at_commit(repo, *parent, path)?.unwrap_or_default()
            } else {
                Vec::new()
            };
            let old_lines = split_file_lines(&old_data);
            let new_lines = split_file_lines(&new_data);
            changes.insert(path.clone(), line_diff_hunks(&old_lines, &new_lines));
        }
        for track in &mut tracks {
            let Some(hunks) = changes.get(&track.path) else {
                continue;
            };
            let touched = hunks.iter().any(|hunk| {
                if hunk.new_start == hunk.new_end {
                    track.start <= hunk.new_start && hunk.new_start <= track.end
                } else {
                    hunk.new_start < track.end && hunk.new_end > track.start
                }
            });
            if touched {
                selected.insert(*oid);
                ranges_by_commit
                    .entry(*oid)
                    .or_default()
                    .push(track.clone());
            }
            track.start = map_line_position(track.start, false, hunks);
            track.end = map_line_position(track.end, true, hunks).max(track.start + 1);
        }
    }
    Ok((
        values
            .into_iter()
            .filter(|(oid, _)| selected.contains(oid))
            .collect(),
        ranges_by_commit,
    ))
}

fn parse_hunk_header(line: &[u8]) -> Option<(usize, usize, usize, usize, &[u8])> {
    let first = line.windows(2).position(|window| window == b"@@")?;
    let second = line[first + 2..]
        .windows(2)
        .position(|window| window == b"@@")?
        + first
        + 2;
    let fields = line[first + 2..second]
        .split(|byte| byte.is_ascii_whitespace())
        .filter(|field| !field.is_empty())
        .collect::<Vec<_>>();
    let parse = |field: &[u8]| {
        let value = field.get(1..)?;
        let (start, count) = value
            .iter()
            .position(|byte| *byte == b',')
            .map_or((value, None), |comma| {
                (&value[..comma], Some(&value[comma + 1..]))
            });
        Some((
            std::str::from_utf8(start).ok()?.parse().ok()?,
            count
                .and_then(|count| std::str::from_utf8(count).ok()?.parse().ok())
                .unwrap_or(1),
        ))
    };
    let (old_start, old_count) = parse(fields.iter().find(|field| field.starts_with(b"-"))?)?;
    let (new_start, new_count) = parse(fields.iter().find(|field| field.starts_with(b"+"))?)?;
    Some((
        old_start,
        old_count,
        new_start,
        new_count,
        &line[second + 2..],
    ))
}

fn trim_line_log_hunk(hunk: &[Vec<u8>], path: &[u8], ranges: &[LineTrack]) -> Option<Vec<Vec<u8>>> {
    let (old_start, _, new_start, _, _suffix) = parse_hunk_header(hunk.first()?)?;
    let mut old_line = old_start;
    let mut new_line = new_start;
    let mut first_old = None;
    let mut first_new = None;
    let mut old_count = 0usize;
    let mut new_count = 0usize;
    let mut body = Vec::new();
    let mut selected_previous = false;
    for line in hunk.iter().skip(1) {
        let marker = *line.first().unwrap_or(&0);
        if marker == b'\\' {
            if selected_previous {
                body.push(line.clone());
            }
            continue;
        }
        let line_number = new_line.saturating_sub(1);
        let selected = ranges.iter().any(|range| {
            range.path.as_bytes() == path && range.start <= line_number && line_number < range.end
        });
        match marker {
            b'+' => {
                selected_previous = selected;
                if selected {
                    first_new.get_or_insert(new_line);
                    new_count += 1;
                    body.push(line.clone());
                }
                new_line += 1;
            }
            b'-' => {
                selected_previous = selected;
                if selected {
                    first_old.get_or_insert(old_line);
                    old_count += 1;
                    body.push(line.clone());
                }
                old_line += 1;
            }
            b' ' => {
                selected_previous = selected;
                if selected {
                    first_old.get_or_insert(old_line);
                    first_new.get_or_insert(new_line);
                    old_count += 1;
                    new_count += 1;
                    body.push(line.clone());
                }
                old_line += 1;
                new_line += 1;
            }
            _ => {
                selected_previous = false;
            }
        }
    }
    if body.is_empty() {
        return None;
    }
    let old_header_start = if old_count == 0 {
        old_start
    } else {
        first_old.unwrap_or(old_start)
    };
    let new_header_start = if new_count == 0 {
        new_start
    } else {
        first_new.unwrap_or(new_start)
    };
    let mut result = vec![
        format!("@@ -{old_header_start},{old_count} +{new_header_start},{new_count} @@\n")
            .into_bytes(),
    ];
    result.extend(body);
    Some(result)
}

fn append_selected_diff_file(
    output: &mut Vec<u8>,
    header: &[Vec<u8>],
    hunks: &[Vec<Vec<u8>>],
    path: &[u8],
    ranges: &[LineTrack],
) {
    let selected = hunks
        .iter()
        .filter_map(|hunk| trim_line_log_hunk(hunk, path, ranges))
        .collect::<Vec<_>>();
    if selected.is_empty() {
        return;
    }
    for line in header {
        output.extend_from_slice(line);
    }
    for hunk in selected {
        for line in hunk {
            output.extend_from_slice(&line);
        }
    }
}

fn filter_line_log_patch(diff: &[u8], ranges: &[LineTrack]) -> Vec<u8> {
    let mut output = Vec::new();
    let mut header = Vec::<Vec<u8>>::new();
    let mut hunks = Vec::<Vec<Vec<u8>>>::new();
    let mut current_hunk = None::<Vec<Vec<u8>>>;
    let mut path = Vec::<u8>::new();
    for line in diff.split_inclusive(|byte| *byte == b'\n') {
        if line.starts_with(b"diff --git ") {
            if !header.is_empty() {
                if let Some(hunk) = current_hunk.take() {
                    hunks.push(hunk);
                }
                append_selected_diff_file(&mut output, &header, &hunks, &path, ranges);
            }
            header.clear();
            hunks.clear();
            current_hunk = None;
            path.clear();
            header.push(line.to_vec());
        } else if line.starts_with(b"+++ b/") || path.is_empty() && line.starts_with(b"--- a/") {
            path = line[6..].strip_suffix(b"\n").unwrap_or(&line[6..]).to_vec();
            header.push(line.to_vec());
        } else if line.starts_with(b"@@ ") {
            if let Some(hunk) = current_hunk.take() {
                hunks.push(hunk);
            }
            current_hunk = Some(vec![line.to_vec()]);
        } else if let Some(hunk) = current_hunk.as_mut() {
            hunk.push(line.to_vec());
        } else {
            header.push(line.to_vec());
        }
    }
    if !header.is_empty() {
        if let Some(hunk) = current_hunk {
            hunks.push(hunk);
        }
        append_selected_diff_file(&mut output, &header, &hunks, &path, ranges);
    }
    output
}

fn show_tag_header(repo: &Repository, parsed: &ParsedArgs) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    let now = now_timestamp();
    let timezone = std::env::var("TZ").unwrap_or_else(|_| "UTC".into());
    for operand in parsed
        .arguments
        .iter()
        .filter(|arg| arg.as_os_str() != "--")
    {
        let Ok(oid) = ori_core::revision::resolve(repo, &operand.to_string_lossy()) else {
            continue;
        };
        let object = repo.read_object(&oid)?;
        if object.kind != ori_core::object::ObjectKind::Tag {
            continue;
        }
        let tag = ori_core::object::typed::Tag::parse(&object.data, repo.hash)?;
        output
            .extend_from_slice(format!("tag {}\n", String::from_utf8_lossy(&tag.name)).as_bytes());
        if let Some(tagger) = tag.tagger {
            output.extend_from_slice(
                format!(
                    "Tagger: {} <{}>\nDate:   {}\n",
                    String::from_utf8_lossy(&tagger.name),
                    String::from_utf8_lossy(&tagger.email),
                    format_date_with_tz(tagger.date, "default", now, &timezone)?
                )
                .as_bytes(),
            );
        }
        output.push(b'\n');
        output.extend_from_slice(&tag.message);
        if !output.ends_with(b"\n") {
            output.push(b'\n');
        }
        output.push(b'\n');
    }
    Ok(output)
}

fn show_non_commit_objects(repo: &Repository, parsed: &ParsedArgs) -> Result<Option<Vec<u8>>> {
    let operands = parsed
        .arguments
        .iter()
        .filter(|arg| arg.as_os_str() != "--")
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    if operands.is_empty() {
        return Ok(None);
    }
    let mut resolved = Vec::new();
    let mut has_non_commit = false;
    for operand in &operands {
        let oid = match ori_core::revision::resolve(repo, operand) {
            Ok(oid) => oid,
            Err(error) if operand.starts_with(':') => return Err(error),
            Err(_) => return Ok(None),
        };
        let object = repo.read_object(&oid)?;
        if object.kind != ori_core::object::ObjectKind::Commit {
            has_non_commit = true;
        }
        resolved.push((operand.clone(), oid, object));
    }
    if !has_non_commit
        || resolved
            .iter()
            .any(|(_, _, object)| object.kind == ori_core::object::ObjectKind::Tag)
    {
        return Ok(None);
    }
    if resolved
        .iter()
        .any(|(_, _, object)| object.kind == ori_core::object::ObjectKind::Commit)
    {
        return Err(Error::fatal(
            "cannot mix commit and non-commit objects in this show invocation",
        ));
    }
    let mut output = Vec::new();
    for (operand, _oid, object) in resolved {
        match object.kind {
            ori_core::object::ObjectKind::Blob => output.extend_from_slice(&object.data),
            ori_core::object::ObjectKind::Tree => {
                let tree = ori_core::object::typed::Tree::parse(&object.data, repo.hash)?;
                output.extend_from_slice(format!("tree {operand}\n\n").as_bytes());
                for entry in tree.entries {
                    output.extend_from_slice(&entry.name);
                    if entry.mode & 0o170000 == 0o040000 {
                        output.push(b'/');
                    }
                    output.push(b'\n');
                }
            }
            ori_core::object::ObjectKind::Tag => {
                output.extend_from_slice(&object.data);
                if !output.ends_with(b"\n") {
                    output.push(b'\n');
                }
            }
            ori_core::object::ObjectKind::Commit => unreachable!(),
        }
    }
    Ok(Some(output))
}

fn log_color_enabled(parsed: &ParsedArgs, repo: &Repository) -> Result<bool> {
    let config = Config::read_all(Some(repo))?;
    let mut choice = None;
    for option in &parsed.options {
        match option.name.as_str() {
            "color" => {
                let value = option
                    .value
                    .as_deref()
                    .and_then(|value| value.to_str())
                    .unwrap_or("always");
                choice = Some(match value.to_ascii_lowercase().as_str() {
                    "always" | "true" | "yes" | "on" => true,
                    "auto" => {
                        io::stdout().is_terminal() || std::env::var_os("GIT_PAGER_IN_USE").is_some()
                    }
                    "never" | "false" | "no" | "off" => false,
                    _ => return Err(Error::fatal(format!("invalid color value: {value}"))),
                });
            }
            "no-color" => choice = Some(false),
            _ => (),
        }
    }
    let enabled = choice.unwrap_or_else(|| match config.value("color.ui").unwrap_or("auto") {
        "always" => true,
        "never" | "false" => false,
        "auto" => io::stdout().is_terminal() || std::env::var_os("GIT_PAGER_IN_USE").is_some(),
        value => is_true(value),
    });
    if std::env::var_os("GIT_PAGER_IN_USE").is_some()
        && config
            .value("color.pager")
            .is_some_and(|value| !is_true(value))
    {
        return Ok(false);
    }
    Ok(enabled)
}

fn colorize_log_headers(output: Vec<u8>) -> Vec<u8> {
    let mut colored = Vec::with_capacity(output.len() + 16);
    let mut at = 0;
    while at < output.len() {
        let end = output[at..]
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(output.len(), |offset| at + offset + 1);
        let line = &output[at..end];
        if line.starts_with(b"commit ") {
            colored.extend_from_slice(b"\x1b[33m");
            colored.extend_from_slice(line);
            if line.ends_with(b"\n") {
                colored.splice(
                    colored.len() - 1..colored.len() - 1,
                    b"\x1b[m".iter().copied(),
                );
            } else {
                colored.extend_from_slice(b"\x1b[m");
            }
        } else {
            colored.extend_from_slice(line);
        }
        at = end;
    }
    colored
}

#[allow(clippy::too_many_arguments)]
fn render_commit(
    output: &mut Vec<u8>,
    repo: &Repository,
    oid: ObjectId,
    commit: &Commit,
    pretty: &str,
    abbreviation: Option<usize>,
    default_abbreviation: usize,
    merge_parent: Option<ObjectId>,
    decorations: Vec<String>,
    now: i64,
    options: &WalkOptions,
    mailmap: &[MailmapRule],
    source: &str,
    children_by_parent: &BTreeMap<ObjectId, Vec<ObjectId>>,
) -> Result<()> {
    let full = oid.to_hex();
    let short = abbreviation.map_or_else(
        || full.clone(),
        |length| full[..length.min(full.len())].to_owned(),
    );
    let short_hash = full[..default_abbreviation.min(full.len())].to_owned();
    let subject = String::from_utf8_lossy(
        commit
            .message
            .split(|byte| *byte == b'\n')
            .next()
            .unwrap_or_default(),
    )
    .into_owned();
    let body = String::from_utf8_lossy(&commit.message).into_owned();
    let author_name = String::from_utf8_lossy(&commit.author.name).into_owned();
    let author_email = String::from_utf8_lossy(&commit.author.email).into_owned();
    let committer_name = String::from_utf8_lossy(&commit.committer.name).into_owned();
    let committer_email = String::from_utf8_lossy(&commit.committer.email).into_owned();
    let (mapped_author_name, mapped_author_email) =
        map_mailmap(mailmap, &author_name, &author_email);
    let (mapped_committer_name, mapped_committer_email) =
        map_mailmap(mailmap, &committer_name, &committer_email);
    let author_name = if options.use_mailmap == Some(true) {
        &mapped_author_name
    } else {
        &author_name
    };
    let author_email = if options.use_mailmap == Some(true) {
        &mapped_author_email
    } else {
        &author_email
    };
    let committer_name = if options.use_mailmap == Some(true) {
        &mapped_committer_name
    } else {
        &committer_name
    };
    let committer_email = if options.use_mailmap == Some(true) {
        &mapped_committer_email
    } else {
        &committer_email
    };
    let date = |date: Date, mode: &str| {
        let mode = if mode == "default" {
            options.date_format.as_deref().unwrap_or("default")
        } else {
            mode
        };
        format_date_with_tz(
            date,
            mode,
            now,
            &std::env::var("TZ").unwrap_or_else(|_| "UTC".into()),
        )
    };
    match pretty
        .strip_prefix("format:")
        .or_else(|| pretty.strip_prefix("tformat:"))
    {
        Some(format) => {
            let text = format_commit(
                repo,
                oid,
                format,
                &full,
                &short_hash,
                commit,
                &subject,
                &body,
                author_name,
                author_email,
                committer_name,
                committer_email,
                &mapped_author_name,
                &mapped_author_email,
                &mapped_committer_name,
                &mapped_committer_email,
                &decorations,
                source,
                options.date_format.as_deref().unwrap_or("default"),
                options.color.as_deref() == Some("always"),
                &date,
            )?;
            output.extend_from_slice(text.as_bytes());
        }
        None => match pretty {
            "oneline" => {
                output.extend_from_slice(short.as_bytes());
                output.push(b' ');
                output.extend_from_slice(subject.as_bytes());
                output.push(b'\n');
            }
            "short" => {
                output.extend_from_slice(
                    format!(
                        "commit {full}\nAuthor: {author_name} <{author_email}>\n\n    {subject}\n"
                    )
                    .as_bytes(),
                );
            }
            "reference" => output.extend_from_slice(format!("{subject} ({short})\n").as_bytes()),
            "raw" => {
                output.extend_from_slice(
                    format!("commit {full}\n tree {}\n", commit.tree).as_bytes(),
                );
                for parent in &commit.parents {
                    output.extend_from_slice(format!(" parent {parent}\n").as_bytes());
                }
                output.extend_from_slice(
                    format!(
                        "author {}\ncommitter {}\n\n",
                        String::from_utf8_lossy(&commit.author.to_bytes()),
                        String::from_utf8_lossy(&commit.committer.to_bytes())
                    )
                    .as_bytes(),
                );
                output.extend_from_slice(&commit.message);
            }
            _ => {
                if let Some(parent) = merge_parent {
                    output.extend_from_slice(format!("commit {full} (from {parent})").as_bytes());
                } else {
                    output.extend_from_slice(format!("commit {full}").as_bytes());
                }
                if options.parents {
                    for parent in &commit.parents {
                        output.extend_from_slice(format!(" {}", parent.to_hex()).as_bytes());
                    }
                }
                if options.children
                    && let Some(children) = children_by_parent.get(&oid)
                {
                    for child in children {
                        output.extend_from_slice(format!(" {}", child.to_hex()).as_bytes());
                    }
                }
                if !decorations.is_empty() {
                    output.extend_from_slice(format!(" ({})", decorations.join(", ")).as_bytes());
                }
                if commit.parents.len() > 1 {
                    let parents = commit
                        .parents
                        .iter()
                        .map(|parent| {
                            let value = parent.to_hex();
                            value[..default_abbreviation.min(value.len())].to_owned()
                        })
                        .collect::<Vec<_>>()
                        .join(" ");
                    output.extend_from_slice(format!("\nMerge: {parents}").as_bytes());
                }
                output.extend_from_slice(
                    format!(
                        "\nAuthor: {author_name} <{author_email}>\nDate:   {}\n\n",
                        date(commit.author.date, "default")?
                    )
                    .as_bytes(),
                );
                for line in body.lines() {
                    output.extend_from_slice(format!("    {line}\n").as_bytes());
                }
                if body.is_empty() {
                    output.push(b'\n');
                }
            }
        },
    }
    let _ = repo;
    Ok(())
}

#[derive(Clone, Copy)]
struct PendingPadding {
    width: usize,
    mode: Option<PadMode>,
}

#[derive(Clone, Copy)]
enum PadMode {
    Truncate,
    LeftTruncate,
    MiddleTruncate,
}

#[allow(clippy::too_many_arguments)]
fn format_commit(
    repo: &Repository,
    object_id: ObjectId,
    format: &str,
    oid: &str,
    short: &str,
    commit: &Commit,
    subject: &str,
    body: &str,
    author_name: &str,
    author_email: &str,
    committer_name: &str,
    committer_email: &str,
    mapped_author_name: &str,
    mapped_author_email: &str,
    mapped_committer_name: &str,
    mapped_committer_email: &str,
    decorations: &[String],
    source: &str,
    date_mode: &str,
    color_enabled: bool,
    date: &impl Fn(Date, &str) -> Result<String>,
) -> Result<String> {
    let mut output = String::new();
    let chars: Vec<char> = format.chars().collect();
    let mut index = 0;
    let mut padding = None;
    let mut wrapping: Option<(usize, usize, usize)> = None;
    let mut color = color_enabled;
    let mut active_color: Option<&'static str> = None;
    while index < chars.len() {
        if chars[index] != '%' {
            output.push(chars[index]);
            index += 1;
            continue;
        }
        index += 1;
        let Some(code) = chars.get(index).copied() else {
            output.push('%');
            break;
        };
        index += 1;
        if code == '%' {
            output.push('%');
            continue;
        }
        if code == '<' && chars.get(index) == Some(&'(') {
            index += 1;
            let start = index;
            while index < chars.len() && chars[index] != ')' {
                index += 1;
            }
            let spec = chars[start..index.min(chars.len())]
                .iter()
                .collect::<String>();
            index = (index + 1).min(chars.len());
            let mut parts = spec.split(',');
            let width = parts.next().unwrap_or_default().trim().parse().unwrap_or(0);
            let mode = match parts.next().unwrap_or_default().trim() {
                "trunc" => Some(PadMode::Truncate),
                "ltrunc" => Some(PadMode::LeftTruncate),
                "mtrunc" => Some(PadMode::MiddleTruncate),
                _ => None,
            };
            padding = Some(PendingPadding { width, mode });
            continue;
        }
        if code == 'w' && chars.get(index) == Some(&'(') {
            index += 1;
            let start = index;
            while index < chars.len() && chars[index] != ')' {
                index += 1;
            }
            let spec = chars[start..index.min(chars.len())]
                .iter()
                .collect::<String>();
            index = (index + 1).min(chars.len());
            let mut fields = spec.split(',');
            let width = fields.next().unwrap_or_default().parse().unwrap_or(0);
            let indent1 = fields.next().unwrap_or("0").parse().unwrap_or(0);
            let indent2 = fields.next().unwrap_or("0").parse().unwrap_or(0);
            wrapping = (width > 0).then_some((width, indent1, indent2));
            continue;
        }
        if code == 'C' {
            let spec = if chars.get(index) == Some(&'(') {
                index += 1;
                let start = index;
                while index < chars.len() && chars[index] != ')' {
                    index += 1;
                }
                let value = chars[start..index.min(chars.len())]
                    .iter()
                    .collect::<String>();
                index = (index + 1).min(chars.len());
                value
            } else {
                let start = index;
                while index < chars.len() && chars[index].is_ascii_alphabetic() {
                    index += 1;
                }
                chars[start..index].iter().collect::<String>()
            };
            let (force, name) = spec
                .strip_prefix("always,")
                .map_or((false, spec.as_str()), |name| (true, name));
            if name == "auto" {
                color = true;
                continue;
            }
            let sequence = color_sequence(name);
            if name == "reset" {
                active_color = None;
                if color || force {
                    output.push_str("\x1b[m");
                }
            } else if let Some(sequence) = sequence {
                active_color = Some(sequence);
                if color || force {
                    output.push_str(sequence);
                }
            }
            continue;
        }
        if code == 'n' {
            output.push('\n');
            continue;
        }
        if code == 'x' && index + 1 < chars.len() {
            let hex = format!("{}{}", chars[index], chars[index + 1]);
            if let Ok(byte) = u8::from_str_radix(&hex, 16) {
                output.push(char::from(byte));
                index += 2;
                continue;
            }
        }
        if code == '(' {
            let start = index - 1;
            let mut depth = 1usize;
            while index < chars.len() && depth > 0 {
                if chars[index] == '(' {
                    depth += 1;
                }
                if chars[index] == ')' {
                    depth -= 1;
                }
                index += 1;
            }
            let token = chars[start + 1..index.saturating_sub(1)]
                .iter()
                .collect::<String>();
            let value = if let Some(options) = token.strip_prefix("trailers:") {
                format_trailers(body, options)
            } else if token == "trailers" {
                format_trailers(body, "")
            } else if token.starts_with("describe") {
                describe_commit(
                    repo,
                    object_id,
                    token.strip_prefix("describe").unwrap_or(""),
                )?
            } else {
                format!("%({token})")
            };
            output.push_str(&value);
            continue;
        }
        if matches!(code, 'a' | 'c')
            && chars
                .get(index)
                .is_some_and(|next| "nNeElLdDriItIsah".contains(*next))
        {
            let field = chars[index];
            index += 1;
            let (raw_name, raw_email, map_name, map_email, stamp) = if code == 'a' {
                (
                    author_name,
                    author_email,
                    mapped_author_name,
                    mapped_author_email,
                    commit.author.date,
                )
            } else {
                (
                    committer_name,
                    committer_email,
                    mapped_committer_name,
                    mapped_committer_email,
                    commit.committer.date,
                )
            };
            let value = match field {
                'n' => raw_name.to_owned(),
                'N' => map_name.to_owned(),
                'e' => raw_email.to_owned(),
                'E' => map_email.to_owned(),
                'l' => raw_email.split('@').next().unwrap_or(raw_email).to_owned(),
                'L' => map_email.split('@').next().unwrap_or(map_email).to_owned(),
                'd' => date(stamp, date_mode)?,
                'D' => date(stamp, "rfc")?,
                'r' => date(stamp, "relative")?,
                'I' => date(stamp, "iso-strict")?,
                'i' => date(stamp, "iso")?,
                's' => date(stamp, "short")?,
                'a' => date(stamp, "human")?,
                't' => stamp.timestamp.to_string(),
                'h' => date(stamp, "human")?,
                _ => String::new(),
            };
            append_formatted(&mut output, &value, &mut padding, active_color, color);
            continue;
        }
        if code == 'G'
            && chars
                .get(index)
                .is_some_and(|field| matches!(field, '?' | 'G' | 'S' | 'K' | 'F' | 'P' | 'T'))
        {
            return Err(Error::fatal(
                "GPG signature placeholders are unavailable because signature verification is not implemented",
            ));
        }
        let value = match code {
            'H' => oid.to_owned(),
            'h' => short.to_owned(),
            'T' => commit.tree.to_hex(),
            't' => {
                let tree = commit.tree.to_hex();
                tree[..7.min(tree.len())].to_owned()
            }
            'P' => commit
                .parents
                .iter()
                .map(ObjectId::to_hex)
                .collect::<Vec<_>>()
                .join(" "),
            'p' => commit
                .parents
                .iter()
                .map(|id| {
                    let hex = id.to_hex();
                    hex[..7.min(hex.len())].to_owned()
                })
                .collect::<Vec<_>>()
                .join(" "),
            's' => subject.to_owned(),
            'b' => body
                .split_once('\n')
                .map(|(_, body)| body.to_owned())
                .unwrap_or_default(),
            'B' => body.to_owned(),
            'f' => subject
                .chars()
                .map(|ch| {
                    if ch.is_ascii_alphanumeric() || ch == '-' {
                        ch
                    } else {
                        '-'
                    }
                })
                .collect::<String>()
                .trim_matches('-')
                .to_owned(),
            'N' => {
                let note = super::notes::display_note(repo, object_id, None)?;
                if note.is_empty() {
                    String::new()
                } else {
                    format!(
                        "{}\n",
                        String::from_utf8_lossy(&note).trim_end_matches('\n')
                    )
                }
            }
            'd' => {
                if decorations.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", decorations.join(", "))
                }
            }
            'D' => decorations
                .iter()
                .map(|item| item.strip_prefix("HEAD -> ").unwrap_or(item))
                .collect::<Vec<_>>()
                .join(", "),
            'S' => source.to_owned(),
            'm' => String::new(),
            'e' => String::new(),
            other => format!("%{other}"),
        };
        append_formatted(&mut output, &value, &mut padding, active_color, color);
    }
    if let Some((width, first, continuation)) = wrapping {
        output = wrap_text(&output, width, first, continuation);
    }
    if color && active_color.is_some() {
        output.push_str("\x1b[m");
    }
    Ok(output)
}

fn color_sequence(name: &str) -> Option<&'static str> {
    match name {
        "red" => Some("\x1b[31m"),
        "green" => Some("\x1b[32m"),
        "yellow" => Some("\x1b[33m"),
        "blue" => Some("\x1b[34m"),
        "magenta" => Some("\x1b[35m"),
        "cyan" => Some("\x1b[36m"),
        "bold" => Some("\x1b[1m"),
        "dim" => Some("\x1b[2m"),
        _ => None,
    }
}

fn append_formatted(
    output: &mut String,
    value: &str,
    padding: &mut Option<PendingPadding>,
    color: Option<&str>,
    enabled: bool,
) {
    let mut value = value.to_owned();
    if let Some(spec) = padding.take() {
        value = pad_value(&value, spec);
    }
    if enabled && let Some(color) = color {
        output.push_str(color);
    }
    output.push_str(&value);
    if enabled && color.is_some() {
        output.push_str("\x1b[m");
    }
}

fn pad_value(value: &str, spec: PendingPadding) -> String {
    let width = value.chars().count();
    if width > spec.width {
        let Some(mode) = spec.mode else {
            return value.to_owned();
        };
        if spec.width < 2 {
            return value.chars().take(spec.width).collect();
        }
        let keep = spec.width - 2;
        return match mode {
            PadMode::Truncate => format!("{}..", value.chars().take(keep).collect::<String>()),
            PadMode::LeftTruncate => {
                format!("..{}", value.chars().skip(width - keep).collect::<String>())
            }
            PadMode::MiddleTruncate => {
                let left = keep / 2;
                let right = keep - left;
                format!(
                    "{}..{}",
                    value.chars().take(left).collect::<String>(),
                    value.chars().skip(width - right).collect::<String>()
                )
            }
        };
    }
    format!("{value}{}", " ".repeat(spec.width - width))
}

fn wrap_text(text: &str, width: usize, first_indent: usize, continuation_indent: usize) -> String {
    let mut out = String::new();
    let mut line = String::new();
    let mut indent = first_indent;
    let mut column = indent;
    line.push_str(&" ".repeat(indent));
    for word in text.split_inclusive(char::is_whitespace) {
        if word == "\n" || word.ends_with('\n') {
            let piece = word.trim_end_matches('\n');
            if !piece.is_empty() {
                line.push_str(piece);
            }
            out.push_str(&line);
            out.push('\n');
            line.clear();
            indent = continuation_indent;
            column = indent;
            line.push_str(&" ".repeat(indent));
            continue;
        }
        let word_width = word.chars().count();
        if column > indent && column + word_width > width {
            out.push_str(line.trim_end());
            out.push('\n');
            line.clear();
            indent = continuation_indent;
            column = indent;
            line.push_str(&" ".repeat(indent));
        }
        line.push_str(word);
        column += word_width;
    }
    out.push_str(line.trim_end());
    out
}

fn format_trailers(message: &str, spec: &str) -> String {
    let mut options = BTreeMap::<String, String>::new();
    for item in spec.replace("%x2C", ",").replace("%x20", " ").split(',') {
        if item.is_empty() {
            continue;
        }
        let (key, value) = item.split_once('=').unwrap_or((item, "true"));
        options.insert(key.trim().to_ascii_lowercase(), value.trim().to_owned());
    }
    let mut lines = message.trim_end_matches('\n').lines().collect::<Vec<_>>();
    let mut start = lines.len();
    while start > 0
        && (lines[start - 1].starts_with(' ')
            || lines[start - 1].starts_with('\t')
            || lines[start - 1].contains(':'))
    {
        start -= 1;
    }
    if start == lines.len() {
        return String::new();
    }
    while start > 0 && lines[start - 1].trim().is_empty() {
        start -= 1;
    }
    lines = lines[start..].to_vec();
    let keys = options
        .iter()
        .filter(|(key, _)| key.as_str() == "key")
        .map(|(_, value)| value.to_ascii_lowercase())
        .collect::<Vec<_>>();
    let only = options
        .get("only")
        .is_none_or(|value| !matches!(value.as_str(), "false" | "no" | "off" | "0"));
    let unfold = options
        .get("unfold")
        .is_some_and(|value| matches!(value.as_str(), "true" | "yes" | "on" | "1"));
    let key_only = options.contains_key("keyonly");
    let value_only = options.contains_key("valueonly");
    let kv_separator = options
        .get("key_value_separator")
        .map(String::as_str)
        .unwrap_or(": ");
    let mut trailers: Vec<String> = Vec::new();
    for line in lines {
        if line.starts_with(' ') || line.starts_with('\t') {
            if unfold && let Some(last) = trailers.last_mut() {
                last.push(' ');
                last.push_str(line.trim());
            } else if !only {
                trailers.push(line.to_owned());
            }
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            if !only {
                trailers.push(line.to_owned());
            }
            continue;
        };
        if !keys.is_empty()
            && !keys.iter().any(|wanted| {
                wanted
                    .trim_end_matches(':')
                    .eq_ignore_ascii_case(key.trim())
            })
        {
            continue;
        }
        let rendered = if key_only {
            key.to_owned()
        } else if value_only {
            value.trim_start().to_owned()
        } else {
            format!("{key}{kv_separator}{}", value.trim_start())
        };
        trailers.push(rendered);
    }
    trailers.join(options.get("separator").map(String::as_str).unwrap_or("\n"))
}

fn describe_commit(repo: &Repository, oid: ObjectId, spec: &str) -> Result<String> {
    let mut tags = false;
    let mut abbrev = 7usize;
    let mut patterns = Vec::new();
    let mut excludes = Vec::new();
    let options = spec
        .strip_prefix(':')
        .unwrap_or("")
        .split(',')
        .filter(|s| !s.is_empty());
    for option in options {
        if option == "tags" || option == "tags=true" {
            tags = true;
        } else if option == "tags=false" {
            tags = false;
        } else if let Some(value) = option.strip_prefix("abbrev=") {
            abbrev = value.parse().unwrap_or(7);
        } else if let Some(value) = option.strip_prefix("match=") {
            patterns.push(value);
        } else if let Some(value) = option.strip_prefix("exclude=") {
            excludes.push(value);
        }
    }
    let mut distances = BTreeMap::new();
    let mut queue = std::collections::VecDeque::from([(oid, 0usize)]);
    while let Some((current, distance)) = queue.pop_front() {
        if distances.contains_key(&current) {
            continue;
        }
        distances.insert(current, distance);
        for parent in ori_core::revision::read_commit(repo, current)?.parents {
            queue.push_back((parent, distance + 1));
        }
    }
    let mut candidates = Vec::new();
    for (name, target) in repo.enumerate_refs()? {
        let Some(tag) = name.strip_prefix("refs/tags/") else {
            continue;
        };
        if !patterns.is_empty()
            && !patterns
                .iter()
                .any(|pattern| ori_core::wildmatch::wildmatch_str(pattern, tag, 0))
        {
            continue;
        }
        if excludes
            .iter()
            .any(|pattern| ori_core::wildmatch::wildmatch_str(pattern, tag, 0))
        {
            continue;
        }
        if !tags && repo.read_object(&target)?.kind != ori_core::object::ObjectKind::Tag {
            continue;
        }
        let Ok(commit) = ori_core::revision::resolve_commit(repo, &name) else {
            continue;
        };
        if let Some(distance) = distances.get(&commit) {
            candidates.push((*distance, tag.to_owned(), commit));
        }
    }
    candidates.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    let Some((distance, tag, _)) = candidates.first() else {
        return Ok(String::new());
    };
    if *distance == 0 {
        return Ok(tag.clone());
    }
    let full = oid.to_hex();
    let unique = repo
        .all_object_ids()?
        .into_iter()
        .filter(|candidate| {
            candidate
                .to_hex()
                .starts_with(&full[..abbrev.min(full.len())])
        })
        .count();
    let prefix_len = if unique == 1 {
        abbrev.min(full.len())
    } else {
        7.min(full.len())
    };
    Ok(format!("{tag}-{distance}-g{}", &full[..prefix_len]))
}

pub(super) fn resolve_pretty_format(repo: &Repository, requested: &str) -> Result<String> {
    let config = Config::read_all(Some(repo))?;
    let mut current = requested.to_owned();
    let mut seen = BTreeSet::new();
    for _ in 0..16 {
        if !seen.insert(current.to_ascii_lowercase()) {
            return Err(Error::fatal(format!(
                "invalid --pretty format: '{requested}' references an alias which points to itself"
            )));
        }
        if let Some(alias) = config.value(&format!("pretty.{current}")) {
            current = alias.to_owned();
            continue;
        }
        if matches!(
            current.as_str(),
            "oneline" | "short" | "medium" | "full" | "fuller" | "reference" | "email" | "raw"
        ) || current.starts_with("format:")
            || current.starts_with("tformat:")
        {
            return Ok(current);
        }
        if current.contains('%') {
            return Ok(format!("tformat:{current}"));
        }
        return Err(Error::fatal(format!(
            "invalid --pretty format: {requested}"
        )));
    }
    Err(Error::fatal(format!(
        "invalid --pretty format: {requested}"
    )))
}

fn now_timestamp() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}
