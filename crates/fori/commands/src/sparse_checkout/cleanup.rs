use super::{Matcher, Rules};
use crate::{Context, stage::Snapshot};
use fori_core::{Error, HashKind, RepoPath, Result};
use fori_repo::Ignore;
use fori_work::{FileStat, checkout::Worktree};
use std::io::Write;

#[derive(Default)]
pub(super) struct Cleanup {
    pub(super) names: Vec<Vec<u8>>,
    pub(super) before: Vec<FileStat>,
    pub(super) warnings: Vec<u8>,
}

pub(super) fn excluded<'a>(cone: &super::Cone, path: &'a [u8]) -> Option<&'a [u8]> {
    path.split_inclusive(|&b| b == b'/')
        .scan(0usize, |end, part| {
            *end = end.checked_add(part.len())?;
            path.get(..*end)
        })
        .find(|name| name.ends_with(b"/") && !cone.includes(name))
}

impl Cleanup {
    pub(super) fn plan<H: HashKind>(
        ctx: &Context<'_>,
        base: &Snapshot<H>,
        rules: &Rules,
        tree: &Worktree,
        protected: &[&[u8]],
    ) -> Result<Self> {
        let mut result = Self::default();
        let Matcher::Cone(cone) = &rules.0 else { return Ok(result) };
        let mut ignore = None;
        let mut previous = &[][..];
        let mut cursor = base.index.cursor();
        let mut children = Vec::new();
        for slot in base.index.slots() {
            let path = base.index.path(slot)?;
            if !previous.is_empty() && path.starts_with(previous) {
                continue;
            }
            // Only the outermost excluded directory is relevant. An untracked
            // file anywhere below it protects all of its ignored siblings too.
            let Some(dir) = excluded(cone, path) else {
                continue;
            };
            previous = dir;
            // Never enumerate an embedded repository or treat an ignored
            // conflict as an untracked file eligible for removal.
            let first = protected.partition_point(|p| *p < dir);
            if protected.get(first).is_some_and(|path| path.starts_with(dir)) {
                continue;
            }
            let Some(root) = dir.strip_suffix(b"/") else { continue };
            let root = RepoPath::new(root)?;
            let Some(stat) = tree.stat(root)? else { continue };
            if stat.mode & 0o170000 != 0o040000 {
                continue;
            }
            children.clear();
            tree.displace(root, &mut children)?;
            let start = result.names.len();
            let mut tracked = false;
            let mut untracked = false;
            for (child, actual) in children.drain(..) {
                let name = RepoPath::new(&child)?;
                if cursor.get(&child, 0)?.is_some() {
                    tracked = true;
                    continue;
                }
                if actual.mode & 0o170000 != 0o040000 {
                    if ignore.is_none() {
                        ignore = Some(Ignore::open(&ctx.repo)?);
                    }
                    let global = ignore.as_ref().ok_or_else(|| Error::invalid("missing ignore rules"))?;
                    if !tree.ignored(global, name, false)? {
                        untracked = true;
                        break;
                    }
                }
                result.names.push(child);
                result.before.push(actual);
            }
            if untracked {
                let _ = writeln!(
                    result.warnings,
                    "warning: directory '{}' contains untracked files, but is not in the sparse-checkout cone",
                    String::from_utf8_lossy(dir)
                );
            }
            if tracked || untracked {
                result.names.truncate(start);
                result.before.truncate(start);
            } else {
                result.names.push(root.as_bytes().to_vec());
                result.before.push(stat);
            }
        }
        Ok(result)
    }

    pub(super) fn include<'a, H: HashKind>(
        &'a self,
        plan: &mut fori_work::checkout::Plan<'a, H>,
        mut observed: Vec<(RepoPath<'a>, FileStat)>,
    ) -> Result<()> {
        for (name, before) in self.names.iter().zip(&self.before) {
            observed.push((RepoPath::new(name)?, *before));
        }
        plan.displace(&self.names)?;
        plan.expect_removals(observed)
    }

    pub(super) fn save<H: HashKind>(
        &self,
        ctx: &Context<'_>,
        tree: &mut Worktree,
        plan: &fori_work::checkout::Plan<'_, H>,
    ) -> Result<()> {
        if plan.removals.is_empty() {
            return Ok(());
        }
        // Sparse cleanup only retires these entries, never reads their contents.
        // A multiply linked input also needs a safe descriptor pin at release.
        if plan.expected.len() != plan.removals.len()
            || plan.expected.iter().any(|f| {
                f.is_none_or(|f| {
                    f.nlink > 1
                        && !matches!(f.mode & 0o170000, 0o040000 | 0o100000 | 0o120000)
                        && !cfg!(target_os = "linux")
                })
            })
        {
            return Err(Error::unsupported("unobserved or linked special file in sparse cleanup"));
        }
        crate::restore::save_displaced(ctx, tree, plan, self.names.iter().map(Vec::as_slice))
    }

    pub(super) fn verify(&self, tree: &Worktree) -> Result<()> {
        for (name, before) in self.names.iter().zip(&self.before) {
            if tree.stat(RepoPath::new(name)?)? != Some(*before) {
                return Err(Error::invalid("ignored file changed during sparse checkout"));
            }
        }
        Ok(())
    }
}
