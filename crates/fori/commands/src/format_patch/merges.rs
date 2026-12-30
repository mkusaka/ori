//! Merge selection belongs to the revision walk. These modes only affect the selected letter.
use super::{Error, Result};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Off,
    First,
    Separate,
    Combined { dense: bool, all_paths: bool },
    Remerge,
}

impl Mode {
    pub(super) fn configured(ctx: &super::Context<'_>) -> Result<Self> {
        let mut default = Self::Separate;
        for (i, (source, key, value)) in ctx.repo.config.entries().enumerate() {
            if key != b"log.diffmerges" {
                continue;
            }
            default = Self::parse(value.unwrap_or_default(), default).map_err(|_| {
                if let (Some(file), Some(line)) = (&source.file, ctx.repo.config.entry_line(i)) {
                    let path =
                        ctx.repo.layout.worktree.as_ref().and_then(|root| file.strip_prefix(root).ok()).unwrap_or(file);
                    Error::invalid(format!(
                        "bad config variable 'log.diffmerges' in file '{}' at line {line}",
                        path.display()
                    ))
                } else {
                    Error::invalid("unable to parse 'log.diffmerges' from command-line config")
                }
            })?;
        }
        Ok(default)
    }

    pub(crate) fn parse(value: &[u8], default: Self) -> Result<Self> {
        Ok(match value {
            b"off" | b"none" => Self::Off,
            b"1" | b"first-parent" => Self::First,
            b"separate" => Self::Separate,
            b"c" | b"combined" => Self::Combined { dense: false, all_paths: false },
            b"cc" | b"dense-combined" => Self::Combined { dense: true, all_paths: false },
            b"r" | b"remerge" => Self::Remerge,
            b"m" | b"on" => default,
            _ => {
                return Err(Error::invalid(format!(
                    "invalid value for '--diff-merges': '{}'",
                    String::from_utf8_lossy(value)
                )));
            }
        })
    }

    pub(super) fn combined(self) -> bool {
        matches!(self, Self::Combined { .. })
    }
}

pub(super) struct Letter {
    pub first_line: usize,
    pub eight_bit: bool,
    pub author: std::ops::Range<usize>,
    pub prefix: usize,
    pub earlier: Vec<Vec<u8>>,
}

impl Letter {
    // One serial, file and signature per commit, but a complete header and body per nonempty diff.
    pub(super) fn repeat(
        &self,
        header: &mut Vec<u8>,
        content: &[u8],
        budget: &mut crate::bounded::Budget,
    ) -> Result<()> {
        if self.earlier.is_empty() {
            return Ok(());
        }
        let prefix = content.get(..self.prefix).ok_or_else(|| Error::invalid("missing merge mail body"))?;
        let width = header.len();
        budget.charge(width.saturating_add(prefix.len()).saturating_add(1).saturating_mul(self.earlier.len()))?;
        for patch in &self.earlier {
            budget.charge(patch.len())?;
            header.extend_from_slice(prefix);
            header.extend_from_slice(patch);
            header.push(b'\n');
            header.extend_from_within(..width);
        }
        Ok(())
    }
}
