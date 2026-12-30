//! Commands with a revision or message must finish parsing operands before
//! opening the path list, especially when it consumes standard input.
use crate::Context;
use fori_core::{Error, Result};
use std::{
    ffi::{OsStr, OsString},
    os::unix::ffi::OsStrExt,
};

#[derive(Default)]
pub(crate) struct PathFile<'a> {
    pub(super) file: Option<&'a OsStr>,
    pub(crate) nul: bool,
}

impl<'a> PathFile<'a> {
    pub(crate) fn source(&mut self, ctx: &Context<'_>, value: &'a [u8]) -> Result<()> {
        let optional = value.strip_prefix(b":(optional)");
        let file = OsStr::from_bytes(optional.unwrap_or(value));
        if optional.is_some() {
            if file.is_empty() {
                return Err(Error::invalid("empty optional pathspec filename"));
            }
            // Git prefixes filenames except for the stdin sentinel. Only ENOENT
            // leaves the previous source in force; a failed stat must not widen selection.
            let base = if file == "-" { ctx.root()? } else { &ctx.cwd };
            let path = base.join(file);
            if !path.try_exists().map_err(|e| Error::io("stat", &path, e))? {
                return Ok(());
            }
        }
        self.file = (!file.is_empty()).then_some(file);
        Ok(())
    }

    pub(crate) fn append<'b>(
        self,
        ctx: &Context<'_>,
        input: &'b mut Vec<u8>,
        decoded: &'b mut Vec<u8>,
        specs: &mut Vec<&'b [u8]>,
    ) -> Result<()> {
        super::file_paths(ctx, self.file, self.nul, input, decoded, specs)
    }

    pub(crate) fn option(&mut self, flag: &'a [u8], args: &mut std::slice::Iter<'a, OsString>) -> Result<bool> {
        match flag {
            b"--pathspec-file-nul" => self.nul = true,
            b"--no-pathspec-file-nul" => self.nul = false,
            b"--pathspec-from-file" => {
                self.file = Some(args.next().ok_or_else(|| Error::invalid("--pathspec-from-file requires a value"))?);
            }
            _ if let Some(file) = flag.strip_prefix(b"--pathspec-from-file=") => {
                self.file = Some(OsStr::from_bytes(file))
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    pub(crate) fn read(
        self,
        ctx: &Context<'_>,
        explicit: &[OsString],
        conflict: Option<&str>,
    ) -> Result<Option<Vec<OsString>>> {
        if self.file.is_some() {
            if let Some(other) = conflict {
                return Err(Error::invalid(format!(
                    "options '--pathspec-from-file' and '{other}' cannot be used together"
                )));
            }
            if !explicit.is_empty() {
                return Err(Error::invalid("'--pathspec-from-file' and pathspec arguments cannot be used together"));
            }
        } else if !self.nul {
            return Ok(None);
        }
        let (mut input, mut decoded, mut specs) = (Vec::new(), Vec::new(), Vec::new());
        self.append(ctx, &mut input, &mut decoded, &mut specs)?;
        Ok(Some(specs.into_iter().map(|s| OsStr::from_bytes(s).to_owned()).collect()))
    }
}
