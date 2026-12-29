use super::Command;
use crate::{Context, revision::number};
use fori_core::{Error, Result};
use fori_diff::text::{Unified, Whitespace, rename::MAX_SCORE};
use fori_repo::Pathspec;
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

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

#[derive(Default)]
pub(super) struct Options {
    pub colour: crate::colour::Palette,
    pub names: Names,
    pub filesystem: bool,
    pub patch: bool,
    pub non_dense: bool,
    pub stat: bool,
    pub compact_summary: bool,
    pub stat_width: usize,
    pub stat_name: usize,
    pub stat_graph: usize,
    pub merge_summary: Option<bool>,
    pub numstat: bool,
    pub shortstat: bool,
    pub dirstat: Option<super::dirstat::Settings>,
    pub pickaxe: Option<super::pickaxe::Search>,
    pub words: Option<Box<super::words::Words>>,
    pub drivers: Option<Box<super::drivers::Drivers>>,
    pub whitespace: Option<Box<super::colour::Rules>>,
    pub z: bool,
    pub exit: bool,
    pub quiet: bool,
    pub recursive: bool,
    pub max_depth: usize,
    pub root: bool,
    pub no_id: bool,
    pub cached: bool,
    pub ignore_submodules: Option<crate::status::submodules::Ignore>,
    pub submodule: Submodule,
    pub submodule_prefix: Vec<u8>,
    pub reverse: bool,
    pub abbrev: Option<usize>,
    pub full_index: bool,
    pub prefixes: Option<(&'static [u8], &'static [u8])>,
    pub source: Option<Vec<u8>>,
    pub destination: Option<Vec<u8>>,
    pub ellipsis: bool,
    pub detection: Detection,
    pub threshold: u16,
    pub limit: usize,
    pub unified: Unified<'static>,
}

pub(crate) fn configured_patch(config: &fori_repo::Config) -> Result<Unified<'static>> {
    let mut options = Options::default();
    if let Some(algorithm) = config.get("diff.algorithm") {
        set_algorithm(&mut options, algorithm)?;
    }
    options.unified.context = usize::try_from(config.integer("diff.context", 3)?)
        .map_err(|_| Error::invalid("diff.context cannot be negative"))?;
    options.unified.inter_hunk = usize::try_from(config.integer("diff.interhunkcontext", 0)?)
        .map_err(|_| Error::invalid("diff.interHunkContext cannot be negative"))?;
    Ok(options.unified)
}

fn set_algorithm(options: &mut Options, name: &[u8]) -> Result<()> {
    use fori_diff::text::Algorithm;
    options.unified.diff.minimal = name.eq_ignore_ascii_case(b"minimal");
    options.unified.diff.algorithm = match name.to_ascii_lowercase().as_slice() {
        b"patience" => Algorithm::Patience(&[]),
        b"histogram" => Algorithm::Histogram,
        b"minimal" | b"default" | b"myers" => Algorithm::Myers,
        _ => return Err(Error::invalid("unknown diff algorithm")),
    };
    Ok(())
}

fn score(bytes: &[u8]) -> Result<u16> {
    if bytes.is_empty() {
        return Ok(MAX_SCORE / 2);
    }
    let digits = bytes.strip_suffix(b"%").unwrap_or(bytes);
    let scale = if bytes.ends_with(b"%") {
        100
    } else {
        10usize
            .checked_pow(u32::try_from(digits.len()).unwrap_or(u32::MAX))
            .ok_or_else(|| Error::invalid("invalid similarity"))?
    };
    let n = number(digits)?.min(scale);
    Ok(((n as u128 * u128::from(MAX_SCORE)) / (scale as u128)) as u16)
}

impl Options {
    pub(super) fn summary(&self) -> bool {
        self.stat || self.numstat || self.shortstat || self.dirstat.is_some() || self.merge_summary.is_some()
    }
    pub(super) fn bodies(&self) -> bool {
        self.patch
            || self.pickaxe.is_some()
            || self.summary()
            || self.unified.diff.whitespace != Whitespace::Exact
            || self.unified.diff.ignore_blank_lines
    }
    pub(super) fn term(&self) -> u8 {
        if self.z { 0 } else { b'\n' }
    }

    pub(super) fn parse<'a>(
        ctx: &Context<'_>,
        args: &'a [OsString],
        command: Command,
    ) -> Result<(Self, Vec<&'a [u8]>, Pathspec)> {
        let mut external = command == Command::Diff;
        let porcelain = matches!(command, Command::Diff | Command::Log);
        let mut textconv = porcelain;
        let config = &ctx.repo.config;
        let mut options = Self {
            colour: if porcelain { ctx.colour("diff")? } else { ctx.colour("diff")?.force(false) },
            recursive: command != Command::Tree,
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
            options.stat_width = std::env::var("COLUMNS").ok().and_then(|s| s.parse().ok()).unwrap_or(0);
            options.stat_name = usize::try_from(config.integer("diff.statnamewidth", 0)?).unwrap_or(0);
            options.stat_graph = usize::try_from(config.integer("diff.statgraphwidth", 0)?).unwrap_or(0);
        }
        let mut no_prefix = porcelain && config.boolean("diff.noprefix", false)?;
        let mut mnemonic = command == Command::Diff && config.boolean("diff.mnemonicprefix", false)?;
        if porcelain && !no_prefix && !mnemonic {
            options.source = config.get("diff.srcprefix").map(<[u8]>::to_vec);
            options.destination = config.get("diff.dstprefix").map(<[u8]>::to_vec);
        }
        let mut revs = Vec::new();
        let explicit = args.iter().any(|a| a == "--");
        let mut directories = super::dirstat::Settings::default();
        let mut copies = false;
        let mut search = super::pickaxe::Request::default();
        let mut words = super::words::Request::default();
        let warning = config.get("diff.dirstat").filter(|_| porcelain).and_then(|value| directories.parse(value));
        let mut implicit = None;
        let mut iter = args.iter();
        while let Some(arg) = iter.next() {
            let arg = arg.as_bytes();
            // Repeated -C includes unchanged sources, not just changed files.
            if arg.starts_with(b"-C") || arg == b"--find-copies" || arg.starts_with(b"--find-copies=") {
                if copies {
                    return Err(Error::unsupported("copy detection from unchanged sources"));
                }
                copies = true;
            }
            match arg {
                b"--" => break,
                [b'-', flag @ (b'S' | b'G'), pattern @ ..] => {
                    let value = if pattern.is_empty() {
                        iter.next().ok_or_else(|| Error::invalid("missing pickaxe value"))?.as_bytes()
                    } else {
                        pattern
                    };
                    search.set(*flag, value)?;
                }
                b"--pickaxe-regex" => search.regex = true,
                b"--regexp-ignore-case" | b"-i" if command == Command::Log => search.fold = true,
                b"--no-pickaxe-regex" => return Err(Error::invalid("unrecognized argument: --no-pickaxe-regex")),
                b"--no-prefix" | b"--default-prefix" => {
                    no_prefix = arg == b"--no-prefix";
                    mnemonic = false;
                    options.source = None;
                    options.destination = None;
                }
                _ if let Some(value) = arg.strip_prefix(b"--src-prefix=") => options.source = Some(value.to_vec()),
                _ if let Some(value) = arg.strip_prefix(b"--dst-prefix=") => options.destination = Some(value.to_vec()),
                // A single raw tree comparison has no history lanes to draw.
                b"--graph" | b"--no-graph" if command == Command::Tree => (),
                b"--raw" => options.names = Names::Raw,
                b"--name-only" => options.names = Names::Only,
                b"--name-status" => options.names = Names::Status,
                b"--stat" => options.stat = true,
                b"--compact-summary" => {
                    options.stat = true;
                    options.compact_summary = true;
                }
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
                b"--quiet" => {
                    options.quiet = true;
                    options.exit = true;
                }
                b"--exit-code" => options.exit = true,
                b"-z" => options.z = true,
                b"-r" => options.recursive = true,
                b"-R" => options.reverse = true,
                b"--root" => options.root = true,
                b"--no-commit-id" => options.no_id = true,
                b"--cached" | b"--staged" if matches!(command, Command::Diff | Command::Index) => options.cached = true,
                b"--no-textconv" => textconv = false,
                b"--textconv" => textconv = true,
                b"--no-renames" => options.detection = Detection::Off,
                b"--find-renames" => options.detection = Detection::Renames,
                b"--find-copies" => options.detection = Detection::Copies,
                [b'-', flag @ (b'M' | b'C'), rest @ ..] => {
                    options.detection = if *flag == b'M' { Detection::Renames } else { Detection::Copies };
                    options.threshold = score(rest)?;
                }
                b"--abbrev" => options.abbrev = Some(0),
                b"--no-abbrev" => options.abbrev = Some(usize::MAX),
                b"--full-index" => options.full_index = true,
                b"-a" | b"--text" => options.unified.force_text = true,
                b"-w" | b"--ignore-all-space" => options.unified.diff.whitespace = Whitespace::IgnoreAll,
                b"-b" | b"--ignore-space-change" => options.unified.diff.whitespace = Whitespace::IgnoreChange,
                b"--ignore-space-at-eol" => options.unified.diff.whitespace = Whitespace::IgnoreSpaceAtEol,
                b"--ignore-cr-at-eol" => options.unified.diff.whitespace = Whitespace::IgnoreCrAtEol,
                b"--ignore-blank-lines" => options.unified.diff.ignore_blank_lines = true,
                b"--ignore-submodules" => options.ignore_submodules = Some(crate::status::submodules::Ignore::All),
                _ if let Some(value) = arg.strip_prefix(b"--ignore-submodules=") => {
                    options.ignore_submodules = Some(crate::status::submodules::Ignore::parse(value)?);
                }
                b"--submodule" | b"--submodule=log" => options.submodule = Submodule::Log,
                b"--submodule=short" => options.submodule = Submodule::Short,
                b"--submodule=diff" => options.submodule = Submodule::Diff,
                b"--no-indent-heuristic" => options.unified.diff.indent_heuristic = false,
                b"--minimal" => options.unified.diff.minimal = true,
                b"--patience" => set_algorithm(&mut options, b"patience")?,
                b"--histogram" => set_algorithm(&mut options, b"histogram")?,
                _ if command == Command::Diff && words.option(arg)? => (),
                b"--no-color" | b"--color=never" => options.colour = options.colour.force(false),
                b"--color" | b"--color=always" => options.colour = options.colour.force(true),
                b"--color=auto" => options.colour = options.colour.auto(),
                b"--no-ext-diff" => external = false,
                b"--ext-diff" => external = true,
                [b'-', b'U', n @ ..] => {
                    options.patch = true;
                    if !n.is_empty() {
                        options.unified.context = number(n)?;
                    }
                }
                _ if arg.starts_with(b"--") => {
                    let mut pair = arg.splitn(2, |&b| b == b'=');
                    let key = pair.next().unwrap_or_default();
                    let value = pair.next().ok_or_else(|| Error::unsupported("diff option"))?;
                    match key {
                        b"--abbrev" => options.abbrev = Some(number(value)?.max(4)),
                        b"--diff-algorithm" => set_algorithm(&mut options, value)?,
                        b"--inter-hunk-context" => options.unified.inter_hunk = number(value)?,
                        b"--stat-width" => {
                            options.stat = true;
                            options.stat_width = number(value)?;
                        }
                        b"--stat-name-width" => {
                            options.stat = true;
                            options.stat_name = number(value)?;
                        }
                        b"--stat-graph-width" => {
                            options.stat = true;
                            options.stat_graph = number(value)?;
                        }
                        b"--unified" => {
                            options.patch = true;
                            options.unified.context = number(value)?;
                        }
                        b"--find-renames" | b"--find-copies" => {
                            options.detection =
                                if key == b"--find-renames" { Detection::Renames } else { Detection::Copies };
                            options.threshold = score(value)?;
                        }
                        _ => return Err(Error::unsupported("diff option")),
                    }
                }
                _ if arg.starts_with(b"-") => return Err(Error::unsupported("diff option")),
                _ if !explicit
                    && (command == Command::Files
                        || ctx.repo.layout.worktree.is_some()
                            && ctx.cwd.join(std::ffi::OsStr::from_bytes(arg)).symlink_metadata().is_ok()) =>
                {
                    let start = args.len().saturating_sub(iter.len()).saturating_sub(1);
                    implicit = args.get(start..);
                    break;
                }
                _ => revs.push(arg),
            }
        }
        words.compile(ctx, &mut options)?;
        options.pickaxe = search.compile()?;
        if options.pickaxe.is_some() && options.merge_summary.is_some() {
            return Err(Error::unsupported("pickaxe summary"));
        }
        if options.names == Names::None && !options.patch && !options.summary() {
            if porcelain {
                options.patch = true;
            } else {
                options.names = Names::Raw;
            }
        }
        if options.bodies() {
            options.drivers = super::drivers::Drivers::open(
                ctx,
                external && options.patch,
                textconv && (options.patch || options.pickaxe.is_some()),
            )?;
        }
        if options.bodies()
            && config.entries().any(|(_, key, _)| {
                key.strip_prefix(b"diff.").is_some_and(|tail| {
                    [b".algorithm".as_slice(), b".funcname", b".xfuncname"].iter().any(|suffix| tail.ends_with(suffix))
                })
            })
        {
            return Err(Error::unsupported("custom diff driver"));
        }
        options.recursive |= options.patch || options.summary();
        if matches!(options.names, Names::Only | Names::Status) && (options.patch || options.summary()) {
            return Err(Error::invalid("incompatible diff output options"));
        }
        let paths = Pathspec::parse(&ctx.repo.layout.prefix, implicit.unwrap_or(iter.as_slice()))?;
        if paths.needs_attributes() {
            return Err(Error::unsupported("diff attribute pathspec"));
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
        if options.submodule == Submodule::Diff && (options.source.is_some() || options.destination.is_some()) {
            return Err(Error::unsupported("custom prefixes with inline submodule diff"));
        }
        if options.patch && options.colour.enabled() && options.words.is_none() {
            options.whitespace = Some(Box::new(super::colour::Rules::new(ctx)?));
        }
        Ok((options, revs, paths))
    }
}
