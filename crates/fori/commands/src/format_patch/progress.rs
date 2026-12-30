//! Delayed progress for the final pass over the selected messages.
use super::{Result, Write, output_error};
use std::time::Instant;

pub(super) struct Progress {
    start: Instant,
    delay: u64,
    total: usize,
    last: Option<(u64, usize)>,
    columns: usize,
    prefix: &'static str,
}

impl Progress {
    pub(super) fn new(total: usize) -> Self {
        let delay = std::env::var("GIT_PROGRESS_DELAY").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
        let columns = std::env::var("COLUMNS").ok().and_then(|v| v.parse().ok()).filter(|&n| n > 0).unwrap_or(80);
        Self { start: Instant::now(), delay, total, last: None, columns, prefix: "Generating patches: " }
    }

    pub(super) fn update(&mut self, n: usize) -> Result<()> {
        let tick = self.start.elapsed().as_secs();
        let percent = n * 100 / self.total;
        if tick < self.delay || self.last == Some((tick, percent)) {
            return Ok(());
        }
        self.last = Some((tick, percent));
        let counters = format!("{percent:3}% ({n}/{})", self.total);
        let mut err = std::io::stderr().lock();
        if self.prefix != "  " && self.prefix.len() + counters.len() > self.columns {
            writeln!(err, "{:<width$}", self.prefix.trim_end(), width = self.columns).map_err(output_error)?;
            self.prefix = "  ";
        }
        write!(err, "{}{counters}\r", self.prefix).map_err(output_error)
    }

    pub(super) fn finish(self) -> Result<()> {
        if self.last.is_some() {
            writeln!(std::io::stderr(), "{}100% ({1}/{1}), done.", self.prefix, self.total).map_err(output_error)?;
        }
        Ok(())
    }
}
