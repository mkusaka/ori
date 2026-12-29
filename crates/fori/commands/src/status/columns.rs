//! Status measures quoted names in bytes, excluding colour escapes.
use super::{Options, quoted};
use crate::{column::Mode, output_error};
use fori_core::{Error, Result};
use std::io::Write;

#[derive(Clone, Copy, Default)]
pub(super) struct Columns(Mode);
impl Columns {
    pub(super) fn parse(&mut self, value: &[u8], explicit: bool) -> Result<()> {
        self.0.status(value, explicit)
    }
    pub(super) fn list<'a>(
        &self,
        out: &mut dyn Write,
        opts: &Options,
        colour: &[u8],
        names: impl Iterator<Item = &'a [u8]>,
    ) -> Result<()> {
        let mut scratch = Vec::new();
        let mut data = Vec::new();
        let mut ends = Vec::new();
        let reset = if colour.is_empty() { b"".as_slice() } else { opts.colours.reset() };
        for name in names {
            quoted(&mut data, opts, name, &mut scratch);
            if self.0.enabled() {
                ends.push(data.len());
            } else {
                for part in [b"\t".as_slice(), colour, &data, reset, b"\n"] {
                    out.write_all(part).map_err(output_error)?;
                }
                data.clear();
            }
        }
        if ends.is_empty() {
            return Ok(());
        }
        let mut cells = Vec::with_capacity(ends.len());
        let mut start = 0;
        for end in ends {
            let name = data.get(start..end).ok_or_else(|| Error::invalid("column name"))?;
            cells.push((name, name.len()));
            start = end;
        }
        self.0.print_status(&cells, out, colour, reset)
    }
}
