//! Classify arguments once unless detached options require rebinding.
//! Dispatch and diagnostics stay in run:
//! for example, a reflog request takes precedence over disk format errors.
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct Preflight<'a> {
    pub end: usize,
    pub bind: bool,
    bad_number: bool,
    pub reflog: bool,
    pub graph: bool,
    pub no_walk: bool,
    pub oneline: bool,
    pub bisect: bool,
    pub incremental: bool,
    pub full: bool,
    pub quiet: bool,
    pub connectivity: bool,
    pub objects: bool,
    pub edges: bool,
    pub exclude_promisor: bool,
    pub stdin: bool,
    pub ignore_missing: bool,
    pub bitmap: bool,
    pub test_bitmap: bool,
    pub disk_usage: bool,
    pub human: bool,
    pub bad_disk_format: Option<&'a [u8]>,
    pub boundary: bool,
    pub maximal: bool,
    pub filter: bool,
    pub filter_provided: bool,
    pub print_omitted: bool,
    pub missing_only: bool,
    pub count: bool,
    pub header: bool,
    pub parents: bool,
    pub timestamp: bool,
    pub children: bool,
    pub special: bool,
}

pub(super) fn detached(arg: &[u8]) -> bool {
    matches!(
        arg,
        b"--glob"
            | b"--grep"
            | b"--author"
            | b"--committer"
            | b"--filter"
            | b"--exclude-hidden"
            | b"--date"
            | b"--encoding"
    )
}

fn bad_number(arg: &[u8]) -> bool {
    matches!(arg, [b'-', b'-', b'0'..=b'9', ..])
}

impl<'a> Preflight<'a> {
    pub(super) fn scan(args: &'a [OsString]) -> Self {
        let mut flags = Self::default();
        for arg in args {
            let arg = arg.as_bytes();
            if arg == b"--" {
                break;
            }
            flags.end += 1;
            if !arg.starts_with(b"-") {
                continue;
            }
            match arg {
                b"-g" | b"--walk-reflogs" => flags.reflog = true,
                b"--graph" | b"--no-graph" => flags.graph = arg == b"--graph",
                b"--do-walk" | b"--no-walk" | b"--no-walk=sorted" | b"--no-walk=unsorted" => {
                    flags.no_walk = arg != b"--do-walk";
                }
                b"--bisect" | b"--bisect-all" | b"--bisect-vars" => flags.bisect = true,
                b"--objects" => flags.objects = true,
                b"--objects-edge" | b"--objects-edge-aggressive" => flags.edges = true,
                b"--maximal-only" => flags.maximal = true,
                b"--count" => flags.count = true,
                b"--ignore-missing" => flags.ignore_missing = true,
                value if value.starts_with(b"--connectivity-check=") => {
                    flags.connectivity = true;
                    flags.incremental |= value == b"--connectivity-check=incremental";
                    flags.full |= value == b"--connectivity-check=full";
                    flags.special |= flags.incremental || flags.full;
                }
                _ => {
                    if !flags.bind {
                        flags.bind = detached(arg)
                            || arg == b"--end-of-options"
                            || crate::log::rename_option(arg, || None).is_some();
                    }
                    flags.bad_number |= bad_number(arg);
                    flags.expansion(arg);
                }
            }
        }
        flags.connectivity &= flags.objects && flags.quiet;
        flags
    }

    // None requests usage. Expansion may remove an operand such as
    // `--default --1` or introduce a path separator from stdin.
    pub(super) fn explicit_paths(&self, args: &[OsString]) -> Option<bool> {
        if !self.special {
            return (!self.bad_number).then_some(self.end < args.len());
        }
        for arg in args {
            if arg == "--" {
                return Some(true);
            }
            if bad_number(arg.as_bytes()) {
                return None;
            }
        }
        Some(false)
    }

    // Only these options require the expansion pass before Listing::parse_args.
    fn expansion(&mut self, arg: &'a [u8]) {
        match arg {
            b"--oneline" => self.oneline = true,
            b"--quiet" | b"--no-quiet" => self.quiet = arg == b"--quiet",
            b"--stdin" => self.stdin = true,
            b"--exclude-promisor-objects" => self.exclude_promisor = true,
            b"--use-bitmap-index" => self.bitmap = true,
            b"--test-bitmap" => self.test_bitmap = true,
            b"--disk-usage" => self.disk_usage = true,
            b"--disk-usage=human" => {
                self.disk_usage = true;
                self.human = true;
            }
            value if let Some(format) = value.strip_prefix(b"--disk-usage=") => {
                self.bad_disk_format.get_or_insert(format);
            }
            b"--boundary" => self.boundary = true,
            b"--filter-provided-objects" => self.filter_provided = true,
            b"--filter-print-omitted" => self.print_omitted = true,
            b"--missing-only" => self.missing_only = true,
            b"--header" => self.header = true,
            b"--parents" => self.parents = true,
            b"--timestamp" => self.timestamp = true,
            b"--children" => self.children = true,
            b"--no-filter" => self.filter = true,
            value if value.starts_with(b"--filter=") => self.filter = true,
            b"--default"
            | b"--show-signature"
            | b"--no-show-signature"
            | b"--no-notes"
            | b"--no-standard-notes"
            | b"--commit-header"
            | b"--no-commit-header"
            | b"-z"
            | b"--in-commit-order"
            | b"--verify-objects"
            | b"--unpacked"
            | b"--no-kept-objects"
            | b"--cherry"
            | b"--cherry-mark"
            | b"--cherry-pick"
            | b"--simplify-by-decoration"
            | b"--left-only"
            | b"--right-only" => (),
            _ => {
                let key = arg.split(|&b| b == b'=').next().unwrap_or_default();
                self.special |= !arg.contains(&b'=') && crate::log::MessageQuery::default().option(arg)
                    || arg.starts_with(b"--abbrev")
                    || arg.starts_with(b"--no-abbrev")
                    || arg.starts_with(b"--missing=")
                    || matches!(
                        key,
                        b"--oneline"
                            | b"--pretty"
                            | b"--format"
                            | b"--grep"
                            | b"--author"
                            | b"--committer"
                            | b"--progress"
                            | b"--encoding"
                    );
                return;
            }
        }
        self.special = true;
    }
}
