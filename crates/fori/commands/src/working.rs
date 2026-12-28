use crate::{Context, stage::Snapshot};
use fori_core::{Error, HashKind, Lock, Result};
use fori_index::{Edit, StatData, StatOptions, Timestamp, WriteOptions};
use fori_work::FileStat;
use std::{io::Write, ops::Range};

pub(super) fn policy(ctx: &Context<'_>) -> Result<StatOptions> {
    let config = &ctx.repo.config;
    if config.boolean("core.sparsecheckout", false)? || config.get("core.fsmonitor").is_some() {
        return Err(Error::unsupported("sparse checkout or fsmonitor"));
    }
    Ok(StatOptions {
        check_stat: !config.get("core.checkstat").is_some_and(|s| s.eq_ignore_ascii_case(b"minimal")),
        trust_ctime: config.boolean("core.trustctime", true)?,
        file_mode: config.boolean("core.filemode", true)?,
        symlinks: config.boolean("core.symlinks", true)?,
        nanoseconds: config.boolean("core.usenanosec", false)?,
        check_device: false,
    })
}

pub(super) fn mode(file: &FileStat, prior: Option<u32>, opts: StatOptions) -> Result<u32> {
    match file.mode & 0o170000 {
        0o120000 => Ok(0o120000),
        0o100000 if prior == Some(0o120000) && !opts.symlinks => Ok(0o120000),
        0o100000 if !opts.file_mode => Ok(if prior == Some(0o100755) { 0o100755 } else { 0o100644 }),
        0o100000 => Ok(if file.mode & 0o100 != 0 { 0o100755 } else { 0o100644 }),
        _ => Err(Error::unsupported("non-regular worktree entry")),
    }
}

pub(super) enum Action {
    Refresh(StatData),
    Racy,
}

#[derive(Default)]
pub(super) struct Updates {
    names: Vec<u8>,
    items: Vec<(Range<usize>, Action)>,
}

impl Updates {
    pub(super) fn push(&mut self, path: &[u8], action: Action) {
        let start = self.names.len();
        self.names.extend_from_slice(path);
        self.items.push((start..self.names.len(), action));
    }

    pub(super) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub(super) fn encode<H: HashKind>(&self, ctx: &Context<'_>, base: &Snapshot<H>) -> Result<Vec<u8>> {
        let mut edits = Vec::with_capacity(self.items.len());
        let mut dirty = Vec::new();
        for (range, action) in &self.items {
            let path = self.names.get(range.clone()).ok_or_else(|| Error::invalid("index edit path"))?;
            edits.push(match *action {
                Action::Refresh(stat) => Edit::Stat(path, stat),
                Action::Racy => {
                    dirty.push(path);
                    continue;
                }
            });
        }
        edits.sort_unstable_by_key(|e| match e {
            Edit::Put(e) => e.path,
            Edit::Remove(p) | Edit::Stat(p, _) => *p,
        });
        let options = WriteOptions {
            skip_hash: ctx.repo.config.boolean("index.skiphash", false)?,
            timestamp: base.timestamp(),
            nanoseconds: ctx.repo.config.boolean("core.usenanosec", false)?,
            racily_dirty: &dirty,
        };
        let mut bytes = Vec::new();
        base.index.write(&edits, &options, &mut bytes)?;
        Ok(bytes)
    }
}

impl<H: HashKind> Snapshot<H> {
    pub(super) fn timestamp(&self) -> Timestamp {
        self.metadata.as_ref().map(|m| StatData::from(m).mtime).unwrap_or_default()
    }
}

pub(super) fn publish(ctx: &Context<'_>, mut lock: Lock, bytes: &[u8]) -> Result<()> {
    lock.write_all(bytes).map_err(|e| Error::io("write index", lock.path(), e))?;
    lock.commit()?;
    ctx.post_index_change()
}
