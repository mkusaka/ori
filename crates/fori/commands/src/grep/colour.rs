use crate::{colour::Palette, output_error};
use fori_core::{Error, Result};
use std::io::Write;

#[derive(Default)]
pub(super) enum Mode {
    #[default]
    Config,
    Force(bool),
    Auto,
}

impl Mode {
    pub(super) fn parse(value: &[u8]) -> Result<Self> {
        match value {
            b"always" => Ok(Self::Force(true)),
            b"never" => Ok(Self::Force(false)),
            b"auto" => Ok(Self::Auto),
            _ => Err(Error::unsupported("grep color mode")),
        }
    }

    pub(super) fn resolve(&self, palette: Palette) -> Option<Box<Colours>> {
        let p = match self {
            Self::Force(on) => palette.force(*on),
            Self::Auto => palette.auto(),
            Self::Config => palette,
        };
        if !p.enabled() {
            return None;
        }
        let ink = |key, default: &[u8]| Ink(p.slot(key, default).to_vec());
        let matched = p.slot("match", b"\x1b[1;31m");
        let separator = ink("separator", b"\x1b[36m");
        let mut divider = Vec::new();
        separator.paint(&mut divider, b"--");
        divider.push(b'\n');
        // Slot names and defaults from Git grep.c and grep.h.
        Some(Box::new(Colours {
            filename: ink("filename", b"\x1b[35m"),
            line: ink("linenumber", b"\x1b[32m"),
            column: ink("column", b"\x1b[32m"),
            selected: ink("selected", b""),
            context: ink("context", b""),
            function: ink("function", b""),
            matched: ink("matchselected", matched),
            other_match: ink("matchcontext", matched),
            separator,
            divider,
        }))
    }
}

pub(super) struct Colours {
    pub filename: Ink,
    pub line: Ink,
    pub column: Ink,
    pub selected: Ink,
    pub context: Ink,
    pub function: Ink,
    pub matched: Ink,
    pub other_match: Ink,
    pub separator: Ink,
    pub divider: Vec<u8>,
}

pub(super) struct Ink(Vec<u8>);

impl Ink {
    fn end(&self, out: &mut Vec<u8>) {
        if !self.0.is_empty() {
            out.extend_from_slice(b"\x1b[m");
        }
    }
    pub(super) fn paint(&self, out: &mut Vec<u8>, bytes: &[u8]) {
        out.extend_from_slice(&self.0);
        out.extend_from_slice(bytes);
        self.end(out);
    }
    pub(super) fn number(&self, out: &mut Vec<u8>, value: usize) -> Result<()> {
        out.extend_from_slice(&self.0);
        write!(out, "{value}").map_err(output_error)?;
        self.end(out);
        Ok(())
    }
}
