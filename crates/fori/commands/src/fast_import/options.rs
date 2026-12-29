use super::input::{Input, decimal};
use crate::Context;
use fori_core::{Error, Result};
use fori_odb::{PackOptions, ReceiveOptions};
use std::ffi::{OsStr, OsString};
use std::io::BufRead;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

#[derive(Default)]
pub(super) struct Options {
    pub force: bool,
    pub done: bool,
    pub quiet: bool,
    pub raw_permissive: bool,
    pub now: bool,
    pub import: Option<(PathBuf, bool)>,
    pub export: Option<PathBuf>,
    pub fd: u32,
    pub pack: PackOptions,
    pub threshold: u64,
    pub install: ReceiveOptions,
    relative: bool,
}

impl Options {
    pub(super) fn parse(ctx: &Context<'_>, args: &[OsString], input: &mut Input<impl BufRead>) -> Result<Self> {
        let storage = ctx.storage()?;
        if ctx.repo.config.integer("fastimport.unpacklimit", 0)? != 0 {
            return Err(Error::unsupported("fast-import loose object conversion"));
        }
        let mut opts = Self {
            fd: 1,
            pack: PackOptions { compression: storage.pack_compression, depth: 50, window: 10, ..Default::default() },
            install: ReceiveOptions {
                keep: Some(b"fast-import".to_vec()),
                fsync_method: storage.fsync_method,
                fsync_pack: storage.fsync_pack,
                fsync_index: storage.fsync_pack_metadata,
                no_reverse_index: !storage.write_reverse_index,
                ..Default::default()
            },
            threshold: u64::try_from(ctx.repo.config.integer("core.bigfilethreshold", 512 << 20)?)
                .map_err(|_| Error::invalid("invalid big file threshold"))?,
            ..Default::default()
        };
        // Refuse unsupported argv before reading a producer's pipe. Stream
        // settings come first, and explicit argv overrides them.
        let mut cli = Self::default();
        for arg in args {
            let option =
                arg.as_bytes().strip_prefix(b"--").ok_or_else(|| Error::unsupported("fast-import argument"))?;
            cli.option(ctx, option, true)?;
        }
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
        for arg in args {
            opts.option(
                ctx,
                arg.as_bytes().strip_prefix(b"--").ok_or_else(|| Error::invalid("invalid option"))?,
                true,
            )?;
        }
        Ok(opts)
    }
    // A feature and an `option git` command have disjoint namespaces. In
    // particular, an invalid `option git force` must never authorize a rewind.
    fn stream(&mut self, ctx: &Context<'_>, arg: &[u8], feature: bool) -> Result<()> {
        let key = arg.split(|&b| b == b'=').next().unwrap_or_default();
        let option = matches!(
            key,
            b"quiet" | b"depth" | b"big-file-threshold" | b"export-pack-edges" | b"signed-commits" | b"signed-tags"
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
            (b"force", None) => self.force = true,
            (b"done", None) => self.done = true,
            (b"quiet" | b"no-stats", None) => self.quiet = true,
            (b"relative-marks", None) => self.relative = true,
            (b"no-relative-marks", None) => self.relative = false,
            (b"alias" | b"cat-blob" | b"ls" | b"get-mark" | b"notes", None) if !trusted => (),
            (b"signed-commits" | b"signed-tags", Some(b"verbatim")) => (),
            (b"date-format", Some(format)) => {
                if !matches!(format, b"raw" | b"raw-permissive" | b"now") {
                    return Err(if trusted {
                        Error::unsupported("fast-import date format")
                    } else {
                        Error::invalid("unsupported fast-import date format")
                    });
                }
                self.now = format == b"now";
                self.raw_permissive = format == b"raw-permissive";
            }
            (b"cat-blob-fd", Some(fd)) if trusted => {
                self.fd = u32::try_from(decimal(fd)?).map_err(|_| Error::invalid("invalid cat-blob fd"))?
            }
            (b"depth", Some(depth)) => {
                self.pack.depth = usize::try_from(decimal(depth)?).map_err(|_| Error::invalid("invalid depth"))?;
                if self.pack.depth > 8191 {
                    return Err(Error::invalid("--depth cannot exceed 8191"));
                }
            }
            (b"big-file-threshold", Some(value)) => self.threshold = decimal(value)?,
            (b"import-marks" | b"import-marks-if-exists" | b"export-marks", Some(value)) => {
                let base =
                    if self.relative { ctx.repo.layout.git_dir.join("info/fast-import") } else { ctx.cwd.clone() };
                let path = base.join(OsStr::from_bytes(value));
                if key == b"export-marks" {
                    self.export = Some(path);
                } else {
                    self.import = Some((path, key == b"import-marks-if-exists"));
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
