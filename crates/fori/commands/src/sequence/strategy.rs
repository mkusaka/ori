//! The same ort options are persisted as config entries for cherry-pick
//! and revert, but as a quoted command line for rebase.
use fori_core::{Error, Result};
use fori_diff::{merge::Options, text::merge::Favor};
use std::{io::Write, os::unix::ffi::OsStrExt, path::Path};

#[derive(Default)]
pub(super) struct Strategy {
    name: Option<&'static str>,
    options: Vec<&'static str>,
}

impl Strategy {
    pub(super) fn parse<'a>(&mut self, arg: &[u8], args: &mut impl Iterator<Item = &'a [u8]>) -> Result<bool> {
        let mut next = || args.next().ok_or_else(|| Error::invalid("missing merge strategy argument"));
        match arg {
            b"--strategy" => self.select(next()?)?,
            b"-X" | b"--strategy-option" => self.push(next()?)?,
            _ if let Some(name) = arg.strip_prefix(b"--strategy=") => self.select(name)?,
            _ if let Some(value) = arg.strip_prefix(b"-X").or_else(|| arg.strip_prefix(b"--strategy-option=")) => {
                self.push(value)?
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    pub(super) fn select(&mut self, name: &[u8]) -> Result<()> {
        self.name = Some(match name {
            b"ort" => "ort",
            b"recursive" => "recursive",
            _ => return Err(Error::unsupported("replay merge strategy")),
        });
        Ok(())
    }

    pub(super) fn push(&mut self, value: &[u8]) -> Result<()> {
        self.options.push(match value {
            b"ours" => "ours",
            b"theirs" => "theirs",
            b"no-renames" => "no-renames",
            b"ignore-space-change" => "ignore-space-change",
            b"ignore-all-space" => "ignore-all-space",
            b"ignore-space-at-eol" => "ignore-space-at-eol",
            b"ignore-cr-at-eol" => "ignore-cr-at-eol",
            _ => return Err(Error::unsupported("replay strategy option")),
        });
        Ok(())
    }

    pub(super) fn specified(&self) -> bool {
        self.name.is_some() || self.has_options()
    }

    pub(super) fn has_options(&self) -> bool {
        !self.options.is_empty()
    }

    pub(super) fn configure(&self, mut settings: Options<'static>) -> Options<'static> {
        for &option in &self.options {
            match option {
                "ours" => settings.favor = Favor::Ours,
                "theirs" => settings.favor = Favor::Theirs,
                "ignore-space-change" => settings.whitespace = fori_diff::text::Whitespace::IgnoreChange,
                "ignore-all-space" => settings.whitespace = fori_diff::text::Whitespace::IgnoreAll,
                "ignore-space-at-eol" => settings.whitespace = fori_diff::text::Whitespace::IgnoreSpaceAtEol,
                "ignore-cr-at-eol" => settings.whitespace = fori_diff::text::Whitespace::IgnoreCrAtEol,
                _ => settings.renames = None,
            }
        }
        settings
    }

    // Git sequencer.c:save_opts writes the signing key between the strategy and its options.
    pub(super) fn append(&self, body: &mut Vec<u8>, signing: Option<&[u8]>) -> Result<()> {
        if let Some(name) = self.name {
            writeln!(body, "\tstrategy = {name}").map_err(crate::output_error)?;
        }
        if let Some(key) = signing {
            crate::config::edit::pair_annotated(b"gpg-sign", key, body, None);
        }
        for option in &self.options {
            writeln!(body, "\tstrategy-option = {option}").map_err(crate::output_error)?;
        }
        Ok(())
    }

    pub(super) fn save(&self, mut write: impl FnMut(&'static str, &[u8]) -> Result<()>) -> Result<()> {
        if self.specified() {
            let name = self.name.unwrap_or("ort");
            write("strategy", format!("{name}\n").as_bytes())?;
        }
        if !self.options.is_empty() {
            // All accepted options are literal words without quotes or escapes.
            let text = format!("\"{}\"\n", self.options.join("\" \""));
            write("strategy_opts", text.as_bytes())?;
        }
        Ok(())
    }

    pub(super) fn load(dir: &Path) -> Result<Self> {
        let mut strategy = Self::default();
        if let Some(name) = super::resume::read(dir, "strategy")? {
            strategy.select(name.trim_ascii_end())?;
            if let Some(raw) = super::resume::read(dir, "strategy_opts")? {
                for value in crate::alias::split(raw.trim_ascii_end())? {
                    strategy.push(value.as_bytes())?;
                }
            }
        }
        Ok(strategy)
    }
}
