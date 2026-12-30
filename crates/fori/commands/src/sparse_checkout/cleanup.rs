use super::{Matcher, Rules};
use crate::{Context, stage::Snapshot};
use fori_core::{Error, HashKind, Id, ObjectKind, RepoPath, Result, Sha256, hash_object};
use fori_repo::{DiscoverOptions, Ignore, Repository, Scope};
use fori_work::{FileStat, checkout::Worktree};
use std::{collections::BTreeMap, io::Write};

pub(super) fn current_repo(ctx: &Context<'_>) -> Result<Repository> {
    let layout = &ctx.repo.layout;
    let options = DiscoverOptions {
        git_dir: Some(&layout.git_dir),
        worktree: layout.worktree.as_deref(),
        overrides: &ctx.overrides,
    };
    let fresh = Repository::discover_with(&ctx.cwd, &options)?;
    if fresh.layout.common_dir != layout.common_dir
        || fresh.layout.index_file != layout.index_file
        || fresh.config.boolean("core.ignorecase", false)? != ctx.repo.config.boolean("core.ignorecase", false)?
    {
        return Err(Error::invalid("repository settings changed during sparse checkout"));
    }
    Ok(fresh)
}

fn exclusions(repo: &Repository, sources: &mut Vec<(Scope, Id<Sha256>)>) -> Result<Ignore> {
    Ignore::open_with(repo, |scope, _, bytes| {
        sources.push((scope, hash_object(ObjectKind::Blob, bytes)?));
        Ok(())
    })
}

fn fingerprint(data: Option<&[u8]>) -> Result<Option<Id<Sha256>>> {
    data.map(|bytes| hash_object(ObjectKind::Blob, bytes)).transpose()
}

#[derive(Default)]
pub(super) struct Cleanup {
    pub(super) names: Vec<Vec<u8>>,
    pub(super) before: Vec<FileStat>,
    pub(super) warnings: Vec<u8>,
    sources: Vec<(Scope, Id<Sha256>)>,
    layers: BTreeMap<Vec<u8>, (Option<Id<Sha256>>, bool)>,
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
            let mut layers = BTreeMap::new();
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
                        ignore = Some(exclusions(&ctx.repo, &mut result.sources)?);
                    }
                    let global = ignore.as_ref().ok_or_else(|| Error::invalid("missing ignore rules"))?;
                    if !tree.ignored_with(global, name, false, |base, data| {
                        let digest = fingerprint(data)?;
                        if let Some((previous, _)) = layers.get(base).or_else(|| result.layers.get(base)) {
                            if *previous != digest {
                                return Err(Error::invalid("ignore rules changed during sparse checkout"));
                            }
                        } else {
                            let inside = base == root.as_bytes() || base.starts_with(dir);
                            layers.insert(base.to_vec(), (digest, inside));
                        }
                        Ok(())
                    })? {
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
                result.layers.extend(layers);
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

    pub(super) fn verify_exclusions(&self, ctx: &Context<'_>, tree: &Worktree, removed: bool) -> Result<()> {
        if self.layers.is_empty() {
            return Ok(());
        }
        let fresh = current_repo(ctx)?;
        let changed = || Error::invalid("ignore rules changed during sparse checkout");
        if fresh.config.raw("core.excludesfile") != ctx.repo.config.raw("core.excludesfile") {
            return Err(changed());
        }
        let mut sources = Vec::new();
        exclusions(&fresh, &mut sources)?;
        if sources != self.sources {
            return Err(changed());
        }
        // Ignore files inside retired directories moved with their siblings.
        for (base, &(digest, inside)) in &self.layers {
            let expected = if removed && inside { None } else { digest };
            if fingerprint(tree.ignore_file(base)?.as_deref())? != expected {
                return Err(changed());
            }
        }
        Ok(())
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
