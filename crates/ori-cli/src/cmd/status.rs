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
    Opt::string(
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
    let mut short = false;
    let mut branch_header = false;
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
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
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
    let repo = ori_core::repo::Repository::discover()?;
    let config = Config::read_all(Some(&repo))?;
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
        snapshot.head_oid.and_then(|head| {
            repo.enumerate_refs()
                .ok()?
                .values()
                .any(|oid| *oid == head)
                .then(|| format!("HEAD detached at {}", &head.to_hex()[..7]))
        })
    } else {
        None
    };
    let output = match porcelain {
        Some(1) => porcelain_v1(&snapshot, nul, branch_header),
        Some(2) => porcelain_v2(&snapshot, nul, branch_header),
        _ if short => short_format(&snapshot, nul, branch_header),
        _ => long_format(&snapshot, &config, detached_at.as_deref()),
    };
    io::stdout().lock().write_all(&output)?;
    Ok(())
}

fn usage(message: impl Into<String>) -> Error {
    Error::Usage(format!("error: {}\n{USAGE}", message.into()))
}

fn short_format(snapshot: &StatusSnapshot, nul: bool, branch: bool) -> Vec<u8> {
    let mut out = Vec::new();
    if branch {
        append_branch_v1(&mut out, snapshot);
    }
    for item in &snapshot.items {
        let (x, y) = status_codes(item, false);
        if x == ' ' && y == ' ' {
            continue;
        }
        out.extend_from_slice(format!("{x}{y} ").as_bytes());
        out.extend_from_slice(&format_path(&item.path, nul));
        out.push(if nul { 0 } else { b'\n' });
    }
    out
}
fn porcelain_v1(snapshot: &StatusSnapshot, nul: bool, branch: bool) -> Vec<u8> {
    let mut out = Vec::new();
    if branch {
        append_branch_v1(&mut out, snapshot);
    }
    for item in &snapshot.items {
        let (x, y) = status_codes(item, false);
        out.extend_from_slice(format!("{x}{y} ").as_bytes());
        out.extend_from_slice(&format_path(&item.path, nul));
        out.push(if nul { 0 } else { b'\n' });
    }
    out
}
fn porcelain_v2(snapshot: &StatusSnapshot, nul: bool, branch: bool) -> Vec<u8> {
    let mut out = Vec::new();
    if branch {
        if let Some(oid) = snapshot.head_oid {
            out.extend_from_slice(format!("# branch.oid {oid}\n").as_bytes());
        } else {
            out.extend_from_slice(b"# branch.oid (initial)\n");
        }
        if let Some(name) = &snapshot.branch {
            out.extend_from_slice(format!("# branch.head {name}\n").as_bytes());
        } else {
            out.extend_from_slice(b"# branch.head (detached)\n");
        }
    }
    for item in &snapshot.items {
        let (x, y) = status_codes(item, true);
        if item.untracked || item.ignored {
            out.extend_from_slice(if item.ignored { b"! " } else { b"? " });
            out.extend_from_slice(&format_path(&item.path, nul));
        } else if item.stages.iter().any(Option::is_some) {
            let stages = &item.stages;
            out.extend_from_slice(
                format!(
                    "u {x}{y} N... {:06o} {:06o} {:06o} {:06o} {} {} {} ",
                    stages[0].as_ref().map_or(0, |e| e.mode),
                    stages[1].as_ref().map_or(0, |e| e.mode),
                    stages[2].as_ref().map_or(0, |e| e.mode),
                    item.worktree_mode,
                    stages[0].as_ref().map_or_else(
                        || "0".repeat(item.head_oid.map_or(20, |o| o.kind().size()) * 2),
                        |e| e.oid.to_hex()
                    ),
                    stages[1]
                        .as_ref()
                        .map_or_else(|| "0".repeat(40), |e| e.oid.to_hex()),
                    stages[2]
                        .as_ref()
                        .map_or_else(|| "0".repeat(40), |e| e.oid.to_hex())
                )
                .as_bytes(),
            );
            out.extend_from_slice(&format_path(&item.path, nul));
        } else {
            out.extend_from_slice(
                format!(
                    "1 {x}{y} N... {:06o} {:06o} {:06o} {} {} ",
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
fn append_branch_v1(out: &mut Vec<u8>, snapshot: &StatusSnapshot) {
    match &snapshot.branch {
        Some(name) => out.extend_from_slice(format!("## {name}\n").as_bytes()),
        None => out.extend_from_slice(b"## HEAD (no branch)\n"),
    }
}
fn status_codes(item: &StatusItem, porcelain: bool) -> (char, char) {
    let (mut x, mut y) = (item.index_status, item.worktree_status);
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
fn long_format(snapshot: &StatusSnapshot, config: &Config, detached_at: Option<&str>) -> Vec<u8> {
    let hints = config.value("advice.statushints").is_none_or(is_true)
        && std::env::var("GIT_ADVICE").as_deref() != Ok("0");
    let mut out = Vec::new();
    match &snapshot.branch {
        Some(branch) => out.extend_from_slice(format!("On branch {branch}\n").as_bytes()),
        None => out.extend_from_slice(
            format!(
                "{}\n",
                detached_at.unwrap_or("Not currently on any branch.")
            )
            .as_bytes(),
        ),
    }
    if snapshot.head_oid.is_none() {
        out.extend_from_slice(b"\nNo commits yet\n");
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
    if !staged.is_empty() {
        out.extend_from_slice(b"\nChanges to be committed:\n");
        if hints {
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
            out.extend_from_slice(b"nothing to commit, working tree clean\n");
        } else if staged.is_empty() {
            out.extend_from_slice(b"\nnothing added to commit but untracked files present (use \"git add\" to track)\n");
        }
    } else if staged.is_empty() {
        out.extend_from_slice(
            b"\nno changes added to commit (use \"git add\" and/or \"git commit -a\")\n",
        );
    }
    out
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
