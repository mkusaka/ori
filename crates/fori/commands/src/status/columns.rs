//! Buffer quoted names only for column output. Padding is based on the
//! visible path, never on the length of the colour escape sequences.
use super::{Options, quoted};
use crate::output_error;
use fori_core::{Error, Result};
use std::io::{IsTerminal, Write};

#[derive(Clone, Copy, Default)]
pub(super) struct Columns {
    enabled: bool,
    rows: bool,
    dense: bool,
}
impl Columns {
    pub(super) fn parse(&mut self, value: &[u8], explicit: bool) -> Result<()> {
        if explicit {
            self.enabled = true;
        }
        for word in value.split(|&b| b == b',' || b.is_ascii_whitespace()) {
            match word {
                b"" => (),
                b"always" => self.enabled = true,
                b"never" | b"plain" => self.enabled = false,
                b"auto" => self.enabled = std::io::stdout().is_terminal(),
                b"column" => self.rows = false,
                b"row" => self.rows = true,
                b"dense" => self.dense = true,
                b"nodense" => self.dense = false,
                _ => return Err(Error::invalid("invalid column mode")),
            }
        }
        Ok(())
    }
    fn position(&self, row: usize, col: usize, rows: usize, cols: usize) -> usize {
        if self.rows {
            row.saturating_mul(cols).saturating_add(col)
        } else {
            col.saturating_mul(rows).saturating_add(row)
        }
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
        let mut cells = Vec::new();
        let mut max = 0;
        for name in names {
            let start = data.len();
            quoted(&mut data, opts, name, &mut scratch);
            if !self.enabled {
                out.write_all(b"\t").map_err(output_error)?;
                cell(out, opts, colour, &data)?;
                out.write_all(b"\n").map_err(output_error)?;
                data.clear();
            } else {
                max = max.max(data.len().saturating_sub(start));
                cells.push(start..data.len());
            }
        }
        if cells.is_empty() {
            return Ok(());
        }
        let width = std::env::var("COLUMNS")
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|&n| n > 0)
            .unwrap_or(80)
            .saturating_sub(8);
        let mut cols = (width / max.saturating_add(1)).clamp(1, cells.len());
        let mut widths = vec![max; cols];
        if self.dense {
            // A partially filled final column does not need the width of
            // the longest name in other columns. Try one more column at a time.
            let mut trial = Vec::new();
            let initial = cols;
            for n in initial..=cells.len().min(width.div_ceil(2).max(1)) {
                let rows = cells.len().div_ceil(n);
                trial.clear();
                trial.resize(n, 0usize);
                for (i, range) in cells.iter().enumerate() {
                    let col = if self.rows { i % n } else { i / rows };
                    let w = trial.get_mut(col).ok_or_else(|| Error::invalid("column layout"))?;
                    *w = (*w).max(range.len());
                }
                if trial.iter().fold(n, |sum, w| sum.saturating_add(*w)) > width {
                    break;
                }
                cols = n;
                std::mem::swap(&mut widths, &mut trial);
            }
        }
        let rows = cells.len().div_ceil(cols);
        let mut spaces = Vec::new();
        for row in 0..rows {
            out.write_all(b"\t").map_err(output_error)?;
            spaces.clear();
            for (col, &width) in widths.iter().enumerate() {
                let Some(range) = cells.get(self.position(row, col, rows, cols)) else { break };
                out.write_all(&spaces).map_err(output_error)?;
                cell(out, opts, colour, data.get(range.clone()).ok_or_else(|| Error::invalid("column name"))?)?;
                spaces.resize(width.saturating_sub(range.len()).saturating_add(1), b' ');
            }
            out.write_all(b"\n").map_err(output_error)?;
        }
        Ok(())
    }
}
fn cell(out: &mut dyn Write, opts: &Options, colour: &[u8], path: &[u8]) -> Result<()> {
    if colour.is_empty() {
        return out.write_all(path).map_err(output_error);
    }
    out.write_all(colour)
        .and_then(|()| out.write_all(path))
        .and_then(|()| out.write_all(opts.colours.reset()))
        .map_err(output_error)
}
