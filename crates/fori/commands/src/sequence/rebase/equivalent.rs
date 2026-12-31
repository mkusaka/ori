//! Identify equivalent upstream changes before building the todo. Never
//! read a diff's blobs unless a path/mode fingerprint matches on both sides.
use super::{Replay, Request, revision};
use crate::{Context, patch_id::Fingerprints};
use fori_core::{HashKind, Id, Result};
use fori_history::{Commit, History, Need, Page};
use std::collections::{HashMap, HashSet};

struct Local<H: HashKind> {
    id: Id<H>,
    base: Option<Id<H>>,
    tree: Id<H>,
    digest: Option<Id<H>>,
}

pub(super) fn empty<H: HashKind>(base: Option<Id<H>>, tree: Id<H>) -> Result<bool> {
    Ok(tree
        == match base {
            Some(id) => id,
            None => fori_core::hash_object(fori_core::ObjectKind::Tree, b"")?,
        })
}

pub(super) fn filter<H: HashKind>(
    ctx: &Context<'_>,
    machine: &Replay<'_, H>,
    request: &Request<'_>,
    graph: &mut History<'_, H>,
    head: Id<H>,
    upstream: Option<Id<H>>,
    ids: &mut Vec<Id<H>>,
) -> Result<()> {
    let compare = upstream.filter(|_| !request.reapply);
    if ids.is_empty() || compare.is_none() && !request.discard_empty {
        return Ok(());
    }
    let objects = machine.objects;
    let mut local = HashMap::<Id<H>, Vec<Local<H>>>::new();
    let mut scratch = Vec::new();
    let mut buf = Vec::new();
    let mut fingerprints = Fingerprints::default();
    let mut omit = HashSet::new();
    for &id in ids.iter() {
        objects.read(&id, &mut buf)?;
        let commit = Commit::<H>::parse(&buf)?;
        let base = commit.parents().next().map(|id| revision::tree(objects, id, &mut scratch)).transpose()?;
        if empty(base, commit.tree)? {
            if request.discard_empty {
                omit.insert(id);
            }
        } else if compare.is_some() {
            let key = fingerprints.compute(objects, base, commit.tree, true)?;
            local.entry(key).or_default().push(Local { id, base, tree: commit.tree, digest: None });
        }
    }
    let mut skipped = HashSet::new();
    if let Some(upstream) = compare
        && !local.is_empty()
    {
        let mut walk = graph.excluding(&[upstream], &[head], Default::default())?;
        let mut page = Page::default();
        while walk.read_page(Need::Bodies, 256, &mut page)? {
            for (_, raw) in page.bodies() {
                let commit = Commit::<H>::parse(raw)?;
                if commit.parents().nth(1).is_some() {
                    continue;
                }
                let base = commit.parents().next().map(|id| revision::tree(objects, id, &mut scratch)).transpose()?;
                let header = fingerprints.compute(objects, base, commit.tree, true)?;
                let Some(candidates) = local.get_mut(&header) else { continue };
                let digest = fingerprints.compute(objects, base, commit.tree, false)?;
                for item in candidates {
                    if item.digest.is_none() {
                        item.digest = Some(fingerprints.compute(objects, item.base, item.tree, false)?);
                    }
                    if item.digest == Some(digest) {
                        skipped.insert(item.id);
                    }
                }
            }
        }
    }
    if !skipped.is_empty() && !request.quiet && ctx.repo.config.boolean("advice.skippedcherrypicks", true)? {
        for &id in ids.iter().filter(|id| skipped.contains(*id)) {
            let hex = id.hex();
            let short = revision::abbreviated(objects, id, &hex, machine.minimum)?;
            eprintln!("warning: skipped previously applied commit {}", String::from_utf8_lossy(short));
        }
        // Git sequencer.c, advice on an equivalent patch.
        eprintln!(
            "hint: use --reapply-cherry-picks to include skipped commits\nhint: Disable this message with \"git config set --global advice.skippedCherryPicks false\""
        );
    }
    ids.retain(|id| !omit.contains(id) && !skipped.contains(id));
    Ok(())
}
