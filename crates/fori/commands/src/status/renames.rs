use super::{Record, Snapshot};
use crate::{
    Context,
    diff_tree::{options::Detection, queue::Queue},
};
use fori_core::{Error, HashKind, ObjectKind, Result, hash_object};
use fori_diff::{Change, Item, text::rename::MAX_SCORE};
use fori_odb::ObjectStore;
use fori_work::{Cleaner, ObservedRead};

// Unlike diff's option parser, status uses just the numeric prefix (diff.c:6316).
pub(super) fn score(value: &[u8]) -> u16 {
    let (mut number, mut scale) = (0u64, 1u64);
    let mut decimal = false;
    for &byte in value {
        match byte {
            b'.' if !decimal => {
                decimal = true;
                scale = 1;
            }
            b'%' => {
                scale = if decimal { scale * 100 } else { 100 };
                break;
            }
            b'0'..=b'9' => {
                if scale < 100_000 {
                    number = number * 10 + u64::from(byte - b'0');
                    scale *= 10;
                }
            }
            _ => break,
        }
    }
    u16::try_from(number.min(scale) * u64::from(MAX_SCORE) / scale).unwrap_or(MAX_SCORE)
}

#[derive(Clone, Copy)]
pub(super) struct Renames {
    pub mode: Detection,
    pub limit: usize,
    pub minimum: u16,
}

impl Renames {
    pub(super) fn configured(config: &fori_repo::Config) -> Result<Self> {
        let key = if config.raw("status.renames").is_some() { "status.renames" } else { "diff.renames" };
        let mode = if config.get(key).is_some_and(|v| v.eq_ignore_ascii_case(b"copies")) {
            Detection::Copies
        } else if config.boolean(key, true)? {
            Detection::Renames
        } else {
            Detection::Off
        };
        let limit = config.integer("status.renamelimit", config.integer("diff.renamelimit", 1000)?)?;
        Ok(Self { mode, limit: usize::try_from(limit).map_err(|_| Error::invalid("rename limit"))?, minimum: 0 })
    }

    pub(super) fn detect<H: HashKind>(
        self,
        ctx: &Context<'_>,
        base: &Snapshot<H>,
        store: &ObjectStore<H>,
        records: &mut Vec<Record<H>>,
        names: &[u8],
        observing: bool,
    ) -> Result<bool> {
        if self.mode == Detection::Off {
            return Ok(false);
        }
        let mut filtered = false;
        for staged in [true, false] {
            let status = |r: &Record<H>| if staged { r.x } else { r.y };
            if !records.iter().any(|r| status(r) == b'A')
                || !records
                    .iter()
                    .any(|r| status(r) == b'D' || self.mode == Detection::Copies && matches!(status(r), b'M' | b'T'))
            {
                continue;
            }
            let mut queue = Queue::default();
            let mut cleaner = None;
            let mut data = Vec::new();
            let mut by_path = Vec::new();
            for (i, r) in records.iter().enumerate() {
                if !(matches!(status(r), b'A' | b'D')
                    || self.mode == Detection::Copies && matches!(status(r), b'M' | b'T'))
                {
                    continue;
                }
                by_path.push((names.get(r.name.clone()).ok_or_else(bad)?, i));
            }
            by_path.sort_unstable();
            for &(path, i) in &by_path {
                let r = records.get(i).ok_or_else(bad)?;
                let before = if staged { r.head } else { r.index };
                let after = if staged {
                    r.index
                } else if r.y == b'A' {
                    // Only intent-to-add destinations are missing from the object store.
                    if cleaner.is_none() {
                        cleaner = Some(Cleaner::with_blobs(&ctx.repo, &base.index, |id, buf| {
                            store.read(id, buf).map(|_| ())
                        })?);
                    }
                    let cleaner = cleaner.as_mut().ok_or_else(bad)?;
                    let stat = cleaner.stat(path)?;
                    let read = if observing {
                        match stat {
                            Some(stat) => cleaner.read_observed(path, &stat, &mut data)?,
                            None => ObservedRead::Missing,
                        }
                    } else {
                        let stat = stat.ok_or_else(|| Error::invalid("rename destination disappeared"))?;
                        ObservedRead::Content(cleaner.read(path, &stat, &mut data)?)
                    };
                    match read {
                        ObservedRead::Content(read) => {
                            filtered |= read.filter_ran;
                            let id = hash_object(ObjectKind::Blob, &data)?;
                            queue.remember(id, &data);
                            Item { mode: r.disk, id }
                        }
                        ObservedRead::Missing => {
                            records[i].y = b'D';
                            records[i].disk = 0;
                            continue;
                        }
                        ObservedRead::Changed(_) => continue,
                    }
                } else {
                    Item { mode: r.disk, id: r.index.id }
                };
                queue.add(
                    Change {
                        path,
                        unmerged: false,
                        before: (before.mode != 0).then_some(before),
                        after: (after.mode != 0).then_some(after),
                    },
                    false,
                );
            }
            queue.detect(store, self.mode, self.minimum, self.limit)?;
            for pair in queue.pairs {
                let Some(from) = pair.from else { continue };
                let lookup = |span: std::ops::Range<usize>| {
                    let path = queue.paths.get(span).ok_or_else(bad)?;
                    let pos = by_path.binary_search_by_key(&path, |&(name, _)| name).map_err(|_| bad())?;
                    by_path.get(pos).map(|&(_, i)| i).ok_or_else(bad)
                };
                let source = records.get_mut(lookup(from)?).ok_or_else(bad)?;
                let old_name = source.name.clone();
                if pair.status == b'R' {
                    if staged {
                        source.x = b'.';
                    } else {
                        source.y = b'.';
                        // In A -> B -> C, B is still the staged destination.
                        source.disk = source.index.mode;
                    }
                }
                let target = records.get_mut(lookup(pair.path)?).ok_or_else(bad)?;
                target.rename = Some((old_name, pair.status, pair.score));
                if staged {
                    target.x = pair.status;
                } else {
                    target.y = pair.status;
                    target.index = pair.old;
                }
                target.head = pair.old;
            }
            records.retain(|r| r.x != b'.' || r.y != b'.');
        }
        Ok(filtered)
    }
}
fn bad() -> Error {
    Error::corrupt("status rename pair")
}
