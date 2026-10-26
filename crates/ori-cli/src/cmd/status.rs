use std::fs;
use std::io::{self, Write};

use ori_core::config::{Config, is_true};
use ori_core::status::{IgnoredMode, StatusItem, StatusSnapshot};
use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, OptionKind, ParsedArgs};

pub(super) const USAGE: &str = "usage: git status [<options>] [--] [<pathspec>...]";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(Some('s'), "short", false, "give the output in short format"),
    Opt::boolean(Some('b'), "branch", false, "show the branch information"),
    Opt::new(
        Some('z'),
        None,
        OptionKind::Boolean,
        false,
        None,
        "terminate entries with NUL",
    ),
    Opt::new(
        None,
        Some("porcelain"),
        OptionKind::OptionalString,
        false,
        Some("version"),
        "machine-readable output",
    ),
    Opt::boolean(None, "long", false, "give the output in long format"),
    Opt::new(
        None,
        Some("ignored"),
        OptionKind::OptionalString,
        true,
        Some("mode"),
        "show ignored files",
    ),
    Opt::optional(
        Some('u'),
        "untracked-files",
        "mode",
        false,
        "show untracked files",
    ),
    Opt::optional(
        None,
        "ignore-submodules",
        "when",
        false,
        "ignore changes in submodules",
    ),
    Opt::boolean(None, "no-column", false, "disable column output"),
    Opt::optional(
        None,
        "column",
        "style",
        false,
        "show untracked files in columns",
    ),
    Opt::boolean(
        None,
        "ahead-behind",
        false,
        "compute full ahead/behind values",
    ),
    Opt::boolean(
        None,
        "no-ahead-behind",
        false,
        "do not compute ahead/behind values",
    ),
    Opt::boolean(None, "show-stash", false, "show stash information"),
    Opt::boolean(None, "renames", false, "detect renames"),
    Opt::boolean(None, "no-renames", false, "disable rename detection"),
    Opt::boolean(Some('v'), "verbose", false, "show detailed information"),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    let repo = ori_core::repo::Repository::discover()?;
    let config = Config::read_all(Some(&repo))?;
    let mut short = config.value("status.short").is_some_and(is_true);
    let mut branch_header = config.value("status.branch").is_some_and(is_true);
    let nul = parsed.is_set("z");
    let mut porcelain = None;
    let untracked = parsed
        .value("untracked-files")
        .map(|value| value.to_string_lossy().into_owned());
    let ignored_option = parsed.boolean("ignored");
    let mut ignored = ignored_option.unwrap_or(false);
    let mut ignored_mode = parsed
        .value("ignored")
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| "traditional".into());
    for option in &parsed.options {
        match option.name.as_str() {
            "short" => short = !option.negated,
            "branch" => branch_header = !option.negated,
            "porcelain" => {
                let version = option
                    .value
                    .as_deref()
                    .and_then(|value| value.to_str())
                    .unwrap_or("1");
                porcelain = Some(match version {
                    "v1" | "1" => 1,
                    "v2" | "2" => 2,
                    value => return Err(usage(format!("unsupported porcelain version '{value}'"))),
                });
            }
            "long" if !option.negated => {
                short = false;
                porcelain = None;
            }
            "ignored" => {
                ignored = !option.negated;
                if let Some(value) = option.value.as_deref() {
                    ignored_mode = value.to_string_lossy().into_owned();
                }
            }
            _ => (),
        }
    }
    if nul && porcelain.is_none() {
        porcelain = Some(1);
    }
    let show_stash = parsed
        .boolean("show-stash")
        .unwrap_or_else(|| config.value("status.showstash").is_some_and(is_true));
    let untracked = untracked.unwrap_or_else(|| {
        config
            .value("status.showUntrackedFiles")
            .unwrap_or("normal")
            .to_owned()
    });
    let untracked = match untracked.as_str() {
        "true" => "normal",
        "false" => "no",
        "1" => "normal",
        "0" => "no",
        other => other,
    };
    if !matches!(untracked, "no" | "normal" | "all") {
        return Err(usage(format!(
            "'{}' is not a valid untracked files mode",
            untracked
        )));
    }
    if ignored_mode == "no" {
        ignored = false;
    }
    if !matches!(ignored_mode.as_str(), "no" | "traditional" | "matching") {
        return Err(usage(format!(
            "'{}' is not a valid ignored mode",
            ignored_mode
        )));
    }
    let walker_ignored_mode = if !ignored {
        IgnoredMode::None
    } else if ignored_mode == "matching" {
        IgnoredMode::Matching
    } else {
        IgnoredMode::Traditional
    };
    let mut snapshot =
        repo.status_snapshot_with_mode(untracked, walker_ignored_mode, |path, error| {
            let reason = error.to_string();
            let reason = reason.split(" (os error").next().unwrap_or(&reason);
            eprintln!(
                "warning: could not open directory '{}/': {reason}",
                String::from_utf8_lossy(path)
            );
        })?;
    let ignore_override = parsed
        .value("ignore-submodules")
        .map(|value| value.to_string_lossy().into_owned())
        .or_else(|| parsed.is_set("ignore-submodules").then(|| "all".to_owned()))
        .or_else(|| config.value("diff.ignoreSubmodules").map(str::to_owned));
    if let Some(ignore) = ignore_override.as_deref()
        && !matches!(ignore, "none" | "all" | "dirty" | "untracked")
    {
        return Err(usage(format!(
            "'{}' is not a valid ignore-submodules value",
            ignore
        )));
    }
    let module_ignores = repo
        .worktree
        .as_deref()
        .map(|root| super::submodule::ignore_settings(&repo, root))
        .transpose()?
        .unwrap_or_default();
    let renames = parsed
        .boolean("renames")
        .unwrap_or_else(|| config.value("status.renames").map(is_true).unwrap_or(true))
        && !parsed.is_set("no-renames");
    if renames {
        detect_renames(&mut snapshot);
    }
    for ignore in module_ignores.values() {
        if !matches!(ignore.as_str(), "none" | "all" | "dirty" | "untracked") {
            return Err(Error::fatal(format!(
                "bad config value for 'submodule.ignore': {ignore}"
            )));
        }
    }
    snapshot.items.retain(|item| {
        if item.head_mode & 0o170000 != 0o160000 && item.index_mode & 0o170000 != 0o160000 {
            return true;
        }
        let ignore = ignore_override
            .as_deref()
            .or_else(|| module_ignores.get(&item.path).map(String::as_str))
            .unwrap_or("none");
        match ignore {
            "all" => false,
            "dirty" => item.index_status != ' ' || item.worktree_status == 'M',
            "untracked" => item.worktree_status != '?',
            _ => true,
        }
    });
    let ahead_behind = parsed.boolean("ahead-behind").unwrap_or(true);
    let paths = parsed.arguments;
    if !paths.is_empty() {
        let cwd = std::env::current_dir()?;
        let worktree = repo
            .worktree
            .as_deref()
            .unwrap_or(std::path::Path::new("."));
        let prefix = ori_core::worktree::os_bytes(
            cwd.strip_prefix(worktree)
                .unwrap_or(std::path::Path::new(""))
                .as_os_str(),
        )
        .to_vec();
        let root = ori_core::worktree::os_bytes(worktree.as_os_str()).to_vec();
        let specs = paths
            .iter()
            .map(|p| ori_core::worktree::os_bytes(p.as_os_str()).to_vec())
            .collect::<Vec<_>>();
        let pathspec = ori_core::pathspec::Pathspec::parse(
            &specs,
            &prefix,
            &root,
            ori_core::pathspec::GlobalPathspecFlags::from_environment(),
        )?;
        snapshot
            .items
            .retain(|item| pathspec.match_path(&item.path, None).is_some());
    }
    if porcelain.is_none() && config.value("status.relativepaths").is_none_or(is_true) {
        let cwd = std::env::current_dir()?;
        if let Some(worktree) = repo.worktree.as_deref()
            && let Ok(prefix) = cwd.strip_prefix(worktree)
        {
            let prefix = ori_core::worktree::os_bytes(prefix.as_os_str());
            if !prefix.is_empty() {
                let mut prefix = prefix.to_vec();
                prefix.push(b'/');
                for item in &mut snapshot.items {
                    if let Some(relative) = item.path.strip_prefix(prefix.as_slice()) {
                        item.path = relative.to_vec();
                    }
                }
            }
        }
    }
    snapshot.items.sort_by(|left, right| {
        let group = |item: &StatusItem| {
            if item.untracked {
                1
            } else if item.ignored {
                2
            } else {
                0
            }
        };
        group(left)
            .cmp(&group(right))
            .then(left.path.cmp(&right.path))
    });
    let detached_at = if snapshot.branch.is_none() {
        snapshot
            .head_oid
            .and_then(|head| detached_description(&repo, head))
    } else {
        None
    };
    let mut output = match porcelain {
        Some(1) => porcelain_v1(&repo, &snapshot, nul, branch_header),
        Some(2) => porcelain_v2(
            &repo,
            &snapshot,
            nul,
            branch_header,
            show_stash,
            ahead_behind,
            untracked != "no",
        ),
        _ if short => short_format(&repo, &snapshot, nul, branch_header),
        _ => long_format(
            &repo,
            &snapshot,
            &config,
            detached_at.as_deref(),
            untracked,
            show_stash,
        ),
    };
    if porcelain.is_none()
        && !short
        && config
            .value("status.displaycommentprefix")
            .is_some_and(is_true)
    {
        let marker = config
            .value("core.commentchar")
            .unwrap_or("#")
            .as_bytes()
            .first()
            .copied()
            .unwrap_or(b'#');
        output = comment_prefix(&output, marker);
    }
    io::stdout().lock().write_all(&output)?;
    Ok(())
}

fn usage(message: impl Into<String>) -> Error {
    Error::Usage(format!("error: {}\n{USAGE}", message.into()))
}

fn short_format(
    repo: &ori_core::repo::Repository,
    snapshot: &StatusSnapshot,
    nul: bool,
    branch: bool,
) -> Vec<u8> {
    let mut out = Vec::new();
    if branch {
        append_branch_v1(&mut out, snapshot, Some(repo));
    }
    for item in &snapshot.items {
        let (x, y) = status_codes(item, false);
        if x == ' ' && y == ' ' {
            continue;
        }
        out.extend_from_slice(format!("{x}{y} ").as_bytes());
        if let Some(original) = &item.original_path {
            if nul {
                out.extend_from_slice(&format_path(&item.path, true));
                out.push(0);
                out.extend_from_slice(&format_path(original, true));
            } else {
                out.extend_from_slice(&format_path(original, false));
                out.extend_from_slice(b" -> ");
                out.extend_from_slice(&format_path(&item.path, false));
            }
        } else {
            out.extend_from_slice(&format_path(&item.path, nul));
        }
        out.push(if nul { 0 } else { b'\n' });
    }
    out
}
fn porcelain_v1(
    repo: &ori_core::repo::Repository,
    snapshot: &StatusSnapshot,
    nul: bool,
    branch: bool,
) -> Vec<u8> {
    let mut out = Vec::new();
    if branch {
        append_branch_v1(&mut out, snapshot, Some(repo));
    }
    for item in &snapshot.items {
        let (x, y) = status_codes_v1(item);
        out.extend_from_slice(format!("{x}{y} ").as_bytes());
        if let Some(original) = &item.original_path {
            if nul {
                out.extend_from_slice(&format_path(&item.path, true));
                out.push(0);
                out.extend_from_slice(&format_path(original, true));
            } else {
                out.extend_from_slice(&format_path(original, false));
                out.extend_from_slice(b" -> ");
                out.extend_from_slice(&format_path(&item.path, false));
            }
        } else {
            out.extend_from_slice(&format_path(&item.path, nul));
        }
        out.push(if nul { 0 } else { b'\n' });
    }
    out
}
fn porcelain_v2(
    repo: &ori_core::repo::Repository,
    snapshot: &StatusSnapshot,
    nul: bool,
    branch: bool,
    show_stash: bool,
    ahead_behind: bool,
    include_untracked: bool,
) -> Vec<u8> {
    let mut out = Vec::new();
    if branch {
        if let Some(oid) = snapshot.head_oid {
            append_v2_header(&mut out, &format!("# branch.oid {oid}"), nul);
        } else {
            append_v2_header(&mut out, "# branch.oid (initial)", nul);
        }
        if let Some(name) = &snapshot.branch {
            append_v2_header(&mut out, &format!("# branch.head {name}"), nul);
            if let Some((upstream, ahead, behind)) = branch_tracking(repo, name) {
                append_v2_header(&mut out, &format!("# branch.upstream {upstream}"), nul);
                let equal = ahead == 0 && behind == 0;
                if ahead_behind || equal {
                    append_v2_header(&mut out, &format!("# branch.ab +{ahead} -{behind}"), nul);
                } else {
                    append_v2_header(&mut out, "# branch.ab +? -?", nul);
                }
            }
        } else {
            append_v2_header(&mut out, "# branch.head (detached)", nul);
        }
        if show_stash {
            let count = stash_count(repo);
            if count > 0 {
                append_v2_header(&mut out, &format!("# stash {count}"), nul);
            }
        }
    }
    for item in &snapshot.items {
        let (x, y) = status_codes(item, true);
        if item.untracked || item.ignored {
            out.extend_from_slice(if item.ignored { b"! " } else { b"? " });
            out.extend_from_slice(&format_path(&item.path, nul));
        } else if item.stages.iter().any(Option::is_some) {
            let stages = &item.stages;
            let hash_width = snapshot.head_oid.map_or(20, |oid| oid.kind().size()) * 2;
            out.extend_from_slice(
                format!(
                    "u {x}{y} N... {:06o} {:06o} {:06o} {:06o} {} {} {} ",
                    stages[0].as_ref().map_or(0, |e| e.mode),
                    stages[1].as_ref().map_or(0, |e| e.mode),
                    stages[2].as_ref().map_or(0, |e| e.mode),
                    item.worktree_mode,
                    stages[0]
                        .as_ref()
                        .map_or_else(|| "0".repeat(hash_width), |e| e.oid.to_hex()),
                    stages[1]
                        .as_ref()
                        .map_or_else(|| "0".repeat(hash_width), |e| e.oid.to_hex()),
                    stages[2]
                        .as_ref()
                        .map_or_else(|| "0".repeat(hash_width), |e| e.oid.to_hex())
                )
                .as_bytes(),
            );
            out.extend_from_slice(&format_path(&item.path, nul));
        } else if let Some(original) = &item.original_path {
            let sub = submodule_status(repo, item, include_untracked, item.index_oid);
            out.extend_from_slice(
                format!(
                    "2 {x}{y} {sub} {:06o} {:06o} {:06o} {} {} R100 ",
                    item.head_mode,
                    item.index_mode,
                    item.worktree_mode,
                    item.head_oid
                        .map_or_else(|| "0".repeat(40), |oid| oid.to_hex()),
                    item.index_oid
                        .map_or_else(|| "0".repeat(40), |oid| oid.to_hex())
                )
                .as_bytes(),
            );
            out.extend_from_slice(&format_path(&item.path, nul));
            out.push(if nul { 0 } else { b'\t' });
            out.extend_from_slice(&format_path(original, nul));
        } else {
            let sub = submodule_status(repo, item, include_untracked, item.index_oid);
            out.extend_from_slice(
                format!(
                    "1 {x}{y} {sub} {:06o} {:06o} {:06o} {} {} ",
                    item.head_mode,
                    item.index_mode,
                    item.worktree_mode,
                    item.head_oid
                        .map_or_else(|| "0".repeat(40), |oid| oid.to_hex()),
                    item.index_oid
                        .map_or_else(|| "0".repeat(40), |oid| oid.to_hex())
                )
                .as_bytes(),
            );
            out.extend_from_slice(&format_path(&item.path, nul));
        }
        out.push(if nul { 0 } else { b'\n' });
    }
    out
}
fn append_v2_header(out: &mut Vec<u8>, header: &str, nul: bool) {
    out.extend_from_slice(header.as_bytes());
    out.push(if nul { 0 } else { b'\n' });
}

fn append_branch_v1(
    out: &mut Vec<u8>,
    snapshot: &StatusSnapshot,
    tracking: Option<&ori_core::repo::Repository>,
) {
    match &snapshot.branch {
        Some(name) => {
            let mut line = format!("## {name}");
            if let Some(repo) = tracking
                && let Some((upstream, ahead, behind)) = branch_tracking(repo, name)
            {
                line.push_str(&format!("...{upstream}"));
                if ahead > 0 || behind > 0 {
                    let mut counts = Vec::new();
                    if ahead > 0 {
                        counts.push(format!("ahead {ahead}"));
                    }
                    if behind > 0 {
                        counts.push(format!("behind {behind}"));
                    }
                    line.push_str(&format!(" [{}]", counts.join(", ")));
                }
            }
            line.push('\n');
            out.extend_from_slice(line.as_bytes());
        }
        None => out.extend_from_slice(b"## HEAD (no branch)\n"),
    }
}
fn status_codes_v1(item: &StatusItem) -> (char, char) {
    let (x, mut y) = status_codes(item, false);
    if (item.head_mode | item.index_mode) & 0o170000 == 0o160000 && y != ' ' {
        y = 'M';
    }
    (x, y)
}

fn status_codes(item: &StatusItem, porcelain: bool) -> (char, char) {
    let (mut x, mut y) = (item.index_status, item.worktree_status);
    if porcelain && (item.head_mode | item.index_mode) & 0o170000 == 0o160000 && y != ' ' {
        y = 'M';
    }
    if item.untracked {
        return ('?', '?');
    }
    if item.ignored {
        return ('!', '!');
    }
    if porcelain {
        if x == ' ' {
            x = '.';
        }
        if y == ' ' {
            y = '.';
        }
    }
    (x, y)
}
fn detect_renames(snapshot: &mut StatusSnapshot) {
    let deleted = snapshot
        .items
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            item.index_status == 'D' && item.worktree_status == ' ' && item.head_oid.is_some()
        })
        .map(|(index, item)| (index, item.head_oid.unwrap()))
        .collect::<Vec<_>>();
    let added = snapshot
        .items
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            item.index_status == 'A' && item.index_oid.is_some() && item.original_path.is_none()
        })
        .map(|(index, item)| (index, item.index_oid.unwrap()))
        .collect::<Vec<_>>();
    let mut remove = Vec::new();
    for (target_index, oid) in added {
        if let Some((source_index, _)) = deleted.iter().find(|(source_index, old_oid)| {
            !remove.contains(source_index) && *old_oid == oid && *source_index != target_index
        }) {
            snapshot.items[target_index].index_status = 'R';
            snapshot.items[target_index].head_mode = snapshot.items[*source_index].head_mode;
            snapshot.items[target_index].head_oid = snapshot.items[*source_index].head_oid;
            snapshot.items[target_index].original_path =
                Some(snapshot.items[*source_index].path.clone());
            remove.push(*source_index);
        }
    }
    remove.sort_unstable();
    for index in remove.into_iter().rev() {
        snapshot.items.remove(index);
    }
}

fn submodule_description(
    repo: &ori_core::repo::Repository,
    item: &StatusItem,
    include_untracked: bool,
) -> Option<String> {
    if (item.head_mode | item.index_mode) & 0o170000 != 0o160000 {
        return None;
    }
    let root = repo.worktree.as_deref()?;
    let path = ori_core::worktree::worktree_path(root, &item.path);
    let submodule = ori_core::repo::Repository::open_worktree(&path).ok()?;
    let new_commits = submodule
        .resolve_ref("HEAD")
        .is_ok_and(|head| item.head_oid.is_some_and(|base| head != base));
    let snapshot = submodule
        .status_snapshot(if include_untracked { "all" } else { "no" }, false)
        .ok()?;
    let modified = snapshot.items.iter().any(|entry| {
        !entry.untracked && (entry.index_status != ' ' || entry.worktree_status != ' ')
    });
    let untracked = include_untracked && snapshot.items.iter().any(|entry| entry.untracked);
    let mut parts = Vec::new();
    if new_commits {
        parts.push("new commits");
    }
    if modified {
        parts.push("modified content");
    }
    if untracked {
        parts.push("untracked content");
    }
    (!parts.is_empty()).then(|| parts.join(", "))
}

fn submodule_status(
    repo: &ori_core::repo::Repository,
    item: &StatusItem,
    include_untracked: bool,
    commit_base: Option<ori_core::ObjectId>,
) -> String {
    if (item.head_mode | item.index_mode) & 0o170000 != 0o160000 {
        return "N...".to_owned();
    }
    let mut commit = false;
    let mut modified = false;
    let mut untracked = false;
    if let Some(root) = repo.worktree.as_deref() {
        let path = ori_core::worktree::worktree_path(root, &item.path);
        if let Ok(submodule) = ori_core::repo::Repository::open_worktree(&path) {
            commit = submodule
                .resolve_ref("HEAD")
                .is_ok_and(|head| commit_base.is_some_and(|base| head != base));
            if let Ok(snapshot) =
                submodule.status_snapshot(if include_untracked { "all" } else { "no" }, false)
            {
                untracked = include_untracked && snapshot.items.iter().any(|entry| entry.untracked);
                modified = snapshot.items.iter().any(|entry| {
                    !entry.untracked && (entry.index_status != ' ' || entry.worktree_status != ' ')
                });
            }
        }
    }
    if !commit && !modified && !untracked {
        match item.worktree_status {
            'M' => commit = true,
            'm' => modified = true,
            '?' => untracked = true,
            _ => (),
        }
    }
    format!(
        "S{}{}{}",
        if commit { 'C' } else { '.' },
        if modified { 'M' } else { '.' },
        if untracked { 'U' } else { '.' }
    )
}

fn format_path(path: &[u8], nul: bool) -> Vec<u8> {
    if nul
        || path
            .iter()
            .all(|b| (0x20..0x7f).contains(b) && *b != b'"' && *b != b'\\')
    {
        return path.to_vec();
    }
    let mut out = vec![b'"'];
    for byte in path {
        match byte {
            b'"' => out.extend_from_slice(b"\\\""),
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\t' => out.extend_from_slice(b"\\t"),
            b if !(0x20..0x7f).contains(b) => {
                out.extend_from_slice(format!("\\{:03o}", b).as_bytes())
            }
            b => out.push(*b),
        }
    }
    out.push(b'"');
    out
}
fn long_format(
    repo: &ori_core::repo::Repository,
    snapshot: &StatusSnapshot,
    config: &Config,
    detached_at: Option<&str>,
    untracked_mode: &str,
    show_stash: bool,
) -> Vec<u8> {
    let hints = config.value("advice.statushints").is_none_or(is_true)
        && std::env::var("GIT_ADVICE").as_deref() != Ok("0");
    let mut out = Vec::new();
    if let Some((directory, interactive)) = active_rebase(repo) {
        append_rebase_progress(&mut out, repo, &directory, interactive);
    } else {
        match &snapshot.branch {
            Some(branch) => {
                out.extend_from_slice(format!("On branch {branch}\n").as_bytes());
                if let Some((upstream, ahead, behind)) = branch_tracking(repo, branch) {
                    if ahead > 0 && behind > 0 {
                        out.extend_from_slice(
                        format!("Your branch and '{upstream}' have diverged,\nand have {ahead} and {behind} different commits each, respectively.\n").as_bytes(),
                    );
                        if hints {
                            out.extend_from_slice(b"  (use \"git pull\" if you want to integrate the remote branch with yours)\n");
                        }
                    } else if ahead > 0 {
                        out.extend_from_slice(
                            format!(
                                "Your branch is ahead of '{upstream}' by {ahead} commit{}.\n",
                                if ahead == 1 { "" } else { "s" }
                            )
                            .as_bytes(),
                        );
                    } else if behind > 0 {
                        out.extend_from_slice(format!("Your branch is behind '{upstream}' by {behind} commit{}, and can be fast-forwarded.\n", if behind == 1 { "" } else { "s" }).as_bytes());
                    } else {
                        out.extend_from_slice(
                            format!("Your branch is up to date with '{upstream}'.\n").as_bytes(),
                        );
                    }
                }
            }
            None => out.extend_from_slice(
                format!(
                    "{}\n",
                    detached_at.unwrap_or("Not currently on any branch.")
                )
                .as_bytes(),
            ),
        }
    }
    let staged: Vec<_> = snapshot
        .items
        .iter()
        .filter(|i| {
            !i.untracked
                && !i.ignored
                && i.index_status != ' '
                && !i.stages.iter().any(Option::is_some)
        })
        .collect();
    let unstaged: Vec<_> = snapshot
        .items
        .iter()
        .filter(|i| {
            !i.untracked
                && !i.ignored
                && i.worktree_status != ' '
                && !i.stages.iter().any(Option::is_some)
        })
        .collect();
    let unmerged: Vec<_> = snapshot
        .items
        .iter()
        .filter(|i| i.stages.iter().any(Option::is_some))
        .collect();
    let untracked: Vec<_> = snapshot.items.iter().filter(|i| i.untracked).collect();
    let ignored: Vec<_> = snapshot.items.iter().filter(|i| i.ignored).collect();
    let has_unmerged = !unmerged.is_empty();
    let before_operation = out.len();
    append_operation_hints(
        &mut out,
        repo,
        snapshot,
        hints,
        !staged.is_empty(),
        has_unmerged,
    );
    let operation_in_progress = out.len() > before_operation;
    while out.ends_with(b"\n\n") {
        out.pop();
    }
    if snapshot.head_oid.is_none() {
        out.extend_from_slice(b"\nNo commits yet\n");
    }
    if show_stash {
        let count = stash_count(repo);
        if count > 0 {
            out.extend_from_slice(format!("# stash {count}\n").as_bytes());
        }
    }
    if !staged.is_empty() {
        out.extend_from_slice(b"\nChanges to be committed:\n");
        if hints && !operation_in_progress {
            out.extend_from_slice(b"  (use \"git restore --staged <file>...\" to unstage)\n\n");
        }
        for item in &staged {
            out.extend_from_slice(
                format!(
                    "\t{}:   {}\n",
                    status_word(item.index_status),
                    String::from_utf8_lossy(&item.path)
                )
                .as_bytes(),
            );
        }
    }
    if !unstaged.is_empty() {
        out.extend_from_slice(b"\nChanges not staged for commit:\n");
        if hints {
            out.extend_from_slice(b"  (use \"git add <file>...\" to update what will be committed)\n  (use \"git restore <file>...\" to discard changes in working directory)\n\n");
        }
        for item in &unstaged {
            if let Some(description) = submodule_description(repo, item, untracked_mode != "no") {
                out.extend_from_slice(
                    format!(
                        "\tmodified:   {} ({description})\n",
                        String::from_utf8_lossy(&item.path)
                    )
                    .as_bytes(),
                );
            } else {
                out.extend_from_slice(
                    format!(
                        "\t{}:   {}\n",
                        status_word(item.worktree_status),
                        String::from_utf8_lossy(&item.path)
                    )
                    .as_bytes(),
                );
            }
        }
    }
    if !unmerged.is_empty() {
        out.extend_from_slice(b"\nUnmerged paths:\n");
        if hints {
            out.extend_from_slice(b"  (use \"git add <file>...\" to mark resolution)\n\n");
        }
        for item in &unmerged {
            out.extend_from_slice(
                format!(
                    "\t{}:   {}\n",
                    "both modified",
                    String::from_utf8_lossy(&item.path)
                )
                .as_bytes(),
            );
        }
    }
    if !untracked.is_empty() {
        out.extend_from_slice(b"\nUntracked files:\n");
        if hints {
            out.extend_from_slice(
                b"  (use \"git add <file>...\" to include in what will be committed)\n\n",
            );
        }
        for item in &untracked {
            out.extend_from_slice(
                format!("\t{}\n", String::from_utf8_lossy(&item.path)).as_bytes(),
            );
        }
    }
    if !ignored.is_empty() {
        out.extend_from_slice(b"\nIgnored files:\n");
        if hints {
            out.extend_from_slice(
                b"  (use \"git add -f <file>...\" to include in what will be committed)\n\n",
            );
        }
        for item in &ignored {
            out.extend_from_slice(
                format!("\t{}\n", String::from_utf8_lossy(&item.path)).as_bytes(),
            );
        }
    }
    if staged.is_empty() && unstaged.is_empty() && unmerged.is_empty() {
        if untracked.is_empty() && ignored.is_empty() {
            if operation_in_progress {
                out.push(b'\n');
            }
            if untracked_mode == "no" {
                out.extend_from_slice(b"nothing to commit (use -u to show untracked files)\n");
            } else {
                out.extend_from_slice(b"nothing to commit, working tree clean\n");
            }
        } else if staged.is_empty() {
            out.extend_from_slice(b"\nnothing added to commit but untracked files present (use \"git add\" to track)\n");
        }
    } else if staged.is_empty() {
        if hints {
            out.extend_from_slice(
                b"\nno changes added to commit (use \"git add\" and/or \"git commit -a\")\n",
            );
        } else {
            out.extend_from_slice(b"\nno changes added to commit\n");
        }
    } else if untracked_mode == "no" {
        out.extend_from_slice(
            b"Untracked files not listed (use -u option to show untracked files)\n",
        );
    }
    out
}

fn detached_description(
    repo: &ori_core::repo::Repository,
    head: ori_core::ObjectId,
) -> Option<String> {
    let log = fs::read_to_string(repo.git_dir.join("logs/HEAD")).ok()?;
    let refs = repo.enumerate_refs().unwrap_or_default();
    let mut expected = head.to_hex();
    let mut followed_commits = false;
    for line in log.lines().rev() {
        let (metadata, message) = line.split_once('\t')?;
        let mut fields = metadata.split_ascii_whitespace();
        let old = fields.next()?;
        let new = fields.next()?;
        if !new.eq_ignore_ascii_case(&expected) {
            return None;
        }
        if message.starts_with("commit") {
            expected = old.to_owned();
            followed_commits = true;
            continue;
        }
        let target = message
            .strip_prefix("checkout: moving from ")
            .and_then(|text| text.rsplit_once(" to ").map(|(_, to)| to))?;
        let name = detached_target_name(target, new, &head, &refs);
        return Some(format!(
            "HEAD detached {} {name}",
            if followed_commits { "from" } else { "at" }
        ));
    }
    None
}

fn detached_target_name(
    target: &str,
    checkout_oid: &str,
    head: &ori_core::ObjectId,
    refs: &std::collections::BTreeMap<String, ori_core::ObjectId>,
) -> String {
    if let Some(name) = target.strip_prefix("refs/tags/") {
        return name.to_owned();
    }
    if target.starts_with("refs/heads/") || target.starts_with("refs/remotes/") {
        return target.to_owned();
    }
    if refs.contains_key(&format!("refs/heads/{target}")) {
        return format!("refs/heads/{target}");
    }
    if refs.contains_key(&format!("refs/tags/{target}")) {
        return target.to_owned();
    }
    if refs.contains_key(target) {
        return target.to_owned();
    }
    let short_oid = if target == "HEAD" || is_object_name(target, head.kind().size() * 2) {
        checkout_oid.to_owned()
    } else {
        head.to_hex()
    };
    short_oid[..short_oid.len().min(7)].to_owned()
}

fn is_object_name(value: &str, full_length: usize) -> bool {
    value.len() == full_length && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn branch_tracking(
    repo: &ori_core::repo::Repository,
    branch: &str,
) -> Option<(String, usize, usize)> {
    let config = Config::read_all(Some(repo)).ok()?;
    let remote = config.value(&format!("branch.{branch}.remote"))?;
    let merge = config.value(&format!("branch.{branch}.merge"))?;
    let short_merge = merge.strip_prefix("refs/heads/").unwrap_or(merge);
    let (upstream_name, upstream_ref) = if remote == "." {
        (short_merge.to_owned(), merge.to_owned())
    } else {
        (
            format!("{remote}/{short_merge}"),
            format!("refs/remotes/{remote}/{short_merge}"),
        )
    };
    let upstream_oid = repo.resolve_ref(&upstream_ref).ok()?;
    let head_oid = repo.resolve_ref("HEAD").ok()?;
    let local = ori_core::revision::reachable_commits(repo, &[head_oid], false)
        .ok()?
        .into_keys()
        .collect::<std::collections::BTreeSet<_>>();
    let upstream = ori_core::revision::reachable_commits(repo, &[upstream_oid], false)
        .ok()?
        .into_keys()
        .collect::<std::collections::BTreeSet<_>>();
    let ahead = local.difference(&upstream).count();
    let behind = upstream.difference(&local).count();
    Some((upstream_name, ahead, behind))
}

fn stash_count(repo: &ori_core::repo::Repository) -> usize {
    fs::read_to_string(repo.common_dir.join("logs/refs/stash"))
        .map(|log| log.lines().count())
        .unwrap_or_else(|_| usize::from(repo.common_dir.join("refs/stash").exists()))
}

fn read_marker(repo: &ori_core::repo::Repository, name: &str) -> Option<String> {
    fs::read_to_string(repo.git_dir.join(name))
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn active_rebase(repo: &ori_core::repo::Repository) -> Option<(std::path::PathBuf, bool)> {
    let merge = repo.git_dir.join("rebase-merge");
    if merge.is_dir() {
        return Some((merge.clone(), merge.join("interactive").exists()));
    }
    let apply = repo.git_dir.join("rebase-apply");
    if apply.is_dir() && !apply.join("applying").exists() {
        return Some((apply, false));
    }
    None
}

fn append_rebase_progress(
    out: &mut Vec<u8>,
    repo: &ori_core::repo::Repository,
    directory: &std::path::Path,
    interactive: bool,
) {
    let onto = read_marker_from(directory, "onto").unwrap_or_default();
    let short_onto = &onto[..onto.len().min(7)];
    if !interactive {
        out.extend_from_slice(format!("rebase in progress; onto {short_onto}\n").as_bytes());
        return;
    }

    out.extend_from_slice(
        format!("interactive rebase in progress; onto {short_onto}\n").as_bytes(),
    );
    let done = rebase_commands(repo, directory.join("done"));
    let todo = rebase_commands(repo, directory.join("git-rebase-todo"));
    if let Some(last) = done.last() {
        let count = done.len();
        out.extend_from_slice(
            format!(
                "Last command done ({count} command{} done):\n   {last}\n",
                if count == 1 { "" } else { "s" }
            )
            .as_bytes(),
        );
    } else {
        out.extend_from_slice(b"No commands done.\n");
    }
    if let Some(next) = todo.first() {
        let count = todo.len();
        out.extend_from_slice(
            format!(
                "Next command to do ({count} remaining command{}):\n   {next}\n",
                if count == 1 { "" } else { "s" }
            )
            .as_bytes(),
        );
    } else {
        out.extend_from_slice(b"No commands remaining.\n");
    }
}

fn read_marker_from(directory: &std::path::Path, name: &str) -> Option<String> {
    fs::read_to_string(directory.join(name))
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn rebase_commands(repo: &ori_core::repo::Repository, path: std::path::PathBuf) -> Vec<String> {
    fs::read_to_string(path)
        .map(|contents| {
            contents
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(|line| abbreviate_rebase_command(repo, line))
                .collect()
        })
        .unwrap_or_default()
}

fn abbreviate_rebase_command(repo: &ori_core::repo::Repository, line: &str) -> String {
    let Some((command, remainder)) = line.split_once(' ') else {
        return line.to_owned();
    };
    let Some((object_name, description)) = remainder.split_once(' ') else {
        return line.to_owned();
    };
    let full_length = repo.hash.size() * 2;
    if !is_object_name(object_name, full_length) {
        return line.to_owned();
    }
    let short_length = (7..=full_length)
        .find(|length| {
            repo.resolve_object_prefix(&object_name[..*length])
                .is_ok_and(|oid| oid.to_hex() == object_name)
        })
        .unwrap_or(full_length);
    format!("{command} {} {description}", &object_name[..short_length])
}

fn append_operation_hints(
    out: &mut Vec<u8>,
    repo: &ori_core::repo::Repository,
    snapshot: &StatusSnapshot,
    hints: bool,
    staged: bool,
    unmerged: bool,
) {
    let branch = snapshot.branch.as_deref().unwrap_or("HEAD");
    if repo.git_dir.join("MERGE_HEAD").exists() {
        if unmerged {
            out.extend_from_slice(b"You have unmerged paths.\n");
            if hints {
                out.extend_from_slice(b"  (fix conflicts and run \"git commit\")\n  (use \"git merge --abort\" to abort the merge)\n\n");
            }
        } else if repo.read_index().is_ok_and(|index| {
            index
                .extensions
                .iter()
                .any(|extension| extension.signature() == *b"REUC")
        }) {
            out.extend_from_slice(b"All conflicts fixed but you are still merging.\n");
            if hints {
                out.extend_from_slice(b"  (use \"git commit\" to conclude merge)\n\n");
            }
        }
    }
    if repo.git_dir.join("CHERRY_PICK_HEAD").exists()
        && let Some(oid) = read_marker(repo, "CHERRY_PICK_HEAD")
    {
        let short = &oid[..oid.len().min(7)];
        out.extend_from_slice(
            format!("You are currently cherry-picking commit {short}.\n").as_bytes(),
        );
        if hints {
            if unmerged {
                out.extend_from_slice(
                    b"  (fix conflicts and run \"git cherry-pick --continue\")\n",
                );
            } else if staged {
                out.extend_from_slice(
                    b"  (all conflicts fixed: run \"git cherry-pick --continue\")\n",
                );
            } else {
                out.extend_from_slice(b"  (run \"git cherry-pick --continue\" to continue)\n");
            }
            out.extend_from_slice(b"  (use \"git cherry-pick --skip\" to skip this patch)\n  (use \"git cherry-pick --abort\" to cancel the cherry-pick operation)\n\n");
        }
    }
    for dirname in ["rebase-merge", "rebase-apply"] {
        let dir = repo.git_dir.join(dirname);
        if !dir.is_dir() {
            continue;
        }
        let applying = dir.join("applying").exists() && dirname == "rebase-apply";
        if applying {
            out.extend_from_slice(b"You are in the middle of an am session.\n");
            if hints && unmerged {
                out.extend_from_slice(b"  (fix conflicts and then run \"git am --continue\")\n  (use \"git am --skip\" to skip this patch)\n  (use \"git am --abort\" to restore the original branch)\n\n");
            }
            continue;
        }
        let onto = fs::read_to_string(dir.join("onto"))
            .ok()
            .map(|value| value.trim().to_owned())
            .unwrap_or_default();
        let short_onto = &onto[..onto.len().min(7)];
        let head_name = fs::read_to_string(dir.join("head-name"))
            .ok()
            .map(|value| value.trim().to_owned())
            .unwrap_or_else(|| format!("refs/heads/{branch}"));
        let rebasing = head_name.strip_prefix("refs/heads/").unwrap_or(&head_name);
        let editing = dir.join("interactive").exists() && dir.join("amend").exists();
        if editing && !short_onto.is_empty() {
            out.extend_from_slice(
                format!(
                    "You are currently editing a commit while rebasing branch '{rebasing}' on '{short_onto}'.\n"
                )
                .as_bytes(),
            );
        } else if short_onto.is_empty() {
            out.extend_from_slice(
                format!("You are currently rebasing branch '{rebasing}'.\n").as_bytes(),
            );
        } else {
            out.extend_from_slice(
                format!("You are currently rebasing branch '{rebasing}' on '{short_onto}'.\n")
                    .as_bytes(),
            );
        }
        if hints {
            if editing {
                out.extend_from_slice(
                    b"  (use \"git commit --amend\" to amend the current commit)\n  (use \"git rebase --continue\" once you are satisfied with your changes)\n\n",
                );
            } else if unmerged {
                out.extend_from_slice(
                    b"  (fix conflicts and then run \"git rebase --continue\")\n",
                );
            } else if staged {
                out.extend_from_slice(b"  (all conflicts fixed: run \"git rebase --continue\")\n");
            } else {
                out.extend_from_slice(
                    b"  (use \"git rebase --continue\" once you are satisfied with your changes)\n",
                );
            }
            if unmerged {
                out.extend_from_slice(b"  (use \"git rebase --skip\" to skip this patch)\n");
            }
            if !editing {
                out.extend_from_slice(
                    b"  (use \"git rebase --abort\" to check out the original branch)\n\n",
                );
            }
        }
    }
    if let Some(started) = read_marker(repo, "BISECT_START") {
        let bisect_branch = started.strip_prefix("refs/heads/").unwrap_or(&started);
        out.extend_from_slice(
            format!("You are currently bisecting, started from branch '{bisect_branch}'.\n")
                .as_bytes(),
        );
        if hints {
            out.extend_from_slice(
                b"  (use \"git bisect reset\" to get back to the original branch)\n\n",
            );
        }
    }
}
fn comment_prefix(input: &[u8], marker: u8) -> Vec<u8> {
    let mut output =
        Vec::with_capacity(input.len() + input.iter().filter(|byte| **byte == b'\n').count() * 2);
    for line in input.split_inclusive(|byte| *byte == b'\n') {
        output.push(marker);
        if line != b"\n" {
            output.push(b' ');
            output.extend_from_slice(line.strip_suffix(b"\n").unwrap_or(line));
            if line.ends_with(b"\n") {
                output.push(b'\n');
            }
        } else {
            output.push(b'\n');
        }
    }
    output
}

fn status_word(code: char) -> &'static str {
    match code {
        'A' => "new file",
        'D' => "deleted",
        'R' => "renamed",
        'T' => "type changed",
        _ => "modified",
    }
}
