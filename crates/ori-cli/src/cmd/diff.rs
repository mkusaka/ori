//! Diff-family command parsing and byte-oriented output formatting.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, Stdio};
use std::rc::Rc;

use ori_core::diff::{self, Algorithm, DiffOptions, DiffResult, Whitespace};
use ori_core::hash::HashKind;
use ori_core::object::typed::Commit;
use ori_core::pathspec::{GlobalPathspecFlags, Pathspec};
use ori_core::repo::Repository;
use ori_core::tree_diff::{self, ChangeKind, DiffChange, DiffEntry};
use ori_core::walk::{EntryKind, WalkOptions, walk_worktree};
use ori_core::worktree::{os_bytes, worktree_path};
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
    spec(None, "indent-heuristic", ValueKind::Flag),
    spec(None, "no-indent-heuristic", ValueKind::Flag),
    spec(None, "patience", ValueKind::Flag),
    spec(None, "histogram", ValueKind::Flag),
    spec(None, "word-diff", ValueKind::Optional),
    spec(None, "word-diff-regex", ValueKind::Required),
    spec(None, "color-words", ValueKind::Optional),
    spec(None, "color-moved", ValueKind::Optional),
    spec(None, "color-moved-ws", ValueKind::Required),
    spec(None, "inter-hunk-context", ValueKind::Required),
    spec(None, "cached", ValueKind::Flag),
    spec(None, "cc", ValueKind::Flag),
    spec(None, "combined-all-paths", ValueKind::Flag),
    spec(None, "color", ValueKind::Optional),
    spec(None, "diff-filter", ValueKind::Required),
    spec(None, "dst-prefix", ValueKind::Required),
    spec(None, "exit-code", ValueKind::Flag),
    spec(None, "full-index", ValueKind::Flag),
    spec(None, "function-context", ValueKind::Flag),
    spec(None, "find-copies-harder", ValueKind::Flag),
    spec(None, "ignore-blank-lines", ValueKind::Flag),
    spec(None, "ignore-cr-at-eol", ValueKind::Flag),
    spec(None, "ignore-space-at-eol", ValueKind::Flag),
    spec(None, "name-only", ValueKind::Flag),
    spec(None, "name-status", ValueKind::Flag),
    spec(None, "no-color", ValueKind::Flag),
    spec(None, "no-ext-diff", ValueKind::Flag),
    spec(None, "ext-diff", ValueKind::Flag),
    spec(None, "textconv", ValueKind::Flag),
    spec(None, "no-textconv", ValueKind::Flag),
    spec(None, "no-index", ValueKind::Flag),
    spec(None, "no-prefix", ValueKind::Flag),
    spec(None, "no-renames", ValueKind::Flag),
    spec(None, "numstat", ValueKind::Flag),
    spec(None, "patch-with-raw", ValueKind::Flag),
    spec(None, "patch-with-stat", ValueKind::Flag),
    spec(None, "raw", ValueKind::Flag),
    spec(None, "relative", ValueKind::Optional),
    spec(None, "rotate-to", ValueKind::Required),
    spec(None, "skip-to", ValueKind::Required),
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
    spec(None, "stat-graph-width", ValueKind::Required),
    spec(None, "dirstat-by-file", ValueKind::Optional),
    spec(None, "cumulative", ValueKind::Flag),
    spec(None, "summary", ValueKind::Flag),
    spec(None, "text", ValueKind::Flag),
    spec(None, "no-commit-id", ValueKind::Flag),
    spec(None, "stdin", ValueKind::Flag),
    spec(None, "dirstat", ValueKind::Optional),
    spec(None, "ignore-matching-lines", ValueKind::Required),
    spec(None, "ignore-submodules", ValueKind::Optional),
    spec(None, "output", ValueKind::Required),
    spec(None, "line-prefix", ValueKind::Required),
    spec(None, "max-depth", ValueKind::Required),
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
    Dirstat,
    NameOnly,
    NameStatus,
    Stat,
    Numstat,
    Shortstat,
    Summary,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WordDiffMode {
    None,
    Plain,
    Color,
    Porcelain,
}

#[derive(Clone, Debug)]
pub struct RenderOptions {
    format: Format,
    pub patch: bool,
    /// `--summary` alongside another format: creation, deletion and mode
    /// lines after it.
    summary: bool,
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
    indent_heuristic: Option<bool>,
    word_diff: WordDiffMode,
    word_regex: Option<Vec<u8>>,
    word_regex_explicit: bool,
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
    stat_graph_width: Option<usize>,
    dirstat: Option<String>,
    order_file: Option<PathBuf>,
    rotate_to: Option<Vec<u8>>,
    skip_to: Option<Vec<u8>>,
    relative: Option<Option<Vec<u8>>>,
    line_prefix: Option<Vec<u8>>,
    pub output: Option<PathBuf>,
    function_context: bool,
    combined: bool,
    combined_dense: bool,
    combined_all_paths: bool,
    color: Option<String>,
    color_moved: Option<String>,
    color_moved_ws: Option<String>,
    external_diff: bool,
    no_external_diff: bool,
    textconv: bool,
    textconv_explicit: bool,
    explicit_format: bool,
    raw_worktree_zero: bool,
    /// log without `--root`: a root commit's diff follows `log.showroot`.
    root_from_config: bool,
    /// `--no-index` never hashes the old side either.
    raw_old_zero: bool,
    check: bool,
    submodule: bool,
    submodule_format: Option<String>,
    external_exit_status: Rc<Cell<Option<i32>>>,
    ignore_submodules: Option<String>,
    pickaxe: Option<(bool, Vec<u8>)>,
}

impl RenderOptions {
    pub fn disable_color(&mut self) {
        self.color = Some("never".to_owned());
    }

    pub fn set_context(&mut self, lines: usize) {
        self.context = lines;
    }

    pub fn set_default_abbreviation(&mut self, length: usize) {
        if !self.abbrev_explicit {
            self.abbrev = length;
        }
    }

    pub fn set_combined(&mut self, dense: bool) {
        self.combined = true;
        self.combined_dense = dense;
    }

    pub fn is_patch_format(&self) -> bool {
        self.format == Format::Patch
    }
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            format: Format::Patch,
            patch: true,
            summary: false,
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
            indent_heuristic: None,
            word_diff: WordDiffMode::None,
            word_regex: None,
            word_regex_explicit: false,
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
            stat_graph_width: None,
            dirstat: None,
            order_file: None,
            rotate_to: None,
            skip_to: None,
            relative: None,
            line_prefix: None,
            output: None,
            function_context: false,
            combined: false,
            combined_dense: false,
            combined_all_paths: false,
            color: None,
            color_moved: None,
            color_moved_ws: None,
            external_diff: false,
            no_external_diff: false,
            textconv: true,
            textconv_explicit: false,
            explicit_format: false,
            raw_worktree_zero: false,
            raw_old_zero: false,
            root_from_config: false,
            check: false,
            submodule: false,
            submodule_format: None,
            external_exit_status: Rc::new(Cell::new(None)),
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
    /// `-m`: diff a merge against each parent in turn.
    separate: bool,
    /// The commit diff-tree names before its changes, when there are any.
    commit_header: Option<ObjectId>,
    /// `--max-depth`; negative values mean no limit.
    max_depth: Option<usize>,
    depth_limit: Option<DepthLimit>,
}

/// `--max-depth`: tree diffs stop descending this many directory levels below
/// the shallowest pathspec covering a directory (below each top-level entry
/// when no pathspec is given) and report the boundary tree itself.
#[derive(Clone, Debug)]
struct DepthLimit {
    max: usize,
    specs: Vec<Vec<u8>>,
}

impl DepthLimit {
    fn descends(&self, dir: &[u8]) -> bool {
        let depth = |path: &[u8]| path.split(|byte| *byte == b'/').count();
        if self.specs.is_empty() {
            return depth(dir) - 1 < self.max;
        }
        let mut shallowest = None::<usize>;
        for spec in &self.specs {
            if spec.starts_with(dir) && spec.get(dir.len()) == Some(&b'/') {
                return true;
            }
            if spec.is_empty() {
                shallowest = Some(depth(dir) - 1);
            } else if dir.starts_with(spec) && matches!(dir.get(spec.len()), None | Some(b'/')) {
                let below = depth(dir) - depth(spec);
                shallowest = Some(shallowest.map_or(below, |best| best.min(below)));
            }
        }
        shallowest.is_none_or(|below| below < self.max)
    }

    fn collapse(
        &self,
        repo: &Repository,
        changes: Vec<DiffChange>,
        old: Option<&str>,
        new: &str,
    ) -> Result<Vec<DiffChange>> {
        let old = old
            .map(|name| ori_core::revision::resolve(repo, name))
            .transpose()?;
        let new = ori_core::revision::resolve(repo, new)?;
        let tree_at = |side: Option<ObjectId>, dir: &[u8]| -> Result<Option<DiffEntry>> {
            let Some(side) = side else { return Ok(None) };
            Ok(tree_diff::tree_entry_oid(repo, side, dir)?
                .filter(|(_, mode, _)| mode & 0o170000 == 0o040000)
                .map(|(path, mode, oid)| DiffEntry {
                    path,
                    mode,
                    oid,
                    data: Vec::new(),
                }))
        };
        let mut out: Vec<DiffChange> = Vec::with_capacity(changes.len());
        for change in changes {
            let path = change.path();
            let boundary = path
                .iter()
                .enumerate()
                .filter(|(_, byte)| **byte == b'/')
                .map(|(at, _)| &path[..at])
                .find(|dir| !self.descends(dir));
            let Some(dir) = boundary else {
                out.push(change);
                continue;
            };
            if out.last().is_some_and(|last| last.path() == dir) {
                continue;
            }
            let (before, after) = (tree_at(old, dir)?, tree_at(Some(new), dir)?);
            let kind = match (&before, &after) {
                (Some(_), Some(_)) => ChangeKind::Modified,
                (None, Some(_)) => ChangeKind::Added,
                (Some(_), None) => ChangeKind::Deleted,
                (None, None) => continue,
            };
            out.push(DiffChange {
                kind,
                old: before,
                new: after,
                similarity: None,
            });
        }
        Ok(out)
    }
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
                    "indent-heuristic" => out.render.indent_heuristic = Some(true),
                    "no-indent-heuristic" => out.render.indent_heuristic = Some(false),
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
                    "word-diff" => {
                        out.render.word_diff = match value.unwrap_or("plain") {
                            "plain" => WordDiffMode::Plain,
                            "color" => WordDiffMode::Color,
                            "porcelain" => WordDiffMode::Porcelain,
                            "none" => WordDiffMode::None,
                            other => return Err(usage(format!("invalid word-diff mode: {other}"))),
                        };
                    }
                    "word-diff-regex" => {
                        out.render.word_diff = WordDiffMode::Plain;
                        out.render.word_regex = value.map(|v| v.as_bytes().to_vec());
                        out.render.word_regex_explicit = true;
                    }
                    "color-words" => {
                        out.render.word_diff = WordDiffMode::Color;
                        out.render.word_regex = value.map(|v| v.as_bytes().to_vec());
                        out.render.word_regex_explicit = value.is_some();
                        if out.render.color.is_none() {
                            out.render.color = Some("always".to_owned());
                        }
                    }
                    "color-moved" => {
                        out.render.color_moved = Some(value.unwrap_or("zebra").to_owned())
                    }
                    "color-moved-ws" => out.render.color_moved_ws = value.map(str::to_owned),
                    "ignore-space-change" => out.render.whitespace = Whitespace::IgnoreChange,
                    "ignore-all-space" => out.render.whitespace = Whitespace::IgnoreAll,
                    "ignore-space-at-eol" => out.render.whitespace = Whitespace::IgnoreSpaceAtEol,
                    "ignore-cr-at-eol" => out.render.whitespace = Whitespace::IgnoreCrAtEol,
                    "ignore-blank-lines" => out.render.ignore_blank_lines = true,
                    "ignore-matching-lines" => out
                        .render
                        .ignore_matching_lines
                        .push(value.unwrap_or("").as_bytes().to_vec()),
                    "combined" => out.render.combined = true,
                    "cc" => {
                        out.render.combined = true;
                        out.render.combined_dense = true;
                    }
                    "combined-all-paths" => out.render.combined_all_paths = true,
                    "separate" => out.separate = true,
                    "patch" => {
                        out.render.format = Format::Patch;
                        out.render.patch = true;
                        out.render.explicit_format = true;
                    }
                    "patch-with-stat" => {
                        out.render.format = Format::Stat;
                        out.render.patch = true;
                        out.render.explicit_format = true;
                    }
                    "patch-with-raw" => {
                        out.render.format = Format::Raw;
                        out.render.patch = true;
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
                    "no-ext-diff" => {
                        out.render.external_diff = false;
                        out.render.no_external_diff = true;
                    }
                    "ext-diff" => {
                        out.render.external_diff = true;
                        out.render.no_external_diff = false;
                    }
                    "textconv" => {
                        out.render.textconv = true;
                        out.render.textconv_explicit = true;
                    }
                    "no-textconv" => {
                        out.render.textconv = false;
                        out.render.textconv_explicit = true;
                    }
                    "color" => out.render.color = Some(value.unwrap_or("auto").to_owned()),
                    "no-color" => out.render.color = Some("never".to_owned()),
                    "function-context" => out.render.function_context = true,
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
                        out.render.summary = true;
                        if !out.render.explicit_format {
                            out.render.format = Format::Summary;
                            out.render.patch = false;
                            out.render.explicit_format = true;
                        }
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
                    "relative" => out.render.relative = Some(value.map(|v| v.as_bytes().to_vec())),
                    "rotate-to" => out.render.rotate_to = value.map(|v| v.as_bytes().to_vec()),
                    "skip-to" => out.render.skip_to = value.map(|v| v.as_bytes().to_vec()),
                    "line-prefix" => out.render.line_prefix = value.map(|v| v.as_bytes().to_vec()),
                    "output" => out.render.output = value.map(PathBuf::from),
                    "root" => out.root = true,
                    "no-commit-id" => out.no_commit_id = true,
                    "stdin" => out.stdin = true,
                    "stat-count" => out.render.stat_count = Some(require_usize("--stat-count")?),
                    "stat-name-width" => {
                        out.render.stat_name_width = Some(require_usize("--stat-name-width")?)
                    }
                    "stat-width" => out.render.stat_width = require_usize("--stat-width")?,
                    "stat-graph-width" => {
                        out.render.stat_graph_width = Some(require_usize("--stat-graph-width")?)
                    }
                    "order-file" => out.render.order_file = value.map(PathBuf::from),
                    "dirstat" => {
                        out.render.format = Format::Dirstat;
                        out.render.patch = false;
                        out.render.explicit_format = true;
                        out.render.dirstat = Some(value.unwrap_or("").to_owned());
                    }
                    "dirstat-by-file" => {
                        out.render.format = Format::Dirstat;
                        out.render.patch = false;
                        out.render.explicit_format = true;
                        out.render.dirstat = Some(format!("files,{}", value.unwrap_or("")));
                    }
                    "max-depth" => {
                        let depth = value.and_then(|v| v.parse::<i64>().ok()).ok_or_else(|| {
                            Error::Usage(format!(
                                "error: invalid value for '--max-depth': '{}'",
                                value.unwrap_or("")
                            ))
                        })?;
                        out.max_depth = usize::try_from(depth).ok();
                        out.recursive = true;
                    }
                    "cumulative" => out
                        .render
                        .dirstat
                        .get_or_insert_with(String::new)
                        .push_str(",cumulative"),
                    _ => {}
                }
            }
            super::options::ParsedToken::Argument(_) => {}
        }
    }
    if out.render.combined_dense && !out.render.explicit_format {
        out.render.format = Format::Patch;
        out.render.patch = true;
        out.render.explicit_format = true;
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
    if let Some(value) = config.value("diff.statWidth") {
        render.stat_width = value.parse().unwrap_or(render.stat_width);
    }
    if render.stat_graph_width.is_none()
        && let Some(value) = config.value("diff.statGraphWidth")
    {
        render.stat_graph_width = value.parse().ok();
    }
    if render.stat_name_width.is_none()
        && let Some(value) = config.value("diff.statNameWidth")
    {
        render.stat_name_width = value.parse().ok();
    }
    if render.stat_count.is_none()
        && let Some(value) = config.value("diff.statCount")
    {
        render.stat_count = value.parse().ok();
    }
    if render.word_regex.is_none()
        && let Some(value) = config.value("diff.wordRegex")
    {
        render.word_regex = Some(value.as_bytes().to_vec());
    }
    if render.color.is_none()
        && let Some(value) = config
            .value("color.diff")
            .or_else(|| config.value("color.ui"))
    {
        render.color = Some(if ori_core::config::is_true(value) {
            "always".to_owned()
        } else {
            value.to_owned()
        });
    }
    if render.indent_heuristic.is_none()
        && let Some(value) = config.value("diff.indentHeuristic")
    {
        render.indent_heuristic = Some(ori_core::config::is_true(value));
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
    if let Some(max) = parsed.max_depth {
        let (prefix, root) = repo_prefix(&repo);
        let spec = Pathspec::parse(
            &parsed.paths,
            &prefix,
            &root,
            GlobalPathspecFlags::from_environment(),
        )?;
        let Some(specs) = spec.literal_patterns() else {
            return Err(Error::fatal(
                "max-depth cannot be used with wildcard pathspecs",
            ));
        };
        let unsupported = match command {
            Command::Tree => None,
            Command::Files => Some("worktree"),
            Command::Index => Some("index"),
            Command::Diff if parsed.cached => Some("index"),
            Command::Diff => match parsed.revisions.as_slice() {
                [] => Some("worktree"),
                [range] if range.contains("..") => None,
                [_] => Some("index"),
                _ => None,
            },
        };
        if let Some(side) = unsupported {
            return Err(Error::fatal(format!(
                "max-depth is not supported for {side} diffs"
            )));
        }
        parsed.depth_limit = Some(DepthLimit {
            max,
            specs: specs
                .into_iter()
                .map(|spec| spec.strip_suffix(b"/").unwrap_or(spec).to_vec())
                .collect(),
        });
    }
    // diff-tree reports top-level entries unless asked to recurse; content
    // formats and combined diffs always recurse.
    if matches!(command, Command::Tree)
        && parsed.depth_limit.is_none()
        && !parsed.recursive
        && !parsed.tree
        && !parsed.render.patch
        && !parsed.render.combined
        && matches!(
            parsed.render.format,
            Format::Raw | Format::NameOnly | Format::NameStatus
        )
    {
        parsed.depth_limit = Some(DepthLimit {
            max: 0,
            specs: Vec::new(),
        });
    }
    apply_diff_config(&repo, &mut parsed.render)?;
    if !parsed.render.abbrev_explicit {
        parsed.render.abbrev = repo.abbreviation_length()?;
    }
    if !parsed.render.no_external_diff
        && !parsed.render.external_diff
        && matches!(command, Command::Diff)
    {
        parsed.render.external_diff = true;
    }
    if matches!(command, Command::Tree) && !parsed.render.textconv_explicit {
        parsed.render.textconv = false;
    }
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
    if matches!(command, Command::Tree) && parsed.revisions.len() == 1 && !parsed.stdin {
        let oid = ori_core::revision::resolve(&repo, &parsed.revisions[0])?;
        parsed.commit_header = Some(oid);
        if let Ok(commit) = ori_core::revision::read_commit(&repo, oid)
            && commit.parents.len() > 1
            && !parsed.render.combined
        {
            if parsed.separate {
                for parent in commit.parents {
                    let mut against = parsed.clone();
                    against.revisions = vec![parent.to_hex(), oid.to_hex()];
                    run_diff(&repo, against, default, command)?;
                }
            }
            return Ok(());
        }
    }
    run_diff(&repo, parsed, default, command)
}

/// Compare, filter and print one diff once options and config are settled.
fn run_diff(repo: &Repository, parsed: Parsed, default: Format, command: Command) -> Result<()> {
    let mut warnings = Vec::new();
    let comparison = match command {
        Command::Files => compare_files(repo, &parsed, &mut warnings),
        Command::Index => compare_index(repo, &parsed, &mut warnings),
        Command::Tree => compare_tree_command(repo, &parsed),
        Command::Diff => compare_diff(repo, &parsed, &mut warnings),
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
    for warning in warnings {
        eprint!("{warning}");
    }
    let options = apply_pathspec(repo, &parsed, changes)?;
    changes = options;
    let mut render = parsed.render.clone();
    if let Some(relative) = &render.relative {
        let base = relative
            .as_ref()
            .map_or_else(|| repo_prefix(repo).0, Clone::clone);
        relativize_changes(&mut changes, &base);
    }
    render.raw_full = default == Format::Raw && !render.abbrev_explicit;
    if matches!(command, Command::Files | Command::Index | Command::Tree)
        && !render.explicit_format
        && render.patch
    {
        render.format = Format::Raw;
        render.patch = false;
    }
    let copy_sources = if render.copies_harder {
        unchanged_sources(repo, &parsed, command)?
    } else {
        Vec::new()
    };
    changes.retain(|change| effective_change(change, &render));
    apply_submodule_ignore(repo, &mut changes, render.ignore_submodules.as_deref())?;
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
        let sources = filter_copy_sources(repo, &parsed, copy_sources)?;
        tree_diff::detect_copies(
            &mut changes,
            &sources,
            render.copy_threshold.unwrap_or(50),
            render.rename_limit,
        );
    }
    order_changes(&mut changes, render.order_file.as_deref())?;
    rotate_changes(
        &mut changes,
        render.rotate_to.as_deref(),
        render.skip_to.as_deref(),
    )?;
    changes = filter_changes(changes, render.diff_filter.as_deref());
    render.raw_worktree_zero = matches!(command, Command::Files)
        || matches!(command, Command::Index) && !parsed.cached
        || matches!(command, Command::Diff) && parsed.revisions.is_empty() && !parsed.cached;
    let merge = parsed
        .commit_header
        .filter(|_| render.combined)
        .map(|oid| ori_core::revision::read_commit(repo, oid))
        .transpose()?
        .filter(|commit| commit.parents.len() > 1);
    let mut output = if let Some(commit) = merge {
        // Summary formats describe the change from the first parent; the
        // patch and raw forms are combined.
        let mut output = Vec::new();
        if !matches!(render.format, Format::Raw | Format::Patch) {
            let mut summary = render.clone();
            summary.patch = false;
            output = render_changes(repo, &changes, &summary)?;
        }
        if render.patch || render.format == Format::Raw {
            if !output.is_empty() {
                output.push(b'\n');
            }
            let mut combined = render.clone();
            if combined.format != Format::Raw {
                combined.format = Format::Patch;
            }
            output.extend(render_combined_commit_diff(
                repo,
                &commit,
                &combined,
                &parsed.paths,
            )?);
        }
        output
    } else {
        let mut output = if render.submodule_format.as_deref() == Some("log") {
            submodule_worktree_notes(
                repo,
                render.ignore_submodules.as_deref().unwrap_or("untracked"),
            )?
        } else {
            Vec::new()
        };
        output.extend(render_changes(repo, &changes, &render)?);
        output
    };
    if let Some(oid) = parsed.commit_header
        && !parsed.no_commit_id
        && !output.is_empty()
    {
        let mut prefixed = format!("{oid}\n").into_bytes();
        prefixed.extend_from_slice(&output);
        output = prefixed;
    }
    let check_output = if render.check {
        check_whitespace(repo, &changes)?
    } else {
        Vec::new()
    };
    if !render.quiet {
        let mut emitted = check_output.clone();
        emitted.extend_from_slice(&output);
        if let Some(prefix) = &render.line_prefix {
            emitted = prefix_lines(&emitted, prefix);
        }
        if let Some(path) = &render.output {
            ori_core::config::write_lockfile(path, &emitted)?;
        } else {
            io::stdout().write_all(&emitted)?;
        }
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
    if (render.exit_code || render.quiet)
        && let Some(status) = render.external_exit_status.get()
    {
        return if status == 0 {
            Ok(())
        } else {
            Err(Error::Exit(1, String::new()))
        };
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
        Command::Tree if parsed.revisions.len() >= 2 => {
            tree_diff::tree_snapshot_pair(repo, &parsed.revisions[0], &parsed.revisions[1])?
        }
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
        Command::Diff if parsed.revisions.len() >= 2 => {
            tree_diff::tree_snapshot_pair(repo, &parsed.revisions[0], &parsed.revisions[1])?
        }
        Command::Diff
            if !parsed.render.copies_harder
                && parsed
                    .revisions
                    .first()
                    .is_some_and(|r| is_treeish(repo, r)) =>
        {
            tree_diff::tree_snapshot_to_worktree(repo, &parsed.revisions[0])?
        }
        Command::Diff
            if parsed
                .revisions
                .first()
                .is_some_and(|r| is_treeish(repo, r)) =>
        {
            let old = tree_diff::tree_snapshot(repo, &parsed.revisions[0])?;
            let index = tree_diff::index_snapshot(repo)?;
            let mut paths = old.keys().chain(index.keys()).cloned().collect::<Vec<_>>();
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
    let paths = walk_worktree(
        root,
        &[],
        None,
        None,
        WalkOptions {
            skip_git_entries: true,
            current_git_dir: Some(&repo.git_dir),
            ..WalkOptions::default()
        },
        super::worktree::warn_unreadable_directory,
    )?;
    let mut snapshot = BTreeMap::new();
    for entry in paths {
        if entry.kind == EntryKind::Directory
            || entry
                .path
                .split(|byte| *byte == b'/')
                .any(|part| part == b".git")
        {
            continue;
        }
        let path = entry.path;
        snapshot.insert(
            path.clone(),
            tree_diff::filesystem_entry(&worktree_path(root, &path), path, repo.hash)?,
        );
    }
    Ok(snapshot)
}

fn compare_files(
    repo: &Repository,
    _parsed: &Parsed,
    warnings: &mut Vec<String>,
) -> Result<Vec<DiffChange>> {
    let index = tree_diff::index_snapshot(repo)?;
    let work = worktree_snapshot_for_diff(repo, index.keys().cloned(), warnings)?;
    Ok(tree_diff::compare(&index, &work))
}

fn compare_index(
    repo: &Repository,
    parsed: &Parsed,
    warnings: &mut Vec<String>,
) -> Result<Vec<DiffChange>> {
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
        let mut work = worktree_snapshot_for_diff(repo, paths, warnings)?;
        if parsed.render.copies_harder {
            work = full_worktree_snapshot(repo)?;
        }
        Ok(tree_diff::compare(&tree, &work))
    }
}

fn compare_diff(
    repo: &Repository,
    parsed: &Parsed,
    warnings: &mut Vec<String>,
) -> Result<Vec<DiffChange>> {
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
        let (old, new) = tree_diff::tree_snapshot_pair(repo, &base_tree.to_hex(), &right.to_hex())?;
        return Ok(tree_diff::compare(&old, &new));
    }
    if parsed.revisions.len() == 1
        && let Some((left, right)) = parsed.revisions[0].split_once("..")
    {
        let left = if left.is_empty() { "HEAD" } else { left };
        let right = if right.is_empty() { "HEAD" } else { right };
        return compare_revision_operands(repo, parsed, left, right);
    }
    if parsed.revisions.len() >= 2 {
        return compare_revision_operands(repo, parsed, &parsed.revisions[0], &parsed.revisions[1]);
    }
    if let Some(rev) = parsed.revisions.first() {
        if is_treeish(repo, rev) {
            let tree = tree_diff::tree_snapshot(repo, rev)?;
            let index = tree_diff::index_snapshot(repo)?;
            let paths = tree.keys().chain(index.keys()).cloned().collect::<Vec<_>>();
            return Ok(tree_diff::compare(
                &tree,
                &worktree_snapshot_for_diff(repo, paths, warnings)?,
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
            &worktree_snapshot_for_diff(repo, selected, warnings)?,
        ));
    }
    compare_files(repo, parsed, warnings)
}

fn worktree_snapshot_for_diff(
    repo: &Repository,
    paths: impl IntoIterator<Item = Vec<u8>>,
    warnings: &mut Vec<String>,
) -> Result<BTreeMap<Vec<u8>, DiffEntry>> {
    let snapshot = tree_diff::worktree_snapshot_for_diff(repo, paths)?;
    warnings.extend(snapshot.warnings);
    Ok(snapshot.entries)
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
                output.extend(compare_trees(repo, parsed, Some(pair[0]), pair[1])?);
            }
        }
        return Ok(output);
    }
    if revisions.len() >= 2 {
        return compare_trees(repo, parsed, Some(&revisions[0]), &revisions[1]);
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
                return compare_trees(repo, parsed, None, rev);
            }
            return Ok(Vec::new());
        }
        compare_trees(repo, parsed, Some(&commit.parents[0].to_hex()), rev)
    } else {
        Err(Error::fatal("diff-tree requires a tree-ish"))
    }
}

fn compare_trees(
    repo: &Repository,
    parsed: &Parsed,
    old: Option<&str>,
    new: &str,
) -> Result<Vec<DiffChange>> {
    let before = match old {
        Some(name) => tree_diff::tree_snapshot(repo, name)?,
        None => BTreeMap::new(),
    };
    let changes = tree_diff::compare(&before, &tree_diff::tree_snapshot(repo, new)?);
    match &parsed.depth_limit {
        Some(limit) => limit.collapse(repo, changes, old, new),
        None => Ok(changes),
    }
}

fn revision_blob_entry(repo: &Repository, name: &str) -> Result<Option<DiffEntry>> {
    let oid = ori_core::revision::resolve(repo, name)?;
    let object = repo.read_object(&oid)?;
    if object.kind != ori_core::object::ObjectKind::Blob {
        return Ok(None);
    }
    let (path, mode) = if let Some((treeish, path)) = name.split_once(':') {
        if let Some(entry) = tree_diff::tree_entry(repo, treeish, path.as_bytes())? {
            (entry.path, entry.mode)
        } else {
            (path.as_bytes().to_vec(), 0o100644)
        }
    } else {
        (name.as_bytes().to_vec(), 0o100644)
    };
    Ok(Some(DiffEntry {
        path,
        mode,
        oid,
        data: object.data,
    }))
}

fn revision_diff_snapshot(repo: &Repository, name: &str) -> Result<BTreeMap<Vec<u8>, DiffEntry>> {
    if let Some(entry) = revision_blob_entry(repo, name)? {
        return Ok(BTreeMap::from([(entry.path.clone(), entry)]));
    }
    tree_diff::tree_snapshot(repo, name)
}

fn compare_revision_operands(
    repo: &Repository,
    parsed: &Parsed,
    old_name: &str,
    new_name: &str,
) -> Result<Vec<DiffChange>> {
    if let (Some(old), Some(new)) = (
        revision_blob_entry(repo, old_name)?,
        revision_blob_entry(repo, new_name)?,
    ) {
        return Ok(vec![DiffChange {
            kind: ChangeKind::Modified,
            old: Some(old),
            new: Some(new),
            similarity: None,
        }]);
    }
    let old = revision_diff_snapshot(repo, old_name)?;
    let new = revision_diff_snapshot(repo, new_name)?;
    let changes = tree_diff::compare(&old, &new);
    match &parsed.depth_limit {
        Some(limit) => limit.collapse(repo, changes, Some(old_name), new_name),
        None => Ok(changes),
    }
}

fn maybe_tree_snapshot(repo: &Repository, name: &str) -> Result<BTreeMap<Vec<u8>, DiffEntry>> {
    if name == "HEAD" && repo.resolve_ref("HEAD").is_err() {
        return Ok(BTreeMap::new());
    }
    tree_diff::tree_snapshot(repo, name)
}
fn is_treeish(repo: &Repository, name: &str) -> bool {
    ori_core::revision::resolve(repo, &format!("{name}^{{tree}}")).is_ok()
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
    let leading = spec.literal_patterns().unwrap_or_default();
    Ok(changes
        .into_iter()
        .filter(|change| {
            let path = change.path();
            spec.match_path(path, None).is_some()
                || change
                    .new
                    .as_ref()
                    .or(change.old.as_ref())
                    .is_some_and(|entry| entry.mode & 0o170000 == 0o040000)
                    && leading.iter().any(|pattern| {
                        pattern.starts_with(path) && pattern.get(path.len()) == Some(&b'/')
                    })
        })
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
    render.raw_worktree_zero = true;
    render.raw_old_zero = true;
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
        let paths = walk_worktree(
            path,
            &[],
            None,
            None,
            WalkOptions::default(),
            super::worktree::warn_unreadable_directory,
        )?;
        for entry in paths {
            if entry.kind == EntryKind::Directory {
                continue;
            }
            let mut file_label = label.to_vec();
            if !file_label.is_empty() && !file_label.ends_with(b"/") {
                file_label.push(b'/');
            }
            file_label.extend_from_slice(&entry.path);
            output.insert(
                entry.path.clone(),
                tree_diff::filesystem_entry(&worktree_path(path, &entry.path), file_label, hash)?,
            );
        }
        Ok(output)
    } else {
        let entry = tree_diff::filesystem_entry(path, label.to_vec(), hash)?;
        Ok(BTreeMap::from([(label.to_vec(), entry)]))
    }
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

fn rotate_changes(
    changes: &mut Vec<DiffChange>,
    rotate: Option<&[u8]>,
    skip: Option<&[u8]>,
) -> Result<()> {
    if let Some(target) = rotate {
        let Some(index) = changes.iter().position(|change| change.path() == target) else {
            return Err(Error::fatal(format!(
                "No such path '{}' in the diff",
                String::from_utf8_lossy(target)
            )));
        };
        changes.rotate_left(index);
    }
    if let Some(target) = skip {
        let Some(index) = changes.iter().position(|change| change.path() == target) else {
            return Err(Error::fatal(format!(
                "No such path '{}' in the diff",
                String::from_utf8_lossy(target)
            )));
        };
        changes.drain(..index);
    }
    Ok(())
}

fn relativize_changes(changes: &mut Vec<DiffChange>, prefix: &[u8]) {
    if prefix.is_empty() {
        return;
    }
    let mut prefix = prefix.to_vec();
    while prefix.last() == Some(&b'/') {
        prefix.pop();
    }
    let mut slash_prefix = prefix.clone();
    slash_prefix.push(b'/');
    changes.retain_mut(|change| {
        let mut included = false;
        for entry in [&mut change.old, &mut change.new].into_iter().flatten() {
            if entry.path == prefix {
                entry.path.clear();
                included = true;
            } else if let Some(relative) = entry.path.strip_prefix(slash_prefix.as_slice()) {
                entry.path = relative.to_vec();
                included = true;
            }
        }
        included
    });
}

fn prefix_lines(input: &[u8], prefix: &[u8]) -> Vec<u8> {
    let mut output = Vec::with_capacity(input.len());
    for line in input.split_inclusive(|byte| *byte == b'\n') {
        output.extend_from_slice(prefix);
        output.extend_from_slice(line);
    }
    output
}

fn render_dirstat(output: &mut Vec<u8>, changes: &[DiffChange], options: &RenderOptions) {
    let value = options.dirstat.as_deref().unwrap_or("");
    let mut by_files = false;
    let mut cumulative = false;
    let mut threshold = 3.0_f64;
    for part in value.split(',').filter(|part| !part.is_empty()) {
        match part {
            "files" => by_files = true,
            "cumulative" => cumulative = true,
            "noncumulative" => cumulative = false,
            "lines" | "changes" => by_files = false,
            _ => {
                if let Ok(number) = part.parse::<f64>() {
                    threshold = number;
                }
            }
        }
    }
    let mut totals = BTreeMap::<Vec<u8>, usize>::new();
    let mut total = 0usize;
    for change in changes {
        let weight = if by_files {
            1
        } else {
            let (added, deleted) = change_counts(change);
            added.parse::<usize>().unwrap_or(0) + deleted.parse::<usize>().unwrap_or(0)
        };
        total += weight;
        let path = change.path();
        for (index, byte) in path.iter().enumerate() {
            if *byte == b'/' {
                *totals.entry(path[..=index].to_vec()).or_default() += weight;
                if !cumulative {
                    break;
                }
            }
        }
    }
    if total == 0 {
        return;
    }
    for (path, weight) in totals {
        let percent = weight as f64 * 100.0 / total as f64;
        if percent + f64::EPSILON < threshold {
            continue;
        }
        output.extend_from_slice(format!("{percent:6.1}% ").as_bytes());
        output.extend_from_slice(&quote_path(&path, false));
        output.push(b'\n');
    }
}

fn effective_change(change: &DiffChange, options: &RenderOptions) -> bool {
    let (Some(old), Some(new)) = (&change.old, &change.new) else {
        return true;
    };
    if old.mode != new.mode || old.mode & 0o170000 == 0o040000 {
        return true;
    }
    let engine = DiffOptions {
        algorithm: options.algorithm.clone(),
        whitespace: options.whitespace,
        ignore_blank_lines: options.ignore_blank_lines,
        ignore_matching_lines: options.ignore_matching_lines.clone(),
        context: options.context,
        inter_hunk_context: options.inter_hunk_context,
        indent_heuristic: options.indent_heuristic.unwrap_or(true),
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
    // Trees reach the queue only as `--max-depth` boundaries; they have no
    // content to patch or count.
    let is_tree = |change: &DiffChange| {
        [&change.old, &change.new]
            .iter()
            .any(|side| side.as_ref().is_some_and(|e| e.mode & 0o170000 == 0o040000))
    };
    let all = changes;
    let files: std::borrow::Cow<[DiffChange]> = if all.iter().any(is_tree) {
        all.iter()
            .filter(|change| !is_tree(change))
            .cloned()
            .collect()
    } else {
        all.into()
    };
    let changes = &*files;
    match options.format {
        Format::Patch | Format::Summary => {}
        Format::Raw => {
            for change in all {
                render_raw(&mut output, hash, change, options);
            }
        }
        Format::Dirstat => render_dirstat(&mut output, changes, options),
        Format::NameOnly => {
            for change in all {
                output.extend_from_slice(&quote_path(change.path(), options.nul));
                output.push(if options.nul { 0 } else { b'\n' });
            }
        }
        Format::NameStatus => {
            for change in all {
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
        Format::Stat | Format::Shortstat => render_stat(&mut output, changes, options),
    }
    let names_only = matches!(options.format, Format::NameOnly | Format::NameStatus);
    if options.format == Format::Summary || options.summary && !names_only {
        for change in changes {
            render_summary(&mut output, change);
        }
    }
    if options.patch && !names_only {
        if !output.is_empty() && !changes.is_empty() {
            output.push(b'\n');
        }
        for (index, change) in changes.iter().enumerate() {
            render_patch(
                &mut output,
                hash,
                change,
                options,
                repo,
                index + 1,
                changes.len(),
            )?;
        }
    }
    if options.patch && color_enabled(options, repo) {
        output = colorize_diff(output, options, repo)?;
    }
    Ok(output)
}

fn color_enabled(options: &RenderOptions, repo: Option<&Repository>) -> bool {
    let configured = options.color.clone().or_else(|| {
        let repo = repo?;
        let config = ori_core::config::Config::read_all(Some(repo)).ok()?;
        config
            .value("color.diff")
            .or_else(|| config.value("color.ui"))
            .map(str::to_owned)
    });
    match configured
        .as_deref()
        .unwrap_or("auto")
        .to_ascii_lowercase()
        .as_str()
    {
        "always" | "true" | "yes" | "on" | "1" => true,
        "never" | "false" | "no" | "off" | "0" => false,
        _ => io::stdout().is_terminal(),
    }
}

fn colorize_diff(
    input: Vec<u8>,
    options: &RenderOptions,
    repo: Option<&Repository>,
) -> Result<Vec<u8>> {
    let config = repo
        .map(|repo| ori_core::config::Config::read_all(Some(repo)))
        .transpose()?;
    let style = |slot: &str, default: &str| {
        config
            .as_ref()
            .and_then(|config| config.value(&format!("color.diff.{slot}")))
            .unwrap_or(default)
            .to_owned()
    };
    let meta = color_open(&style("meta", "bold"));
    let frag = color_open(&style("frag", "cyan"));
    let old = color_open(&style("old", "red"));
    let new = color_open(&style("new", "green"));
    let old_moved = color_open(&style("oldMoved", "bold magenta"));
    let new_moved = color_open(&style("newMoved", "bold cyan"));
    let (moved_old, moved_new) = options.color_moved.as_ref().map_or_else(
        || {
            (
                std::collections::BTreeSet::new(),
                std::collections::BTreeSet::new(),
            )
        },
        |_| {
            color_moved_lines(
                &input,
                options.color_moved_ws.as_deref().unwrap_or("default"),
            )
        },
    );
    let mut output = Vec::with_capacity(input.len() + input.len() / 3);
    for line in input.split_inclusive(|byte| *byte == b'\n') {
        if line.contains(&0x1b) {
            output.extend_from_slice(line);
            continue;
        }
        let body = line.strip_suffix(b"\n").unwrap_or(line);
        let moved_key = if body.first().is_some_and(|byte| matches!(byte, b'+' | b'-')) {
            Some(normalize_moved_line(
                &body[1..],
                options.color_moved_ws.as_deref().unwrap_or("default"),
            ))
        } else {
            None
        };
        let color = if body.starts_with(b"@@") {
            Some(&frag)
        } else if body.starts_with(b"diff ")
            || body.starts_with(b"index ")
            || body.starts_with(b"old mode ")
            || body.starts_with(b"new mode ")
            || body.starts_with(b"new file mode ")
            || body.starts_with(b"deleted file mode ")
            || body.starts_with(b"similarity index ")
            || body.starts_with(b"rename ")
            || body.starts_with(b"copy ")
            || body.starts_with(b"--- ")
            || body.starts_with(b"+++ ")
        {
            Some(&meta)
        } else if body.starts_with(b"+") && !body.starts_with(b"+++") {
            Some(
                if moved_key
                    .as_ref()
                    .is_some_and(|key| moved_new.contains(key))
                {
                    &new_moved
                } else {
                    &new
                },
            )
        } else if body.starts_with(b"-") && !body.starts_with(b"---") {
            Some(
                if moved_key
                    .as_ref()
                    .is_some_and(|key| moved_old.contains(key))
                {
                    &old_moved
                } else {
                    &old
                },
            )
        } else {
            None
        };
        if body.starts_with(b"+") && !body.starts_with(b"+++") {
            let added_color = color.unwrap_or(&new);
            output.extend_from_slice(added_color);
            output.push(b'+');
            output.extend_from_slice(b"\x1b[m");
            output.extend_from_slice(added_color);
            output.extend_from_slice(&body[1..]);
            output.extend_from_slice(b"\x1b[m");
        } else if body.starts_with(b" ")
            || options.word_diff == WordDiffMode::Color && color.is_none() && !body.is_empty()
        {
            output.extend_from_slice(body);
            output.extend_from_slice(b"\x1b[m");
        } else if let Some(color) = color {
            output.extend_from_slice(color);
            output.extend_from_slice(body);
            output.extend_from_slice(b"\x1b[m");
        } else if options.word_diff == WordDiffMode::Plain {
            output.extend_from_slice(&color_plain_word_markers(body, &old, &new));
        } else {
            output.extend_from_slice(body);
        }
        if line.ends_with(b"\n") {
            output.push(b'\n');
        }
    }
    Ok(output)
}

fn color_moved_lines(
    input: &[u8],
    whitespace: &str,
) -> (
    std::collections::BTreeSet<Vec<u8>>,
    std::collections::BTreeSet<Vec<u8>>,
) {
    let mut deleted = BTreeMap::<Vec<u8>, usize>::new();
    let mut added = BTreeMap::<Vec<u8>, usize>::new();
    for line in input.split(|byte| *byte == b'\n') {
        if line.starts_with(b"-") && !line.starts_with(b"---") {
            *deleted
                .entry(normalize_moved_line(&line[1..], whitespace))
                .or_default() += 1;
        } else if line.starts_with(b"+") && !line.starts_with(b"+++") {
            *added
                .entry(normalize_moved_line(&line[1..], whitespace))
                .or_default() += 1;
        }
    }
    let mut old = std::collections::BTreeSet::new();
    let mut new = std::collections::BTreeSet::new();
    for (line, count) in deleted {
        if added.get(&line).is_some_and(|added| *added > 0) && count > 0 {
            old.insert(line.clone());
            new.insert(line);
        }
    }
    (old, new)
}

fn normalize_moved_line(line: &[u8], whitespace: &str) -> Vec<u8> {
    match whitespace {
        "ignore-all-space" => line
            .iter()
            .copied()
            .filter(|byte| !byte.is_ascii_whitespace())
            .collect(),
        "allow-indentation-change" => line
            .iter()
            .position(|byte| !byte.is_ascii_whitespace())
            .map_or_else(Vec::new, |start| line[start..].to_vec()),
        _ => {
            let mut output = Vec::with_capacity(line.len());
            let mut in_space = false;
            for byte in line {
                if byte.is_ascii_whitespace() {
                    if !in_space {
                        output.push(b' ');
                    }
                    in_space = true;
                } else {
                    output.push(*byte);
                    in_space = false;
                }
            }
            output
        }
    }
}

fn color_open(style: &str) -> Vec<u8> {
    let mut codes = Vec::new();
    for word in style.split_whitespace() {
        let code = match word.to_ascii_lowercase().as_str() {
            "bold" => Some("1"),
            "dim" | "faint" => Some("2"),
            "ul" | "underline" => Some("4"),
            "blink" => Some("5"),
            "reverse" => Some("7"),
            "strike" => Some("9"),
            "black" => Some("30"),
            "red" => Some("31"),
            "green" => Some("32"),
            "yellow" => Some("33"),
            "blue" => Some("34"),
            "magenta" => Some("35"),
            "cyan" => Some("36"),
            "white" => Some("37"),
            "brightblack" => Some("90"),
            "brightred" => Some("91"),
            "brightgreen" => Some("92"),
            "brightyellow" => Some("93"),
            "brightblue" => Some("94"),
            "brightmagenta" => Some("95"),
            "brightcyan" => Some("96"),
            "brightwhite" => Some("97"),
            _ => None,
        };
        if let Some(code) = code {
            codes.push(code);
        }
    }
    if codes.is_empty() {
        Vec::new()
    } else {
        format!("\x1b[{}m", codes.join(";")).into_bytes()
    }
}

fn color_plain_word_markers(line: &[u8], old: &[u8], new: &[u8]) -> Vec<u8> {
    let mut output = Vec::new();
    let mut at = 0;
    while at < line.len() {
        if line[at..].starts_with(b"[-")
            && let Some(end) = line[at + 2..].windows(2).position(|pair| pair == b"-]")
        {
            output.extend_from_slice(old);
            output.extend_from_slice(b"[-");
            output.extend_from_slice(&line[at + 2..at + 2 + end]);
            output.extend_from_slice(b"-]");
            output.extend_from_slice(b"\x1b[m");
            at += end + 4;
        } else if line[at..].starts_with(b"{+")
            && let Some(end) = line[at + 2..].windows(2).position(|pair| pair == b"+}")
        {
            output.extend_from_slice(new);
            output.extend_from_slice(b"{+");
            output.extend_from_slice(&line[at + 2..at + 2 + end]);
            output.extend_from_slice(b"+}");
            output.extend_from_slice(b"\x1b[m");
            at += end + 4;
        } else {
            output.push(line[at]);
            at += 1;
        }
    }
    output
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

fn diff_driver(repo: &Repository, path: &[u8]) -> Result<Option<String>> {
    match repo.worktree_attribute(path, b"diff")? {
        ori_core::attributes::AttributeValue::Value(driver) if !driver.is_empty() => {
            Ok(Some(String::from_utf8_lossy(&driver).into_owned()))
        }
        _ => Ok(None),
    }
}

fn diff_function_pattern(repo: &Repository, path: &[u8]) -> Result<Option<Vec<u8>>> {
    let Some(driver) = diff_driver(repo, path)? else {
        return Ok(None);
    };
    let config = ori_core::config::Config::read_all(Some(repo))?;
    Ok(config
        .value(&format!("diff.{driver}.xfuncname"))
        .map(|value| value.as_bytes().to_vec()))
}

fn diff_word_regex(repo: &Repository, path: &[u8]) -> Result<Option<Vec<u8>>> {
    let Some(driver) = diff_driver(repo, path)? else {
        return Ok(None);
    };
    let config = ori_core::config::Config::read_all(Some(repo))?;
    Ok(config
        .value(&format!("diff.{driver}.wordRegex"))
        .map(|value| value.as_bytes().to_vec()))
}

fn run_external_diff(
    output: &mut Vec<u8>,
    repo: &Repository,
    change: &DiffChange,
    old: Option<&DiffEntry>,
    new: Option<&DiffEntry>,
    options: &RenderOptions,
    path_position: (usize, usize),
) -> Result<bool> {
    let (path_counter, path_total) = path_position;
    let config = ori_core::config::Config::read_all(Some(repo))?;
    let driver = diff_driver(repo, change.path())?;
    let attribute_command = driver
        .as_deref()
        .and_then(|name| config.value(&format!("diff.{name}.command")));
    if driver.is_none()
        && matches!(
            repo.worktree_attribute(change.path(), b"diff")?,
            ori_core::attributes::AttributeValue::Unset
        )
    {
        let left = old.map_or(&[][..], |entry| entry.path.as_slice());
        let right = new.map_or(left, |entry| entry.path.as_slice());
        output.extend_from_slice(b"Binary files ");
        output.extend_from_slice(&prefixed_path(left, true, &RenderOptions::default()));
        output.extend_from_slice(b" and ");
        output.extend_from_slice(&prefixed_path(right, false, &RenderOptions::default()));
        output.extend_from_slice(b" differ\\n");
        return Ok(true);
    }
    let command = attribute_command
        .map(str::to_owned)
        .or_else(|| std::env::var("GIT_EXTERNAL_DIFF").ok())
        .or_else(|| config.value("diff.external").map(str::to_owned));
    let Some(command) = command else {
        return Ok(false);
    };
    static NEXT_TEMP: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let temp = std::env::temp_dir().join(format!(
        "ori-diff-{}-{}",
        std::process::id(),
        NEXT_TEMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    fs::create_dir(&temp)?;
    let old_file = temp.join("old");
    let new_file = temp.join("new");
    fs::write(
        &old_file,
        old.map_or(&[][..], |entry| entry.data.as_slice()),
    )?;
    fs::write(
        &new_file,
        new.map_or(&[][..], |entry| entry.data.as_slice()),
    )?;
    let null = ObjectId::null(repo.hash).to_hex();
    let old_oid = old.map_or_else(|| null.clone(), |entry| entry.oid.to_hex());
    let new_oid = new.map_or_else(|| null.clone(), |entry| entry.oid.to_hex());
    let old_mode = old.map_or(0, |entry| entry.mode);
    let new_mode = new.map_or(0, |entry| entry.mode);
    let invocation = format!("{command} \"$@\"");
    let status = ProcessCommand::new("sh")
        .arg("-c")
        .arg(invocation)
        .arg("git")
        .arg(os_string(change.path()))
        .arg(&old_file)
        .arg(old_oid)
        .arg(format!("{old_mode:06o}"))
        .arg(&new_file)
        .arg(new_oid)
        .arg(format!("{new_mode:06o}"))
        .env("GIT_DIFF_PATH_COUNTER", path_counter.to_string())
        .env("GIT_DIFF_PATH_TOTAL", path_total.to_string())
        .current_dir(repo.worktree.as_deref().unwrap_or(Path::new(".")))
        .stdin(Stdio::null())
        .output();
    let _ = fs::remove_dir_all(&temp);
    let result = status?;
    output.extend_from_slice(&result.stdout);
    if !options.quiet && !result.stderr.is_empty() {
        io::stderr().write_all(&result.stderr)?;
    }
    let trust = std::env::var("GIT_EXTERNAL_DIFF_TRUST_EXIT_CODE")
        .ok()
        .is_some_and(|value| ori_core::config::is_true(&value))
        || driver
            .as_deref()
            .and_then(|name| config.value(&format!("diff.{name}.trustExitCode")))
            .is_some_and(ori_core::config::is_true)
        || config
            .value("diff.trustExitCode")
            .is_some_and(ori_core::config::is_true);
    let status = result.status.code().unwrap_or(128);
    if trust && status <= 1 {
        options.external_exit_status.set(Some(
            options.external_exit_status.get().unwrap_or(0).max(status),
        ));
    } else if !(options.quiet && status <= 1) && !result.status.success() {
        return Err(Error::fatal("external diff died, stopping at file"));
    }
    Ok(true)
}

fn textconv_blob(repo: &Repository, path: &[u8], data: &[u8]) -> Result<Option<Vec<u8>>> {
    let Some(driver) = diff_driver(repo, path)? else {
        return Ok(None);
    };
    let config = ori_core::config::Config::read_all(Some(repo))?;
    let Some(command) = config.value(&format!("diff.{driver}.textconv")) else {
        return Ok(None);
    };
    static NEXT_TEMP: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let path = std::env::temp_dir().join(format!(
        "ori-textconv-{}-{}",
        std::process::id(),
        NEXT_TEMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    fs::write(&path, data)?;
    let invocation = format!("{command} \"$1\"");
    let result = ProcessCommand::new("sh")
        .arg("-c")
        .arg(invocation)
        .arg("textconv")
        .arg(&path)
        .current_dir(repo.worktree.as_deref().unwrap_or(Path::new(".")))
        .stdin(Stdio::null())
        .output();
    let _ = fs::remove_file(&path);
    let result = result?;
    if !result.status.success() {
        return Err(Error::fatal(format!("textconv filter '{command}' failed")));
    }
    Ok(Some(result.stdout))
}

fn render_patch(
    out: &mut Vec<u8>,
    hash: HashKind,
    change: &DiffChange,
    opt: &RenderOptions,
    repo: Option<&Repository>,
    path_counter: usize,
    path_total: usize,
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
    if opt.external_diff
        && let Some(repo) = repo
        && run_external_diff(out, repo, change, old, new, opt, (path_counter, path_total))?
    {
        return Ok(());
    }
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
    let original_old = old.map_or(&[][..], |e| e.data.as_slice());
    let original_new = new.map_or(&[][..], |e| e.data.as_slice());
    let converted = if opt.textconv {
        if let Some(repo) = repo {
            Some((
                old.filter(|entry| entry.mode & 0o170000 != 0o120000)
                    .map(|entry| textconv_blob(repo, old_path, &entry.data))
                    .transpose()?
                    .flatten(),
                new.filter(|entry| entry.mode & 0o170000 != 0o120000)
                    .map(|entry| textconv_blob(repo, new_path, &entry.data))
                    .transpose()?
                    .flatten(),
            ))
        } else {
            None
        }
    } else {
        None
    };
    let (old_data, new_data) =
        converted
            .as_ref()
            .map_or((original_old, original_new), |(old, new)| {
                (
                    old.as_deref().unwrap_or(original_old),
                    new.as_deref().unwrap_or(original_new),
                )
            });
    if old_data.contains(&0) || new_data.contains(&0) {
        out.extend_from_slice(b"Binary files ");
        out.extend_from_slice(&prefixed_path(old_path, true, opt));
        out.extend_from_slice(b" and ");
        out.extend_from_slice(&prefixed_path(new_path, false, opt));
        out.extend_from_slice(b" differ\n");
        return Ok(());
    }
    let function_pattern = if let Some(repo) = repo {
        diff_function_pattern(repo, new_path)?
    } else {
        None
    };
    let line_options = DiffOptions {
        algorithm: opt.algorithm.clone(),
        context: opt.context,
        inter_hunk_context: opt.inter_hunk_context,
        whitespace: opt.whitespace,
        ignore_blank_lines: opt.ignore_blank_lines,
        ignore_matching_lines: opt.ignore_matching_lines.clone(),
        function_context: opt.function_context,
        indent_heuristic: opt.indent_heuristic.unwrap_or(true),
        function_pattern,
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
    if opt.word_diff != WordDiffMode::None {
        let regex = if opt.word_regex_explicit {
            opt.word_regex.clone()
        } else if let Some(repo) = repo {
            diff_word_regex(repo, new_path)?.or_else(|| opt.word_regex.clone())
        } else {
            opt.word_regex.clone()
        };
        out.extend_from_slice(&word_diff_patch(
            &patch,
            opt.word_diff,
            regex.as_deref(),
            color_enabled(opt, repo),
        ));
    } else {
        out.extend_from_slice(&patch);
    }
    if append_submodule_log && let Some(repo) = repo {
        render_submodule_log(out, repo, change)?;
    }
    Ok(())
}

fn word_diff_patch(
    patch: &[u8],
    mode: WordDiffMode,
    regex: Option<&[u8]>,
    colored: bool,
) -> Vec<u8> {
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
            render_word_line(&mut output, old, new, mode, regex, colored);
            index += 2;
        } else if lines[index].first() == Some(&b'-') && !lines[index].starts_with(b"---") {
            render_word_line(&mut output, &lines[index][1..], b"", mode, regex, colored);
            index += 1;
        } else if lines[index].first() == Some(&b'+') && !lines[index].starts_with(b"+++") {
            render_word_line(&mut output, b"", &lines[index][1..], mode, regex, colored);
            index += 1;
        } else if mode == WordDiffMode::Porcelain && lines[index].first() == Some(&b' ') {
            render_porcelain_segment(&mut output, b' ', &lines[index][1..]);
            index += 1;
        } else if mode == WordDiffMode::Color && lines[index].first() == Some(&b' ') {
            output.extend_from_slice(&lines[index][1..]);
            index += 1;
        } else {
            output.extend_from_slice(lines[index]);
            index += 1;
        }
    }
    output
}

fn render_word_line(
    output: &mut Vec<u8>,
    old: &[u8],
    new: &[u8],
    mode: WordDiffMode,
    regex: Option<&[u8]>,
    colored: bool,
) {
    let old_terminated = old.ends_with(b"\n");
    let new_terminated = new.ends_with(b"\n");
    let old = old.strip_suffix(b"\n").unwrap_or(old);
    let new = new.strip_suffix(b"\n").unwrap_or(new);
    match mode {
        WordDiffMode::Plain | WordDiffMode::Color => {
            let fragments = word_diff_fragments(old, new, regex);
            emit_word_fragments(output, &fragments, mode, colored);
            if new_terminated || (new.is_empty() && old_terminated) {
                output.push(b'\n');
            }
        }
        WordDiffMode::Porcelain => {
            for (kind, bytes) in word_diff_fragments(old, new, regex) {
                render_porcelain_segment(output, kind, &bytes);
            }
            if new_terminated || (new.is_empty() && old_terminated) {
                output.extend_from_slice(b"~\n");
            }
        }
        WordDiffMode::None => {}
    }
}

fn render_porcelain_segment(output: &mut Vec<u8>, marker: u8, bytes: &[u8]) {
    let mut start = 0;
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'\n' {
            output.push(marker);
            output.extend_from_slice(&bytes[start..index]);
            output.push(b'\n');
            output.extend_from_slice(b"~\n");
            start = index + 1;
        }
    }
    if start < bytes.len() {
        output.push(marker);
        output.extend_from_slice(&bytes[start..]);
        output.push(b'\n');
    }
}

fn word_diff_fragments(old: &[u8], new: &[u8], regex: Option<&[u8]>) -> Vec<(u8, Vec<u8>)> {
    let old_tokens = word_tokens(old, regex);
    let new_tokens = word_tokens(new, regex);
    let rows = old_tokens.len() + 1;
    let cols = new_tokens.len() + 1;
    if rows.saturating_mul(cols) > 1_000_000 {
        return vec![(b'-', old.to_vec()), (b'+', new.to_vec())];
    }
    let mut lcs = vec![0usize; rows * cols];
    for i in (0..old_tokens.len()).rev() {
        for j in (0..new_tokens.len()).rev() {
            lcs[i * cols + j] = if old_tokens[i] == new_tokens[j] {
                lcs[(i + 1) * cols + j + 1] + 1
            } else {
                lcs[(i + 1) * cols + j].max(lcs[i * cols + j + 1])
            };
        }
    }
    let mut ops = Vec::<(u8, Vec<u8>)>::new();
    let (mut i, mut j) = (0, 0);
    while i < old_tokens.len() || j < new_tokens.len() {
        if i < old_tokens.len() && j < new_tokens.len() && old_tokens[i] == new_tokens[j] {
            ops.push((b' ', old_tokens[i].clone()));
            i += 1;
            j += 1;
        } else if i < old_tokens.len()
            && (j == new_tokens.len() || lcs[(i + 1) * cols + j] >= lcs[i * cols + j + 1])
        {
            ops.push((b'-', old_tokens[i].clone()));
            i += 1;
        } else {
            ops.push((b'+', new_tokens[j].clone()));
            j += 1;
        }
    }
    let mut grouped = Vec::<(u8, Vec<u8>)>::new();
    for (kind, bytes) in ops {
        if let Some((last_kind, last)) = grouped.last_mut()
            && *last_kind == kind
        {
            last.extend_from_slice(&bytes);
        } else {
            grouped.push((kind, bytes));
        }
    }
    grouped
}

fn word_tokens(input: &[u8], regex: Option<&[u8]>) -> Vec<Vec<u8>> {
    let mut matches = Vec::<(usize, usize)>::new();
    let mut at = 0;
    while at < input.len() {
        if let Some(end) = word_match_end(input, at, regex)
            && end > at
        {
            matches.push((at, end));
            at = end;
        } else {
            at += 1;
        }
    }
    if matches.is_empty() {
        return vec![input.to_vec()];
    }
    let mut tokens = Vec::new();
    let mut cursor = 0;
    for (start, end) in matches {
        if cursor < start {
            tokens.push(input[cursor..start].to_vec());
        }
        tokens.push(input[start..end].to_vec());
        cursor = end;
    }
    if cursor < input.len() {
        tokens.push(input[cursor..].to_vec());
    }
    tokens
}

fn word_match_end(input: &[u8], at: usize, regex: Option<&[u8]>) -> Option<usize> {
    let pattern = regex.unwrap_or(b"[^[:space:]]+");
    if pattern == b"[^[:space:]]+" {
        let mut end = at;
        while input
            .get(end)
            .is_some_and(|byte| !byte.is_ascii_whitespace())
        {
            end += 1;
        }
        return (end > at).then_some(end);
    }
    let (atom_start, atom_end, negate, class) = if pattern.first() == Some(&b'.') {
        (1, 1, false, false)
    } else if pattern.first() == Some(&b'[') {
        let close = pattern.iter().position(|byte| *byte == b']')?;
        (
            1 + usize::from(pattern.get(1) == Some(&b'^')),
            close,
            pattern.get(1) == Some(&b'^'),
            true,
        )
    } else {
        return Some(at + 1);
    };
    let atom = &pattern[atom_start..atom_end];
    let matches = |byte: u8| {
        let hit = if !class {
            true
        } else if atom == b":space:" {
            byte.is_ascii_whitespace()
        } else if atom == b":alnum:" {
            byte.is_ascii_alphanumeric()
        } else if atom == b":alpha:" {
            byte.is_ascii_alphabetic()
        } else if atom == b":digit:" {
            byte.is_ascii_digit()
        } else if atom.len() == 3 && atom[1] == b'-' {
            (atom[0]..=atom[2]).contains(&byte)
        } else {
            atom.contains(&byte)
        };
        hit != negate
    };
    if !input.get(at).is_some_and(|byte| matches(*byte)) {
        return None;
    }
    let quantifier = pattern.get(if class { atom_end + 1 } else { 1 }).copied();
    let repeat = matches!(quantifier, Some(b'+' | b'*'));
    let min = usize::from(quantifier != Some(b'*'));
    let mut end = at;
    while end < input.len() && matches(input[end]) && (repeat || end == at) {
        end += 1;
    }
    (end - at >= min).then_some(end)
}

fn emit_word_fragments(
    output: &mut Vec<u8>,
    fragments: &[(u8, Vec<u8>)],
    mode: WordDiffMode,
    colored: bool,
) {
    let mut index = 0;
    while index < fragments.len() {
        if fragments[index].0 == b' ' {
            output.extend_from_slice(&fragments[index].1);
            index += 1;
            continue;
        }
        let mut old = Vec::new();
        let mut new = Vec::new();
        while index < fragments.len() && fragments[index].0 != b' ' {
            if fragments[index].0 == b'-' {
                old.extend_from_slice(&fragments[index].1);
            } else {
                new.extend_from_slice(&fragments[index].1);
            }
            index += 1;
        }
        if !old.is_empty() {
            if mode == WordDiffMode::Plain {
                if colored {
                    output.extend_from_slice(b"\x1b[31m");
                }
                output.extend_from_slice(b"[-");
                output.extend_from_slice(&old);
                output.extend_from_slice(b"-]");
                if colored {
                    output.extend_from_slice(b"\x1b[m");
                }
            } else if colored {
                output.extend_from_slice(b"\x1b[31m");
                output.extend_from_slice(&old);
                output.extend_from_slice(b"\x1b[m");
            } else {
                output.extend_from_slice(&old);
            }
        }
        if !new.is_empty() {
            if mode == WordDiffMode::Plain {
                if colored {
                    output.extend_from_slice(b"\x1b[32m");
                }
                output.extend_from_slice(b"{+");
                output.extend_from_slice(&new);
                output.extend_from_slice(b"+}");
                if colored {
                    output.extend_from_slice(b"\x1b[m");
                }
            } else if colored {
                output.extend_from_slice(b"\x1b[32m");
                output.extend_from_slice(&new);
                output.extend_from_slice(b"\x1b[m");
            } else {
                output.extend_from_slice(&new);
            }
        }
    }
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
    let old_oid = match old {
        Some(e) if !opt.raw_old_zero => e.oid.to_hex(),
        _ => ObjectId::null(hash).to_hex(),
    };
    let new_oid = if opt.raw_worktree_zero
        && new.is_some()
        && !matches!(change.kind, ChangeKind::Renamed | ChangeKind::Copied)
    {
        ObjectId::null(hash).to_hex()
    } else {
        new.map_or_else(|| ObjectId::null(hash).to_hex(), |e| e.oid.to_hex())
    };
    out.extend_from_slice(
        format!(
            ":{old_mode:06o} {new_mode:06o} {} {} {}",
            raw_oid(&old_oid, opt),
            raw_oid(&new_oid, opt),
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
    let path = match change.kind {
        ChangeKind::Renamed | ChangeKind::Copied => change.path(),
        _ => old.or(new).map_or(&[][..], |e| e.path.as_slice()),
    };
    out.extend_from_slice(&quote_path(path, opt.nul));
    out.push(if opt.nul { 0 } else { b'\n' });
}
/// An object name as raw output prints it: full, or abbreviated with the
/// ellipsis `GIT_PRINT_SHA1_ELLIPSIS=yes` asks for.
fn raw_oid(hex: &str, opt: &RenderOptions) -> String {
    let len = if opt.raw_full {
        hex.len()
    } else {
        opt.abbrev.max(4).min(hex.len())
    };
    let ellipsis = len < hex.len()
        && std::env::var_os("GIT_PRINT_SHA1_ELLIPSIS").is_some_and(|value| value == "yes");
    format!("{}{}", &hex[..len], if ellipsis { "..." } else { "" })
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
    let name_width = opt
        .stat_name_width
        .unwrap_or(natural_name_width)
        .min(natural_name_width);
    let max_value = counts
        .iter()
        .filter_map(|(a, d)| Some(a.parse::<usize>().ok()?.saturating_add(d.parse().ok()?)))
        .max()
        .unwrap_or(1)
        .max(1);
    let count_width = max_value.to_string().len();
    let graph_width = opt.stat_width.saturating_sub(name_width + count_width + 6);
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
            let (plus, minus) = if max_value <= graph_width {
                (a, d)
            } else {
                let scale = |x: usize| {
                    if x == 0 {
                        0
                    } else {
                        1 + x * graph_width.saturating_sub(1) / max_value
                    }
                };
                let total = scale(n);
                if a < d {
                    let plus = scale(a);
                    (plus, total.saturating_sub(plus).max(usize::from(d > 0)))
                } else {
                    let minus = scale(d);
                    (total.saturating_sub(minus).max(usize::from(a > 0)), minus)
                }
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

fn render_combined_commit_diff(
    repo: &Repository,
    commit: &Commit,
    options: &RenderOptions,
    paths: &[Vec<u8>],
) -> Result<Vec<u8>> {
    if commit.parents.len() < 2 {
        return Ok(Vec::new());
    }
    let parent_trees = commit
        .parents
        .iter()
        .map(|parent| tree_diff::tree_snapshot(repo, &parent.to_hex()))
        .collect::<Result<Vec<_>>>()?;
    let result_tree = tree_diff::tree_snapshot(repo, &commit.tree.to_hex())?;
    let selected_paths = if paths.is_empty() {
        result_tree
            .keys()
            .chain(parent_trees.iter().flat_map(|tree| tree.keys()))
            .cloned()
            .collect::<std::collections::BTreeSet<_>>()
    } else {
        let (prefix, root) = repo_prefix(repo);
        let pathspec = Pathspec::parse(
            paths,
            &prefix,
            &root,
            GlobalPathspecFlags::from_environment(),
        )?;
        result_tree
            .keys()
            .chain(parent_trees.iter().flat_map(|tree| tree.keys()))
            .filter(|path| pathspec.match_path(path, None).is_some())
            .cloned()
            .collect()
    };
    let mut output = Vec::new();
    for path in selected_paths {
        let parents = parent_trees
            .iter()
            .map(|tree| tree.get(&path))
            .collect::<Vec<_>>();
        let result = result_tree.get(&path);
        if parents.iter().any(|entry| match (entry, result) {
            (None, None) => true,
            (Some(old), Some(new)) => old.mode == new.mode && old.data == new.data,
            _ => false,
        }) {
            continue;
        }
        if options.format == Format::Raw {
            let mut statuses = Vec::new();
            for parent in &parents {
                statuses.push(if parent.is_none() {
                    b'A'
                } else if result.is_none() {
                    b'D'
                } else {
                    b'M'
                });
            }
            output.extend_from_slice(b"::");
            for (index, parent) in parents.iter().enumerate() {
                if index > 0 {
                    output.push(b' ');
                }
                output.extend_from_slice(
                    format!("{:06o}", parent.map_or(0, |entry| entry.mode)).as_bytes(),
                );
            }
            output.push(b' ');
            output.extend_from_slice(
                format!("{:06o}", result.map_or(0, |entry| entry.mode)).as_bytes(),
            );
            output.push(b' ');
            for (index, parent) in parents.iter().enumerate() {
                if index > 0 {
                    output.push(b' ');
                }
                let oid = parent.map_or_else(
                    || ObjectId::null(repo.hash).to_hex(),
                    |entry| entry.oid.to_hex(),
                );
                output.extend_from_slice(raw_oid(&oid, options).as_bytes());
            }
            output.extend_from_slice(b" ");
            let oid = result.map_or_else(
                || ObjectId::null(repo.hash).to_hex(),
                |entry| entry.oid.to_hex(),
            );
            output.extend_from_slice(raw_oid(&oid, options).as_bytes());
            output.push(b' ');
            output.extend_from_slice(&statuses);
            output.push(b'\t');
            output.extend_from_slice(&quote_path(&path, options.nul));
            if options.combined_all_paths {
                for parent in &parents {
                    output.push(b'\t');
                    output.extend_from_slice(&quote_path(
                        parent.map_or(&path, |entry| entry.path.as_slice()),
                        options.nul,
                    ));
                }
            }
            output.push(if options.nul { 0 } else { b'\n' });
            continue;
        }
        let result_entry = result;
        let old_lines = parents
            .iter()
            .map(|entry| entry.map_or(&[][..], |entry| entry.data.as_slice()))
            .map(split_diff_lines)
            .collect::<Vec<_>>();
        let new_lines = result_entry.map_or(&[][..], |entry| entry.data.as_slice());
        let new_lines = split_diff_lines(new_lines);
        let alignments = old_lines
            .iter()
            .map(|old| align_lines(old, &new_lines))
            .collect::<Vec<_>>();
        let oid_width = if options.full_index {
            repo.hash.size() * 2
        } else {
            options.abbrev.max(4).min(repo.hash.size() * 2)
        };
        let old_oids = parents
            .iter()
            .map(|entry| {
                let oid = entry.map_or_else(
                    || ObjectId::null(repo.hash).to_hex(),
                    |entry| entry.oid.to_hex(),
                );
                oid[..oid_width].to_owned()
            })
            .collect::<Vec<_>>();
        if options.combined_dense {
            output.extend_from_slice(b"diff --cc ");
        } else {
            output.extend_from_slice(b"diff --combined ");
        }
        output.extend_from_slice(&quote_path(&path, false));
        output.push(b'\n');
        output.extend_from_slice(b"index ");
        output.extend_from_slice(old_oids.join(",").as_bytes());
        output.extend_from_slice(b"..");
        let result_oid = result_entry.map_or_else(
            || ObjectId::null(repo.hash).to_hex(),
            |entry| entry.oid.to_hex(),
        );
        output.extend_from_slice(&result_oid.as_bytes()[..oid_width]);
        output.push(b'\n');
        if options.combined_all_paths {
            for parent in &parents {
                output.extend_from_slice(b"--- ");
                output.extend_from_slice(&prefixed_path(
                    parent.map_or(&path, |entry| entry.path.as_slice()),
                    true,
                    options,
                ));
                output.push(b'\n');
            }
        } else {
            output.extend_from_slice(b"--- ");
            output.extend_from_slice(&prefixed_path(&path, true, options));
            output.push(b'\n');
        }
        output.extend_from_slice(b"+++ ");
        output.extend_from_slice(&prefixed_path(&path, false, options));
        output.push(b'\n');
        output.extend_from_slice(b"@@@");
        for lines in &old_lines {
            output.extend_from_slice(b" -");
            append_combined_range(&mut output, lines.len());
        }
        output.extend_from_slice(b" +");
        append_combined_range(&mut output, new_lines.len());
        output.extend_from_slice(b" @@@\n");
        for (slot, new_line) in new_lines.iter().enumerate() {
            let mut deleted = Vec::<(Vec<u8>, Vec<u8>)>::new();
            for (parent_index, (_, by_slot)) in alignments.iter().enumerate() {
                if let Some(lines) = by_slot.get(slot) {
                    for line in lines {
                        if let Some((_, markers)) = deleted.iter_mut().find(|(old, _)| old == line)
                        {
                            markers[parent_index] = b'-';
                        } else {
                            let mut markers = vec![b' '; parents.len()];
                            markers[parent_index] = b'-';
                            deleted.push((line.clone(), markers));
                        }
                    }
                }
            }
            for (line, markers) in deleted {
                output.extend_from_slice(&markers);
                output.extend_from_slice(&line);
                output.push(b'\n');
            }
            let mut markers = Vec::with_capacity(parents.len());
            for alignment in &alignments {
                markers.push(if alignment.0[slot].is_some() {
                    b' '
                } else {
                    b'+'
                });
            }
            output.extend_from_slice(&markers);
            output.extend_from_slice(new_line);
            output.push(b'\n');
        }
        let slot = new_lines.len();
        for (parent_index, (_, by_slot)) in alignments.iter().enumerate() {
            if let Some(lines) = by_slot.get(slot) {
                for line in lines {
                    let mut markers = vec![b' '; parents.len()];
                    markers[parent_index] = b'-';
                    output.extend_from_slice(&markers);
                    output.extend_from_slice(line);
                    output.push(b'\n');
                }
            }
        }
    }
    if options.patch && color_enabled(options, Some(repo)) {
        output = colorize_diff(output, options, Some(repo))?;
    }
    Ok(output)
}

fn split_diff_lines(data: &[u8]) -> Vec<Vec<u8>> {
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

fn align_lines(old: &[Vec<u8>], new: &[Vec<u8>]) -> (Vec<Option<usize>>, Vec<Vec<Vec<u8>>>) {
    let cols = new.len() + 1;
    let mut lcs = vec![0usize; (old.len() + 1) * cols];
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            lcs[i * cols + j] = if old[i] == new[j] {
                lcs[(i + 1) * cols + j + 1] + 1
            } else {
                lcs[(i + 1) * cols + j].max(lcs[i * cols + j + 1])
            };
        }
    }
    let mut mapping = vec![None; new.len()];
    let mut deleted = vec![Vec::new(); new.len() + 1];
    let (mut i, mut j) = (0, 0);
    while i < old.len() || j < new.len() {
        if i < old.len() && j < new.len() && old[i] == new[j] {
            mapping[j] = Some(i);
            i += 1;
            j += 1;
        } else if i < old.len()
            && (j == new.len() || lcs[(i + 1) * cols + j] >= lcs[i * cols + j + 1])
        {
            deleted[j].push(old[i].clone());
            i += 1;
        } else {
            j += 1;
        }
    }
    (mapping, deleted)
}

fn append_combined_range(output: &mut Vec<u8>, count: usize) {
    if count == 0 {
        output.extend_from_slice(b"0,0");
    } else {
        output.extend_from_slice(format!("1,{count}").as_bytes());
    }
}

/// Render one commit's tree diff, shared with `log` and `show`.
pub fn render_commit_diff(
    repo: &Repository,
    commit: &Commit,
    options: &RenderOptions,
    paths: &[Vec<u8>],
) -> Result<Vec<u8>> {
    render_commit_diff_parent(repo, commit, options, paths, 0)
}

pub fn render_commit_diff_parent(
    repo: &Repository,
    commit: &Commit,
    options: &RenderOptions,
    paths: &[Vec<u8>],
    parent_index: usize,
) -> Result<Vec<u8>> {
    let mut options = options.clone();
    apply_diff_config(repo, &mut options)?;
    if commit.parents.is_empty()
        && options.root_from_config
        && ori_core::config::Config::read_all(Some(repo))?
            .value("log.showroot")
            .is_some_and(|value| !ori_core::config::is_true(value))
    {
        return Ok(Vec::new());
    }
    if options.combined
        && options.format == Format::Patch
        && commit.parents.len() > 1
        && parent_index == 0
    {
        let mut output = render_combined_commit_diff(repo, commit, &options, paths)?;
        if let Some(prefix) = &options.line_prefix {
            output = prefix_lines(&output, prefix);
        }
        return Ok(output);
    }
    let after = tree_diff::tree_snapshot(repo, &commit.tree.to_hex())?;
    let before = if let Some(parent) = commit.parents.get(parent_index) {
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
    if let Some(relative) = &options.relative {
        let base = relative
            .as_ref()
            .map_or_else(|| repo_prefix(repo).0, Clone::clone);
        relativize_changes(&mut changes, &base);
    }
    if options.rename_threshold.is_some() {
        tree_diff::detect_renames(
            &mut changes,
            options.rename_threshold.unwrap_or(50),
            false,
            false,
            0,
        );
    }
    order_changes(&mut changes, options.order_file.as_deref())?;
    rotate_changes(
        &mut changes,
        options.rotate_to.as_deref(),
        options.skip_to.as_deref(),
    )?;
    changes = filter_changes(changes, options.diff_filter.as_deref());
    let output = render_changes(repo, &changes, &options)?;
    Ok(if let Some(prefix) = &options.line_prefix {
        prefix_lines(&output, prefix)
    } else {
        output
    })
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
        "indent-heuristic",
        "no-indent-heuristic",
        "patience",
        "histogram",
        "word-diff",
        "word-diff-regex",
        "color-words",
        "color",
        "no-color",
        "color-moved",
        "color-moved-ws",
        "combined",
        "cc",
        "combined-all-paths",
        "function-context",
        "ext-diff",
        "no-ext-diff",
        "textconv",
        "no-textconv",
        "relative",
        "line-prefix",
        "rotate-to",
        "skip-to",
        "order-file",
        "stat-width",
        "stat-name-width",
        "stat-count",
        "stat-graph-width",
        "dirstat",
        "output",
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
    if (selected.options.is_empty()
        || selected
            .options
            .iter()
            .all(|option| matches!(option.name.as_str(), "color" | "no-color")))
        && (!show || parsed.is_set("quiet"))
    {
        return Ok(None);
    }
    let root = parsed.is_set("root");
    let parsed = parse(selected, Format::Patch)?;
    let mut options = parsed.render;
    if !options.explicit_format && options.patch {
        options.format = Format::Patch;
    }
    options.root_from_config = !root;
    Ok(Some(options))
}
