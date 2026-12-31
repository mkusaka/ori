use super::{Context, Error, HashKind, Id, Matches, Result, Search, Snapshot, Source, revision};
use crate::{
    effects::claim::Claimed,
    submodule::children::{Children, check_refresh},
    transfer::{promisor, receive},
};
use fori_odb::{ObjectStore, ReceivedPack, StoreOptions};
use fori_repo::Repository;

pub(super) struct Revision<'a, H: HashKind> {
    pub id: Id<H>,
    pub prefix: &'a [u8],
    pub active: &'a [u8],
    pub pending: &'a mut Vec<Pending<H>>,
}

pub(crate) struct Download<H: HashKind> {
    pack: ReceivedPack<H>,
    scratch: Claimed,
}

pub(super) struct Pending<H: HashKind> {
    pub repo: Option<Repository>,
    pub download: Download<H>,
}

impl<H: HashKind> Pending<H> {
    pub(super) fn publish(self, parent: &Context<'_>) -> Result<()> {
        let mut sink = std::io::sink();
        if let Some(repo) = self.repo {
            let cwd = repo.layout.worktree.clone().ok_or_else(|| Error::invalid("no promisor worktree"))?;
            let child = Context {
                repo,
                cwd,
                out: &mut sink,
                optional_locks: false,
                overrides: parent.overrides.clone(),
                git_dir: None,
                storage: Default::default(),
                author_env: None,
                paging: false,
            };
            self.download.install(&child)
        } else {
            self.download.install(parent)
        }
    }
}

impl<H: HashKind> Download<H> {
    pub(crate) fn stage(ctx: &Context<'_>, store: &mut ObjectStore<H>, wants: Vec<Id<H>>) -> Result<Self> {
        let scratch = Claimed::scratch(ctx.repo.layout.worktree.as_deref())?;
        scratch.packs()?;
        let opts =
            StoreOptions { alternates: store.dirs().map(std::path::Path::to_owned).collect(), ..Default::default() };
        let staged = ObjectStore::open(scratch.path(), &opts)?;
        let pack =
            promisor::download(ctx, &staged, wants)?.ok_or_else(|| Error::invalid("missing promised objects"))?;
        *store = ObjectStore::open(scratch.path(), &opts)?;
        Ok(Self { pack, scratch })
    }

    pub(crate) fn install(self, ctx: &Context<'_>) -> Result<()> {
        let store = ctx.objects::<H>()?;
        let mut opts = receive::options::<H>(ctx, false)?;
        opts.missing_blobs();
        let pack = &self.pack;
        let path = self.scratch.path().join("pack").join(format!("pack-{}.pack", pack.checksum));
        receive::install_staged(&opts, &store, pack, &path)?;
        Ok(())
    }
}

impl<H: HashKind> Search<'_, H> {
    // No persistent changes if a later child refuses its pathspec, driver,
    // repository layout or remote. Search against the staged pack first.
    pub(super) fn promises(
        &mut self,
        ctx: &Context<'_>,
        ids: &[Id<H>],
        links: &[(usize, Vec<u8>)],
    ) -> Result<Option<Download<H>>> {
        if !crate::submodule::children::partial(self.repo) {
            return Ok(None);
        }
        let mut present = Vec::new();
        self.store.probe(ids, &mut present)?;
        let wants: Vec<_> = ids
            .iter()
            .zip(present)
            .enumerate()
            .filter_map(|(i, (&id, found))| {
                (!found && links.binary_search_by_key(&i, |link| link.0).is_err()).then_some(id)
            })
            .collect();
        if wants.is_empty() {
            return Ok(None);
        }
        Download::stage(ctx, &mut self.store, wants).map(Some)
    }
}

impl<H: HashKind> Search<'_, H> {
    pub(super) fn work(
        &self,
        ctx: &Context<'_>,
        out: &mut Matches,
        converters: Option<&super::Converters>,
    ) -> Result<()> {
        if self.opts.source == Source::Directory {
            return self.directory(&ctx.cwd, out);
        }
        let snapshot = Snapshot::<H>::read_for_diff(&self.repo.layout.index_file)?;
        let image = &snapshot.index;
        let mut assumed = None;
        let mut entries = image.slots().map(|slot| {
            let mut entry = image.entry(slot)?;
            if self.opts.source == Source::Work && entry.flags.assume_valid && entry.mode & 0o170000 == 0o100000 {
                let map = match &assumed {
                    Some(map) => map,
                    None => assumed.insert(crate::ranges::replacements::<H>(ctx)?),
                };
                entry.id = map.resolve(entry.id)?;
            }
            Ok(entry)
        });
        if !self.opts.recurse {
            return self.index(image, entries, out, converters);
        }
        let mut children = None;
        loop {
            // Keep index order, including when a pathspec matches only a descendant.
            let mut link = None;
            let run = entries.by_ref().map_while(|entry| match entry {
                Ok(e) if e.mode == 0o160000 && e.stage == 0 => {
                    link = Some(e.path);
                    None
                }
                other => Some(other),
            });
            self.index(image, run, out, converters)?;
            let Some(path) = link else { return Ok(()) };
            if self.paths.needs_attributes() && !self.selector(image)?(path, &mut Vec::new())? {
                continue;
            }
            if children.is_none() {
                children = Some(Children::active(ctx, &snapshot)?);
            }
            if let Some(children) = &children {
                self.child(ctx, children, path, None, out)?;
            }
        }
    }

    pub(super) fn child(
        &self,
        ctx: &Context<'_>,
        children: &Children,
        path: &[u8],
        tree: Option<Revision<'_, H>>,
        out: &mut Matches,
    ) -> Result<()> {
        if self.depth >= 32 {
            return Err(Error::unsupported("deep submodule grep"));
        }
        let checkout = tree.as_ref().map_or(path, |rev| rev.active);
        let mut sink = std::io::sink();
        let Some(child) = children.open(ctx, checkout, &mut sink)? else { return Ok(()) };
        let mut base = self.base.to_vec();
        base.extend_from_slice(path);
        base.push(b'/');
        let mut nested = Search::<H> {
            repo: &child.repo,
            store: child.objects()?,
            replacements: super::replacements(&child, self.opts)?,
            base: &base,
            depth: self.depth + 1,
            ..*self
        };
        match tree {
            Some(rev) => {
                if crate::submodule::children::partial(&child.repo) {
                    check_refresh(&ctx.repo, &child.repo, checkout)?;
                }
                let tree = revision::tree(&nested.store, nested.replacements.resolve(rev.id)?, &mut Vec::new())?;
                if let Some(download) = nested.tree(&child, tree, rev.prefix, out, rev.pending)? {
                    rev.pending.push(Pending { repo: Some(child.repo), download });
                }
                Ok(())
            }
            None if self.opts.textconv => nested.converted(&child, out, &[]),
            None => nested.work(&child, out, None),
        }
    }
}
