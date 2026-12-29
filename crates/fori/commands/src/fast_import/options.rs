use super::input::{Input, decimal};
use crate::Context;
use fori_core::{Error, Result};
use fori_odb::{PackOptions, ReceiveOptions};
use std::ffi::{OsStr, OsString};
use std::io::BufRead;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum DateFormat {
    #[default]
    Raw,
    Permissive,
    Rfc2822,
    Now,
}

#[derive(Default)]
pub(super) enum CommitSignatures {
    #[default]
    Verbatim,
    WarnVerbatim,
    Strip,
    WarnStrip,
    Abort,
    StripInvalid,
    AbortInvalid,
    SignInvalid(Vec<u8>),
}

#[derive(Default)]
pub(super) struct Options {
    pub signatures: CommitSignatures,
    pub tag_signatures: CommitSignatures,
    pub submodules: std::collections::BTreeMap<Vec<u8>, [Option<PathBuf>; 2]>,
    allow_unsafe_features: bool,
    pub force: bool,
    pub done: bool,
    pub quiet: bool,
    pub stats: bool,
    pub date: DateFormat,
    pub no_active_branches: bool,
    pub import: Vec<(PathBuf, bool)>,
    pub export: Option<PathBuf>,
    pub edges: Option<PathBuf>,
    pub fd: i32,
    pub pack: PackOptions,
    pub threshold: u64,
    pub unpack_limit: u32,
    pub install: ReceiveOptions,
    relative: bool,
}

// Git parses these options in base zero, unlike decimal marks and data sizes.
// Only the big-file threshold also accepts config-style unit suffixes.
fn unsigned(value: &[u8], units: bool) -> Result<u64> {
    let bad = || Error::invalid("fast-import option requires a non-negative integer");
    if value.contains(&b'-') || (!units && matches!(value.last(), Some(b'k' | b'K' | b'm' | b'M' | b'g' | b'G'))) {
        return Err(bad());
    }
    if matches!(value.first(), Some(b'1'..=b'9')) && value.iter().all(u8::is_ascii_digit) {
        return decimal(value);
    }
    u64::try_from(fori_repo::config_integer(value).map_err(|_| bad())?).map_err(|_| bad())
}

impl Options {
    pub(super) fn parse(ctx: &Context<'_>, args: &[OsString], input: &mut Input<impl BufRead>) -> Result<Self> {
        let storage = ctx.storage()?;
        let config = &ctx.repo.config;
        let limit = config.integer("fastimport.unpacklimit", config.integer("transfer.unpacklimit", 100)?)?;
        let mut opts = Self {
            unpack_limit: u32::try_from(limit).map_err(|_| Error::invalid("invalid fast-import unpack limit"))?,
            fd: 1,
            stats: true,
            pack: PackOptions { compression: storage.pack_compression, depth: 50, window: 10, ..Default::default() },
            install: ReceiveOptions {
                keep: Some(b"fast-import".to_vec()),
                fsync_method: storage.fsync_method,
                fsync_pack: storage.fsync_pack,
                fsync_index: storage.fsync_pack_metadata,
                // fast-import writes its own index without a reverse sidecar.
                no_reverse_index: true,
                ..Default::default()
            },
            threshold: u64::try_from(ctx.repo.config.integer("core.bigfilethreshold", 512 << 20)?)
                .map_err(|_| Error::invalid("invalid big file threshold"))?,
            ..Default::default()
        };
        // Scan permissions before stream features, consuming option values even
        // when they look like switches. A positional argument ends the scan.
        let mut cli = Self::default();
        let mut argv = Vec::new();
        let mut args = args.iter();
        let mut invalid = None;
        while let Some(arg) = args.next() {
            let Some(raw) = arg.as_bytes().strip_prefix(b"--") else {
                invalid = Some(Error::unsupported("fast-import argument"));
                break;
            };
            let mut fields = raw.splitn(2, |&b| b == b'=');
            let key = fields.next().unwrap_or_default();
            let spelling = super::usage::spelling(key);
            let mut option = spelling.map_or(key, |s| s.trim_end_matches('=').as_bytes()).to_vec();
            if let Some(value) = fields
                .next()
                .or_else(|| if spelling?.ends_with('=') { args.next().map(|s| s.as_bytes()) } else { None })
            {
                option.push(b'=');
                option.extend_from_slice(value);
            }
            if let Err(err) = cli.option(ctx, &option, true) {
                invalid = Some(err);
                break;
            }
            argv.push(option);
        }
        opts.allow_unsafe_features = cli.allow_unsafe_features;
        while let Some(line) = input.next()? {
            if let Some(feature) = line.strip_prefix(b"feature ") {
                opts.stream(ctx, feature, true)?;
            } else if let Some(option) = line.strip_prefix(b"option git ") {
                opts.stream(ctx, option, false)?;
            } else if !line.starts_with(b"option ") {
                input.unread();
                break;
            }
        }
        if let Some(err) = invalid {
            return Err(err);
        }
        if !cli.import.is_empty() {
            opts.import.clear();
        }
        for arg in argv {
            opts.option(ctx, &arg, true)?;
        }
        Ok(opts)
    }
    // A feature and an `option git` command have disjoint namespaces. In
    // particular, an invalid `option git force` must never authorize a rewind.
    fn stream(&mut self, ctx: &Context<'_>, arg: &[u8], feature: bool) -> Result<()> {
        let key = arg.split(|&b| b == b'=').next().unwrap_or_default();
        let option = matches!(
            key,
            b"quiet"
                | b"stats"
                | b"depth"
                | b"active-branches"
                | b"big-file-threshold"
                | b"export-pack-edges"
                | b"signed-commits"
                | b"signed-tags"
        );
        if feature == option || key == b"no-stats" {
            return Err(if feature {
                Error::invalid(format!(
                    "this version of fast-import does not support feature {}.",
                    String::from_utf8_lossy(arg)
                ))
            } else {
                Error::invalid(format!(
                    "this version of fast-import does not support option: {}",
                    String::from_utf8_lossy(arg)
                ))
            });
        }
        self.option(ctx, arg, false)
    }
    fn option(&mut self, ctx: &Context<'_>, arg: &[u8], trusted: bool) -> Result<()> {
        let mut parts = arg.splitn(2, |&b| b == b'=');
        let key = parts.next().unwrap_or_default();
        let value = parts.next();
        if !trusted
            && !self.allow_unsafe_features
            && matches!(
                key,
                b"rewrite-submodules-from"
                    | b"rewrite-submodules-to"
                    | b"export-pack-edges"
                    | b"import-marks"
                    | b"import-marks-if-exists"
                    | b"export-marks"
            )
        {
            let kind = if key == b"export-pack-edges" { "option" } else { "feature" };
            return Err(Error::invalid(format!(
                "{kind} '{}' forbidden in input without --allow-unsafe-features",
                String::from_utf8_lossy(key)
            )));
        }
        match (key, value) {
            (b"allow-unsafe-features" | b"no-allow-unsafe-features", None) if trusted => {
                self.allow_unsafe_features = key == b"allow-unsafe-features"
            }
            (b"export-pack-edges", Some(path)) => self.edges = Some(ctx.cwd.join(OsStr::from_bytes(path))),
            (b"force", None) => self.force = true,
            (b"done", None) => self.done = true,
            (b"quiet", None) => {
                self.quiet = true;
                self.stats = false;
            }
            (b"no-stats", None) => self.stats = false,
            (b"stats", None) => self.stats = true,
            (b"relative-marks", None) => self.relative = true,
            (b"no-relative-marks", None) => self.relative = false,
            (b"alias" | b"cat-blob" | b"ls" | b"get-mark" | b"notes", None) if !trusted => (),
            (b"rewrite-submodules-from" | b"rewrite-submodules-to", Some(spec)) => {
                let bad = || Error::invalid("expected submodule name:filename");
                let mut fields = spec.splitn(2, |&c| c == b':');
                let name = fields.next().filter(|s| !s.is_empty()).ok_or_else(bad)?;
                let file = fields.next().filter(|s| !s.is_empty()).ok_or_else(bad)?;
                let path =
                    if self.relative { ctx.repo.layout.git_dir.join("info/fast-import") } else { ctx.cwd.clone() };
                let pair = self.submodules.entry(name.to_vec()).or_default();
                let slot = pair.get_mut(usize::from(key == b"rewrite-submodules-to")).ok_or_else(bad)?;
                *slot = Some(path.join(OsStr::from_bytes(file)));
            }
            (b"signed-commits" | b"signed-tags", Some(mode)) => {
                let policy = match mode {
                    b"verbatim" => CommitSignatures::Verbatim,
                    b"warn-verbatim" => CommitSignatures::WarnVerbatim,
                    b"strip" => CommitSignatures::Strip,
                    b"warn-strip" => CommitSignatures::WarnStrip,
                    b"abort" => CommitSignatures::Abort,
                    b"strip-if-invalid" => CommitSignatures::StripInvalid,
                    b"abort-if-invalid" => CommitSignatures::AbortInvalid,
                    b"sign-if-invalid" if trusted => CommitSignatures::SignInvalid(Vec::new()),
                    s if trusted && let Some(key) = s.strip_prefix(b"sign-if-invalid=") => {
                        CommitSignatures::SignInvalid(key.to_vec())
                    }
                    _ => return Err(Error::unsupported("fast-import signature policy")),
                };
                if key == b"signed-tags" {
                    self.tag_signatures = policy;
                } else {
                    self.signatures = policy;
                }
            }
            (b"date-format", Some(format)) => {
                self.date = match format {
                    b"raw" => DateFormat::Raw,
                    b"raw-permissive" => DateFormat::Permissive,
                    b"rfc2822" => DateFormat::Rfc2822,
                    b"now" => DateFormat::Now,
                    _ if trusted => return Err(Error::unsupported("fast-import date format")),
                    _ => return Err(Error::invalid("unsupported fast-import date format")),
                };
            }
            (b"cat-blob-fd", Some(fd)) if trusted => {
                self.fd = i32::try_from(unsigned(fd, false)?).map_err(|_| Error::invalid("invalid cat-blob fd"))?;
            }
            (b"depth", Some(depth)) => {
                self.pack.depth =
                    usize::try_from(unsigned(depth, false)?).map_err(|_| Error::invalid("invalid depth"))?;
                if self.pack.depth > 8191 {
                    return Err(Error::invalid("--depth cannot exceed 8191"));
                }
            }
            (b"active-branches", Some(value)) => self.no_active_branches = unsigned(value, false)? == 0,
            (b"big-file-threshold", Some(value)) => self.threshold = unsigned(value, true)?,
            (b"import-marks" | b"import-marks-if-exists" | b"export-marks", Some(value)) => {
                let base =
                    if self.relative { ctx.repo.layout.git_dir.join("info/fast-import") } else { ctx.cwd.clone() };
                let path = base.join(OsStr::from_bytes(value));
                if key == b"export-marks" {
                    self.export = Some(path);
                } else {
                    if !trusted && !self.import.is_empty() {
                        return Err(Error::invalid("Only one import-marks command allowed per stream"));
                    }
                    self.import.push((path, key == b"import-marks-if-exists"));
                }
            }
            _ if trusted => return Err(Error::unsupported("fast-import option")),
            _ => {
                return Err(Error::invalid(format!(
                    "unsupported fast-import feature: {}",
                    String::from_utf8_lossy(key)
                )));
            }
        }
        Ok(())
    }
}
