use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io::{self, Write};
use std::time::{SystemTime, UNIX_EPOCH};

use ori_core::config::Config;
use ori_core::date::{Date, format_date_with_tz};
use ori_core::object::typed::Commit;
use ori_core::repo::Repository;
use ori_core::{Error, ObjectId, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};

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

fn parse_walk_options(args: &[OsString], log_mode: bool) -> Result<WalkOptions> {
    let mut options = WalkOptions::default();
    let mut index = 0;
    let mut end = false;
    while index < args.len() {
        let arg = args[index].to_string_lossy();
        if !end && arg == "--" {
            end = true;
        } else if !end && arg == "--all" {
            options.all = true;
        } else if !end && arg == "--first-parent" {
            options.first_parent = true;
        } else if !end && arg == "--reverse" {
            options.reverse = true;
        } else if !end
            && (arg == "--topo-order" || arg == "--date-order" || arg == "--author-date-order")
        {
            options.topo_order |= arg == "--topo-order";
        } else if !end && arg == "--parents" {
            options.parents = true;
        } else if !end && arg == "--children" {
            options.children = true;
        } else if !end && arg == "--ancestry-path" {
            options.ancestry_path = true;
        } else if !end && arg == "--boundary" {
            options.boundary = true;
        } else if !end && arg == "--count" {
            options.count = true;
        } else if !end && arg == "--objects" {
            options.objects = true;
        } else if !end && arg == "--branches" {
            options.ref_filters.push("refs/heads/*".into());
        } else if !end && arg == "--tags" {
            options.ref_filters.push("refs/tags/*".into());
        } else if !end && arg == "--remotes" {
            options.ref_filters.push("refs/remotes/*".into());
        } else if !end && arg == "--exclude" {
            index += 1;
            options.ref_excludes.push(
                args.get(index)
                    .ok_or_else(|| usage("--exclude requires a pattern"))?
                    .to_string_lossy()
                    .into_owned(),
            );
        } else if !end && arg == "--min-parents" {
            index += 1;
            options.min_parents = Some(parse_usize(args.get(index), "--min-parents")?);
        } else if !end && arg == "--max-parents" {
            index += 1;
            options.max_parents = Some(parse_usize(args.get(index), "--max-parents")?);
        } else if !end && arg == "--left-right" {
            options.left_right = true;
        } else if !end && arg == "--decorate" {
            options.decorate = true;
        } else if !end && arg == "--no-decorate" {
            options.no_decorate = true;
        } else if !end && arg == "--abbrev-commit" {
            options.abbrev_commit = true;
        } else if !end && arg == "--merges" {
            options.merges = Some(true);
        } else if !end && arg == "--no-merges" {
            options.merges = Some(false);
        } else if !end && arg == "--oneline" {
            options.pretty = Some("oneline".into());
            options.abbrev_commit = true;
        } else if !end && arg == "-i" {
            options.grep_ignore_case = true;
        } else if !end && (arg == "-E" || arg == "-F" || arg == "--fixed-strings") {
        } else if !end && arg == "--author" {
            index += 1;
            options.author = Some(
                args.get(index)
                    .ok_or_else(|| usage("--author requires a value"))?
                    .to_string_lossy()
                    .into_owned(),
            );
        } else if !end && arg == "--committer" {
            index += 1;
            options.committer = Some(
                args.get(index)
                    .ok_or_else(|| usage("--committer requires a value"))?
                    .to_string_lossy()
                    .into_owned(),
            );
        } else if !end && arg == "--grep" {
            index += 1;
            options.grep = Some(
                args.get(index)
                    .ok_or_else(|| usage("--grep requires a value"))?
                    .to_string_lossy()
                    .into_owned(),
            );
        } else if !end && arg == "--since" {
            index += 1;
            options.since = Some(parse_date(
                args.get(index)
                    .ok_or_else(|| usage("--since requires a date"))?
                    .to_string_lossy()
                    .as_ref(),
            )?);
        } else if !end && arg == "--until" {
            index += 1;
            options.until = Some(parse_date(
                args.get(index)
                    .ok_or_else(|| usage("--until requires a date"))?
                    .to_string_lossy()
                    .as_ref(),
            )?);
        } else if !end && arg == "--max-count" {
            index += 1;
            options.max_count = Some(parse_usize(args.get(index), "--max-count")?);
        } else if !end && arg == "--skip" {
            index += 1;
            options.skip = parse_usize(args.get(index), "--skip")?;
        } else if !end && arg == "--pretty" {
            index += 1;
            options.pretty = Some(
                args.get(index)
                    .ok_or_else(|| usage("--pretty requires a format"))?
                    .to_string_lossy()
                    .into_owned(),
            );
        } else if !end && arg == "--format" {
            index += 1;
            options.pretty = Some(format!(
                "format:{}",
                args.get(index)
                    .ok_or_else(|| usage("--format requires a format"))?
                    .to_string_lossy()
            ));
        } else if !end && let Some(value) = arg.strip_prefix("--branches=") {
            options.ref_filters.push(ref_pattern("refs/heads/", value));
        } else if !end && let Some(value) = arg.strip_prefix("--tags=") {
            options.ref_filters.push(ref_pattern("refs/tags/", value));
        } else if !end && let Some(value) = arg.strip_prefix("--remotes=") {
            options
                .ref_filters
                .push(ref_pattern("refs/remotes/", value));
        } else if !end && let Some(value) = arg.strip_prefix("--glob=") {
            options.ref_filters.push(ref_pattern("refs/", value));
        } else if !end && let Some(value) = arg.strip_prefix("--min-parents=") {
            options.min_parents = Some(value.parse().map_err(|_| usage("invalid --min-parents"))?);
        } else if !end && let Some(value) = arg.strip_prefix("--max-parents=") {
            options.max_parents = Some(value.parse().map_err(|_| usage("invalid --max-parents"))?);
        } else if !end && let Some(value) = arg.strip_prefix("--max-count=") {
            options.max_count = Some(value.parse().map_err(|_| usage("invalid --max-count"))?);
        } else if !end
            && arg.len() == 2
            && arg.starts_with('-')
            && arg.as_bytes()[1].is_ascii_digit()
        {
            options.max_count = Some(arg[1..].parse().map_err(|_| usage("invalid -n value"))?);
        } else if !end && let Some(value) = arg.strip_prefix("-n") {
            options.max_count = Some(value.parse().map_err(|_| usage("invalid -n value"))?);
        } else if !end && let Some(value) = arg.strip_prefix("--skip=") {
            options.skip = value.parse().map_err(|_| usage("invalid --skip"))?;
        } else if !end && let Some(value) = arg.strip_prefix("--author=") {
            options.author = Some(value.to_owned());
        } else if !end && let Some(value) = arg.strip_prefix("--committer=") {
            options.committer = Some(value.to_owned());
        } else if !end && let Some(value) = arg.strip_prefix("--grep=") {
            options.grep = Some(value.to_owned());
        } else if !end
            && let Some(value) = arg
                .strip_prefix("--since=")
                .or_else(|| arg.strip_prefix("--after="))
        {
            options.since = Some(parse_date(value)?);
        } else if !end
            && let Some(value) = arg
                .strip_prefix("--until=")
                .or_else(|| arg.strip_prefix("--before="))
        {
            options.until = Some(parse_date(value)?);
        } else if !end && let Some(value) = arg.strip_prefix("--pretty=") {
            options.pretty = Some(value.to_owned());
        } else if !end && let Some(value) = arg.strip_prefix("--format=") {
            options.pretty = Some(
                if matches!(
                    value,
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
                    value.to_owned()
                } else {
                    format!("format:{value}")
                },
            );
        } else if !end
            && (arg == "--cherry-mark"
                || arg == "--cherry-pick"
                || arg == "--no-walk"
                || arg == "--no-patch"
                || arg == "-s"
                || arg == "--stat"
                || arg == "--name-status"
                || arg == "--name-only"
                || arg == "--raw"
                || arg == "--numstat"
                || arg == "--shortstat"
                || arg == "--summary"
                || arg == "-p"
                || arg == "--patch"
                || arg == "--graph"
                || arg == "--date"
                || arg.starts_with("--date="))
        {
        } else if end {
            options.paths.push(arg.into_owned());
        } else if arg.starts_with('-') && !arg.starts_with("^-") {
            return Err(usage(format!("unknown option: {arg}")));
        } else {
            let revision = arg.to_string();
            if !log_mode && revision == "--merges" {
                options.includes.push(revision);
            } else {
                add_revision(&mut options, &revision)?;
            }
        }
        index += 1;
    }
    Ok(options)
}

fn parse_usize(value: Option<&OsString>, option: &str) -> Result<usize> {
    value
        .and_then(|value| value.to_str())
        .ok_or_else(|| usage(format!("{option} requires a value")))?
        .parse()
        .map_err(|_| usage(format!("invalid value for {option}")))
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
    topo_sort(
        &mut values,
        &children,
        options.all || !options.ref_filters.is_empty(),
    );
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

fn topo_sort(
    values: &mut [(ObjectId, Commit)],
    children: &BTreeMap<ObjectId, Vec<ObjectId>>,
    prefer_ascending_ties: bool,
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
    let mut ordered = Vec::with_capacity(values.len());
    while let Some(oid) = if prefer_ascending_ties {
        ready.pop_first()
    } else {
        ready.pop_last()
    } {
        if remaining.remove(&oid).is_none() {
            continue;
        }
        ordered.push(oid);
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

pub fn rev_list(args: &[OsString]) -> Result<()> {
    let options = parse_walk_options(args, false)?;
    let repo = Repository::discover()?;
    let values = walk(&repo, &options)?;
    if options.count {
        println!("{}", values.len());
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
        for (_, commit) in &values {
            append_tree_objects(&repo, commit.tree, "", &mut seen)?;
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
    seen: &mut BTreeSet<ObjectId>,
) -> Result<()> {
    if seen.insert(tree_oid) {
        println!("{tree_oid} {path}");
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
            append_tree_objects(repo, entry.oid, &entry_path, seen)?;
        } else if seen.insert(entry.oid) {
            println!("{} {entry_path}", entry.oid);
        }
    }
    Ok(())
}

pub fn log(args: &[OsString], show: bool) -> Result<()> {
    let mut options = parse_walk_options(args, true)?;
    if show {
        options.max_count = Some(1);
    }
    let repo = Repository::discover()?;
    if let Some(pretty) = options.pretty.as_deref() {
        options.pretty = Some(resolve_pretty_format(&repo, pretty)?);
    }
    let values = walk(&repo, &options)?;
    let sides = left_right_sets(&repo, &options)?;
    let refs = if options.decorate && !options.no_decorate {
        repo.enumerate_refs()?
    } else {
        BTreeMap::new()
    };
    let now = now_timestamp();
    let diff_options = crate::cmd::diff::log_render_options(args, show)?;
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
        let pretty = options.pretty.as_deref().unwrap_or("medium");
        render_commit(
            &mut output,
            &repo,
            *oid,
            commit,
            pretty,
            options.abbrev_commit,
            refs.iter()
                .filter(|(_, id)| *id == oid)
                .map(|(name, _)| name.as_str())
                .collect(),
            now,
        )?;
        if !output.ends_with(b"\n") {
            output.push(b'\n');
        }
        if let Some(diff_options) = &diff_options {
            if diff_options.patch && !output.ends_with(b"\n\n") {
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
    io::stdout().write_all(&output)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn render_commit(
    output: &mut Vec<u8>,
    repo: &Repository,
    oid: ObjectId,
    commit: &Commit,
    pretty: &str,
    abbrev: bool,
    decorations: Vec<&str>,
    now: i64,
) -> Result<()> {
    let full = oid.to_hex();
    let short = if abbrev {
        full[..7.min(full.len())].to_owned()
    } else {
        full.clone()
    };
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
            'N' => String::new(),
            other => format!("%{other}"),
        };
        output.push_str(&value);
    }
    Ok(output)
}

fn resolve_pretty_format(repo: &Repository, requested: &str) -> Result<String> {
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
