use super::{Listing, objects::Missing, output_error, promisor::Boundary};
use crate::Context;
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_odb::ObjectStore;
use std::collections::{BTreeMap, HashSet};

struct Entry {
    serial: usize,
    info: Vec<u8>,
}

#[derive(Default)]
pub(super) struct Report<H: HashKind> {
    finished: Option<HashSet<Id<H>>>,
    action: Missing,
    promises: HashSet<Id<H>>,
    entries: BTreeMap<Id<H>, Entry>,
    only: bool,
    nul: bool,
}

impl<H: HashKind> Report<H> {
    pub(super) fn new(ctx: &Context<'_>, list: &Listing<'_>) -> Result<Self> {
        let action = if list.exclude_promisor { Missing::Error } else { list.missing };
        let finished = (action == Missing::Promisor && crate::fsck::has_promisor(ctx)?).then(HashSet::new);
        Ok(Self { action, finished, only: list.missing_only, nul: list.nul, ..Self::default() })
    }

    // Git builtin/rev-list.c:finish_commit releases parents before packfile.c
    // collects promises at the first gap. The commit's tree remains visible.
    pub(super) fn finish_commits(&mut self, commits: &[Id<H>]) {
        if let Some(finished) = &mut self.finished {
            finished.extend(commits);
        }
    }

    // Git revision.c records absent tips before builtin/rev-list.c checks links.
    // A bare ID is not a promise and must not exempt a later typed edge.
    pub(super) fn record_tip(&mut self, id: Id<H>) {
        if matches!(self.action, Missing::Print | Missing::Info) {
            let serial = self.entries.len();
            self.entries.entry(id).or_insert(Entry { serial, info: Vec::new() });
        }
    }

    // Git revision.c:handle_commit stops at an absent tag target. An
    // uninteresting tag doesn't contribute a missing target to the report.
    pub(super) fn missing_tip(&mut self, error: Error, named: Id<H>, excluded: bool) -> Result<bool> {
        if self.action != Missing::Error
            && let fori_core::Reason::Missing(hex) = error.reason()
            && let Some(id) = Id::<H>::from_hex(hex.as_bytes())
        {
            if !excluded || named == id {
                self.record_tip(id);
            }
            return Ok(named != id);
        }
        Err(error)
    }

    pub(super) fn link(&mut self, store: &ObjectStore<H>, id: Id<H>, kind: ObjectKind, path: &[u8]) -> Result<()> {
        match self.action {
            Missing::Promisor => {
                if let Some(finished) = self.finished.take() {
                    let members = Boundary::members(store)?;
                    self.promises = Boundary::direct_links(store, &members, |member| finished.contains(member))?;
                }
                if self.promises.contains(&id) {
                    return Ok(());
                }
                return Err(Error::invalid(format!("unexpected missing {} object '{id}'", kind.name())));
            }
            Missing::Allow => return Ok(()),
            Missing::Error => return Err(fori_core::Reason::Missing(id.to_string()).into()),
            Missing::Print | Missing::Info => (),
        }
        let serial = self.entries.len();
        let std::collections::btree_map::Entry::Vacant(slot) = self.entries.entry(id) else { return Ok(()) };
        let info = &mut slot.insert(Entry { serial, info: Vec::new() }).info;
        if self.action != Missing::Info {
            return Ok(());
        }
        if self.nul && !path.is_empty() {
            info.extend_from_slice(b"\0path=");
            info.extend_from_slice(path);
        } else if !path.is_empty() {
            info.extend_from_slice(b" path=");
            let start = info.len();
            fori_diff::quote_path(info, path, true);
            if path.contains(&b' ') && info.get(start) != Some(&b'"') {
                info.insert(start, b'"');
                info.push(b'"');
            }
        }
        info.extend_from_slice(if self.nul { b"\0type=" } else { b" type=" });
        info.extend_from_slice(kind.name().as_bytes());
        Ok(())
    }

    pub(super) fn print(self, ctx: &mut Context<'_>) -> Result<()> {
        if self.entries.is_empty() {
            return Ok(());
        }
        // Git builtin/rev-list.c initializes its oidmap for 16K entries;
        // hashmap.c iterates buckets in ascending order and prepends collisions.
        let mut absent: Vec<_> = self.entries.into_iter().collect();
        let mut buckets = 65536usize;
        while absent.len() > buckets * 4 / 5 {
            buckets *= 4;
        }
        absent.sort_unstable_by_key(|(id, entry)| {
            let hash = u32::from_ne_bytes(id.as_bytes()[..4].try_into().expect("object ID"));
            (hash as usize & (buckets - 1), std::cmp::Reverse(entry.serial))
        });
        let mut bytes = Vec::new();
        for (id, entry) in absent {
            bytes.clear();
            if !self.only && !self.nul {
                bytes.push(b'?');
            }
            bytes.extend_from_slice(id.hex().as_bytes());
            if self.nul {
                bytes.extend_from_slice(b"\0missing=yes");
            }
            bytes.extend_from_slice(&entry.info);
            bytes.push(if self.nul { 0 } else { b'\n' });
            ctx.out.write_all(&bytes).map_err(output_error)?;
        }
        Ok(())
    }
}
