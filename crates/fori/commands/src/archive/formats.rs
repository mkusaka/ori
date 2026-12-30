use super::{Kind, Options};
use crate::{ExitStatus, output_error};
use fori_core::{Error, Result};
use fori_repo::Config;
use std::{collections::HashMap, io::Write, os::unix::ffi::OsStrExt};

// This configuration value names the built-in compressor, not a shell command.
const GZIP: &[u8] = b"git archive gzip";

pub(super) struct Formats<'a> {
    filters: Vec<(&'a [u8], &'a [u8])>,
    mask: Option<u32>,
}

impl<'a> Formats<'a> {
    pub(super) fn read(config: &'a Config) -> Result<Self> {
        let mut names = vec![b"tgz".as_slice(), b"tar.gz"];
        let mut commands: HashMap<_, _> = names.iter().map(|&name| (name, Some(GZIP))).collect();
        let mut mask = Some(0o002);
        for (_, key, value) in config.entries() {
            let Some(field) = key.strip_prefix(b"tar.") else { continue };
            if field == b"umask" {
                mask = match value {
                    Some(b"user") => None,
                    _ => Some(numeric_mask(value.unwrap_or_default())?),
                };
                continue;
            }
            let Some(dot) = field.iter().rposition(|&c| c == b'.') else { continue };
            let (name, suffix) = field.split_at(dot);
            if name.is_empty() {
                continue;
            }
            // The first setting reserves the position, even before .command.
            let command = commands.entry(name).or_insert_with(|| {
                names.push(name);
                None
            });
            match suffix {
                b".command" => {
                    *command = Some(value.ok_or_else(|| {
                        Error::invalid(format!("missing value for '{}'", String::from_utf8_lossy(key)))
                    })?);
                }
                b".remote" => {
                    fori_repo::config_boolean(value).map_err(|_| {
                        Error::invalid(format!(
                            "bad boolean config value '{}' for '{}'",
                            String::from_utf8_lossy(value.unwrap_or_default()),
                            String::from_utf8_lossy(key)
                        ))
                    })?;
                }
                _ => (),
            }
        }
        let filters = names.into_iter().filter_map(|name| Some((name, commands.remove(name)??))).collect();
        Ok(Self { filters, mask })
    }

    fn registered(&self) -> impl Iterator<Item = (&[u8], Kind, Option<&[u8]>)> {
        // The plain tar writer precedes all filters; ZIP follows them.
        std::iter::once((b"tar".as_slice(), Kind::Tar, None))
            .chain(self.filters.iter().map(|&(name, command)| match command {
                GZIP => (name, Kind::Gzip, None),
                _ => (name, Kind::Tar, Some(command)),
            }))
            .chain(std::iter::once((b"zip".as_slice(), Kind::Zip, None)))
    }

    pub(super) fn list(&self, out: &mut dyn Write) -> Result<ExitStatus> {
        for (name, _, _) in self.registered() {
            out.write_all(name).and_then(|()| out.write_all(b"\n")).map_err(output_error)?;
        }
        Ok(ExitStatus::Success)
    }

    pub(super) fn list_file(&self, path: &std::path::Path) -> Result<ExitStatus> {
        if path.try_exists().map_err(|e| Error::io("check archive list", path, e))? {
            return Err(Error::invalid("archive list output already exists"));
        }
        let dir = path.parent().ok_or_else(|| Error::invalid("missing archive directory"))?;
        // Never overwrite a file created by a peer during listing.
        let mut listing = Vec::new();
        self.list(&mut listing)?;
        let mut file = fori_core::TempFile::new(dir, fori_core::FileMode::Normal)?;
        file.write_all(&listing).map_err(|e| Error::io("write archive list", path, e))?;
        file.persist_new(path)?;
        Ok(ExitStatus::Success)
    }

    pub(super) fn select(&self, format: Option<&[u8]>, opts: &mut Options<'_>) -> Result<()> {
        let output = opts.output.map(OsStrExt::as_bytes).unwrap_or_default();
        let name = format
            .or_else(|| {
                self.registered()
                    .map(|(name, _, _)| name)
                    .find(|name| output.strip_suffix(*name).is_some_and(|stem| stem.len() >= 2 && stem.ends_with(b".")))
            })
            .unwrap_or(b"tar");
        let (_, kind, command) = self
            .registered()
            .find(|(n, _, _)| *n == name)
            .ok_or_else(|| Error::invalid(format!("Unknown archive format '{}'", String::from_utf8_lossy(name))))?;
        if opts.level >= 0 && kind == Kind::Tar && command.is_none() {
            return Err(Error::invalid(format!("Argument not supported for format 'tar': -{}", opts.level)));
        }
        if command == Some(b"") {
            return Err(Error::invalid("empty tar filter"));
        }
        if kind != Kind::Zip {
            opts.mask = self.mask.ok_or_else(|| Error::unsupported("tar.umask=user"))?;
        }
        opts.kind = kind;
        opts.filter = command.map(<[u8]>::to_vec);
        Ok(())
    }
}

fn numeric_mask(raw: &[u8]) -> Result<u32> {
    let invalid = |reason: &str| {
        Error::invalid(format!("bad numeric config value '{}' for 'tar.umask': {reason}", String::from_utf8_lossy(raw)))
    };
    let value = fori_repo::checked_config_integer(raw).map_err(|e| invalid(e.reason()))?;
    let mask = i32::try_from(value).map_err(|_| invalid("out of range"))?;
    if !(0..=0o7777).contains(&mask) {
        return Err(Error::unsupported("tar.umask outside permission bits"));
    }
    u32::try_from(mask).map_err(|_| invalid("out of range"))
}
