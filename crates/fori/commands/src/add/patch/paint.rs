//! Coloured/filtered bytes are display-only. Pair lines by count so a
//! filter cannot change the data staged or the editor's input.
use crate::{Context, apply::space::Style, colour::Palette, diff_tree::colour, output_error};
use fori_core::{Error, Result, child};
use std::{
    ffi::{OsStr, OsString},
    io::Write,
    os::unix::ffi::OsStrExt,
    process::Command,
};

#[derive(Default, Clone)]
pub(crate) struct Paint {
    pub(super) interactive: Palette,
    diff: Palette,
    highlight_old: bool,
    style: Style,
    filter: Option<OsString>,
}
impl Paint {
    pub(crate) fn new(ctx: &Context<'_>) -> Result<Self> {
        let interactive = ctx.colour("interactive")?;
        let diff = ctx.colour("diff")?;
        let highlight_old = ctx
            .repo
            .config
            .get("diff.wserrorhighlight")
            .is_some_and(|s| s.split(|&c| c == b',').any(|w| matches!(w, b"old" | b"all")));
        let filter = ctx
            .repo
            .config
            .get("interactive.difffilter")
            .filter(|s| !s.is_empty() && diff.enabled())
            .map(|s| OsStr::from_bytes(s).to_owned());
        Ok(Self { interactive, diff, highlight_old, filter, style: Style::default() })
    }
    pub(crate) fn set_style(&mut self, style: Style) {
        self.style = style;
    }
    pub(super) fn render(&self, text: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        colour::render(&self.diff, text, &mut out, self.highlight_old, self.style);
        out
    }
    // Git recolours edited lines as units instead of colouring the '+' separately.
    pub(super) fn edited(&self, text: &[u8]) -> Option<Vec<u8>> {
        if !self.enabled() {
            return None;
        }
        let mut out = Vec::new();
        for raw in text.split_inclusive(|&c| c == b'\n') {
            let line = raw.strip_suffix(b"\n").unwrap_or(raw);
            let colour = match line.first() {
                Some(b'+') => self.diff.slot("new", b"\x1b[32m"),
                Some(b'-') => self.diff.slot("old", b"\x1b[31m"),
                Some(b'@') => self.diff.slot("frag", b"\x1b[36m"),
                _ => self.diff.slot("context", b""),
            };
            out.extend_from_slice(colour);
            out.extend_from_slice(line);
            out.extend_from_slice(self.diff.reset());
            if raw.ends_with(b"\n") {
                out.push(b'\n');
            }
        }
        Some(out)
    }
    pub(super) fn error(&self, out: &mut dyn Write, parts: &[&[u8]]) -> Result<()> {
        out.write_all(self.interactive.slot("error", b"\x1b[1;31m")).map_err(output_error)?;
        for part in parts {
            out.write_all(part).map_err(output_error)?;
        }
        out.write_all(self.interactive.reset()).and_then(|()| out.write_all(b"\n")).map_err(output_error)
    }
    pub(super) fn enabled(&self) -> bool {
        self.diff.enabled()
    }
    pub(crate) fn has_filter(&self) -> bool {
        self.filter.is_some()
    }
    pub(crate) fn filter(&self, ctx: &Context<'_>, out: Vec<u8>) -> Result<Vec<u8>> {
        let Some(script) = &self.filter else { return Ok(out) };
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg(script).current_dir(ctx.root()?);
        ctx.repo.child_env(&mut cmd);
        let filtered = child::capture(cmd, &out)?;
        std::io::stderr().write_all(&filtered.stderr).map_err(output_error)?;
        if !filtered.status.success() {
            return Err(Error::invalid("interactive diff filter failed"));
        }
        Ok(filtered.stdout)
    }
}
