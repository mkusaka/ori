use super::Command;
use crate::{Context, revision::number};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use fori_diff::text::{Unified, Whitespace, rename::MAX_SCORE};
use fori_history::Overrides;
use fori_repo::Pathspec;
use std::{borrow::Cow, ffi::OsString, os::unix::ffi::OsStrExt};

pub(super) fn ends_options(arg: &OsString) -> bool {
    matches!(arg.as_bytes(), b"--" | b"--end-of-options")
}

// Bind values before looking for no-index paths or --output. A prefix or search
// string that looks like another option must never redirect the command.
pub(crate) fn arguments(args: &[OsString], mut no_index: bool) -> Result<Cow<'_, [OsString]>> {
    let mut joined: Option<Vec<OsString>> = None;
    let mut iter = args.iter().enumerate();
    while let Some((i, arg)) = iter.next() {
        let key = arg.as_bytes();
        if ends_options(arg) {
            if let Some(mut out) = joined {
                out.extend_from_slice(&args[i..]);
                return Ok(Cow::Owned(out));
            }
            break;
        }
        no_index |= key == b"--no-index";
        match key {
            b"--inter-hunk-context"
            | b"--diff-algorithm"
            | b"--diff-filter"
            | b"--anchored"
            | b"--stat-width"
            | b"--stat-count"
            | b"--stat-name-width"
            | b"--stat-graph-width"
            | b"--line-prefix"
            | b"--src-prefix"
            | b"--dst-prefix"
            | b"--find-object"
            | b"--rotate-to"
            | b"--skip-to"
            | b"--word-diff-regex"
            | b"--ignore-matching-lines"
            | b"--ws-error-highlight"
            | b"--output-indicator-new"
            | b"--output-indicator-old"
            | b"--output-indicator-context"
            | b"--output"
            | b"--max-depth"
            | b"-S"
            | b"-G"
            | b"-O"
            | b"-I"
            | b"-l" => {
                let Some((_, value)) = iter.next().filter(|(_, value)| *value != "--" || no_index) else {
                    let kind = if key.starts_with(b"--") { "option" } else { "switch" };
                    let name = String::from_utf8_lossy(key);
                    return Err(Error::invalid(format!("{kind} `{}' requires a value", name.trim_start_matches('-'))));
                };
                let out = joined.get_or_insert_with(|| args[..i].to_vec());
                let mut flag = arg.clone();
                if key.starts_with(b"--") {
                    flag.push("=");
                } else if value.is_empty() {
                    out.push(flag);
                    out.push(value.clone());
                    continue;
                }
                flag.push(value);
                out.push(flag);
            }
            _ => {
                if let Some(out) = &mut joined {
                    out.push(arg.clone())
                }
            }
        }
    }
    Ok(joined.map_or(Cow::Borrowed(args), Cow::Owned))
}

fn late_option(arg: &[u8]) -> Error {
    Error::invalid(format!("option '{}' must come before non-option arguments", String::from_utf8_lossy(arg)))
}

fn check_dashed_revision(ctx: &Context<'_>, arg: &[u8], explicit: bool) -> Result<()> {
    use crate::revision::{is_missing, resolve};
    let result = match ctx.repo.layout.format {
        Format::Sha1 => resolve::<Sha1>(ctx, arg).map(drop),
        Format::Sha256 => resolve::<Sha256>(ctx, arg).map(drop),
    };
    result.map_err(|error| {
        if !is_missing(&error) {
            error
        } else if explicit {
            Error::invalid(format!("bad revision '{}'", String::from_utf8_lossy(arg)))
        } else {
            late_option(arg)
        }
    })
}

pub(super) fn binary_level(config: &fori_repo::Config) -> Result<i32> {
    let level = config.integer("core.compression", 1)?;
    if !(-1..=9).contains(&level) {
        return Err(Error::invalid("invalid core.compression"));
    }
    Ok(if level < 0 { 6 } else { level as i32 })
}

#[derive(Default, Clone, Copy, PartialEq)]
pub(super) enum Names {
    #[default]
    None,
    Only,
    Status,
    Raw,
}
#[derive(Default, Clone, Copy, PartialEq)]
pub(crate) enum Detection {
    #[default]
    Off,
    Renames,
    Copies,
}

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) enum Submodule {
    #[default]
    Short,
    Log,
    Diff,
}

#[derive(Default, Clone, Copy)]
pub(super) struct StatusFilter {
    include: u16,
    exclude: u16,
}

impl StatusFilter {
    fn bit(status: u8) -> u16 {
        b"ACDMRTUXB*".iter().position(|&s| s == status).map_or(0, |n| 1 << n)
    }

    fn add(&mut self, letters: &[u8]) -> Result<()> {
        for &letter in letters {
            let mask = Self::bit(letter.to_ascii_uppercase());
            if mask == 0 {
                return Err(Error::invalid(format!(
                    "unknown change class '{}' in --diff-filter={}",
                    char::from(letter),
                    letters.escape_ascii()
                )));
            }
            if letter.is_ascii_lowercase() {
                self.exclude |= mask;
            } else {
                self.include |= mask;
            }
        }
        Ok(())
    }

    pub(super) fn all_or_none(&self) -> bool {
        self.include & Self::bit(b'*') != 0
    }

    pub(super) fn active(&self) -> bool {
        self.include == 0 && self.exclude != 0 || self.include & !self.exclude != 0
    }

    pub(super) fn matches(&self, status: u8) -> bool {
        let included = if self.include == 0 { u16::MAX } else { self.include };
        included & !self.exclude & Self::bit(status) != 0
    }
}

#[derive(Default)]
pub(super) struct Options {
    pub statuses: StatusFilter,
    pub merge_base: bool,
    pub direct_revisions: bool,
    pub rotate: Option<(Vec<u8>, bool, bool)>,
    pub irreversible: bool,
    pub anchors: Vec<Vec<u8>>,
    pub colour: crate::colour::Palette,
    pub names: Names,
    pub filesystem: bool,
    pub filesystem_renames: bool,
    pub patch: bool,
    pub check: bool,
    pub functions: bool,
    pub indicators: Option<[u8; 3]>,
    pub ignored: Vec<regex::bytes::Regex>,
    pub highlight: u8,
    pub moved: super::colour::moved::Settings,
    pub non_dense: bool,
    pub combined_tree: bool,
    pub combined_paths: bool,
    pub show_trees: bool,
    pub content_exit: bool,
    pub(super) replacements: Option<std::sync::Arc<dyn std::any::Any + Send + Sync>>,
    pub worktree_stage: Option<u8>,
    pub remerge: bool,
    pub line_prefix: Vec<u8>,
    /// Apply the prefix while rendering records, not at the output destination.
    pub record_prefix: bool,
    pub separate: bool,
    pub stream: bool,
    pub stat: bool,
    pub compact_summary: bool,
    pub stat_width: usize,
    pub explicit_width: bool,
    pub stat_count: Option<usize>,
    pub stat_indent: usize,
    pub stat_name: usize,
    pub stat_graph: usize,
    pub merge_summary: Option<bool>,
    pub numstat: bool,
    pub shortstat: bool,
    pub dirstat: Option<super::dirstat::Settings>,
    pub pickaxe: Option<super::pickaxe::Search>,
    pub pickaxe_all: bool,
    pub find_objects: std::collections::HashSet<Vec<u8>>,
    pub words: Option<Box<super::words::Words>>,
    pub drivers: Option<Box<super::drivers::Drivers>>,
    pub whitespace: Option<Box<super::colour::Rules>>,
    pub z: bool,
    pub exit: bool,
    pub quiet: bool,
    pub quick: bool,
    pub textconv: bool,
    pub recursive: bool,
    pub max_depth: usize,
    pub big_file_threshold: usize,
    /// --max-depth controls output. core.maxTreeDepth is a separate safety limit.
    pub tree_levels: Option<usize>,
    pub root: bool,
    pub no_id: bool,
    pub cached: bool,
    pub hide_intent: bool,
    pub match_missing: bool,
    pub ignore_submodules: Option<crate::status::submodules::Ignore>,
    pub submodule: Submodule,
    pub submodule_prefix: Vec<u8>,
    pub refresh_children: bool,
    pub verify_worktree: bool,
    pub tool_raw: bool,
    pub reverse: bool,
    pub abbrev: Option<usize>,
    pub full_raw: bool,
    pub default_abbrev: usize,
    pub full_index: bool,
    pub prefixes: Option<(&'static [u8], &'static [u8])>,
    pub mnemonic: bool,
    pub source: Option<Vec<u8>>,
    pub destination: Option<Vec<u8>>,
    pub ellipsis: bool,
    pub detection: Detection,
    pub harder: bool,
    pub no_rename_empty: bool,
    pub break_rewrites: bool,
    pub break_scores: (u16, u16),
    pub binary_level: Option<i32>,
    pub threshold: u16,
    pub limit: usize,
    pub quiet_rename_limit: bool,
    pub walk_limit: Option<std::rc::Rc<std::cell::Cell<super::queue::Limit>>>,
    pub unified: Unified<'static>,
    pub explicit_algorithm: bool,
    pub order: Option<std::sync::Arc<[fori_repo::Pattern]>>,
    pub relative: Vec<u8>,
}

pub(crate) fn configured_patch(config: &fori_repo::Config) -> Result<Unified<'static>> {
    let mut options = Options::default();
    if let Some(algorithm) = config.get("diff.algorithm") {
        set_algorithm(&mut options, algorithm)?;
    }
    let context = config.integer("diff.context", 3).map_err(|_| {
        let raw = config.get("diff.context").unwrap_or_default();
        Error::invalid(format!(
            "bad numeric config value '{}' for 'diff.context': invalid unit",
            String::from_utf8_lossy(raw)
        ))
    })?;
    options.unified.context = usize::try_from(context).map_err(|_| {
        if let Some(line) = config.line(b"diff.context") {
            Error::invalid(format!("bad config variable 'diff.context' at line {line}"))
        } else {
            Error::invalid("unable to parse 'diff.context' from command-line config")
        }
    })?;
    options.unified.suppress_blank_empty = config.boolean("diff.suppressblankempty", false)?;
    options.unified.inter_hunk = usize::try_from(config.integer("diff.interhunkcontext", 0)?)
        .map_err(|_| Error::invalid("diff.interHunkContext cannot be negative"))?;
    Ok(options.unified)
}

fn unified_lines(value: &[u8]) -> Result<usize> {
    let n = decimal(value).ok_or_else(|| Error::invalid("--unified expects a numerical value"))?;
    usize::try_from(n).map_err(|_| Error::invalid("--unified expects a non-negative integer"))
}

fn decimal(value: &[u8]) -> Option<i32> {
    if value.is_empty() {
        return Some(0);
    }
    std::str::from_utf8(value).ok()?.trim_ascii_start().parse().ok()
}

// Zero means unlimited; a negative count hides every row but not the totals.
fn row_limit(n: i32) -> Option<usize> {
    (n != 0).then_some(n.max(0) as usize)
}

fn inter_hunk(value: &[u8]) -> Result<usize> {
    if value.is_empty() {
        return Err(Error::invalid("option `inter-hunk-context' expects a numerical value"));
    }
    let n = fori_repo::config_integer(value)
        .ok()
        .filter(|&n| n >= 0 && !value.trim_ascii_start().starts_with(b"-"))
        .ok_or_else(|| {
            Error::invalid(
                "option `inter-hunk-context' expects a non-negative integer value with an optional k/m/g suffix",
            )
        })?;
    u32::try_from(n)
        .map(|n| n as usize)
        .map_err(|_| Error::invalid(format!("value {n} for option `inter-hunk-context' not in range [0,4294967295]")))
}

pub(super) fn algorithm(name: &[u8]) -> Result<(fori_diff::text::Algorithm<'static>, bool)> {
    use fori_diff::text::Algorithm;
    match name.to_ascii_lowercase().as_slice() {
        b"patience" => Ok((Algorithm::Patience(&[]), false)),
        b"histogram" => Ok((Algorithm::Histogram, false)),
        b"minimal" => Ok((Algorithm::Myers, true)),
        b"default" | b"myers" => Ok((Algorithm::Myers, false)),
        _ => Err(Error::invalid("unknown diff algorithm")),
    }
}

fn set_algorithm(options: &mut Options, name: &[u8]) -> Result<()> {
    (options.unified.diff.algorithm, options.unified.diff.minimal) = algorithm(name)?;
    options.explicit_algorithm = true;
    Ok(())
}

fn ignore(pattern: &[u8]) -> Result<regex::bytes::Regex> {
    let text = std::str::from_utf8(pattern).map_err(|_| Error::unsupported("non-UTF8 ignore regex"))?;
    let invalid = || Error::invalid(format!("invalid regex given to -I: '{text}'"));
    let expression = crate::grep::pattern::translate(
        text,
        crate::grep::pattern::Settings { syntax: crate::grep::pattern::Syntax::Extended, ..Default::default() },
    )
    .map_err(|error| match error.reason() {
        fori_core::Reason::Invalid(_) => invalid(),
        _ => error,
    })?;
    regex::bytes::RegexBuilder::new(&expression).unicode(false).build().map_err(|_| invalid())
}

pub(crate) fn score(bytes: &[u8], error: &'static str) -> Result<u16> {
    let mut numerator = 0u64;
    let mut scale = 1u64;
    let mut dot = false;
    let percent = bytes.ends_with(b"%");
    // Git keeps five digits on each side of the point but validates the entire operand.
    for &c in bytes.strip_suffix(b"%").unwrap_or(bytes) {
        match c {
            b'.' if !dot => {
                dot = true;
                scale = 1;
            }
            b'0'..=b'9' => {
                if scale < 100_000 {
                    numerator = numerator * 10 + u64::from(c - b'0');
                    scale *= 10;
                }
            }
            _ => return Err(Error::invalid(error)),
        }
    }
    if percent {
        scale = if dot { scale * 100 } else { 100 };
    }
    Ok((numerator.min(scale) * u64::from(MAX_SCORE) / scale) as u16)
}

pub(crate) fn rename_limit(value: &[u8], default: usize) -> Result<usize> {
    if value.is_empty() {
        return Err(Error::invalid("switch `l' expects a numerical value"));
    }
    let n = fori_repo::config_integer(value)
        .map_err(|_| Error::invalid("switch `l' expects an integer value with an optional k/m/g suffix"))?;
    let limit = i32::try_from(n)
        .map_err(|_| Error::invalid(format!("value {n} for switch `l' not in range [{},{}]", i32::MIN, i32::MAX)))?;
    Ok(usize::try_from(limit).unwrap_or(default))
}

// History must validate these even when the walk won't render a diff.
pub(crate) enum Similarity {
    Rename(u16),
    Copy(u16),
    Break(u16, u16),
}

pub(crate) fn similarity(arg: &[u8], rewrites: bool) -> Option<Result<Similarity>> {
    let (name, value) = match arg {
        [b'-', key @ (b'M' | b'C' | b'B'), value @ ..] => (*key, value),
        _ => {
            let mut parts = arg.splitn(2, |&b| b == b'=');
            let key = match parts.next()? {
                b"--find-renames" => b'M',
                b"--find-copies" => b'C',
                b"--break-rewrites" if rewrites => b'B',
                _ => return None,
            };
            (key, parts.next().unwrap_or_default())
        }
    };
    match name {
        b'M' => Some(score(value, "invalid argument to find-renames").map(Similarity::Rename)),
        b'C' => Some(score(value, "invalid argument to find-copies").map(Similarity::Copy)),
        _ if rewrites => {
            let mut fields = value.splitn(2, |&b| b == b'/');
            let mut threshold = |default| {
                score(fields.next().unwrap_or_default(), "break-rewrites expects <n>/<m> form")
                    .map(|n| if n == 0 { default } else { n })
            };
            Some(threshold(MAX_SCORE / 2).and_then(|n| threshold(MAX_SCORE / 5 * 3).map(|m| Similarity::Break(n, m))))
        }
        _ => None,
    }
}

#[test]
fn object_mode_is_a_requirement_not_a_filename() -> Result<()> {
    let mode = |arg: &str| fori_repo::Pathspec::parse(b"", &[arg.into()]).map(|p| p.has_object_mode());
    assert!(mode(r":(exclude,attr:tag=a\,b builtin_objectmode=100644)dir")?);
    assert!(mode(":(attr:!builtin_objectmode)")?);
    assert!(!mode(":(attr:tag=builtin_objectmode)builtin_objectmode")?);
    Ok(())
}

#[test]
fn log_raw_width_is_independent_of_the_commit_heading() -> Result<()> {
    let mut config = fori_repo::Config::default();
    config.parse(fori_repo::Source { scope: fori_repo::Scope::Local, file: None }, b"[core]\nabbrev=11\n")?;
    for (flag, full, width) in [("--no-abbrev", true, 11), ("--abbrev=5", false, 5), ("--abbrev", false, 11)] {
        let args = ["--raw".into(), "-p".into(), flag.into()];
        let (opts, _, paths) = Options::configured(None, &config, std::path::Path::new("."), &args, Command::Log)?;
        let diff = super::LogDiff { opts, paths, high: true, status: Default::default() };
        assert_eq!((diff.opts.full_raw, diff.minimum(40)), (full, width));
        assert!(!diff.opts.full_index);
    }
    Ok(())
}

#[test]
fn plumbing_indent_override() -> Result<()> {
    let mut config = fori_repo::Config::default();
    config
        .parse(fori_repo::Source { scope: fori_repo::Scope::Local, file: None }, b"[diff]\nindentHeuristic=false\n")?;
    for (args, expected) in [(vec![], false), (vec![OsString::from("--indent-heuristic")], true)] {
        let (opts, _, _) = Options::configured(None, &config, std::path::Path::new("."), &args, Command::Tree)?;
        assert_eq!(opts.unified.diff.indent_heuristic, expected);
    }
    Ok(())
}

pub(crate) fn write_prefixed(out: &mut dyn std::io::Write, bytes: &[u8], prefix: &[u8]) -> Result<()> {
    if prefix.is_empty() {
        return out.write_all(bytes).map_err(crate::output_error);
    }
    for line in bytes.split_inclusive(|&b| b == b'\n') {
        out.write_all(prefix).and_then(|()| out.write_all(line)).map_err(crate::output_error)?;
    }
    Ok(())
}

#[test]
fn metadata_summary_does_not_need_blob_bodies() {
    let mut opts = Options { merge_summary: Some(true), ..Options::default() };
    assert!(opts.summary() && !opts.bodies());
    opts.stat = true;
    assert!(opts.bodies());
}

impl Options {
    pub(super) fn replace_blobs(&mut self, ctx: &Context<'_>) -> Result<()> {
        match ctx.repo.layout.format {
            Format::Sha1 => self.set_blob_replacements(crate::ranges::display_overrides::<Sha1>(ctx)?),
            Format::Sha256 => self.set_blob_replacements(crate::ranges::display_overrides::<Sha256>(ctx)?),
        }
        Ok(())
    }

    pub(super) fn set_blob_replacements<H: HashKind>(&mut self, map: Overrides<H>) {
        self.replacements = map.has_replacements().then(|| std::sync::Arc::new(map) as _);
    }

    pub(super) fn blob_id<H: HashKind>(&self, id: Id<H>) -> Result<Id<H>> {
        let Some(map) = self.replacements.as_deref() else { return Ok(id) };
        map.downcast_ref::<Overrides<H>>()
            .ok_or_else(|| Error::corrupt("replacement hash format mismatch"))?
            .resolve(id)
    }

    // Keep logical IDs in the queue and format records; only body lookups use replacements.
    pub(super) fn blob_ids<H: HashKind>(&self, ids: &mut [Id<H>]) -> Result<()> {
        if self.replacements.is_some() {
            for id in ids {
                *id = self.blob_id(*id)?;
            }
        }
        Ok(())
    }

    pub(super) fn blob_inputs<'a, H: HashKind>(&self, ids: &'a [Id<H>]) -> Result<Cow<'a, [Id<H>]>> {
        if self.replacements.is_none() {
            return Ok(Cow::Borrowed(ids));
        }
        let mut mapped = ids.to_vec();
        self.blob_ids(&mut mapped)?;
        Ok(Cow::Owned(mapped))
    }

    pub(super) fn write_output(&self, out: &mut dyn std::io::Write, bytes: &[u8]) -> Result<()> {
        write_prefixed(out, bytes, &self.line_prefix)
    }
    pub(super) fn prepare_quick(&mut self) {
        // Quick comparisons disable rename detection; -s only suppresses output.
        if self.quick {
            self.detection = Detection::Off;
            self.harder = false;
        }
    }
    pub(super) fn queue_rewrites(&self) -> bool {
        self.break_rewrites
            && (self.detection != Detection::Off || self.statuses.active() || self.merge_summary.is_some())
    }
    pub(super) fn summary(&self) -> bool {
        self.stats() || self.merge_summary.is_some()
    }
    pub(super) fn stats(&self) -> bool {
        self.stat || self.numstat || self.shortstat || self.dirstat.is_some()
    }
    pub(super) fn line_stats(&self) -> bool {
        self.stat || self.numstat || self.shortstat || self.dirstat.is_some_and(super::dirstat::Settings::by_line)
    }
    pub(super) fn content_filter(&self) -> bool {
        self.content_exit || !self.ignored.is_empty() || self.unified.diff.whitespace != Whitespace::Exact
    }
    // Record selection can require a patch comparison without emitting a patch.
    pub(super) fn content_probe(&self) -> bool {
        self.content_filter() && if self.quiet { self.exit } else { self.check || self.names != Names::None }
    }
    pub(super) fn driver_probe(&self) -> bool {
        self.content_probe() && self.drivers.as_ref().is_some_and(|d| d.has_program())
    }
    pub(super) fn bodies(&self) -> bool {
        self.patch
            || self.driver_probe()
            || self.check
            || self.break_rewrites
            || !self.ignored.is_empty()
            || self.pickaxe.is_some()
            || self.stats()
            || self.unified.diff.whitespace != Whitespace::Exact
            || self.unified.diff.ignore_blank_lines
    }
    pub(super) fn patch_prefixes(&self) -> (&[u8], &[u8]) {
        let (a, b) = self.prefixes.unwrap_or((b"a/", b"b/"));
        (self.source.as_deref().unwrap_or(a), self.destination.as_deref().unwrap_or(b))
    }
    pub(super) fn width(&self) -> usize {
        self.abbrev.filter(|&n| n != 0).unwrap_or(self.default_abbrev)
    }
    pub(super) fn term(&self) -> u8 {
        if self.z { 0 } else { b'\n' }
    }

    pub(super) fn display_path<'a>(&self, path: &'a [u8]) -> &'a [u8] {
        if self.relative.is_empty() {
            return path;
        }
        let tail = path.strip_prefix(self.relative.as_slice()).unwrap_or(path);
        tail.strip_prefix(b"/").unwrap_or(tail)
    }

    pub(super) fn rank(&self, path: &[u8]) -> usize {
        let Some(order) = &self.order else { return 0 };
        order
            .iter()
            .position(|pattern| {
                let mut prefix = path;
                loop {
                    if pattern.matches(prefix) {
                        return true;
                    }
                    let Some(at) = prefix.iter().rposition(|&b| b == b'/') else { return false };
                    prefix = prefix.split_at(at).0;
                }
            })
            .unwrap_or(order.len())
    }

    pub(super) fn parse<'a>(
        ctx: &Context<'_>,
        args: &'a [OsString],
        command: Command,
    ) -> Result<(Self, Vec<&'a [u8]>, Pathspec)> {
        let parsed = Self::configured(Some(ctx), &ctx.repo.config, &ctx.cwd, args, command)?;
        if parsed.0.tree_levels.is_some() {
            return Err(Error::refused("--max-depth outside a tree comparison"));
        }
        Ok(parsed)
    }
    pub(super) fn configured<'a>(
        ctx: Option<&Context<'_>>,
        config: &fori_repo::Config,
        cwd: &std::path::Path,
        args: &'a [OsString],
        command: Command,
    ) -> Result<(Self, Vec<&'a [u8]>, Pathspec)> {
        Self::configured_from(ctx, config, cwd, args, command, None)
    }
    pub(super) fn configured_from<'a>(
        ctx: Option<&Context<'_>>,
        config: &fori_repo::Config,
        cwd: &std::path::Path,
        args: &'a [OsString],
        command: Command,
        attributes: Option<fori_repo::Attributes>,
    ) -> Result<(Self, Vec<&'a [u8]>, Pathspec)> {
        let mut suppressed = false;
        let mut external = command == Command::Diff;
        let porcelain = matches!(command, Command::Diff | Command::Log);
        let palette = if let Some(ctx) = ctx {
            ctx.colour("diff")?
        } else {
            crate::colour::Palette::configured(config, "diff", false)?
        };
        let mut options = Self {
            moved: super::colour::moved::Settings::configured(config)?,
            highlight: super::colour::highlight(config.get("diff.wserrorhighlight").unwrap_or(b"default"))?,
            colour: if porcelain { palette } else { palette.force(false) },
            recursive: command != Command::Tree,
            full_raw: !porcelain,
            textconv: porcelain,
            hide_intent: matches!(command, Command::Diff | Command::Files),
            // Zero defers automatic sizing until an ID is actually displayed.
            default_abbrev: match config.raw("core.abbrev") {
                None => 0,
                Some(Some(v)) if v.eq_ignore_ascii_case(b"auto") => 0,
                Some(Some(v))
                    if [b"".as_slice(), b"no", b"false", b"off"].iter().any(|s| v.eq_ignore_ascii_case(s)) =>
                {
                    usize::MAX
                }
                _ => match config.integer("core.abbrev", 0)? {
                    n @ 4..=2_147_483_647 => n as usize,
                    _ => return Err(Error::invalid("invalid core.abbrev")),
                },
            },
            big_file_threshold: usize::try_from(config.integer("core.bigfilethreshold", 512 << 20)?)
                .map_err(|_| Error::invalid("invalid core.bigFileThreshold"))?,
            max_depth: usize::try_from(config.integer("core.maxtreedepth", 2048)?)
                .map_err(|_| Error::invalid("exceeded maximum allowed tree depth"))?,
            ellipsis: std::env::var_os("GIT_PRINT_SHA1_ELLIPSIS")
                .map(|v| fori_repo::config_boolean(Some(v.as_bytes())))
                .transpose()?
                .unwrap_or(false),
            limit: usize::try_from(config.integer("diff.renamelimit", 1000)?)
                .map_err(|_| Error::invalid("rename limit"))?,
            ..Default::default()
        };
        if porcelain {
            options.submodule = match config.get("diff.submodule") {
                Some(b"log") => Submodule::Log,
                Some(b"diff") => Submodule::Diff,
                _ => Submodule::Short,
            };
            options.detection = if config.get("diff.renames") == Some(b"copies") {
                Detection::Copies
            } else if config.boolean("diff.renames", true)? {
                Detection::Renames
            } else {
                Detection::Off
            };
            options.unified = configured_patch(config)?;
            options.stat_name = usize::try_from(config.integer("diff.statnamewidth", 0)?).unwrap_or(0);
            options.stat_graph = usize::try_from(config.integer("diff.statgraphwidth", 0)?).unwrap_or(0);
        }
        options.unified.diff.indent_heuristic = config.boolean("diff.indentheuristic", true)?;
        let mut no_prefix = porcelain && config.boolean("diff.noprefix", false)?;
        let mut mnemonic = command == Command::Diff && config.boolean("diff.mnemonicprefix", false)?;
        if porcelain && !no_prefix && !mnemonic {
            options.source = config.get("diff.srcprefix").map(<[u8]>::to_vec);
            options.destination = config.get("diff.dstprefix").map(<[u8]>::to_vec);
        }
        let mut revs = Vec::new();
        let explicit = args.iter().any(|a| a == "--");
        let mut directories = super::dirstat::Settings::default();
        let default_limit = options.limit;
        let mut search = super::pickaxe::Request::default();
        let mut words = super::words::Request::default();
        let warning = config.get("diff.dirstat").filter(|_| porcelain).and_then(|value| directories.parse(value));
        let cwd_prefix = ctx.map_or(&[][..], |ctx| ctx.repo.layout.prefix.as_slice());
        let mut relative = if porcelain && config.boolean("diff.relative", false)? { cwd_prefix } else { &[] };
        let mut order_file = None;
        let mut implicit = None;
        let mut name_only = false;
        let mut name_status = false;
        let mut operands_only = false;
        let mut iter = args.iter();
        while let Some(arg) = iter.next() {
            let arg = arg.as_bytes();
            match arg {
                b"--" => break,
                b"--end-of-options" if !operands_only => operands_only = true,
                _ if operands_only || !arg.starts_with(b"-") => {
                    if operands_only
                        && arg.starts_with(b"-")
                        && arg != b"-"
                        && let Some(ctx) = ctx
                    {
                        check_dashed_revision(ctx, arg, explicit)?;
                    }
                    let file = !explicit
                        && !arg.starts_with(b":")
                        && ctx.is_some_and(|ctx| {
                            ctx.repo.layout.worktree.is_some()
                                && crate::rev_parse::is_filename(ctx, arg, false).unwrap_or(false)
                        });
                    if file
                        && command == Command::Diff
                        && let Some(ctx) = ctx
                        && crate::rev_list::resolves(ctx, arg)?
                    {
                        return Err(crate::revision::ambiguous_argument(arg, "both revision and filename"));
                    }
                    let magic = !explicit
                        && arg.starts_with(b":")
                        && match ctx {
                            Some(ctx) => {
                                let path = crate::rev_parse::is_path(ctx, arg, false);
                                let found = path && crate::rev_list::resolves(ctx, arg)?;
                                if found && crate::rev_parse::is_filename(ctx, arg, false)? {
                                    return Err(crate::revision::ambiguous_argument(arg, "both revision and filename"));
                                }
                                path && !found
                            }
                            None => false,
                        };
                    if !explicit
                        && (command != Command::Log
                            && !arg.contains(&b':')
                            && crate::rev_parse::looks_like_pathspec(arg)
                            || magic
                            || file)
                    {
                        if let Some(ctx) = ctx {
                            crate::rev_parse::verify_paths(ctx, iter.clone().map(|a| a.as_bytes()))?;
                        }
                        let start = args.len().saturating_sub(iter.len()).saturating_sub(1);
                        implicit = args.get(start..);
                        break;
                    }
                    revs.push(arg);
                }
                b"--relative" => relative = cwd_prefix,
                b"--no-relative" => relative = &[],
                _ if arg.starts_with(b"--relative=") => relative = arg.strip_prefix(b"--relative=").unwrap_or_default(),
                [b'-', b'O', path @ ..] => {
                    let path = if path.is_empty() {
                        iter.next().ok_or_else(|| Error::invalid("missing orderfile"))?.as_bytes()
                    } else {
                        path
                    };
                    order_file = Some(cwd.join(std::ffi::OsStr::from_bytes(path)));
                }
                [b'-', flag @ (b'S' | b'G'), pattern @ ..] => {
                    let value = if pattern.is_empty() {
                        iter.next().ok_or_else(|| Error::invalid("missing pickaxe value"))?.as_bytes()
                    } else {
                        pattern
                    };
                    search.set(*flag, value)?;
                }
                b"--no-rename" => return Err(Error::invalid("invalid option: --no-rename")),
                b"--pickaxe-regex" => search.regex = true,
                b"--pickaxe-all" => options.pickaxe_all = true,
                b"--regexp-ignore-case" | b"-i" if command == Command::Log => search.fold = true,
                b"--no-pickaxe-regex" if command != Command::Diff => {
                    return Err(Error::invalid("unrecognized argument: --no-pickaxe-regex"));
                }
                b"--no-prefix" | b"--default-prefix" => {
                    no_prefix = arg == b"--no-prefix";
                    mnemonic = false;
                    options.source = None;
                    options.destination = None;
                }
                _ if let Some(value) = arg.strip_prefix(b"--line-prefix=")
                    && command != Command::Log =>
                {
                    options.line_prefix = value.to_vec()
                }
                _ if let Some(value) = arg.strip_prefix(b"--src-prefix=") => options.source = Some(value.to_vec()),
                _ if let Some(value) = arg.strip_prefix(b"--dst-prefix=") => options.destination = Some(value.to_vec()),
                // A single raw tree comparison has no history lanes to draw.
                b"--graph" | b"--no-graph" if command == Command::Tree => (),
                // Plumbing diffs accept revision display encoding, but never print commit messages.
                b"--encoding" if matches!(command, Command::Index | Command::Files) => {
                    iter.next().ok_or_else(|| Error::invalid("Option '--encoding' requires a value"))?;
                }
                _ if matches!(command, Command::Index | Command::Files) && arg.starts_with(b"--encoding=") => (),
                b"-m" if command == Command::Index => options.match_missing = true,
                b"-m" if command == Command::Tree => {
                    options.separate = true;
                    options.combined_tree = false;
                    options.combined_paths = false;
                }
                b"-m" | b"--dd" | b"--no-diff-merges" if command == Command::Diff => (),
                b"--remerge-diff" if matches!(command, Command::Tree | Command::Diff) => {
                    options.remerge = true;
                    options.combined_paths = false;
                }
                b"-t" if matches!(command, Command::Tree | Command::Log) => {
                    options.show_trees = true;
                    options.recursive = true;
                }
                _ if let Some(value) = arg.strip_prefix(b"--find-object=") => {
                    let ctx = ctx.ok_or_else(|| Error::unsupported("object search without repository"))?;
                    options.recursive = true;
                    let id =
                        match ctx.repo.layout.format {
                            fori_core::Format::Sha1 => crate::revision::resolve::<fori_core::Sha1>(ctx, value)
                                .map(|r| r.id.as_bytes().to_vec()),
                            fori_core::Format::Sha256 => crate::revision::resolve::<fori_core::Sha256>(ctx, value)
                                .map(|r| r.id.as_bytes().to_vec()),
                        }
                        .map_err(|err| match err.reason() {
                            fori_core::Reason::Invalid(_) => {
                                Error::invalid(format!("unable to resolve '{}'", String::from_utf8_lossy(value)))
                            }
                            _ => err,
                        })?;
                    options.find_objects.insert(id);
                }
                b"--combined-all-paths" if matches!(command, Command::Tree | Command::Diff) => {
                    options.combined_paths = true
                }
                b"-c" | b"--cc" if matches!(command, Command::Tree | Command::Diff | Command::Files) => {
                    options.separate = false;
                    options.combined_tree = true;
                    options.combined_paths = false;
                    options.non_dense = arg == b"-c";
                }
                b"--check" => options.check = true,
                _ if let Some(tail) = arg.strip_prefix(b"--output-indicator-") => {
                    let mut parts = tail.splitn(2, |&c| c == b'=');
                    let index = match parts.next() {
                        Some(b"new") => 0,
                        Some(b"old") => 1,
                        Some(b"context") => 2,
                        _ => return Err(Error::unsupported("diff indicator")),
                    };
                    let value = parts
                        .next()
                        .or_else(|| iter.next().map(|v| v.as_bytes()))
                        .ok_or_else(|| Error::invalid("missing output indicator"))?;
                    let byte = match value {
                        [] => 0,
                        [byte] => *byte,
                        _ => {
                            let key = arg.split(|&b| b == b'=').next().unwrap_or_default();
                            return Err(Error::invalid(format!(
                                "{} expects a character, got '{}'",
                                key[2..].escape_ascii(),
                                value.escape_ascii()
                            )));
                        }
                    };
                    options.indicators.get_or_insert(*b"+- ")[index] = byte;
                }
                b"-W" | b"--function-context" => options.functions = true,
                b"--no-function-context" => options.functions = false,
                b"-I" | b"--ignore-matching-lines" => {
                    let expr = iter.next().ok_or_else(|| Error::invalid("missing regex for -I"))?;
                    options.ignored.push(ignore(expr.as_bytes())?);
                }
                _ if let Some(expr) =
                    arg.strip_prefix(b"-I").or_else(|| arg.strip_prefix(b"--ignore-matching-lines=")) =>
                {
                    options.ignored.push(ignore(expr)?)
                }
                _ if let Some(value) = arg.strip_prefix(b"--ws-error-highlight=") => {
                    options.highlight = super::colour::highlight(value)?
                }
                b"-s" | b"--no-patch" => {
                    // Git replaces the whole output mask here. Subsequent
                    // formats can re-enable output without enabling --exit-code.
                    suppressed = true;
                    name_only = false;
                    name_status = false;
                    options.names = Names::None;
                    options.patch = false;
                    options.check = false;
                    options.stat = false;
                    options.shortstat = false;
                    options.numstat = false;
                    options.dirstat = None;
                    options.merge_summary = None;
                    options.binary_level = None;
                }
                b"--raw" => options.names = Names::Raw,
                b"--name-only" => name_only = true,
                b"--name-status" => name_status = true,
                b"--stat" => options.stat = true,
                b"--compact-summary" => {
                    options.stat = true;
                    options.compact_summary = true;
                }
                b"--no-compact-summary" => options.compact_summary = false,
                b"--summary" => options.merge_summary = Some(config.boolean("core.quotepath", true)?),
                b"--numstat" => options.numstat = true,
                b"--shortstat" => options.shortstat = true,
                _ if directories.option(arg)? => options.dirstat = Some(directories),
                b"--patch" | b"-p" | b"-u" => options.patch = true,
                b"--patch-with-stat" => {
                    options.patch = true;
                    options.stat = true;
                }
                b"--patch-with-raw" => {
                    options.patch = true;
                    options.names = Names::Raw;
                }
                b"--quiet" | b"--no-quiet" => options.quick = arg == b"--quiet",
                b"--exit-code" | b"--no-exit-code" => options.exit = arg == b"--exit-code",
                b"-z" => options.z = true,
                b"-r" if command != Command::Pairs => options.recursive = true,
                _ if arg == b"--max-depth" || arg.starts_with(b"--max-depth=") => {
                    let raw = arg
                        .strip_prefix(b"--max-depth=")
                        .or_else(|| iter.next().map(|value| value.as_bytes()))
                        .ok_or_else(|| Error::invalid("--max-depth requires a value"))?;
                    let depth = fori_repo::config_integer(raw)
                        .ok()
                        .and_then(|n| i32::try_from(n).ok())
                        .ok_or_else(|| Error::invalid("invalid value for --max-depth"))?;
                    options.recursive = true;
                    options.tree_levels = usize::try_from(depth).ok();
                }
                b"-R" => options.reverse = true,
                b"--merge-base" if matches!(command, Command::Diff | Command::Tree | Command::Index) => {
                    options.merge_base = true
                }
                b"-D" | b"--irreversible-delete" => options.irreversible = true,
                b"--ita-invisible-in-index" => options.hide_intent = true,
                b"--ita-visible-in-index" => options.hide_intent = false,
                [b'-', b'l', n @ ..] => {
                    let n = if n.is_empty() {
                        iter.next().ok_or_else(|| Error::invalid("missing rename limit"))?.as_bytes()
                    } else {
                        n
                    };
                    options.limit = rename_limit(n, default_limit)?;
                }
                _ if arg.starts_with(b"--anchored=") => {
                    // Combined rows inherit patience, not the ordinary patch's anchor list.
                    set_algorithm(&mut options, b"patience")?;
                    options.anchors.push(arg.strip_prefix(b"--anchored=").unwrap_or_default().to_vec());
                }
                _ if arg.starts_with(b"--rotate-to=") || arg.starts_with(b"--skip-to=") => {
                    let path = arg.splitn(2, |&b| b == b'=').nth(1).unwrap_or_default();
                    let strict = !matches!(command, Command::Log | Command::Pairs);
                    options.rotate = Some((path.to_vec(), arg.starts_with(b"--skip-to="), strict));
                }
                b"--root" if command != Command::Pairs => options.root = true,
                b"--no-commit-id" if command != Command::Pairs => options.no_id = true,
                b"--cached" if command == Command::Index => options.cached = true,
                b"--cached" | b"--staged" if command == Command::Diff => options.cached = true,
                _ if arg.starts_with(b"--diff-filter=") => {
                    options.statuses.add(arg.strip_prefix(b"--diff-filter=").unwrap_or_default())?;
                }
                b"--no-textconv" => options.textconv = false,
                b"--textconv" => options.textconv = true,
                _ if let Some(similarity) = similarity(arg, ctx.is_some()) => match similarity? {
                    Similarity::Rename(score) => {
                        options.detection = Detection::Renames;
                        options.threshold = score;
                    }
                    Similarity::Copy(score) => {
                        options.harder |= options.detection == Detection::Copies;
                        options.detection = Detection::Copies;
                        options.threshold = score;
                    }
                    Similarity::Break(n, m) => {
                        options.break_scores = (n, m);
                        options.break_rewrites = true;
                    }
                },
                b"--no-renames" => options.detection = Detection::Off,
                b"--no-rename-empty" => options.no_rename_empty = true,
                b"--rename-empty" => options.no_rename_empty = false,
                b"--find-copies-harder" => options.harder = true,
                b"--no-find-copies-harder" => options.harder = false,
                b"--abbrev" | b"--no-abbrev" => {
                    options.full_raw = arg == b"--no-abbrev";
                    options.abbrev = Some(0);
                }
                b"--full-index" | b"--no-full-index" => options.full_index = arg == b"--full-index",
                b"--binary" => options.binary_level = Some(binary_level(config)?),
                b"--no-binary" if command == Command::Log => options.binary_level = None,
                b"-a" | b"--text" | b"--no-text" => options.unified.force_text = arg != b"--no-text",
                b"-w" | b"--ignore-all-space" => options.unified.diff.whitespace = Whitespace::IgnoreAll,
                b"-b" | b"--ignore-space-change" => {
                    if options.unified.diff.whitespace != Whitespace::IgnoreAll {
                        options.unified.diff.whitespace = Whitespace::IgnoreChange;
                    }
                }
                b"--ignore-space-at-eol" => {
                    if !matches!(options.unified.diff.whitespace, Whitespace::IgnoreAll | Whitespace::IgnoreChange) {
                        options.unified.diff.whitespace = Whitespace::IgnoreSpaceAtEol;
                    }
                }
                b"--ignore-cr-at-eol" => {
                    if options.unified.diff.whitespace == Whitespace::Exact {
                        options.unified.diff.whitespace = Whitespace::IgnoreCrAtEol;
                    }
                }
                b"--ignore-blank-lines" => options.unified.diff.ignore_blank_lines = true,
                b"--ignore-submodules" => options.ignore_submodules = Some(crate::status::submodules::Ignore::All),
                _ if let Some(value) = arg.strip_prefix(b"--ignore-submodules=") => {
                    options.ignore_submodules =
                        Some(crate::status::submodules::Ignore::parse(value).map_err(|_| {
                            Error::invalid(format!("bad --ignore-submodules argument: {}", value.escape_ascii()))
                        })?);
                }
                b"--submodule" | b"--submodule=log" => options.submodule = Submodule::Log,
                b"--submodule=short" => options.submodule = Submodule::Short,
                b"--submodule=diff" => options.submodule = Submodule::Diff,
                b"--indent-heuristic" => options.unified.diff.indent_heuristic = true,
                b"--no-indent-heuristic" => options.unified.diff.indent_heuristic = false,
                b"--minimal" => set_algorithm(&mut options, b"minimal")?,
                b"--patience" => {
                    // Unlike --diff-algorithm=patience this explicitly forgets previous anchors.
                    options.anchors.clear();
                    set_algorithm(&mut options, b"patience")?;
                }
                b"--histogram" => set_algorithm(&mut options, b"histogram")?,
                _ if options.moved.option(arg)? => (),
                _ if words.option(arg)? => (),
                b"--no-color" | b"--color=never" => options.colour = options.colour.force(false),
                b"--color" | b"--color=always" => options.colour = options.colour.force(true),
                b"--color=auto" => options.colour = options.colour.auto(),
                b"--no-ext-diff" => external = false,
                b"--ext-diff" => external = true,
                b"--unified" => options.patch = true,
                [b'-', b'U', n @ ..] => {
                    options.patch = true;
                    if !n.is_empty() {
                        options.unified.context = unified_lines(n)?;
                    }
                }
                _ if arg.starts_with(b"--") => {
                    let mut pair = arg.splitn(2, |&b| b == b'=');
                    let key = pair.next().unwrap_or_default();
                    let unknown = || {
                        if !porcelain && !matches!(key, b"--output" | b"--find-object" | b"--skip-to" | b"--rotate-to")
                        {
                            Error::invalid(format!("invalid option: {}", arg.escape_ascii()))
                        } else if command != Command::Diff
                            || matches!(
                                key,
                                b"--no-follow"
                                    | b"--no-compact-summary"
                                    | b"--no-exit-code"
                                    | b"--no-quiet"
                                    | b"--no-text"
                                    | b"--no-ignore-matching-lines"
                                    | b"--no-index"
                            )
                            || matches!(
                                key,
                                b"--follow"
                                    | b"--find-object"
                                    | b"--combined-all-paths"
                                    | b"--remerge-diff"
                                    | b"--diff-merges"
                                    | b"--output"
                                    | b"--skip-to"
                                    | b"--rotate-to"
                                    | b"--anchored"
                                    | b"--break-rewrites"
                                    | b"--diff-filter"
                                    | b"--line-prefix"
                                    | b"--src-prefix"
                                    | b"--dst-prefix"
                                    | b"--diff-algorithm"
                                    | b"--inter-hunk-context"
                            )
                        {
                            Error::refused_option("diff", arg)
                        } else {
                            Error::invalid(format!("invalid option: {}", arg.escape_ascii()))
                        }
                    };
                    let value = pair.next().ok_or_else(unknown)?;
                    match key {
                        b"--abbrev" => {
                            options.full_raw = false;
                            options.abbrev = Some(if matches!(command, Command::Diff | Command::Log) {
                                crate::revision::abbreviation_value(value).max(4) as usize
                            } else {
                                number(value)?.max(4)
                            });
                        }
                        b"--diff-algorithm" => set_algorithm(&mut options, value).map_err(|_| {
                            Error::invalid(
                                "option diff-algorithm accepts \"myers\", \"minimal\", \"patience\" and \"histogram\"",
                            )
                        })?,
                        b"--inter-hunk-context" => options.unified.inter_hunk = inter_hunk(value)?,
                        b"--color" => {
                            return Err(Error::invalid("option `color' expects \"always\", \"auto\", or \"never\""));
                        }
                        b"--submodule" => {
                            return Err(Error::invalid(format!(
                                "failed to parse --submodule option parameter: '{}'",
                                value.escape_ascii()
                            )));
                        }
                        b"--stat" => {
                            options.stat = true;
                            let mut fields = value.split(|&b| b == b',');
                            let invalid = || Error::invalid(format!("invalid --stat value: {}", value.escape_ascii()));
                            let field = |n: &[u8]| decimal(n).ok_or_else(invalid);
                            if let Some(n) = fields.next() {
                                // Keep zero distinct: mail substitutes its own default only for zero.
                                options.stat_width = usize::try_from(field(n)?).unwrap_or(80);
                                options.explicit_width = true;
                            }
                            if let Some(n) = fields.next() {
                                options.stat_name = field(n)?.max(0) as usize;
                            }
                            if let Some(n) = fields.next() {
                                options.stat_count = row_limit(field(n)?);
                            }
                            if fields.next().is_some() {
                                return Err(invalid());
                            }
                        }
                        b"--stat-count" | b"--stat-width" | b"--stat-name-width" | b"--stat-graph-width" => {
                            options.stat = true;
                            let parsed = decimal(value).ok_or_else(|| {
                                Error::invalid(format!("{} expects a numerical value", key[2..].escape_ascii()))
                            })?;
                            let n = parsed.max(0) as usize;
                            match key {
                                b"--stat-count" => options.stat_count = row_limit(parsed),
                                b"--stat-width" => {
                                    options.explicit_width = true;
                                    options.stat_width = usize::try_from(parsed).unwrap_or(80);
                                }
                                b"--stat-name-width" => options.stat_name = n,
                                _ => options.stat_graph = n,
                            }
                        }
                        b"--unified" => {
                            options.patch = true;
                            options.unified.context = unified_lines(value)?;
                        }
                        _ => return Err(unknown()),
                    }
                }
                [b'-', b'B' | b'X' | b'h', ..] => return Err(Error::refused_option("diff", arg)),
                [b'-', _, ..] if command != Command::Log => {
                    return Err(Error::invalid(format!("invalid option: {}", arg.escape_ascii())));
                }
                _ => return Err(Error::refused_option("diff", arg)),
            }
        }
        words.compile(ctx, config, &mut options)?;
        options.pickaxe = search.compile(!options.find_objects.is_empty(), options.pickaxe_all)?;
        options.pickaxe_all &= options.pickaxe.is_some();
        options.recursive |= options.pickaxe.is_some();
        options.quiet |= options.quick;
        options.exit |= options.quick;
        options.content_exit = external && options.exit;
        let no_output = suppressed
            && !options.patch
            && !options.summary()
            && options.binary_level.is_none()
            && options.names != Names::Raw;
        // A latched harder search forces copy detection after all switches have been parsed.
        if options.harder {
            options.detection = Detection::Copies;
        }
        if [name_only, name_status, options.check, no_output].into_iter().filter(|&flag| flag).count() > 1 {
            return Err(Error::invalid(
                "options '--name-only', '--name-status', '--check', and '-s' cannot be used together",
            ));
        }
        if name_only {
            options.names = Names::Only;
        } else if name_status {
            options.names = Names::Status;
        }
        if no_output {
            options.quiet = true;
        } else if options.check {
            options.patch = false;
            options.names = Names::None;
            options.stat = false;
            options.numstat = false;
            options.shortstat = false;
            options.dirstat = None;
            options.merge_summary = None;
            options.recursive = true;
            options.whitespace = Some(Box::new(super::colour::Rules::configured(ctx, config)?));
        } else if options.binary_level.is_some() && !matches!(options.names, Names::Only | Names::Status) {
            options.patch = true;
        } else if options.names == Names::None && !options.patch && !options.summary() {
            if porcelain
                || command == Command::Pairs
                || (options.combined_tree && (command == Command::Files || !options.non_dense))
            {
                options.patch = true;
            } else {
                options.names = Names::Raw;
            }
        }
        if !matches!(options.unified.diff.algorithm, fori_diff::text::Algorithm::Patience(_)) {
            options.anchors.clear();
        }
        let probe = options.content_probe();
        if options.bodies()
            || probe
                && (options.textconv && super::drivers::Drivers::configured_textconv(config)
                    || external && super::drivers::Drivers::configured_external(config))
        {
            options.drivers = super::drivers::Drivers::build_with_attributes(
                ctx,
                config,
                ctx.and_then(|ctx| ctx.repo.layout.worktree.as_deref()).unwrap_or(cwd),
                external && (options.patch || probe),
                options.textconv && (options.patch || options.pickaxe.is_some() || probe),
                (
                    porcelain,
                    command == Command::Diff
                        && (revs.len() >= 2 || revs.iter().any(|rev| rev.windows(2).any(|w| w == b".."))),
                ),
                attributes,
            )?;
            if options.patch && options.pickaxe.is_some() && options.drivers.as_ref().is_some_and(|d| d.has_external())
            {
                return Err(Error::unsupported("external diff with pickaxe"));
            }
        }
        if order_file.is_none()
            && porcelain
            && let Some(path) = config.get("diff.orderfile")
        {
            let root = ctx.and_then(|ctx| ctx.repo.layout.worktree.as_deref()).unwrap_or(cwd);
            order_file = Some(root.join(std::ffi::OsStr::from_bytes(path)));
        }
        if let Some(path) = order_file {
            let bytes = std::fs::read(&path).map_err(|e| Error::io("read orderfile", &path, e))?;
            let order: std::sync::Arc<[_]> = bytes
                .split(|&b| b == b'\n')
                .filter(|line| !line.is_empty() && !line.starts_with(b"#"))
                .map(|line| fori_repo::Pattern::new(line, false, false))
                .collect();
            options.order = (!order.is_empty()).then_some(order);
        }
        if options.show_trees && options.tree_levels.is_some() {
            return Err(Error::unsupported("recursive tree entries with depth options"));
        }
        if options.combined_paths {
            if !options.combined_tree {
                return Err(Error::invalid("--combined-all-paths makes no sense without -c or --cc"));
            }
            if command == Command::Tree && revs.len() != 1 || command == Command::Diff && revs.is_empty() {
                return Err(Error::unsupported("combined paths require a merge comparison"));
            }
        }
        if options.remerge && (options.separate || options.combined_tree) {
            return Err(Error::invalid("incompatible diff options"));
        }
        if matches!(options.names, Names::Only | Names::Status) {
            options.patch = false;
            options.stat = false;
            options.numstat = false;
            options.shortstat = false;
            options.merge_summary = None;
            options.dirstat = None;
        }
        // Only what is still printed after names took over needs the files.
        options.recursive |= options.patch || options.summary();
        // diff-tree uses a fixed 80-column default; only terminal widths
        // reserve space for the output prefix.
        options.explicit_width |= matches!(command, Command::Tree | Command::Pairs);
        if porcelain && options.stat && !options.explicit_width {
            options.stat_width = std::env::var("COLUMNS")
                .ok()
                .and_then(|s| s.parse().ok())
                .filter(|&n| n > 0)
                .or_else(|| rustix::termios::tcgetwinsize(std::io::stdout()).ok().map(|size| usize::from(size.ws_col)))
                .unwrap_or(0);
        }
        options.relative.extend_from_slice(relative);
        let paths = config.pathspec(cwd_prefix, implicit.unwrap_or(iter.as_slice()))?;
        if options.tree_levels.is_some() {
            paths.check_depth()?;
            if ctx.is_none()
                || !matches!(command, Command::Diff | Command::Tree)
                || options.cached
                || options.separate
                || options.combined_tree
                || options.bodies()
                || options.harder
                || revs.is_empty()
                || revs.len() > 2
                || (command == Command::Diff
                    && revs.len() == 1
                    && !revs.iter().any(|v| {
                        v.ends_with(b"^!") || v.ends_with(b"^@") || v.windows(2).any(|p| matches!(p, b".." | b"^-"))
                    }))
            {
                return Err(Error::refused("--max-depth requires a tree comparison with raw or name output"));
            }
        }
        if paths.needs_attributes()
            && (command == Command::Log
                || options.show_trees
                || options.separate
                || ctx.is_none_or(|ctx| ctx.repo.layout.worktree.is_none()))
        {
            return Err(Error::unsupported(
                "diff attribute pathspec requires a non-combined comparison with a worktree",
            ));
        }
        if options.patch
            && let Some(value) = std::env::var_os("GIT_DIFF_OPTS")
        {
            let raw = value.as_bytes();
            if let Some(n) = raw.strip_prefix(b"-U").or_else(|| raw.strip_prefix(b"--unified="))
                && let Ok(n) = number(n)
            {
                options.unified.context = n;
            }
        }
        options.mnemonic = mnemonic;
        options.prefixes = if no_prefix {
            Some((b"", b""))
        } else if !mnemonic {
            None
        } else if options.cached {
            Some((b"c/", b"i/"))
        } else if revs.is_empty() {
            Some((b"i/", b"w/"))
        } else if revs.len() == 1 && !revs.iter().any(|v| v.windows(2).any(|p| p == b"..")) {
            Some((b"c/", b"w/"))
        } else {
            None
        };
        if let Some(details) = warning {
            eprintln!("warning: Found errors in 'diff.dirstat' config variable: {details}");
        }
        if options.patch && options.colour.enabled() && options.words.is_none() {
            options.whitespace = Some(Box::new(super::colour::Rules::configured(ctx, config)?));
        }
        Ok((options, revs, paths))
    }
}
