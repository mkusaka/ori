//! Diff-family command parsing and byte-oriented output formatting.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use ori_core::diff::{self, Algorithm, DiffOptions, DiffResult, Whitespace};
use ori_core::hash::HashKind;
use ori_core::object::typed::Commit;
use ori_core::pathspec::{GlobalPathspecFlags, Pathspec};
use ori_core::repo::Repository;
use ori_core::tree_diff::{self, ChangeKind, DiffChange, DiffEntry};
use ori_core::worktree::os_bytes;
use ori_core::{Error, ObjectId, Result};

use super::options::{DeclarativeOption as Opt, OptionKind, ParsedArgs, ParsedToken, ValueKind};

pub(super) const USAGE: &str = "usage: git diff [<options>] [<commit>] [--] [<path>...]";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    spec(Some('0'), "unmerged", ValueKind::Flag),
    spec(Some('1'), "base", ValueKind::Flag),
    spec(Some('2'), "ours", ValueKind::Flag),
    spec(Some('3'), "theirs", ValueKind::Flag),
    spec(Some('B'), "break-rewrites", ValueKind::Optional),
    spec(Some('C'), "find-copies", ValueKind::Optional),
    spec(Some('G'), "pickaxe-g", ValueKind::Required),
    spec(Some('M'), "find-renames", ValueKind::Optional),
    spec(Some('S'), "pickaxe-s", ValueKind::Required),
    spec(Some('R'), "reverse", ValueKind::Flag),
    spec(Some('U'), "unified", ValueKind::Optional),
    spec(Some('b'), "ignore-space-change", ValueKind::Flag),
    spec(Some('c'), "combined", ValueKind::Flag),
    spec(Some('m'), "separate", ValueKind::Flag),
    spec(Some('l'), "rename-limit", ValueKind::Required),
    spec(Some('O'), "order-file", ValueKind::Required),
    spec(Some('p'), "patch", ValueKind::Flag),
    spec(Some('q'), "quiet", ValueKind::Flag),
    spec(Some('r'), "recursive", ValueKind::Flag),
    spec(Some('s'), "no-patch", ValueKind::Flag),
    spec(Some('t'), "tree", ValueKind::Flag),
    spec(Some('w'), "ignore-all-space", ValueKind::Flag),
    spec(Some('z'), "null", ValueKind::Flag),
    spec(None, "abbrev", ValueKind::Optional),
    spec(None, "binary", ValueKind::Flag),
    spec(None, "minimal", ValueKind::Flag),
    spec(None, "patience", ValueKind::Flag),
    spec(None, "histogram", ValueKind::Flag),
    spec(None, "word-diff", ValueKind::Optional),
    spec(None, "word-diff-regex", ValueKind::Required),
    spec(None, "inter-hunk-context", ValueKind::Required),
    spec(None, "cached", ValueKind::Flag),
    spec(None, "cc", ValueKind::Flag),
    spec(None, "color", ValueKind::Optional),
    spec(None, "diff-filter", ValueKind::Required),
    spec(None, "dst-prefix", ValueKind::Required),
    spec(None, "exit-code", ValueKind::Flag),
    spec(None, "full-index", ValueKind::Flag),
    spec(None, "find-copies-harder", ValueKind::Flag),
    spec(None, "ignore-blank-lines", ValueKind::Flag),
    spec(None, "ignore-cr-at-eol", ValueKind::Flag),
    spec(None, "ignore-space-at-eol", ValueKind::Flag),
    spec(None, "name-only", ValueKind::Flag),
    spec(None, "name-status", ValueKind::Flag),
    spec(None, "no-color", ValueKind::Flag),
    spec(None, "no-ext-diff", ValueKind::Flag),
    spec(None, "no-index", ValueKind::Flag),
    spec(None, "no-prefix", ValueKind::Flag),
    spec(None, "no-renames", ValueKind::Flag),
    spec(None, "numstat", ValueKind::Flag),
    spec(None, "patch-with-raw", ValueKind::Flag),
    spec(None, "patch-with-stat", ValueKind::Flag),
    spec(None, "raw", ValueKind::Flag),
    spec(None, "relative", ValueKind::Optional),
    spec(None, "root", ValueKind::Flag),
    spec(None, "shortstat", ValueKind::Flag),
    spec(None, "check", ValueKind::Flag),
    spec(None, "submodule", ValueKind::Optional),
    spec(None, "src-prefix", ValueKind::Required),
    spec(None, "staged", ValueKind::Flag),
    spec(None, "stat", ValueKind::Optional),
    spec(None, "stat-count", ValueKind::Required),
    spec(None, "stat-name-width", ValueKind::Required),
    spec(None, "stat-width", ValueKind::Required),
    spec(None, "summary", ValueKind::Flag),
    spec(None, "text", ValueKind::Flag),
    spec(None, "no-commit-id", ValueKind::Flag),
    spec(None, "stdin", ValueKind::Flag),
    spec(None, "dirstat", ValueKind::Optional),
    spec(None, "ignore-matching-lines", ValueKind::Required),
    spec(None, "ignore-submodules", ValueKind::Optional),
];

const fn spec(short: Option<char>, long: &'static str, value: ValueKind) -> Opt {
    let kind = match value {
        ValueKind::Flag => OptionKind::Boolean,
        ValueKind::Required => OptionKind::String,
        ValueKind::Optional => OptionKind::OptionalString,
    };
    Opt::new(
        short,
        Some(long),
        kind,
        false,
        if matches!(value, ValueKind::Flag) {
            None
        } else {
            Some("value")
        },
        "diff option",
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Patch,
    Raw,
    NameOnly,
    NameStatus,
    Stat,
    Numstat,
    Shortstat,
    Summary,
}

#[derive(Clone, Debug)]
pub struct RenderOptions {
    format: Format,
    pub patch: bool,
    exit_code: bool,
    quiet: bool,
    reverse: bool,
    nul: bool,
    full_index: bool,
    abbrev: usize,
    abbrev_explicit: bool,
    raw_full: bool,
    context: usize,
    inter_hunk_context: usize,
    algorithm: Algorithm,
    algorithm_explicit: bool,
    word_diff: bool,
    whitespace: Whitespace,
    ignore_blank_lines: bool,
    ignore_matching_lines: Vec<Vec<u8>>,
    src_prefix: Vec<u8>,
    dst_prefix: Vec<u8>,
    no_prefix: bool,
    rename_threshold: Option<u8>,
    copy_threshold: Option<u8>,
    copies_harder: bool,
    rename_limit: usize,
    diff_filter: Option<Vec<u8>>,
    stat_width: usize,
    stat_name_width: Option<usize>,
    stat_count: Option<usize>,
    order_file: Option<PathBuf>,
    explicit_format: bool,
    raw_worktree_zero: bool,
    check: bool,
    submodule: bool,
    submodule_format: Option<String>,
    ignore_submodules: Option<String>,
    pickaxe: Option<(bool, Vec<u8>)>,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            format: Format::Patch,
            patch: true,
            exit_code: false,
            quiet: false,
            reverse: false,
            nul: false,
            full_index: false,
            abbrev: 7,
            abbrev_explicit: false,
            raw_full: false,
            context: 3,
            inter_hunk_context: 0,
            algorithm: Algorithm::Myers,
            algorithm_explicit: false,
            word_diff: false,
            whitespace: Whitespace::Exact,
            ignore_blank_lines: false,
            ignore_matching_lines: Vec::new(),
            src_prefix: b"a/".to_vec(),
            dst_prefix: b"b/".to_vec(),
            no_prefix: false,
            rename_threshold: None,
            copy_threshold: None,
            copies_harder: false,
            rename_limit: 0,
            diff_filter: None,
            stat_width: 80,
            stat_name_width: None,
            stat_count: None,
            order_file: None,
            explicit_format: false,
            raw_worktree_zero: false,
            check: false,
            submodule: false,
            submodule_format: None,
            ignore_submodules: None,
            pickaxe: None,
        }
    }
}

#[derive(Clone, Debug, Default)]
struct Parsed {
    render: RenderOptions,
    cached: bool,
    no_index: bool,
    root: bool,
    stdin: bool,
    no_commit_id: bool,
    recursive: bool,
    tree: bool,
    no_patch: bool,
    copies: bool,
    break_rewrites: bool,
    revisions: Vec<String>,
    paths: Vec<Vec<u8>>,
}

fn parse(parsed: ParsedArgs, default: Format) -> Result<Parsed> {
    let mut out = Parsed::default();
    out.render.format = default;
    out.render.patch = default == Format::Patch;
    let separator_index = parsed
        .ordered
        .iter()
        .position(|token| matches!(token, ParsedToken::Argument(arg) if arg == "--"));
    for token in &parsed.ordered {
        match token {
            super::options::ParsedToken::Option(option) => {
                let value = option.value.as_ref().and_then(|v| v.to_str());
                let require_usize = |what: &str| -> Result<usize> {
                    value
                        .and_then(|v| v.parse().ok())
                        .ok_or_else(|| usage(format!("invalid {what}")))
                };
                match option.name.as_str() {
                    "unmerged" => {}
                    "base" | "ours" | "theirs" => {}
                    "break-rewrites" => {
                        out.break_rewrites = true;
                        out.render.rename_threshold =
                            Some(value.and_then(parse_percent).unwrap_or(60));
                    }
                    "find-copies" => {
                        out.copies = true;
                        out.render.copy_threshold =
                            Some(value.and_then(parse_percent).unwrap_or(50));
                    }
                    "find-copies-harder" => {
                        out.copies = true;
                        out.render.copy_threshold = Some(50);
                        out.render.copies_harder = true;
                    }
                    "rename-limit" => out.render.rename_limit = require_usize("-l")?,
                    "pickaxe-s" => {
                        out.render.pickaxe = Some((false, value.unwrap_or("").as_bytes().to_vec()))
                    }
                    "pickaxe-g" => {
                        out.render.pickaxe = Some((true, value.unwrap_or("").as_bytes().to_vec()))
                    }
                    "find-renames" => {
                        out.render.rename_threshold =
                            Some(value.and_then(parse_percent).unwrap_or(50))
                    }
                    "no-renames" => out.render.rename_threshold = None,
                    "reverse" => out.render.reverse = true,
                    "unified" => {
                        out.render.context = value.and_then(|v| v.parse().ok()).unwrap_or(3)
                    }
                    "inter-hunk-context" => {
                        out.render.inter_hunk_context = require_usize("--inter-hunk-context")?
                    }
                    "minimal" => {
                        out.render.algorithm = Algorithm::Minimal;
                        out.render.algorithm_explicit = true;
                    }
                    "patience" => {
                        out.render.algorithm = Algorithm::Patience;
                        out.render.algorithm_explicit = true;
                    }
                    "histogram" => {
                        out.render.algorithm = Algorithm::Histogram;
                        out.render.algorithm_explicit = true;
                    }
                    "word-diff" => out.render.word_diff = value != Some("none"),
                    "word-diff-regex" => out.render.word_diff = true,
                    "ignore-space-change" => out.render.whitespace = Whitespace::IgnoreChange,
                    "ignore-all-space" => out.render.whitespace = Whitespace::IgnoreAll,
                    "ignore-space-at-eol" => out.render.whitespace = Whitespace::IgnoreSpaceAtEol,
                    "ignore-cr-at-eol" => out.render.whitespace = Whitespace::IgnoreCrAtEol,
                    "ignore-blank-lines" => out.render.ignore_blank_lines = true,
                    "ignore-matching-lines" => out
                        .render
                        .ignore_matching_lines
                        .push(value.unwrap_or("").as_bytes().to_vec()),
                    "combined" | "cc" | "separate" => {}
                    "patch" => {
                        out.render.format = Format::Patch;
                        out.render.patch = true;
                        out.render.explicit_format = true;
                    }
                    "patch-with-stat" => {
                        out.render.format = Format::Stat;
                        out.render.patch = false;
                        out.render.explicit_format = true;
                    }
                    "patch-with-raw" => {
                        out.render.format = Format::Raw;
                        out.render.patch = false;
                        out.render.explicit_format = true;
                    }
                    "quiet" => {
                        out.render.quiet = true;
                        out.render.exit_code = true;
                    }
                    "recursive" => out.recursive = true,
                    "no-patch" | "no-patch-short" => {
                        out.no_patch = true;
                        out.render.patch = false;
                    }
                    "tree" => out.tree = true,
                    "null" => out.render.nul = true,
                    "abbrev" => {
                        out.render.abbrev = value.and_then(|v| v.parse().ok()).unwrap_or(7);
                        out.render.abbrev_explicit = true;
                    }
                    "binary" => {
                        out.render.full_index = true;
                        out.render.patch = true;
                    }
                    "cached" | "staged" => out.cached = true,
                    "no-index" => out.no_index = true,
                    "no-ext-diff" => {}
                    "color" | "no-color" => {}
                    "diff-filter" => out.render.diff_filter = value.map(|s| s.as_bytes().to_vec()),
                    "dst-prefix" => {
                        out.render.dst_prefix = value.unwrap_or("b/").as_bytes().to_vec()
                    }
                    "src-prefix" => {
                        out.render.src_prefix = value.unwrap_or("a/").as_bytes().to_vec()
                    }
                    "exit-code" => out.render.exit_code = true,
                    "full-index" => out.render.full_index = true,
                    "name-only" => {
                        out.render.format = Format::NameOnly;
                        out.render.patch = false;
                        out.render.explicit_format = true;
                    }
                    "name-status" => {
                        out.render.format = Format::NameStatus;
                        out.render.patch = false;
                        out.render.explicit_format = true;
                    }
                    "raw" => {
                        out.render.format = Format::Raw;
                        out.render.patch = false;
                        out.render.explicit_format = true;
                    }
                    "stat" => {
                        out.render.format = Format::Stat;
                        out.render.patch = false;
                        out.render.explicit_format = true;
                        if let Some(v) = value {
                            parse_stat_args(&mut out.render, v)?;
                        }
                    }
                    "numstat" => {
                        out.render.format = Format::Numstat;
                        out.render.patch = false;
                        out.render.explicit_format = true;
                    }
                    "shortstat" => {
                        out.render.format = Format::Shortstat;
                        out.render.patch = false;
                        out.render.explicit_format = true;
                    }
                    "summary" => {
                        out.render.format = Format::Summary;
                        out.render.patch = false;
                        out.render.explicit_format = true;
                    }
                    "check" => out.render.check = true,
                    "submodule" => {
                        out.render.submodule = true;
                        out.render.submodule_format = Some(value.unwrap_or("log").to_owned());
                    }
                    "ignore-submodules" => {
                        out.render.ignore_submodules = Some(value.unwrap_or("all").to_owned())
                    }
                    "no-prefix" => out.render.no_prefix = true,
                    "relative" => {}
                    "root" => out.root = true,
                    "no-commit-id" => out.no_commit_id = true,
                    "stdin" => out.stdin = true,
                    "stat-count" => out.render.stat_count = Some(require_usize("--stat-count")?),
                    "stat-name-width" => {
                        out.render.stat_name_width = Some(require_usize("--stat-name-width")?)
                    }
                    "stat-width" => out.render.stat_width = require_usize("--stat-width")?,
                    "order-file" => out.render.order_file = value.map(PathBuf::from),
                    "dirstat" => {
                        out.render.format = Format::Stat;
                        out.render.patch = false;
                        out.render.explicit_format = true;
                    }
                    _ => {}
                }
            }
            super::options::ParsedToken::Argument(_) => {}
        }
    }
    if let Some(separator) = separator_index {
        out.revisions = parsed.ordered[..separator]
            .iter()
            .filter_map(|token| match token {
                ParsedToken::Argument(arg) => Some(arg.to_string_lossy().into_owned()),
                ParsedToken::Option(_) => None,
            })
            .collect();
        out.paths = parsed.ordered[separator + 1..]
            .iter()
            .filter_map(|token| match token {
                ParsedToken::Argument(arg) => Some(os_bytes(arg).to_vec()),
                ParsedToken::Option(_) => None,
            })
            .collect();
    } else {
        out.revisions = parsed
            .arguments
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
    }
    Ok(out)
}

fn parse_percent(value: &str) -> Option<u8> {
    let text = value.strip_suffix('%').unwrap_or(value);
    if text.is_empty() {
        return None;
    }
    let number = if value.ends_with('%') {
        text.parse::<u16>().ok()?
    } else if text.contains('.') {
        (text.parse::<f64>().ok()? * 100.0).round() as u16
    } else {
        let n = text.parse::<u16>().ok()?;
        if n <= 10 { n * 10 } else { n }
    };
    Some(number.min(100) as u8)
}

fn parse_stat_args(options: &mut RenderOptions, value: &str) -> Result<()> {
    let fields = value.split(',').collect::<Vec<_>>();
    if let Some(v) = fields.first().filter(|v| !v.is_empty()) {
        options.stat_width = v.parse().map_err(|_| usage("invalid --stat width"))?;
    }
    if let Some(v) = fields.get(1).filter(|v| !v.is_empty()) {
        options.stat_name_width = Some(v.parse().map_err(|_| usage("invalid --stat name width"))?);
    }
    if let Some(v) = fields.get(2).filter(|v| !v.is_empty()) {
        options.stat_count = Some(v.parse().map_err(|_| usage("invalid --stat count"))?);
    }
    Ok(())
}

fn usage(message: impl Into<String>) -> Error {
    Error::Usage(format!("error: {}\n{USAGE}", message.into()))
}

fn apply_diff_config(repo: &Repository, render: &mut RenderOptions) -> Result<()> {
    let config = ori_core::config::Config::read_all(Some(repo))?;
    if render.ignore_submodules.is_none() {
        render.ignore_submodules = config.value("diff.ignoreSubmodules").map(str::to_owned);
    }
    if let Some(value) = config.value("diff.interHunkContext") {
        render.inter_hunk_context = value.parse::<usize>().map_err(|_| {
            Error::fatal(format!(
                "bad numeric config value '{value}' for 'diff.interhunkcontext' in file .git/config: invalid unit"
            ))
        })?;
    }
    if !render.algorithm_explicit
        && let Some(value) = config.value("diff.algorithm")
    {
        render.algorithm = match value {
            "myers" | "default" => Algorithm::Myers,
            "minimal" => Algorithm::Minimal,
            "patience" => Algorithm::Patience,
            "histogram" => Algorithm::Histogram,
            _ => {
                return Err(Error::fatal(format!(
                    "bad config value for 'diff.algorithm': {value}"
                )));
            }
        };
    }
    Ok(())
}

pub fn run(parsed: ParsedArgs) -> Result<()> {
    execute(parsed, Format::Patch, Command::Diff)
}
pub fn diff_files(parsed: ParsedArgs) -> Result<()> {
    execute(parsed, Format::Raw, Command::Files)
}
pub fn diff_index(parsed: ParsedArgs) -> Result<()> {
    execute(parsed, Format::Raw, Command::Index)
}
pub fn diff_tree(parsed: ParsedArgs) -> Result<()> {
    execute(parsed, Format::Raw, Command::Tree)
}

#[derive(Clone, Copy)]
enum Command {
    Diff,
    Files,
    Index,
    Tree,
}

fn execute(args: ParsedArgs, default: Format, command: Command) -> Result<()> {
    if args.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    let mut parsed = parse(args, default)?;
    if parsed.no_index {
        return no_index(&parsed);
    }
    let repo = Repository::discover()?;
    classify_positionals(&mut parsed, command, &repo);
    apply_diff_config(&repo, &mut parsed.render)?;
    if matches!(command, Command::Diff) && parsed.render.submodule_format.is_none() {
        parsed.render.submodule_format = ori_core::config::Config::read_all(Some(&repo))?
            .value("diff.submodule")
            .map(str::to_owned);
    }
    if let Some(format) = parsed.render.submodule_format.as_deref()
        && !matches!(format, "short" | "log" | "diff")
    {
        return Err(Error::fatal(format!(
            "bad config value for 'diff.submodule': {format}"
        )));
    }
    let comparison = match command {
        Command::Files => compare_files(&repo, &parsed),
        Command::Index => compare_index(&repo, &parsed),
        Command::Tree => compare_tree_command(&repo, &parsed),
        Command::Diff => compare_diff(&repo, &parsed),
    };
    let mut changes = match comparison {
        Ok(changes) => changes,
        Err(_)
            if (parsed.render.quiet || parsed.render.exit_code)
                && parsed.revisions.iter().any(|rev| rev.contains('^'))
                && repo.resolve_ref("HEAD").is_err() =>
        {
            return Err(Error::Exit(1, String::new()));
        }
        Err(error) => return Err(error),
    };
    let options = apply_pathspec(&repo, &parsed, changes)?;
    changes = options;
    let mut render = parsed.render.clone();
    render.raw_full = default == Format::Raw && !render.abbrev_explicit;
    if matches!(command, Command::Files | Command::Index | Command::Tree)
        && !render.explicit_format
        && render.patch
    {
        render.format = Format::Raw;
        render.patch = false;
    }
    let copy_sources = if render.copies_harder {
        unchanged_sources(&repo, &parsed, command)?
    } else {
        Vec::new()
    };
    changes.retain(|change| effective_change(change, &render));
    apply_submodule_ignore(&repo, &mut changes, render.ignore_submodules.as_deref())?;
    changes = apply_pickaxe(changes, &render);
    if render.reverse {
        reverse_changes(&mut changes);
    }
    if render.rename_threshold.is_some() || render.copy_threshold.is_some() {
        let threshold = render
            .rename_threshold
            .or(render.copy_threshold)
            .unwrap_or(50);
        tree_diff::detect_renames(
            &mut changes,
            threshold,
            render.copy_threshold.is_some(),
            render.copies_harder,
            render.rename_limit,
        );
    }
    if render.copies_harder {
        let sources = filter_copy_sources(&repo, &parsed, copy_sources)?;
        tree_diff::detect_copies(
            &mut changes,
            &sources,
            render.copy_threshold.unwrap_or(50),
            render.rename_limit,
        );
    }
    order_changes(&mut changes, render.order_file.as_deref())?;
    changes = filter_changes(changes, render.diff_filter.as_deref());
    render.raw_worktree_zero = matches!(command, Command::Files)
        || matches!(command, Command::Index) && !parsed.cached
        || matches!(command, Command::Diff) && parsed.revisions.is_empty() && !parsed.cached;
    let mut output = if render.submodule_format.as_deref() == Some("log") {
        submodule_worktree_notes(
            &repo,
            render.ignore_submodules.as_deref().unwrap_or("untracked"),
        )?
    } else {
        Vec::new()
    };
    output.extend(render_changes(&repo, &changes, &render)?);
    if matches!(command, Command::Tree) && parsed.revisions.len() == 1 && !parsed.no_commit_id {
        let oid = ori_core::revision::resolve(&repo, &parsed.revisions[0])?;
        let mut prefixed = format!("{oid}\n").into_bytes();
        prefixed.extend_from_slice(&output);
        output = prefixed;
    }
    let check_output = if render.check {
        check_whitespace(&repo, &changes)?
    } else {
        Vec::new()
    };
    if !render.quiet {
        io::stdout().write_all(&check_output)?;
        io::stdout().write_all(&output)?;
    }
    if matches!(command, Command::Tree)
        && parsed.stdin
        && render.exit_code
        && parsed.revisions.is_empty()
    {
        return Err(Error::Exit(1, String::new()));
    }
    if render.check && !check_output.is_empty() {
        return Err(Error::Exit(
            if render.exit_code { 3 } else { 2 },
            String::new(),
        ));
    }
    if render.submodule && changes.is_empty() && (render.exit_code || render.quiet) {
        return Err(Error::Exit(1, String::new()));
    }
    if render.exit_code && !changes.is_empty() {
        return Err(Error::Exit(1, String::new()));
    }
    Ok(())
}

fn classify_positionals(parsed: &mut Parsed, command: Command, repo: &Repository) {
    if parsed.no_index {
        return;
    }
    match command {
        Command::Files => {
            parsed
                .paths
                .extend(parsed.revisions.drain(..).map(String::into_bytes));
        }
        Command::Index => {
            if parsed.revisions.len() > 1 {
                parsed
                    .paths
                    .extend(parsed.revisions.drain(1..).map(String::into_bytes));
            }
        }
        Command::Tree => {
            if parsed.revisions.len() > 2 {
                parsed
                    .paths
                    .extend(parsed.revisions.drain(2..).map(String::into_bytes));
            }
        }
        Command::Diff if parsed.cached => {
            if parsed.revisions.len() > 1 {
                parsed
                    .paths
                    .extend(parsed.revisions.drain(1..).map(String::into_bytes));
            } else if parsed.revisions.len() == 1
                && !is_treeish(repo, &parsed.revisions[0])
                && pathspec_matches_index(repo, parsed.revisions[0].as_bytes())
            {
                parsed.paths.push(parsed.revisions.remove(0).into_bytes());
            }
        }
        Command::Diff => {}
    }
}

#[cfg(unix)]
fn os_string(bytes: &[u8]) -> OsString {
    use std::os::unix::ffi::OsStringExt;
    OsString::from_vec(bytes.to_vec())
}
#[cfg(not(unix))]
fn os_string(bytes: &[u8]) -> OsString {
    OsString::from(String::from_utf8_lossy(bytes).into_owned())
}

fn unchanged_sources(
    repo: &Repository,
    parsed: &Parsed,
    command: Command,
) -> Result<Vec<DiffEntry>> {
    let (old, new) = match command {
        Command::Files => {
            let old = tree_diff::index_snapshot(repo)?;
            let new = tree_diff::worktree_snapshot(repo, old.keys().cloned())?;
            (old, new)
        }
        Command::Index => {
            let before = maybe_tree_snapshot(
                repo,
                parsed
                    .revisions
                    .first()
                    .map(String::as_str)
                    .unwrap_or("HEAD"),
            )?;
            if parsed.cached {
                (before, tree_diff::index_snapshot(repo)?)
            } else {
                let index = tree_diff::index_snapshot(repo)?;
                let paths = before
                    .keys()
                    .chain(index.keys())
                    .cloned()
                    .collect::<Vec<_>>();
                let mut paths = paths;
                paths.sort();
                paths.dedup();
                let work = tree_diff::worktree_snapshot(repo, paths)?;
                (before, work)
            }
        }
        Command::Tree if parsed.revisions.len() >= 2 => (
            tree_diff::tree_snapshot(repo, &parsed.revisions[0])?,
            tree_diff::tree_snapshot(repo, &parsed.revisions[1])?,
        ),
        Command::Tree if parsed.revisions.len() == 1 => {
            let commit = Commit::parse(
                &repo
                    .read_object(&ori_core::revision::resolve(repo, &parsed.revisions[0])?)?
                    .data,
                repo.hash,
            )?;
            let old = if let Some(parent) = commit.parents.first() {
                tree_diff::tree_snapshot(repo, &parent.to_hex())?
            } else {
                BTreeMap::new()
            };
            (old, tree_diff::tree_snapshot(repo, &parsed.revisions[0])?)
        }
        Command::Tree => (BTreeMap::new(), BTreeMap::new()),
        Command::Diff if parsed.cached => (
            maybe_tree_snapshot(
                repo,
                parsed
                    .revisions
                    .first()
                    .map(String::as_str)
                    .unwrap_or("HEAD"),
            )?,
            tree_diff::index_snapshot(repo)?,
        ),
        Command::Diff if parsed.revisions.len() >= 2 => (
            tree_diff::tree_snapshot(repo, &parsed.revisions[0])?,
            tree_diff::tree_snapshot(repo, &parsed.revisions[1])?,
        ),
        Command::Diff
            if parsed
                .revisions
                .first()
                .is_some_and(|r| is_treeish(repo, r)) =>
        {
            let old = tree_diff::tree_snapshot(repo, &parsed.revisions[0])?;
            let index = tree_diff::index_snapshot(repo)?;
            let paths = old.keys().chain(index.keys()).cloned().collect::<Vec<_>>();
            let mut paths = paths;
            paths.sort();
            paths.dedup();
            (old, tree_diff::worktree_snapshot(repo, paths)?)
        }
        Command::Diff => {
            let old = tree_diff::index_snapshot(repo)?;
            let new = tree_diff::worktree_snapshot(repo, old.keys().cloned())?;
            (old, new)
        }
    };
    Ok(old
        .iter()
        .filter_map(|(path, entry)| {
            new.get(path)
                .filter(|other| other.mode == entry.mode && other.data == entry.data)
                .map(|_| entry.clone())
        })
        .collect())
}

fn filter_copy_sources(
    repo: &Repository,
    parsed: &Parsed,
    sources: Vec<DiffEntry>,
) -> Result<Vec<DiffEntry>> {
    if parsed.paths.is_empty() {
        return Ok(sources);
    }
    let (prefix, root) = repo_prefix(repo);
    let spec = Pathspec::parse(
        &parsed.paths,
        &prefix,
        &root,
        GlobalPathspecFlags::from_environment(),
    )?;
    Ok(sources
        .into_iter()
        .filter(|entry| spec.match_path(&entry.path, None).is_some())
        .collect())
}

fn full_worktree_snapshot(repo: &Repository) -> Result<BTreeMap<Vec<u8>, DiffEntry>> {
    let root = repo
        .worktree
        .as_deref()
        .ok_or_else(|| Error::fatal("this operation must be run in a work tree"))?;
    let mut paths = Vec::new();
    collect_regular_files(root, Path::new(""), &mut paths)?;
    paths.retain(|path| {
        !path_label(path)
            .split(|byte| *byte == b'/')
            .any(|part| part == b".git")
    });
    let mut snapshot = BTreeMap::new();
    for relative in paths {
        let path = path_label(&relative);
        snapshot.insert(
            path.clone(),
            tree_diff::filesystem_entry(&root.join(relative), path, repo.hash)?,
        );
    }
    Ok(snapshot)
}

fn compare_files(repo: &Repository, _parsed: &Parsed) -> Result<Vec<DiffChange>> {
    let index = tree_diff::index_snapshot(repo)?;
    let work = tree_diff::worktree_snapshot(repo, index.keys().cloned())?;
    Ok(tree_diff::compare(&index, &work))
}

fn compare_index(repo: &Repository, parsed: &Parsed) -> Result<Vec<DiffChange>> {
    let treeish = parsed
        .revisions
        .first()
        .map(String::as_str)
        .unwrap_or("HEAD");
    let tree = maybe_tree_snapshot(repo, treeish)?;
    if parsed.cached {
        let mut index = tree_diff::index_snapshot(repo)?;
        if parsed.render.copies_harder {
            for (path, entry) in full_worktree_snapshot(repo)?.into_iter() {
                index.entry(path).or_insert(entry);
            }
        }
        Ok(tree_diff::compare(&tree, &index))
    } else {
        let index = tree_diff::index_snapshot(repo)?;
        let mut paths = tree.keys().chain(index.keys()).cloned().collect::<Vec<_>>();
        paths.sort();
        paths.dedup();
        let mut work = tree_diff::worktree_snapshot(repo, paths)?;
        if parsed.render.copies_harder {
            work = full_worktree_snapshot(repo)?;
        }
        Ok(tree_diff::compare(&tree, &work))
    }
}

fn compare_diff(repo: &Repository, parsed: &Parsed) -> Result<Vec<DiffChange>> {
    if parsed.cached {
        let before = parsed
            .revisions
            .first()
            .map(String::as_str)
            .unwrap_or("HEAD");
        let old = maybe_tree_snapshot(repo, before)?;
        let mut new = tree_diff::index_snapshot(repo)?;
        if parsed.render.copies_harder {
            for (path, entry) in full_worktree_snapshot(repo)?.into_iter() {
                new.entry(path).or_insert(entry);
            }
        }
        return Ok(tree_diff::compare(&old, &new));
    }
    if parsed.revisions.len() == 1
        && let Some((left, right)) = parsed.revisions[0].split_once("...")
    {
        let left = if left.is_empty() { "HEAD" } else { left };
        let right = if right.is_empty() { "HEAD" } else { right };
        let left = ori_core::revision::resolve(repo, &format!("{left}^{{commit}}"))?;
        let right = ori_core::revision::resolve(repo, &format!("{right}^{{commit}}"))?;
        let base = ori_core::revision::merge_bases(repo, &[left, right])?
            .into_iter()
            .next()
            .ok_or_else(|| Error::fatal("no merge base found"))?;
        let base_tree = ori_core::revision::read_commit(repo, base)?.tree;
        let old = tree_diff::tree_snapshot(repo, &base_tree.to_hex())?;
        let new = tree_diff::tree_snapshot(repo, &right.to_hex())?;
        return Ok(tree_diff::compare(&old, &new));
    }
    if parsed.revisions.len() == 1
        && let Some((left, right)) = parsed.revisions[0].split_once("..")
    {
        let left = if left.is_empty() { "HEAD" } else { left };
        let right = if right.is_empty() { "HEAD" } else { right };
        return Ok(tree_diff::compare(
            &tree_diff::tree_snapshot(repo, left)?,
            &tree_diff::tree_snapshot(repo, right)?,
        ));
    }
    if parsed.revisions.len() >= 2 {
        let left = tree_diff::tree_snapshot(repo, &parsed.revisions[0])?;
        let right = tree_diff::tree_snapshot(repo, &parsed.revisions[1])?;
        return Ok(tree_diff::compare(&left, &right));
    }
    if let Some(rev) = parsed.revisions.first() {
        if is_treeish(repo, rev) {
            let tree = tree_diff::tree_snapshot(repo, rev)?;
            let index = tree_diff::index_snapshot(repo)?;
            let paths = tree.keys().chain(index.keys()).cloned().collect::<Vec<_>>();
            return Ok(tree_diff::compare(
                &tree,
                &tree_diff::worktree_snapshot(repo, paths)?,
            ));
        }
        let index = tree_diff::index_snapshot(repo)?;
        let wanted = parsed
            .revisions
            .iter()
            .map(|value| value.as_bytes().to_vec())
            .collect::<Vec<_>>();
        let selected = index
            .keys()
            .filter(|path| {
                wanted.iter().any(|name| {
                    let mut prefix = name.clone();
                    prefix.push(b'/');
                    path.as_slice() == name.as_slice() || path.starts_with(&prefix)
                })
            })
            .cloned()
            .collect::<Vec<_>>();
        return Ok(tree_diff::compare(
            &index,
            &tree_diff::worktree_snapshot(repo, selected)?,
        ));
    }
    compare_files(repo, parsed)
}

fn compare_tree_command(repo: &Repository, parsed: &Parsed) -> Result<Vec<DiffChange>> {
    let revisions = &parsed.revisions;
    if revisions.is_empty() && parsed.stdin {
        let mut input = String::new();
        io::stdin().read_to_string(&mut input)?;
        let mut output = Vec::new();
        for line in input.lines() {
            let pair = line.split_whitespace().collect::<Vec<_>>();
            if pair.len() >= 2 {
                let a = tree_diff::tree_snapshot(repo, pair[0])?;
                let b = tree_diff::tree_snapshot(repo, pair[1])?;
                output.extend(tree_diff::compare(&a, &b));
            }
        }
        return Ok(output);
    }
    if revisions.len() >= 2 {
        return Ok(tree_diff::compare(
            &tree_diff::tree_snapshot(repo, &revisions[0])?,
            &tree_diff::tree_snapshot(repo, &revisions[1])?,
        ));
    }
    let Some(rev) = revisions.first() else {
        return Err(usage("diff-tree requires a tree-ish"));
    };
    let commit_oid = ori_core::revision::resolve(repo, rev)?;
    let object = repo.read_object(&commit_oid)?;
    let commit = if object.kind == ori_core::object::ObjectKind::Commit {
        Some(Commit::parse(&object.data, repo.hash)?)
    } else {
        None
    };
    if let Some(commit) = commit {
        if commit.parents.is_empty() {
            if parsed.root {
                let empty = BTreeMap::new();
                return Ok(tree_diff::compare(
                    &empty,
                    &tree_diff::tree_snapshot(repo, rev)?,
                ));
            }
            return Ok(Vec::new());
        }
        let after = tree_diff::tree_snapshot(repo, rev)?;
        let mut output = Vec::new();
        for parent in commit.parents {
            let before = tree_diff::tree_snapshot(repo, &parent.to_hex())?;
            output.extend(tree_diff::compare(&before, &after));
        }
        Ok(output)
    } else {
        Err(Error::fatal("diff-tree requires a tree-ish"))
    }
}

fn maybe_tree_snapshot(repo: &Repository, name: &str) -> Result<BTreeMap<Vec<u8>, DiffEntry>> {
    if name == "HEAD" && repo.resolve_ref("HEAD").is_err() {
        return Ok(BTreeMap::new());
    }
    tree_diff::tree_snapshot(repo, name)
}
fn is_treeish(repo: &Repository, name: &str) -> bool {
    tree_diff::tree_snapshot(repo, name).is_ok()
}

fn pathspec_matches_index(repo: &Repository, path: &[u8]) -> bool {
    let Ok(index) = repo.read_index() else {
        return false;
    };
    let (prefix, root) = repo_prefix(repo);
    let Ok(spec) = Pathspec::parse(
        &[path.to_vec()],
        &prefix,
        &root,
        GlobalPathspecFlags::from_environment(),
    ) else {
        return false;
    };
    index
        .entries
        .iter()
        .any(|entry| spec.match_path(&entry.path, None).is_some())
}

fn apply_pathspec(
    repo: &Repository,
    parsed: &Parsed,
    changes: Vec<DiffChange>,
) -> Result<Vec<DiffChange>> {
    if parsed.paths.is_empty() {
        return Ok(changes);
    }
    let (prefix, root) = repo_prefix(repo);
    let spec = Pathspec::parse(
        &parsed.paths,
        &prefix,
        &root,
        GlobalPathspecFlags::from_environment(),
    )?;
    Ok(changes
        .into_iter()
        .filter(|change| spec.match_path(change.path(), None).is_some())
        .collect())
}

fn repo_prefix(repo: &Repository) -> (Vec<u8>, Vec<u8>) {
    #[cfg(unix)]
    use std::os::unix::ffi::OsStrExt;
    let root = repo.worktree.as_ref().map_or_else(Vec::new, |path| {
        #[cfg(unix)]
        {
            path.as_os_str().as_bytes().to_vec()
        }
        #[cfg(not(unix))]
        {
            path.to_string_lossy().as_bytes().to_vec()
        }
    });
    let prefix = repo
        .worktree
        .as_ref()
        .and_then(|root| {
            std::env::current_dir()
                .ok()?
                .strip_prefix(root)
                .ok()
                .map(|path| {
                    #[cfg(unix)]
                    {
                        path.as_os_str().as_bytes().to_vec()
                    }
                    #[cfg(not(unix))]
                    {
                        path.to_string_lossy().as_bytes().to_vec()
                    }
                })
        })
        .unwrap_or_default();
    (prefix, root)
}

fn no_index(parsed: &Parsed) -> Result<()> {
    let operands = if parsed.paths.is_empty() {
        parsed
            .revisions
            .iter()
            .map(|p| p.as_bytes().to_vec())
            .collect::<Vec<_>>()
    } else {
        parsed.paths.clone()
    };
    if operands.len() < 2 {
        return Err(usage("--no-index requires two paths"));
    }
    let pathspecs = &operands[2..];
    if pathspecs
        .iter()
        .any(|path| Path::new(&os_string(path)).is_absolute())
    {
        return Err(usage("absolute pathspec is outside the working tree"));
    }
    let mut left_path = PathBuf::from(os_string(&operands[0]));
    let mut right_path = PathBuf::from(os_string(&operands[1]));
    let mut left_label = path_label(&left_path);
    let mut right_label = path_label(&right_path);
    let left_is_dir = left_path.is_dir();
    let right_is_dir = right_path.is_dir();
    if left_is_dir != right_is_dir && !pathspecs.is_empty() {
        return Err(usage(
            "pathspecs are not supported when comparing a file and directory",
        ));
    }
    if left_is_dir && !right_is_dir {
        let Some(name) = right_path.file_name() else {
            return Err(usage(
                "cannot compare a directory and a file without a matching name",
            ));
        };
        left_path.push(name);
        left_label = path_label(&left_path);
    } else if right_is_dir && !left_is_dir {
        let Some(name) = left_path.file_name() else {
            return Err(usage(
                "cannot compare a directory and a file without a matching name",
            ));
        };
        right_path.push(name);
        right_label = path_label(&right_path);
    }
    let left_absent = left_path == Path::new("/dev/null");
    let right_absent = right_path == Path::new("/dev/null");
    let left_entry = read_no_index_side(&left_path, &left_label, HashKind::Sha1)?;
    let right_entry = read_no_index_side(&right_path, &right_label, HashKind::Sha1)?;
    let mut changes = match (left_entry, right_entry) {
        (Some(old), Some(new)) if old.mode != new.mode || old.data != new.data => {
            vec![DiffChange {
                kind: ChangeKind::Modified,
                old: Some(old),
                new: Some(new),
                similarity: None,
            }]
        }
        (Some(old), None) => vec![DiffChange {
            kind: ChangeKind::Deleted,
            old: Some(old),
            new: None,
            similarity: None,
        }],
        (None, Some(new)) => vec![DiffChange {
            kind: ChangeKind::Added,
            old: None,
            new: Some(new),
            similarity: None,
        }],
        _ => Vec::new(),
    };
    if left_path.is_dir() && right_path.is_dir() {
        let left = collect_files(&left_path, &left_label, HashKind::Sha1)?;
        let right = collect_files(&right_path, &right_label, HashKind::Sha1)?;
        changes = tree_diff::compare(&left, &right);
        changes
            .retain(|change| no_index_path_matches(change, &left_label, &right_label, pathspecs));
    }
    if !pathspecs.is_empty()
        && !left_absent
        && !right_absent
        && !left_path.is_dir()
        && !right_path.is_dir()
    {
        return Err(usage("pathspecs are not supported when comparing files"));
    }
    changes = filter_changes(changes, parsed.render.diff_filter.as_deref());
    let mut render = parsed.render.clone();
    render.exit_code = true;
    let output = render_changes_with_hash(HashKind::Sha1, &changes, &render, None)?;
    if !render.quiet {
        io::stdout().write_all(&output)?;
    }
    if !changes.is_empty() {
        return Err(Error::Exit(1, String::new()));
    }
    Ok(())
}

fn read_no_index_side(path: &Path, label: &[u8], hash: HashKind) -> Result<Option<DiffEntry>> {
    if path == Path::new("/dev/null") {
        return Ok(None);
    }
    let data = if path == Path::new("-") {
        let mut data = Vec::new();
        io::stdin().read_to_end(&mut data)?;
        data
    } else {
        return collect_single(path, label, hash);
    };
    let oid = ori_core::object::GitObject {
        kind: ori_core::object::ObjectKind::Blob,
        data: data.clone(),
    }
    .oid(hash);
    Ok(Some(DiffEntry {
        path: label.to_vec(),
        mode: 0o100644,
        oid,
        data,
    }))
}

fn no_index_path_matches(
    change: &DiffChange,
    left: &[u8],
    right: &[u8],
    pathspecs: &[Vec<u8>],
) -> bool {
    if pathspecs.is_empty() {
        return true;
    }
    let relative = change
        .old
        .as_ref()
        .and_then(|entry| strip_root(&entry.path, left))
        .or_else(|| {
            change
                .new
                .as_ref()
                .and_then(|entry| strip_root(&entry.path, right))
        })
        .unwrap_or_else(|| change.path());
    let mut has_positive = false;
    let mut matched = false;
    for raw in pathspecs {
        let mut pattern = raw.as_slice();
        let mut exclude = false;
        let mut glob = false;
        if pattern.starts_with(b":!") || pattern.starts_with(b":^") {
            exclude = true;
            pattern = &pattern[2..];
        } else if pattern.starts_with(b":(exclude)") {
            exclude = true;
            pattern = &pattern[10..];
        } else if pattern.starts_with(b":(glob)") {
            glob = true;
            pattern = &pattern[7..];
        } else if pattern.starts_with(b":(glob,exclude)") {
            glob = true;
            exclude = true;
            pattern = &pattern[15..];
        }
        let hit = if glob {
            ori_core::wildmatch::wildmatch(pattern, relative, ori_core::wildmatch::WM_PATHNAME)
        } else {
            relative == pattern
                || relative.starts_with(&[pattern, b"/"].concat())
                || (!pattern.contains(&b'/')
                    && relative.split(|b| *b == b'/').any(|part| part == pattern))
        };
        if exclude {
            if hit {
                return false;
            }
        } else {
            has_positive = true;
            matched |= hit;
        }
    }
    !has_positive || matched
}

fn strip_root<'a>(path: &'a [u8], root: &[u8]) -> Option<&'a [u8]> {
    let mut prefix = root.to_vec();
    while prefix.last() == Some(&b'/') {
        prefix.pop();
    }
    path.strip_prefix(prefix.as_slice())
        .and_then(|tail| tail.strip_prefix(b"/"))
}

fn path_label(path: &Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        path.to_string_lossy().as_bytes().to_vec()
    }
}

fn collect_single(path: &Path, label: &[u8], hash: HashKind) -> Result<Option<DiffEntry>> {
    if path.is_dir() {
        return Ok(None);
    }
    Ok(Some(tree_diff::filesystem_entry(
        path,
        label.to_vec(),
        hash,
    )?))
}

fn collect_files(
    path: &Path,
    label: &[u8],
    hash: HashKind,
) -> Result<BTreeMap<Vec<u8>, DiffEntry>> {
    if path.is_dir() {
        let mut output = BTreeMap::new();
        let mut paths = Vec::new();
        collect_regular_files(path, Path::new(""), &mut paths)?;
        for rel in paths {
            let rel_bytes = path_label(&rel);
            let mut file_label = label.to_vec();
            if !file_label.is_empty() && !file_label.ends_with(b"/") {
                file_label.push(b'/');
            }
            file_label.extend_from_slice(&rel_bytes);
            output.insert(
                file_label.clone(),
                tree_diff::filesystem_entry(&path.join(&rel), file_label, hash)?,
            );
        }
        Ok(output)
    } else {
        let entry = tree_diff::filesystem_entry(path, label.to_vec(), hash)?;
        Ok(BTreeMap::from([(label.to_vec(), entry)]))
    }
}
fn collect_regular_files(root: &Path, rel: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(root.join(rel))? {
        let entry = entry?;
        let name = entry.file_name();
        let next = rel.join(name);
        if entry.file_type()?.is_dir() {
            collect_regular_files(root, &next, out)?;
        } else {
            out.push(next);
        }
    }
    out.sort();
    Ok(())
}

fn filter_changes(mut changes: Vec<DiffChange>, filter: Option<&[u8]>) -> Vec<DiffChange> {
    let Some(filter) = filter else {
        return changes;
    };
    if filter.contains(&b'*') {
        return changes;
    }
    let has_upper = filter.iter().any(u8::is_ascii_uppercase);
    changes.retain(|change| {
        if has_upper {
            filter.contains(&change.kind.letter())
        } else {
            !filter.contains(&change.kind.letter().to_ascii_lowercase())
        }
    });
    changes
}
fn reverse_changes(changes: &mut [DiffChange]) {
    for change in changes {
        std::mem::swap(&mut change.old, &mut change.new);
        change.kind = match change.kind {
            ChangeKind::Added => ChangeKind::Deleted,
            ChangeKind::Deleted => ChangeKind::Added,
            ChangeKind::Renamed => ChangeKind::Renamed,
            ChangeKind::Copied => ChangeKind::Copied,
            x => x,
        };
    }
}
fn order_changes(changes: &mut [DiffChange], order: Option<&Path>) -> Result<()> {
    let Some(path) = order else {
        return Ok(());
    };
    if path == Path::new("/dev/null") {
        return Ok(());
    }
    let patterns = fs::read(path)?
        .split(|b| *b == b'\n')
        .filter(|line| !line.is_empty() && !line.starts_with(b"#"))
        .map(<[u8]>::to_vec)
        .collect::<Vec<_>>();
    changes.sort_by_key(|change| {
        patterns
            .iter()
            .position(|p| ori_core::wildmatch::wildmatch(p, change.path(), 0))
            .unwrap_or(patterns.len())
    });
    Ok(())
}

fn effective_change(change: &DiffChange, options: &RenderOptions) -> bool {
    let (Some(old), Some(new)) = (&change.old, &change.new) else {
        return true;
    };
    if old.mode != new.mode {
        return true;
    }
    let engine = DiffOptions {
        algorithm: options.algorithm.clone(),
        whitespace: options.whitespace,
        ignore_blank_lines: options.ignore_blank_lines,
        ignore_matching_lines: options.ignore_matching_lines.clone(),
        context: options.context,
        inter_hunk_context: options.inter_hunk_context,
        ..DiffOptions::default()
    };
    !matches!(diff::diff(&old.data,&new.data,&engine),DiffResult::Text{patch,..} if patch.is_empty())
}
fn apply_pickaxe(changes: Vec<DiffChange>, options: &RenderOptions) -> Vec<DiffChange> {
    let Some((regex, needle)) = &options.pickaxe else {
        return changes;
    };
    changes
        .into_iter()
        .filter(|change| {
            let old = change.old.as_ref().map_or(&[][..], |e| e.data.as_slice());
            let new = change.new.as_ref().map_or(&[][..], |e| e.data.as_slice());
            if *regex {
                let engine = DiffOptions::default();
                let DiffResult::Text { patch, .. } = diff::diff(old, new, &engine) else {
                    return false;
                };
                patch.split(|b| *b == b'\n').any(|line| {
                    (line.first() == Some(&b'+') && !line.starts_with(b"+++")
                        || line.first() == Some(&b'-') && !line.starts_with(b"---"))
                        && line.windows(needle.len()).any(|w| w == needle)
                })
            } else {
                occurrences(old, needle) != occurrences(new, needle)
            }
        })
        .collect()
}
fn occurrences(haystack: &[u8], needle: &[u8]) -> usize {
    if needle.is_empty() {
        return 0;
    }
    haystack
        .windows(needle.len())
        .filter(|w| *w == needle)
        .count()
}
fn check_whitespace(repo: &Repository, changes: &[DiffChange]) -> Result<Vec<u8>> {
    let config = ori_core::config::Config::read_all(Some(repo))?;
    let mut rules = WhitespaceRules::default();
    if let Some(value) = config.value("core.whitespace") {
        for field in value
            .split(',')
            .map(str::trim)
            .filter(|field| !field.is_empty())
        {
            if let Some(disabled) = field.strip_prefix('-') {
                rules.set(disabled, false);
            } else if let Some(width) = field.strip_prefix("tabwidth=") {
                rules.tab_width = width.parse().unwrap_or(8).max(1);
            } else {
                rules.set(field, true);
            }
        }
    }
    if rules.indent_with_non_tab && rules.tab_in_indent {
        return Err(Error::fatal(
            "tab-in-indent and indent-with-non-tab are mutually exclusive",
        ));
    }
    let mut out = Vec::new();
    for change in changes {
        let Some(new) = &change.new else { continue };
        let old = change
            .old
            .as_ref()
            .map_or(&[][..], |entry| entry.data.as_slice());
        let DiffResult::Text { patch, .. } = diff::diff(old, &new.data, &DiffOptions::default())
        else {
            continue;
        };
        let mut line_no = 0usize;
        for patch_line in patch.split(|byte| *byte == b'\n') {
            if patch_line.starts_with(b"@@") {
                if let Some(start) = patch_line.windows(2).position(|window| window == b"+") {
                    line_no = patch_line[start + 1..]
                        .split(|byte| *byte == b',' || *byte == b' ')
                        .next()
                        .and_then(|number| std::str::from_utf8(number).ok())
                        .and_then(|number| number.parse().ok())
                        .unwrap_or(1);
                }
                continue;
            }
            if patch_line.first() == Some(&b'+') && !patch_line.starts_with(b"+++") {
                let line = &patch_line[1..];
                if let Some(error) = whitespace_error(line, &rules) {
                    out.extend_from_slice(
                        format!(
                            "{}:{}: {}.\n+",
                            String::from_utf8_lossy(&new.path),
                            line_no,
                            error
                        )
                        .as_bytes(),
                    );
                    out.extend_from_slice(line);
                    out.push(b'\n');
                }
                if line.starts_with(b"<<<<<<< ")
                    || line.starts_with(b"=======")
                    || line.starts_with(b">>>>>>> ")
                {
                    out.extend_from_slice(
                        format!(
                            "{}:{}: conflict marker.\n",
                            String::from_utf8_lossy(&new.path),
                            line_no
                        )
                        .as_bytes(),
                    );
                }
                line_no += 1;
            } else if patch_line.first() == Some(&b' ') {
                line_no += 1;
            }
        }
    }
    Ok(out)
}

#[derive(Clone, Copy)]
struct WhitespaceRules {
    trailing: bool,
    space_before_tab: bool,
    indent_with_non_tab: bool,
    tab_in_indent: bool,
    tab_width: usize,
}
impl Default for WhitespaceRules {
    fn default() -> Self {
        Self {
            trailing: true,
            space_before_tab: true,
            indent_with_non_tab: false,
            tab_in_indent: false,
            tab_width: 8,
        }
    }
}
impl WhitespaceRules {
    fn set(&mut self, name: &str, enabled: bool) {
        match name {
            "trailing-space" | "blank-at-eol" | "blank-at-eof" => self.trailing = enabled,
            "space-before-tab" => self.space_before_tab = enabled,
            "indent-with-non-tab" => self.indent_with_non_tab = enabled,
            "tab-in-indent" => self.tab_in_indent = enabled,
            _ => {}
        }
    }
}
fn whitespace_error(line: &[u8], rules: &WhitespaceRules) -> Option<&'static str> {
    if rules.trailing && line.last().is_some_and(|byte| matches!(byte, b' ' | b'\t')) {
        return Some("trailing whitespace");
    }
    let indent_len = line
        .iter()
        .take_while(|byte| matches!(byte, b' ' | b'\t'))
        .count();
    let indent = &line[..indent_len];
    if rules.space_before_tab {
        let mut saw_space = false;
        for byte in indent {
            if *byte == b' ' {
                saw_space = true;
            }
            if *byte == b'\t' && saw_space {
                return Some("space before tab in indent");
            }
        }
    }
    if rules.tab_in_indent && indent.contains(&b'\t') {
        return Some("tab in indent");
    }
    if rules.indent_with_non_tab && indent.contains(&b' ') {
        let columns = indent.iter().fold(0, |columns, byte| {
            if *byte == b'\t' {
                (columns / rules.tab_width + 1) * rules.tab_width
            } else {
                columns + 1
            }
        });
        if columns >= rules.tab_width {
            return Some("indent with spaces");
        }
    }
    None
}

fn submodule_worktree_notes(repo: &Repository, ignore: &str) -> Result<Vec<u8>> {
    if ignore == "all" || ignore == "dirty" {
        return Ok(Vec::new());
    }
    let root = repo
        .worktree
        .as_deref()
        .ok_or("this operation must be run in a work tree")?;
    let mut entries = repo
        .read_index()?
        .entries
        .into_iter()
        .filter(|entry| entry.stage() == 0 && entry.mode & 0o170000 == 0o160000)
        .collect::<Vec<_>>();
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    let mut out = Vec::new();
    for entry in entries {
        let path = ori_core::worktree::worktree_path(root, &entry.path);
        let Ok(child) = Repository::open_worktree(&path) else {
            continue;
        };
        let snapshot = child.status_snapshot("all", false)?;
        let has_untracked = snapshot.items.iter().any(|item| item.untracked);
        let has_modified = snapshot.items.iter().any(|item| {
            !item.untracked && (item.index_status != ' ' || item.worktree_status != ' ')
        });
        let name = String::from_utf8_lossy(&entry.path);
        if has_untracked && ignore != "untracked" {
            writeln!(out, "Submodule {name} contains untracked content")?;
        }
        if has_modified && ignore != "dirty" {
            writeln!(out, "Submodule {name} contains modified content")?;
        }
    }
    Ok(out)
}

fn render_changes(
    repo: &Repository,
    changes: &[DiffChange],
    options: &RenderOptions,
) -> Result<Vec<u8>> {
    render_changes_with_hash(repo.hash, changes, options, Some(repo))
}
fn render_changes_with_hash(
    hash: HashKind,
    changes: &[DiffChange],
    options: &RenderOptions,
    repo: Option<&Repository>,
) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    match options.format {
        Format::Patch => {
            for change in changes {
                if options.patch {
                    render_patch(&mut output, hash, change, options, repo)?;
                }
            }
        }
        Format::Raw => {
            for change in changes {
                render_raw(&mut output, hash, change, options);
            }
            if options.patch {
                for change in changes {
                    render_patch(&mut output, hash, change, options, repo)?;
                }
            }
        }
        Format::NameOnly => {
            for change in changes {
                output.extend_from_slice(&quote_path(change.path(), options.nul));
                output.push(if options.nul { 0 } else { b'\n' });
            }
        }
        Format::NameStatus => {
            for change in changes {
                output.push(change.kind.letter());
                output.push(if options.nul { 0 } else { b'\t' });
                output.extend_from_slice(&quote_path(change.path(), options.nul));
                output.push(if options.nul { 0 } else { b'\n' });
            }
        }
        Format::Numstat => {
            for change in changes {
                render_numstat(&mut output, change, options);
            }
        }
        Format::Stat | Format::Shortstat => {
            render_stat(&mut output, changes, options);
            if options.patch {
                for change in changes {
                    render_patch(&mut output, hash, change, options, repo)?;
                }
            }
        }
        Format::Summary => {
            for change in changes {
                render_summary(&mut output, change);
            }
        }
    }
    Ok(output)
}

fn render_submodule_diff(
    out: &mut Vec<u8>,
    repo: &Repository,
    change: &DiffChange,
    options: &RenderOptions,
) -> Result<()> {
    let old = change
        .old
        .as_ref()
        .filter(|entry| entry.mode & 0o170000 == 0o160000);
    let new = change
        .new
        .as_ref()
        .filter(|entry| entry.mode & 0o170000 == 0o160000);
    let name = change.path();
    let short = |oid: ObjectId| oid.to_hex().chars().take(7).collect::<String>();
    let Some(new) = new else {
        return render_submodule_log(out, repo, change);
    };
    let worktree = repo
        .worktree
        .as_deref()
        .ok_or("this operation must be run in a work tree")?;
    let child_path = ori_core::worktree::worktree_path(worktree, name);
    let Ok(child) = Repository::open_worktree(&child_path) else {
        return render_submodule_log(out, repo, change);
    };
    if child.read_object(&new.oid).is_err()
        || old.is_some_and(|entry| child.read_object(&entry.oid).is_err())
    {
        return render_submodule_log(out, repo, change);
    }
    if let Some(old) = old {
        writeln!(
            out,
            "Submodule {} {}...{}:",
            String::from_utf8_lossy(name),
            short(old.oid),
            short(new.oid)
        )?;
    } else {
        writeln!(
            out,
            "Submodule {} 0000000...{} (new submodule)",
            String::from_utf8_lossy(name),
            short(new.oid)
        )?;
    }
    let old_tree = if let Some(old) = old {
        tree_diff::tree_snapshot(&child, &old.oid.to_hex())?
    } else {
        BTreeMap::new()
    };
    let new_tree = tree_diff::tree_snapshot(&child, &new.oid.to_hex())?;
    let changes = tree_diff::compare(&old_tree, &new_tree);
    let mut child_options = options.clone();
    child_options.src_prefix = options.src_prefix.clone();
    child_options.src_prefix.extend_from_slice(name);
    child_options.src_prefix.push(b'/');
    child_options.dst_prefix = options.dst_prefix.clone();
    child_options.dst_prefix.extend_from_slice(name);
    child_options.dst_prefix.push(b'/');
    out.extend_from_slice(&render_changes(&child, &changes, &child_options)?);
    Ok(())
}

fn render_submodule_log(out: &mut Vec<u8>, repo: &Repository, change: &DiffChange) -> Result<()> {
    let old = change
        .old
        .as_ref()
        .filter(|entry| entry.mode & 0o170000 == 0o160000);
    let new = change
        .new
        .as_ref()
        .filter(|entry| entry.mode & 0o170000 == 0o160000);
    let path = change.path();
    let name = String::from_utf8_lossy(path);
    let short = |oid: ObjectId| oid.to_hex().chars().take(7).collect::<String>();
    if old.is_none() {
        let target = new.expect("gitlink change has a new entry");
        writeln!(
            out,
            "Submodule {name} 0000000...{} (new submodule)",
            short(target.oid)
        )?;
        return Ok(());
    }
    if new.is_none() {
        writeln!(
            out,
            "Submodule {name} {}...0000000 (submodule deleted)",
            short(old.unwrap().oid)
        )?;
        return Ok(());
    }
    let from = old.unwrap().oid;
    let to = new.unwrap().oid;
    let worktree = repo
        .worktree
        .as_deref()
        .ok_or("this operation must be run in a work tree")?;
    let child_path = ori_core::worktree::worktree_path(worktree, path);
    let Ok(child) = Repository::open_worktree(&child_path) else {
        writeln!(
            out,
            "Submodule {name} {}...{} (commits not present)",
            short(from),
            short(to)
        )?;
        return Ok(());
    };
    if child.read_object(&from).is_err() || child.read_object(&to).is_err() {
        writeln!(
            out,
            "Submodule {name} {}...{} (commits not present)",
            short(from),
            short(to)
        )?;
        return Ok(());
    }
    let (forward, backward) = super::submodule::commit_difference(&child, from, to)?;
    if forward.is_empty() && backward.is_empty() {
        writeln!(out, "Submodule {name} {}...{}:", short(from), short(to))?;
    } else if forward.is_empty() {
        writeln!(
            out,
            "Submodule {name} {}..{} (rewind):",
            short(from),
            short(to)
        )?;
    } else if backward.is_empty() {
        writeln!(out, "Submodule {name} {}..{}:", short(from), short(to))?;
    } else {
        writeln!(out, "Submodule {name} {}...{}:", short(from), short(to))?;
    }
    for subject in forward {
        writeln!(out, "  > {subject}")?;
    }
    for subject in backward {
        writeln!(out, "  < {subject}")?;
    }
    Ok(())
}

fn render_patch(
    out: &mut Vec<u8>,
    hash: HashKind,
    change: &DiffChange,
    opt: &RenderOptions,
    repo: Option<&Repository>,
) -> Result<()> {
    let mut old = change.old.as_ref();
    let mut new = change.new.as_ref();
    let mut append_submodule_log = false;
    let format = opt.submodule_format.as_deref();
    let old_gitlink = old.is_some_and(|entry| entry.mode & 0o170000 == 0o160000);
    let new_gitlink = new.is_some_and(|entry| entry.mode & 0o170000 == 0o160000);
    if old_gitlink || new_gitlink {
        let only_gitlinks = old.is_none_or(|entry| entry.mode & 0o170000 == 0o160000)
            && new.is_none_or(|entry| entry.mode & 0o170000 == 0o160000);
        if only_gitlinks && format == Some("log") {
            if let Some(repo) = repo {
                render_submodule_log(out, repo, change)?;
            }
            return Ok(());
        }
        if only_gitlinks && format == Some("diff") {
            if let Some(repo) = repo {
                render_submodule_diff(out, repo, change, opt)?;
            }
            return Ok(());
        }
        if matches!(format, Some("log" | "diff")) {
            if old_gitlink {
                if let Some(repo) = repo {
                    render_submodule_log(out, repo, change)?;
                }
                old = None;
            }
            if new_gitlink {
                new = None;
                append_submodule_log = true;
            }
        }
    }
    let old_path = old.map_or_else(
        || new.map_or(&[][..], |e| e.path.as_slice()),
        |e| e.path.as_slice(),
    );
    let new_path = new.map_or(old_path, |e| e.path.as_slice());
    out.extend_from_slice(b"diff --git ");
    out.extend_from_slice(&prefixed_path(old_path, true, opt));
    out.push(b' ');
    out.extend_from_slice(&prefixed_path(new_path, false, opt));
    out.push(b'\n');
    if change.kind == ChangeKind::Renamed || change.kind == ChangeKind::Copied {
        out.extend_from_slice(
            format!("similarity index {}%\n", change.similarity.unwrap_or(100)).as_bytes(),
        );
        out.extend_from_slice(if change.kind == ChangeKind::Renamed {
            b"rename from "
        } else {
            b"copy from "
        });
        out.extend_from_slice(&quote_path(old_path, false));
        out.push(b'\n');
        out.extend_from_slice(if change.kind == ChangeKind::Renamed {
            b"rename to "
        } else {
            b"copy to "
        });
        out.extend_from_slice(&quote_path(new_path, false));
        out.push(b'\n');
    }
    if let (Some(old), Some(new)) = (old, new) {
        if old.mode != new.mode {
            out.extend_from_slice(
                format!("old mode {:06o}\nnew mode {:06o}\n", old.mode, new.mode).as_bytes(),
            );
        }
    } else if let Some(new) = new {
        out.extend_from_slice(format!("new file mode {:06o}\n", new.mode).as_bytes());
    } else if let Some(old) = old {
        out.extend_from_slice(format!("deleted file mode {:06o}\n", old.mode).as_bytes());
    }
    if (change.kind == ChangeKind::Renamed || change.kind == ChangeKind::Copied)
        && old.is_some_and(|o| new.is_some_and(|n| o.data == n.data && o.mode == n.mode))
    {
        return Ok(());
    }
    let old_oid = old
        .map(|e| e.oid.to_hex())
        .unwrap_or_else(|| ObjectId::null(hash).to_hex());
    let new_oid = new
        .map(|e| e.oid.to_hex())
        .unwrap_or_else(|| ObjectId::null(hash).to_hex());
    if old.map(|e| e.oid) != new.map(|e| e.oid) || change.kind != ChangeKind::Modified {
        let length = if opt.full_index {
            hash.size() * 2
        } else {
            opt.abbrev.max(4).min(hash.size() * 2)
        };
        let mode = match (old, new) {
            (Some(old), Some(new)) if old.mode == new.mode => format!(" {:06o}", new.mode),
            _ => String::new(),
        };
        out.extend_from_slice(
            format!(
                "index {}..{}{}\n",
                &old_oid[..length],
                &new_oid[..length],
                mode
            )
            .as_bytes(),
        );
    }
    if old.is_some_and(|e| e.data.contains(&0)) || new.is_some_and(|e| e.data.contains(&0)) {
        out.extend_from_slice(b"Binary files ");
        out.extend_from_slice(&prefixed_path(old_path, true, opt));
        out.extend_from_slice(b" and ");
        out.extend_from_slice(&prefixed_path(new_path, false, opt));
        out.extend_from_slice(b" differ\n");
        return Ok(());
    }
    let (old_data, new_data) = (
        old.map_or(&[][..], |e| e.data.as_slice()),
        new.map_or(&[][..], |e| e.data.as_slice()),
    );
    let line_options = DiffOptions {
        algorithm: opt.algorithm.clone(),
        context: opt.context,
        inter_hunk_context: opt.inter_hunk_context,
        whitespace: opt.whitespace,
        ignore_blank_lines: opt.ignore_blank_lines,
        ignore_matching_lines: opt.ignore_matching_lines.clone(),
        ..DiffOptions::default()
    };
    let DiffResult::Text { patch, .. } = diff::diff(old_data, new_data, &line_options) else {
        out.extend_from_slice(b"Binary files differ\n");
        return Ok(());
    };
    if patch.is_empty() && old.is_some() && new.is_some() {
        return Ok(());
    }
    out.extend_from_slice(b"--- ");
    if old.is_none() {
        out.extend_from_slice(b"/dev/null");
    } else {
        out.extend_from_slice(&prefixed_path(old_path, true, opt));
    }
    out.push(b'\n');
    out.extend_from_slice(b"+++ ");
    if new.is_none() {
        out.extend_from_slice(b"/dev/null");
    } else {
        out.extend_from_slice(&prefixed_path(new_path, false, opt));
    }
    out.push(b'\n');
    if opt.word_diff {
        out.extend_from_slice(&word_diff_patch(&patch));
    } else {
        out.extend_from_slice(&patch);
    }
    if append_submodule_log && let Some(repo) = repo {
        render_submodule_log(out, repo, change)?;
    }
    Ok(())
}

fn word_diff_patch(patch: &[u8]) -> Vec<u8> {
    let lines = patch
        .split_inclusive(|byte| *byte == b'\n')
        .collect::<Vec<_>>();
    let mut output = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        if lines[index].first() == Some(&b'-')
            && !lines[index].starts_with(b"---")
            && lines
                .get(index + 1)
                .is_some_and(|line| line.first() == Some(&b'+') && !line.starts_with(b"+++"))
        {
            let old = lines[index].strip_prefix(b"-").unwrap_or(lines[index]);
            let new = lines[index + 1]
                .strip_prefix(b"+")
                .unwrap_or(lines[index + 1]);
            output.extend_from_slice(b"[-");
            output.extend_from_slice(old.strip_suffix(b"\n").unwrap_or(old));
            output.extend_from_slice(b"-]{+");
            output.extend_from_slice(new.strip_suffix(b"\n").unwrap_or(new));
            output.extend_from_slice(b"+}");
            if new.ends_with(b"\n") {
                output.push(b'\n');
            }
            index += 2;
        } else {
            output.extend_from_slice(lines[index]);
            index += 1;
        }
    }
    output
}

fn prefixed_path(path: &[u8], source: bool, opt: &RenderOptions) -> Vec<u8> {
    let mut out = Vec::new();
    if !opt.no_prefix {
        out.extend_from_slice(if source {
            &opt.src_prefix
        } else {
            &opt.dst_prefix
        });
    }
    out.extend_from_slice(&quote_path(path, false));
    out
}
fn quote_path(path: &[u8], nul: bool) -> Vec<u8> {
    if nul {
        return path.to_vec();
    }
    if path
        .iter()
        .all(|b| (0x20..0x7f).contains(b) && *b != b'"' && *b != b'\\')
    {
        return path.to_vec();
    }
    let mut out = vec![b'"'];
    for &b in path {
        match b {
            b'"' => out.extend_from_slice(b"\\\""),
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\r' => out.extend_from_slice(b"\\r"),
            b'\t' => out.extend_from_slice(b"\\t"),
            0x07 => out.extend_from_slice(b"\\a"),
            b if !(0x20..0x7f).contains(&b) => {
                out.extend_from_slice(format!("\\{b:03o}").as_bytes())
            }
            b => out.push(b),
        }
    }
    out.push(b'"');
    out
}
fn render_raw(out: &mut Vec<u8>, hash: HashKind, change: &DiffChange, opt: &RenderOptions) {
    let old = change.old.as_ref();
    let new = change.new.as_ref();
    let old_mode = old.map_or(0, |e| e.mode);
    let new_mode = new.map_or(0, |e| e.mode);
    let old_oid = old.map_or_else(|| ObjectId::null(hash).to_hex(), |e| e.oid.to_hex());
    let new_oid = if opt.raw_worktree_zero
        && new.is_some()
        && !matches!(change.kind, ChangeKind::Renamed | ChangeKind::Copied)
    {
        ObjectId::null(hash).to_hex()
    } else {
        new.map_or_else(|| ObjectId::null(hash).to_hex(), |e| e.oid.to_hex())
    };
    let len = if opt.raw_full {
        old_oid.len()
    } else {
        opt.abbrev.max(4).min(old_oid.len())
    };
    out.extend_from_slice(
        format!(
            ":{old_mode:06o} {new_mode:06o} {} {} {}",
            &old_oid[..len],
            &new_oid[..len],
            change.kind.letter() as char
        )
        .as_bytes(),
    );
    if let Some(score) = change.similarity {
        out.extend_from_slice(format!("{score:03}").as_bytes());
    }
    out.push(b'\t');
    if change.kind == ChangeKind::Renamed || change.kind == ChangeKind::Copied {
        out.extend_from_slice(&quote_path(
            old.map_or(&[][..], |e| e.path.as_slice()),
            opt.nul,
        ));
        out.push(if opt.nul { 0 } else { b'\t' });
    }
    out.extend_from_slice(&quote_path(change.path(), opt.nul));
    out.push(if opt.nul { 0 } else { b'\n' });
}
fn render_numstat(out: &mut Vec<u8>, change: &DiffChange, opt: &RenderOptions) {
    let (added, deleted) = change_counts(change);
    let path = if change.kind == ChangeKind::Renamed {
        format!(
            "{} => {}",
            String::from_utf8_lossy(&change.old.as_ref().unwrap().path),
            String::from_utf8_lossy(&change.new.as_ref().unwrap().path)
        )
        .into_bytes()
    } else {
        change.path().to_vec()
    };
    if opt.nul {
        out.extend_from_slice(format!("{added}\t{deleted}\t").as_bytes());
        out.extend_from_slice(&path);
        out.push(0);
    } else {
        out.extend_from_slice(
            format!(
                "{added}\t{deleted}\t{}\n",
                String::from_utf8_lossy(&quote_path(&path, false))
            )
            .as_bytes(),
        );
    }
}
fn change_counts(change: &DiffChange) -> (String, String) {
    let old = change.old.as_ref().map_or(&[][..], |e| e.data.as_slice());
    let new = change.new.as_ref().map_or(&[][..], |e| e.data.as_slice());
    match diff::diff(old, new, &DiffOptions::default()) {
        DiffResult::Binary => ("-".into(), "-".into()),
        DiffResult::Text {
            insertions,
            deletions,
            ..
        } => (insertions.to_string(), deletions.to_string()),
    }
}
fn render_summary(out: &mut Vec<u8>, change: &DiffChange) {
    match change.kind {
        ChangeKind::Renamed => out.extend_from_slice(
            format!(
                " rename {} => {} ({}%)\n",
                String::from_utf8_lossy(&change.old.as_ref().unwrap().path),
                String::from_utf8_lossy(&change.new.as_ref().unwrap().path),
                change.similarity.unwrap_or(100)
            )
            .as_bytes(),
        ),
        ChangeKind::Copied => out.extend_from_slice(
            format!(
                " copy {} => {} ({}%)\n",
                String::from_utf8_lossy(&change.old.as_ref().unwrap().path),
                String::from_utf8_lossy(&change.new.as_ref().unwrap().path),
                change.similarity.unwrap_or(100)
            )
            .as_bytes(),
        ),
        ChangeKind::Added => out.extend_from_slice(
            format!(
                " create mode {:06o} {}\n",
                change.new.as_ref().unwrap().mode,
                String::from_utf8_lossy(change.path())
            )
            .as_bytes(),
        ),
        ChangeKind::Deleted => out.extend_from_slice(
            format!(
                " delete mode {:06o} {}\n",
                change.old.as_ref().unwrap().mode,
                String::from_utf8_lossy(change.path())
            )
            .as_bytes(),
        ),
        _ if change
            .old
            .as_ref()
            .zip(change.new.as_ref())
            .is_some_and(|(a, b)| a.mode != b.mode) =>
        {
            out.extend_from_slice(
                format!(
                    " mode change {:06o} => {:06o} {}\n",
                    change.old.as_ref().unwrap().mode,
                    change.new.as_ref().unwrap().mode,
                    String::from_utf8_lossy(change.path())
                )
                .as_bytes(),
            )
        }
        _ => {}
    }
}
fn render_stat(out: &mut Vec<u8>, changes: &[DiffChange], opt: &RenderOptions) {
    if changes.is_empty() {
        return;
    }
    let counts = changes.iter().map(change_counts).collect::<Vec<_>>();
    let names = changes
        .iter()
        .map(|c| String::from_utf8_lossy(c.path()).into_owned())
        .collect::<Vec<_>>();
    let total_added = counts
        .iter()
        .filter_map(|(a, _)| a.parse::<usize>().ok())
        .sum::<usize>();
    let total_deleted = counts
        .iter()
        .filter_map(|(_, d)| d.parse::<usize>().ok())
        .sum::<usize>();
    let natural_name_width = changes
        .iter()
        .map(|change| {
            if change.kind == ChangeKind::Renamed {
                format!(
                    "{} => {}",
                    String::from_utf8_lossy(&change.old.as_ref().unwrap().path),
                    String::from_utf8_lossy(&change.new.as_ref().unwrap().path)
                )
                .len()
            } else {
                String::from_utf8_lossy(change.path()).len()
            }
        })
        .max()
        .unwrap_or(0);
    let name_width = opt.stat_name_width.unwrap_or(natural_name_width);
    let max_value = counts
        .iter()
        .filter_map(|(a, d)| Some(a.parse::<usize>().ok()?.saturating_add(d.parse().ok()?)))
        .max()
        .unwrap_or(1)
        .max(1);
    let count_width = max_value.to_string().len();
    let graph_width = 40usize.min(opt.stat_width.saturating_sub(name_width + count_width + 6));
    for (emitted, ((name, (adds, dels)), change)) in
        names.iter().zip(&counts).zip(changes).enumerate()
    {
        if opt.stat_count.is_some_and(|limit| emitted >= limit) {
            out.extend_from_slice(b" ...\n");
            break;
        }
        let display_name = if change.kind == ChangeKind::Renamed {
            format!(
                "{} => {}",
                String::from_utf8_lossy(&change.old.as_ref().unwrap().path),
                String::from_utf8_lossy(&change.new.as_ref().unwrap().path)
            )
        } else {
            name.clone()
        };
        let label = if display_name.len() > name_width && name_width > 3 {
            format!(
                "...{}",
                &display_name[display_name.len() - (name_width - 3)..]
            )
        } else {
            display_name
        };
        let (graph, changed) = if adds == "-" {
            ("-".to_owned(), 1)
        } else {
            let a = adds.parse::<usize>().unwrap_or(0);
            let d = dels.parse::<usize>().unwrap_or(0);
            let n = a + d;
            let units = if n == 0 {
                0
            } else if max_value <= graph_width {
                n
            } else {
                (n * graph_width / max_value).max(1).min(graph_width)
            };
            let plus = if a == 0 {
                0
            } else {
                (units * a).checked_div(n).unwrap_or(0).max(1)
            };
            let minus = if d == 0 {
                0
            } else {
                (units * d).checked_div(n).unwrap_or(0).max(1)
            };
            (format!("{}{}", "+".repeat(plus), "-".repeat(minus)), n)
        };
        let _ = change;
        let padding = name_width.saturating_sub(label.len());
        out.push(b' ');
        out.extend_from_slice(label.as_bytes());
        out.extend(std::iter::repeat_n(b' ', padding));
        out.extend_from_slice(
            format!(
                " | {changed:>count_width$}{}\n",
                if graph.is_empty() {
                    String::new()
                } else {
                    format!(" {graph}")
                }
            )
            .as_bytes(),
        );
    }
    if opt.format == Format::Stat {
        let changed_files = changes.len();
        let insertion = if total_added == 1 {
            "insertion"
        } else {
            "insertions"
        };
        let deletion = if total_deleted == 1 {
            "deletion"
        } else {
            "deletions"
        };
        let summary = match (total_added > 0, total_deleted > 0) {
            (true, true) => format!("{total_added} {insertion}(+), {total_deleted} {deletion}(-)"),
            (true, false) => format!("{total_added} {insertion}(+)"),
            (false, true) => format!("{total_deleted} {deletion}(-)"),
            (false, false) => "0 insertions(+), 0 deletions(-)".to_owned(),
        };
        let changed = if changed_files == 1 {
            "1 file changed"
        } else {
            "files changed"
        };
        let changed_count = if changed_files == 1 {
            String::new()
        } else {
            format!("{changed_files} ")
        };
        out.extend_from_slice(format!(" {changed_count}{changed}, {summary}\n").as_bytes());
    }
}

/// Render one commit's tree diff, shared with `log` and `show`.
pub fn render_commit_diff(
    repo: &Repository,
    commit: &Commit,
    options: &RenderOptions,
    paths: &[Vec<u8>],
) -> Result<Vec<u8>> {
    let after = tree_diff::tree_snapshot(repo, &commit.tree.to_hex())?;
    let before = if let Some(parent) = commit.parents.first() {
        tree_diff::tree_snapshot(repo, &parent.to_hex())?
    } else {
        BTreeMap::new()
    };
    let mut changes = tree_diff::compare(&before, &after);
    if !paths.is_empty() {
        let (prefix, root) = repo_prefix(repo);
        let pathspec = Pathspec::parse(
            paths,
            &prefix,
            &root,
            GlobalPathspecFlags::from_environment(),
        )?;
        changes.retain(|change| pathspec.match_path(change.path(), None).is_some());
    }
    apply_submodule_ignore(repo, &mut changes, options.ignore_submodules.as_deref())?;
    if options.rename_threshold.is_some() {
        tree_diff::detect_renames(
            &mut changes,
            options.rename_threshold.unwrap_or(50),
            false,
            false,
            0,
        );
    }
    render_changes(repo, &changes, options)
}

fn apply_submodule_ignore(
    repo: &Repository,
    changes: &mut Vec<DiffChange>,
    explicit: Option<&str>,
) -> Result<()> {
    let config = ori_core::config::Config::read_all(Some(repo))?;
    let configured = explicit.or_else(|| config.value("diff.ignoreSubmodules"));
    if let Some(ignore) = configured
        && !matches!(ignore, "all" | "dirty" | "untracked" | "none")
    {
        return Err(usage(format!(
            "'{}' is not a valid ignore-submodules value",
            ignore
        )));
    }
    let module_ignores = if configured.is_none() {
        repo.worktree
            .as_deref()
            .map(|root| super::submodule::ignore_settings(repo, root))
            .transpose()?
            .unwrap_or_default()
    } else {
        BTreeMap::new()
    };
    changes.retain(|change| {
        let is_gitlink = change
            .old
            .as_ref()
            .is_some_and(|entry| entry.mode & 0o170000 == 0o160000)
            || change
                .new
                .as_ref()
                .is_some_and(|entry| entry.mode & 0o170000 == 0o160000);
        if !is_gitlink {
            return true;
        }
        let ignore = configured
            .or_else(|| module_ignores.get(change.path()).map(String::as_str))
            .unwrap_or("none");
        ignore != "all"
    });
    Ok(())
}

/// Parse the diff output switches embedded in `log`/`show` arguments.
pub fn log_render_options(parsed: &ParsedArgs, show: bool) -> Result<Option<RenderOptions>> {
    let relevant = [
        "patch",
        "no-patch",
        "no-patch-short",
        "stat",
        "name-status",
        "name-only",
        "raw",
        "numstat",
        "shortstat",
        "summary",
        "full-index",
        "reverse-diff",
        "find-renames",
        "find-copies",
        "break-rewrites",
        "no-renames",
        "find-copies-harder",
        "patch-with-stat",
        "patch-with-raw",
        "unified",
        "diff-filter",
        "ignore-submodules",
        "src-prefix",
        "dst-prefix",
        "no-prefix",
        "minimal",
        "patience",
        "histogram",
        "word-diff",
        "inter-hunk-context",
    ];
    let mut selected = ParsedArgs::default();
    for token in &parsed.ordered {
        if let ParsedToken::Option(option) = token
            && relevant.contains(&option.name.as_str())
        {
            let mut option = option.clone();
            if option.name == "reverse-diff" {
                option.name = "reverse".into();
            }
            selected.options.push(option.clone());
            selected.ordered.push(ParsedToken::Option(option));
        }
    }
    if selected.options.is_empty() && !show {
        return Ok(None);
    }
    let parsed = parse(selected, Format::Patch)?;
    let mut options = parsed.render;
    if !options.explicit_format && options.patch {
        options.format = Format::Patch;
    }
    Ok(Some(options))
}
