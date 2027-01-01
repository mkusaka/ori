//! Decide whether the physical index is sufficient before opening any trees.
use super::{Context, Error, HashKind, Options, RepoPath, Result, Snapshot, normalize};
use crate::sparse_checkout::{Rules, expand_snapshot};
use fori_work::checkout::Worktree;

pub(super) struct Selection<H: HashKind> {
    pub(super) base: Snapshot<H>,
    pub(super) recollapse: Option<Rules>,
    pub(super) advise: bool,
}

pub(super) fn select<H: HashKind>(ctx: &Context<'_>, opts: &mut Options<'_>, patterns: bool) -> Result<Selection<H>> {
    let base = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let materialized =
        base.index.has_sparse_directories() && crate::sparse_checkout::materialized_directory(ctx, &base)?;
    let mut recollapse = base.sparse_rules(ctx, opts.sparse || patterns || materialized)?;
    let mut advise =
        recollapse.is_some() && (patterns || materialized) && crate::sparse_checkout::advise_expansion(ctx)?;
    if !materialized
        && !patterns
        && let Some(rules) = &recollapse
        && !opts.intent
        && let [original] = opts.paths.as_slice()
        && !ctx.repo.config.pathspec_defaults.icase()?
        && let Ok(name) = normalize(&ctx.repo.layout.prefix, original)
    {
        // --sparse permits touching excluded paths. A physical leaf or a
        // wholly included subtree never needs to expand its sparse siblings.
        if rules.covers_subtree(&name) {
            opts.rules = recollapse.take();
        } else if base.materialized(&name)? {
            recollapse = None;
        } else if let Some(parent) = collapsed_parent(&base, &name)? {
            let tree = Worktree::open(ctx.root()?, &ctx.repo.config)?;
            if tree.stat(parent)?.is_none() {
                // A skipped leaf alone cannot satisfy an explicit pathspec.
                // The missing directory proves that without walking its tree.
                if !opts.ignore_missing && !opts.refresh && !opts.renormalize {
                    let path = String::from_utf8_lossy(original);
                    return Err(Error::invalid(format!("pathspec '{path}' did not match any files")));
                }
            } else {
                advise = !ctx.repo.config.boolean("sparse.expectfilesoutsideofpatterns", false)?
                    && crate::advice(&ctx.repo.config, "advice.sparseindexexpanded")?;
            }
        }
    }
    let base = if recollapse.is_some() { expand_snapshot(ctx, base)?.0 } else { base };
    Ok(Selection { base, recollapse, advise })
}

fn collapsed_parent<'a, H: HashKind>(base: &Snapshot<H>, name: &'a [u8]) -> Result<Option<RepoPath<'a>>> {
    let mut cursor = base.index.cursor();
    for (i, _) in name.iter().enumerate().filter(|(_, b)| **b == b'/') {
        let dir = name.get(..=i).ok_or_else(|| Error::invalid("sparse path prefix"))?;
        if cursor.get(dir, 0)?.is_some_and(|e| e.mode == fori_diff::DIRECTORY) {
            return Ok(Some(RepoPath::new(name.split_at(i).0)?));
        }
    }
    Ok(None)
}
