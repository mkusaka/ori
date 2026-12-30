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
    file: Option<&'a OsStr>,
    pub(crate) nul: bool,
}

impl<'a> PathFile<'a> {
    pub(crate) fn source(&mut self, file: &'a [u8]) {
        self.file = Some(OsStr::from_bytes(file));
    }

    pub(crate) fn option(&mut self, flag: &'a [u8], args: &mut std::slice::Iter<'a, OsString>) -> Result<bool> {
        match flag {
            b"--pathspec-file-nul" => self.nul = true,
            b"--no-pathspec-file-nul" => self.nul = false,
            b"--pathspec-from-file" => {
                self.file = Some(args.next().ok_or_else(|| Error::invalid("--pathspec-from-file requires a value"))?);
            }
            _ if let Some(file) = flag.strip_prefix(b"--pathspec-from-file=") => self.source(file),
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
        super::file_paths(ctx, self.file, self.nul, &mut input, &mut decoded, &mut specs)?;
        Ok(Some(specs.into_iter().map(|s| OsStr::from_bytes(s).to_owned()).collect()))
    }
}
