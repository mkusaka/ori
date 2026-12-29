//! Compare two sides of a revision range. Only load the changed blobs when
//! both sides contain a patch with the same paths and mode transitions.
use super::Fingerprints;
use crate::revision;
use fori_core::{HashKind, Id, Result};
use fori_history::{Commit, History, Need, Options, Page};
use fori_odb::ObjectStore;
use std::collections::HashMap;

struct Candidate<H: HashKind> {
    base: Option<Id<H>>,
    tree: Id<H>,
    digest: Option<Id<H>>,
}

pub(crate) struct Upstream<H: HashKind> {
    entries: HashMap<Id<H>, Vec<Candidate<H>>>,
    fingerprints: Fingerprints,
}

impl<H: HashKind> Upstream<H> {
    pub(crate) fn collect(
        store: &ObjectStore<H>,
        history: &mut History<'_, H>,
        upstream: Id<H>,
        head: Id<H>,
    ) -> Result<Self> {
        let mut result = Self { entries: HashMap::new(), fingerprints: Fingerprints::default() };
        let mut opts = Options::default();
        opts.parents.max = Some(1);
        let mut walk = history.excluding(&[upstream], &[head], opts)?;
        let mut page = Page::default();
        let mut scratch = Vec::new();
        while walk.read_page(Need::Bodies, 256, &mut page)? {
            for (_, raw) in page.bodies() {
                let commit = Commit::<H>::parse(raw)?;
                let base = commit.parents().next().map(|p| revision::tree(store, p, &mut scratch)).transpose()?;
                let header = result.fingerprints.compute(store, base, commit.tree, true)?;
                result.entries.entry(header).or_default().push(Candidate { base, tree: commit.tree, digest: None });
            }
        }
        Ok(result)
    }

    pub(crate) fn contains(&mut self, store: &ObjectStore<H>, base: Option<Id<H>>, tree: Id<H>) -> Result<bool> {
        if self.entries.is_empty() {
            return Ok(false);
        }
        let header = self.fingerprints.compute(store, base, tree, true)?;
        let Some(matches) = self.entries.get_mut(&header) else { return Ok(false) };
        let digest = self.fingerprints.compute(store, base, tree, false)?;
        for item in matches {
            if item.digest.is_none() {
                item.digest = Some(self.fingerprints.compute(store, item.base, item.tree, false)?);
            }
            if item.digest == Some(digest) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
