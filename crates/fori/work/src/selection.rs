//! An I/O bound, never a new spelling for an index edit. `a`, `a.b`, `a/`
//! sort in that order: a literal needs both a point and a subtree start.
use fori_core::{HashKind, Result};
use fori_index::Image;
use fori_repo::{Pathspec, Repository};

#[derive(Default, Debug)]
pub struct ScanPlan {
    bounds: Vec<Vec<u8>>,
    fold: bool,
    unicode: bool,
    glob_depth: Option<usize>,
    pub(crate) mask: Vec<bool>,
}

impl ScanPlan {
    pub fn paths<H: HashKind>(repo: &Repository, image: &Image<H>, spec: &Pathspec) -> Result<Self> {
        if spec.needs_attributes() || spec.patterns().next().is_none() || image.has_sparse_directories() {
            return Ok(Self::default());
        }
        let prefixes = spec.literal_prefixes().unwrap_or_default();
        let mut plan = Self::literals(repo, image, &prefixes)?;
        plan.glob_depth = spec.glob_parent_depth();
        // Ordered exclusions can be consumed by an earlier exact hit. Keep
        // positives for those callers and for ls-files --error-unmatch.
        let positive = spec.has_exclusions();
        if spec.has_wildcards() || spec.has_icase_exact() || spec.patterns().any(|p| p.ends_with(b"/")) {
            if plan.mask.is_empty() {
                plan.mask.resize(image.len(), true);
            }
            for (slot, take) in image.slots().zip(&mut plan.mask) {
                if *take {
                    let e = image.entry(slot)?;
                    *take = if positive {
                        spec.matches_positive(e.path, e.mode == 0o160000, None)?
                    } else {
                        spec.matches_entry(e.path, e.mode == 0o160000, None)?
                    };
                }
            }
        }
        Ok(plan)
    }

    pub fn literals<H: HashKind>(repo: &Repository, image: &Image<H>, names: &[Vec<u8>]) -> Result<Self> {
        if names.is_empty() || names.iter().any(Vec::is_empty) || image.has_sparse_directories() {
            return Ok(Self::default());
        }
        let mut comparisons = 0usize;
        let mut bounds = starts(names);
        compact(&mut bounds, &mut comparisons);
        // The index is sorted by repository bytes even on a folding volume.
        // Equal keys (conflict stages) share one decision. A missing selected
        // file is distinct from a slot which was never observed.
        let mut mask = Vec::with_capacity(image.len());
        let mut remaining = bounds.as_slice();
        let mut active: &[u8] = b"";
        for slot in image.slots() {
            let path = image.path(slot)?;
            while let Some((next, tail)) = remaining.split_first() {
                comparisons += 1;
                if next.as_slice() > path {
                    break;
                }
                active = next;
                remaining = tail;
            }
            comparisons += 1;
            mask.push(if active.ends_with(b"/") { path.starts_with(active) } else { active == path });
        }
        // Disk entries are already precomposed by Walk. Visit *all* folded
        // aliases of a requested component; directory_name still verifies
        // spelling substitutions. No unrelated operand loses its bound.
        let fold = repo.config.boolean("core.ignorecase", false)?;
        let unicode = disk_bounds(&mut bounds, fold, &mut comparisons);
        fori_core::trace::number("work", "selection_comparisons", comparisons);
        Ok(Self { bounds, fold, unicode, mask, glob_depth: None })
    }

    /// A partial commit has already staged the selected names. Git refreshes
    /// the complement including dirty paths outside the requested subtree.
    pub fn remaining<H: HashKind>(image: &Image<H>, names: &[Vec<u8>]) -> Result<Self> {
        if names.is_empty() {
            return Ok(Self::default());
        }
        let set = fori_repo::LiteralSet::new(names.iter().map(Vec::as_slice));
        let mut mask = Vec::with_capacity(image.len());
        for slot in image.slots() {
            let e = image.entry(slot)?;
            let staged = set.as_ref().map_or_else(
                || names.iter().any(|s| fori_repo::matches_literal_entry(s, e.path, e.mode == 0o160000)),
                |paths| paths.matches(e.path),
            );
            mask.push(!staged);
        }
        Ok(Self { mask, ..Default::default() })
    }

    /// Untracked-only consumers need directory bounds but no slot decisions.
    pub fn listing(repo: &Repository, names: &[Vec<u8>]) -> Result<Self> {
        if names.is_empty() || names.iter().any(Vec::is_empty) {
            return Ok(Self::default());
        }
        let mut bounds = starts(names);
        let fold = repo.config.boolean("core.ignorecase", false)?;
        compact(&mut bounds, &mut 0);
        let unicode = disk_bounds(&mut bounds, fold, &mut 0);
        Ok(Self { bounds, fold, unicode, ..Default::default() })
    }

    pub fn listing_paths(repo: &Repository, spec: &Pathspec) -> Result<Self> {
        let mut plan = Self::listing(repo, &spec.literal_prefixes().unwrap_or_default())?;
        plan.glob_depth = spec.glob_parent_depth();
        Ok(plan)
    }

    pub(crate) fn descend(&self, path: &[u8], depth: usize) -> bool {
        // Even `:(glob)*.txt` selects all descendants of a directory literally named `*.txt`.
        self.glob_depth.is_none_or(|max| depth <= max) || path.iter().any(|c| matches!(c, b'*' | b'?' | b'[' | b'\\'))
    }

    pub fn active(&self) -> bool {
        self.glob_depth.is_some() || !self.bounds.is_empty() || !self.mask.is_empty()
    }

    pub fn selected(&self, slot: fori_index::Slot) -> bool {
        self.mask.is_empty() || self.mask[slot.index()]
    }

    pub(crate) fn covers(&self, path: &[u8], ancestors: bool) -> bool {
        if self.bounds.is_empty() || path.is_empty() {
            return ancestors || self.bounds.is_empty();
        }
        // The secondary clean walk sees raw directory bytes. Only widen
        // within a selected ancestor when normalization can differ.
        if ancestors
            && self.unicode
            && let Some(n) = path.iter().position(|b| !b.is_ascii())
        {
            let end = path[..n].iter().rposition(|&b| b == b'/').unwrap_or(0);
            return self.covers(&path[..end], true);
        }
        let key = || path.iter().map(|c| if self.fold { c.to_ascii_lowercase() } else { *c });
        let pos = self.bounds.partition_point(|p| p.iter().copied().cmp(key()).is_le());
        if pos > 0 {
            let p = &self.bounds[pos - 1];
            if (p.len() == path.len() || p.ends_with(b"/")) && key().take(p.len()).eq(p.iter().copied()) {
                return true;
            }
        }
        if !ancestors {
            return false;
        }
        let dir = || key().chain(std::iter::once(b'/'));
        let at = self.bounds.partition_point(|p| p.iter().copied().cmp(dir()).is_lt());
        self.bounds.get(at).is_some_and(|p| p.iter().copied().take(path.len() + 1).eq(dir()))
    }
}

fn starts(names: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let mut bounds = Vec::with_capacity(names.len() * 2);
    for name in names {
        let leaf = name.strip_suffix(b"/").unwrap_or(name);
        bounds.push(leaf.to_vec());
        let mut dir = leaf.to_vec();
        dir.push(b'/');
        bounds.push(dir);
    }
    bounds
}

fn disk_bounds(bounds: &mut Vec<Vec<u8>>, fold: bool, comparisons: &mut usize) -> bool {
    if fold && bounds.iter().any(|p| p.iter().any(u8::is_ascii_uppercase)) {
        for name in &mut *bounds {
            name.make_ascii_lowercase();
        }
        compact(bounds, comparisons);
    }
    cfg!(target_os = "macos") && bounds.iter().any(|p| !p.is_ascii())
}

fn compact(bounds: &mut Vec<Vec<u8>>, comparisons: &mut usize) {
    bounds.sort_unstable_by(|a, b| {
        *comparisons += 1;
        a.cmp(b)
    });
    bounds.dedup_by(|name, prev| {
        *comparisons += 1;
        if prev.ends_with(b"/") { name.starts_with(prev) } else { name == prev }
    });
}
