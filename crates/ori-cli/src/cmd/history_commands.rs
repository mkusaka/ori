use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};
use std::io::{self, IsTerminal, Write};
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
    Opt::boolean(
        None,
        "ancestry-path",
        false,
        "show only commits on the ancestry path",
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
    Opt::boolean(None, "decorate", true, "print ref names"),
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
    Opt::string(
        None,
        "author",
        "pattern",
        false,
        "limit commits to matching author",
    ),
    Opt::string(
        None,
        "committer",
        "pattern",
        false,
        "limit commits to matching committer",
    ),
    Opt::string(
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
    Opt::boolean(None, "no-walk", false, "only show the given commits"),
    Opt::boolean(None, "graph", false, "show the commit graph"),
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
    Opt::boolean(Some('c'), "combined", false, "show combined diff"),
    Opt::boolean(None, "cc", false, "show dense combined diff"),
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

#[derive(Default)]
struct WalkOptions {
    all: bool,
    first_parent: bool,
    reverse: bool,
    topo_order: bool,
    parents: bool,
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
    author: Option<String>,
    committer: Option<String>,
    grep: Option<String>,
    grep_ignore_case: bool,
    since: Option<i64>,
    until: Option<i64>,
    merges: Option<bool>,
    paths: Vec<String>,
    ref_filters: Vec<String>,
    ref_excludes: Vec<String>,
    min_parents: Option<usize>,
    max_parents: Option<usize>,
    ancestry_path: bool,
    boundary: bool,
    range_anchors: Vec<String>,
}

fn parse_walk_arguments(parsed: &ParsedArgs, log_mode: bool) -> Result<WalkOptions> {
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
                    "graph" => {}
                    "all" => options.all = !option.negated,
                    "first-parent" => options.first_parent = !option.negated,
                    "reverse" => options.reverse = !option.negated,
                    "topo-order" => options.topo_order = !option.negated,
                    "date-order" | "author-date-order" => {}
                    "parents" => options.parents = !option.negated,
                    "children" => options.children = !option.negated,
                    "ancestry-path" => options.ancestry_path = !option.negated,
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
                    }
                    "abbrev-commit" => options.abbrev_commit = !option.negated,
                    "merges" => options.merges = Some(true),
                    "no-merges" => options.merges = Some(false),
                    "oneline" => {
                        options.pretty = Some("oneline".into());
                        options.abbrev_commit = true;
                    }
                    "regexp-ignore-case" => options.grep_ignore_case = !option.negated,
                    "extended-regexp" | "fixed-strings" => {}
                    "author" => options.author = value,
                    "committer" => options.committer = value,
                    "grep" => options.grep = value,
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
                                        | "format:"
                                        | "tformat:"
                                ) {
                                    value
                                } else {
                                    format!("format:{value}")
                                },
                            );
                        }
                    }
                    "cherry-mark" | "cherry-pick" | "no-walk" | "no-patch" | "no-patch-short"
                    | "stat" | "name-status" | "name-only" | "raw" | "numstat" | "shortstat"
                    | "summary" | "patch" | "reverse-diff" | "unified" | "find-renames"
                    | "find-copies" | "break-rewrites" | "find-copies-harder" | "no-renames"
                    | "full-index" | "diff-filter" | "src-prefix" | "dst-prefix" | "no-prefix"
                    | "patch-with-stat" | "patch-with-raw" | "date" => {}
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

fn walk(repo: &Repository, options: &WalkOptions) -> Result<Vec<(ObjectId, Commit)>> {
    let mut include_names = options.includes.clone();
    let exclude_names = options.excludes.clone();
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
        } else {
            includes.push(resolve_commit(repo, &name)?);
        }
    }
    let mut excluded = symmetric_common;
    for name in exclude_names {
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
                ori_core::revision::reachable_commits(
                    repo,
                    &[resolve_commit(repo, &name)?],
                    false,
                )?
                .into_keys(),
            );
        }
    }
    let mut commits = ori_core::revision::reachable_commits(repo, &includes, options.first_parent)?;
    commits.retain(|oid, _| !excluded.contains(oid));
    if options.ancestry_path && !options.range_anchors.is_empty() {
        let anchors = options
            .range_anchors
            .iter()
            .map(|name| resolve_commit(repo, name))
            .collect::<Result<Vec<_>>>()?;
        let mut on_path = BTreeSet::new();
        for oid in commits.keys() {
            let ancestors =
                ori_core::revision::reachable_commits(repo, &[*oid], options.first_parent)?;
            if anchors.iter().all(|anchor| ancestors.contains_key(anchor)) {
                on_path.insert(*oid);
            }
        }
        commits.retain(|oid, _| on_path.contains(oid));
    }
    let children = child_map(&commits);
    let mut values: Vec<_> = commits.into_iter().collect();
    if options.topo_order {
        topo_sort(
            &mut values,
            &children,
            options.all || !options.ref_filters.is_empty(),
        );
    } else {
        date_sort(&mut values, &includes, options.first_parent);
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
        let mut changed = BTreeSet::new();
        for (oid, commit) in &values {
            if commit_changes_path(repo, *oid, commit, &paths)? {
                changed.insert(*oid);
            }
        }
        values.retain(|(oid, _)| changed.contains(oid));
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
    values.retain(|(_, commit)| {
        let author = String::from_utf8_lossy(&commit.author.to_bytes()).into_owned();
        let committer = String::from_utf8_lossy(&commit.committer.to_bytes()).into_owned();
        let message = String::from_utf8_lossy(&commit.message);
        options
            .author
            .as_ref()
            .is_none_or(|needle| author.to_lowercase().contains(&needle.to_lowercase()))
            && options
                .committer
                .as_ref()
                .is_none_or(|needle| committer.to_lowercase().contains(&needle.to_lowercase()))
            && options.grep.as_ref().is_none_or(|needle| {
                let (haystack, needle) = if options.grep_ignore_case {
                    (message.to_lowercase(), needle.to_lowercase())
                } else {
                    (message.to_string(), needle.clone())
                };
                haystack.contains(&needle)
            })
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
    });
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
) {
    // Kahn ordering emits no commit before its selected children. Continue
    // down the previous commit's parent lane whenever that parent is ready;
    // this keeps topo-order from interleaving independent histories.
    let mut remaining: BTreeMap<ObjectId, usize> = values
        .iter()
        .map(|(oid, _)| (*oid, children.get(oid).map_or(0, Vec::len)))
        .collect();
    let by_id: BTreeMap<ObjectId, Commit> = values.iter().cloned().collect();
    let mut ready: BTreeSet<ObjectId> = remaining
        .iter()
        .filter_map(|(oid, count)| (*count == 0).then_some(*oid))
        .collect();
    let mut ordered = Vec::with_capacity(values.len());
    let mut previous = None;
    while !ready.is_empty() {
        let preferred_parent = previous.and_then(|child| {
            by_id.get(&child).and_then(|commit| {
                commit
                    .parents
                    .iter()
                    .rev()
                    .find(|parent| ready.contains(parent))
                    .copied()
            })
        });
        let oid = preferred_parent.unwrap_or_else(|| {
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
    let options = parse_walk_arguments(&parsed, false)?;
    let repo = Repository::discover()?;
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
                .filter_map(|name| resolve_commit(&repo, name).ok())
                .collect()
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
                let roots = values.iter().map(|(oid, _)| *oid).collect::<Vec<_>>();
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
            for (_, commit) in &values {
                append_tree_objects(&repo, commit.tree, "", options.no_object_names, &mut seen)?;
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
            append_tree_objects(repo, entry.oid, &entry_path, no_object_names, seen)?;
        } else if seen.insert(entry.oid) {
            if no_object_names {
                println!("{}", entry.oid);
            } else {
                println!("{} {entry_path}", entry.oid);
            }
        }
    }
    Ok(())
}

pub fn log(parsed: ParsedArgs, show: bool) -> Result<()> {
    let mut options = parse_walk_arguments(&parsed, true)?;
    if show {
        options.max_count = Some(1);
    }
    let repo = Repository::discover()?;
    if let Some(pretty) = options.pretty.as_deref() {
        options.pretty = Some(resolve_pretty_format(&repo, pretty)?);
    }
    let values = if show && options.excludes.is_empty() && options.includes.len() > 1 {
        options
            .includes
            .iter()
            .map(|name| {
                let oid = super::plumbing::resolve_object_name(&repo, name)?;
                let object = repo.read_object(&oid)?;
                if object.kind != ori_core::object::ObjectKind::Commit {
                    return Err(Error::fatal(format!("'{name}' is not a commit")));
                }
                Ok((oid, Commit::parse(&object.data, repo.hash)?))
            })
            .collect::<Result<Vec<_>>>()?
    } else {
        walk(&repo, &options)?
    };
    let sides = left_right_sets(&repo, &options)?;
    let refs = if options.decorate && !options.no_decorate {
        repo.enumerate_refs()?
    } else {
        BTreeMap::new()
    };
    let now = now_timestamp();
    let abbreviation = if options.abbrev_commit {
        Some(default_abbreviation_length(&repo)?)
    } else {
        None
    };
    let diff_options = crate::cmd::diff::log_render_options(&parsed, show)?;
    let mut output = Vec::new();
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
        output.extend_from_slice(marker.as_bytes());
        let commit_output_start = output.len();
        let pretty = options.pretty.as_deref().unwrap_or("medium");
        render_commit(
            &mut output,
            &repo,
            *oid,
            commit,
            pretty,
            abbreviation,
            refs.iter()
                .filter(|(_, id)| *id == oid)
                .map(|(name, _)| name.as_str())
                .collect(),
            now,
        )?;
        if output.len() > commit_output_start && !output.ends_with(b"\n") {
            output.push(b'\n');
        }
        if let Some(diff_options) = &diff_options {
            if output.len() > commit_output_start
                && diff_options.patch
                && !output.ends_with(b"\n\n")
            {
                output.push(b'\n');
            }
            let paths = options
                .paths
                .iter()
                .map(|path| path.as_bytes().to_vec())
                .collect::<Vec<_>>();
            output.extend_from_slice(&crate::cmd::diff::render_commit_diff(
                &repo,
                commit,
                diff_options,
                &paths,
            )?);
        }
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

fn default_abbreviation_length(repo: &Repository) -> Result<usize> {
    let mut minimum = 7;
    let mut previous: Option<String> = None;
    for oid in repo.all_object_ids()? {
        let current = oid.to_hex();
        if let Some(previous) = previous.as_deref() {
            let common = previous
                .bytes()
                .zip(current.bytes())
                .take_while(|(left, right)| left == right)
                .count();
            minimum = minimum.max(common + 1);
        }
        previous = Some(current);
    }
    Ok(minimum)
}

#[allow(clippy::too_many_arguments)]
fn render_commit(
    output: &mut Vec<u8>,
    repo: &Repository,
    oid: ObjectId,
    commit: &Commit,
    pretty: &str,
    abbreviation: Option<usize>,
    decorations: Vec<&str>,
    now: i64,
) -> Result<()> {
    let full = oid.to_hex();
    let short = abbreviation.map_or_else(
        || full.clone(),
        |length| full[..length.min(full.len())].to_owned(),
    );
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
    let date = |date: Date, mode: &str| {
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
                &short,
                commit,
                &subject,
                &body,
                &author_name,
                &author_email,
                &committer_name,
                &committer_email,
                &date,
            )?;
            output.extend_from_slice(text.as_bytes());
        }
        None => {
            match pretty {
                "oneline" => {
                    output.extend_from_slice(short.as_bytes());
                    output.push(b' ');
                    output.extend_from_slice(subject.as_bytes());
                    output.push(b'\n');
                }
                "short" => {
                    output.extend_from_slice(format!("commit {full}\nAuthor: {author_name} <{author_email}>\n\n    {subject}\n").as_bytes());
                }
                "reference" => {
                    output.extend_from_slice(format!("{subject} ({short})\n").as_bytes())
                }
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
                    output.extend_from_slice(format!("commit {full}").as_bytes());
                    if !decorations.is_empty() {
                        output
                            .extend_from_slice(format!(" ({})", decorations.join(", ")).as_bytes());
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
            }
        }
    }
    let _ = repo;
    Ok(())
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
    date: &impl Fn(Date, &str) -> Result<String>,
) -> Result<String> {
    let mut output = String::new();
    let chars: Vec<char> = format.chars().collect();
    let mut index = 0;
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
        if matches!(code, 'a' | 'c')
            && chars
                .get(index)
                .is_some_and(|next| matches!(next, 'n' | 'e' | 'd' | 'D' | 'I' | 'r'))
        {
            let field = chars[index];
            index += 1;
            let value = match (code, field) {
                ('a', 'n') => author_name.to_owned(),
                ('a', 'e') => author_email.to_owned(),
                ('c', 'n') => committer_name.to_owned(),
                ('c', 'e') => committer_email.to_owned(),
                ('a', 'd') => date(commit.author.date, "default")?,
                ('a', 'D') => date(commit.author.date, "rfc")?,
                ('a', 'I') => date(commit.author.date, "iso-strict")?,
                ('a', 'r') => date(commit.author.date, "relative")?,
                ('c', 'd') => date(commit.committer.date, "default")?,
                ('c', 'D') => date(commit.committer.date, "rfc")?,
                ('c', 'I') => date(commit.committer.date, "iso-strict")?,
                ('c', 'r') => date(commit.committer.date, "relative")?,
                _ => unreachable!(),
            };
            output.push_str(&value);
            continue;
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
                        "{}\n\n",
                        String::from_utf8_lossy(&note).trim_end_matches('\n')
                    )
                }
            }
            other => format!("%{other}"),
        };
        output.push_str(&value);
    }
    Ok(output)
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
