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
pub(super) enum Detection {
    #[default]
    Off,
    Renames,
    Copies,
}

#[derive(Default)]
pub(super) struct Options {
    pub names: Names,
    pub patch: bool,
    pub stat: bool,
    pub numstat: bool,
    pub shortstat: bool,
    pub z: bool,
    pub exit: bool,
    pub quiet: bool,
    pub recursive: bool,
    pub root: bool,
    pub no_id: bool,
    pub cached: bool,
    pub reverse: bool,
    pub abbrev: Option<usize>,
    pub full_index: bool,
    pub detection: Detection,
    pub threshold: u16,
    pub limit: usize,
    pub unified: Unified<'static>,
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
        self.stat || self.numstat || self.shortstat
    }
    pub(super) fn bodies(&self) -> bool {
        self.patch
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
        let porcelain = command == Command::Diff;
        let config = &ctx.repo.config;
        let mut options = Self {
            recursive: command != Command::Tree,
            limit: usize::try_from(config.integer("diff.renamelimit", 1000)?)
                .map_err(|_| Error::invalid("rename limit"))?,
            ..Default::default()
        };
        if porcelain {
            options.detection = if config.get("diff.renames") == Some(b"copies") {
                Detection::Copies
            } else if config.boolean("diff.renames", true)? {
                Detection::Renames
            } else {
                Detection::Off
            };
            options.unified.context =
                usize::try_from(config.integer("diff.context", 3)?).map_err(|_| Error::invalid("diff context"))?;
        }
        let mut revs = Vec::new();
        let mut iter = args.iter();
        while let Some(arg) = iter.next() {
            let arg = arg.as_bytes();
            match arg {
                b"--" => break,
                b"--raw" => options.names = Names::Raw,
                b"--name-only" => options.names = Names::Only,
                b"--name-status" => options.names = Names::Status,
                b"--stat" => options.stat = true,
                b"--numstat" => options.numstat = true,
                b"--shortstat" => options.shortstat = true,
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
                b"--no-indent-heuristic" => options.unified.diff.indent_heuristic = false,
                b"--minimal" => options.unified.diff.minimal = true,
                b"--no-color" | b"--color=never" | b"--no-ext-diff" => {}
                [b'-', b'U', n @ ..] => {
                    options.patch = true;
                    options.unified.context = number(if n.is_empty() {
                        iter.next().ok_or_else(|| Error::invalid("missing context"))?.as_bytes()
                    } else {
                        n
                    })?;
                }
                _ if arg.starts_with(b"--") => {
                    let mut pair = arg.splitn(2, |&b| b == b'=');
                    let key = pair.next().unwrap_or_default();
                    let value = pair.next().ok_or_else(|| Error::unsupported("diff option"))?;
                    match key {
                        b"--abbrev" => options.abbrev = Some(number(value)?.max(4)),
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
                _ => revs.push(arg),
            }
        }
        if options.names == Names::None && !options.patch && !options.summary() {
            if porcelain {
                options.patch = true;
            } else {
                options.names = Names::Raw;
            }
        }
        options.recursive |= options.patch || options.summary();
        if matches!(options.names, Names::Only | Names::Status) && (options.patch || options.summary()) {
            return Err(Error::invalid("incompatible diff output options"));
        }
        let paths = Pathspec::parse(&ctx.repo.layout.prefix, iter.as_slice())?;
        if paths.needs_attributes() {
            return Err(Error::unsupported("diff attribute pathspec"));
        }
        Ok((options, revs, paths))
    }
}
