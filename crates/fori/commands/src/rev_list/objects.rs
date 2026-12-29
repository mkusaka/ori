use super::{Listing, output_error, ranges, revision};
use crate::{Context, cat_file::Filter};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_diff::TreeIter;
use fori_history::{Commit, History, Need, Page, Tag};
use fori_odb::ObjectStore;
use std::collections::HashSet;

struct Pending<H: HashKind> {
    item: fori_diff::Item<H>,
    name: std::ops::Range<usize>,
    base: usize,
    depth: usize,
}

pub(super) struct Objects<H: HashKind> {
    max_depth: usize,
    selection: Option<Filter>,
    pending: Vec<Pending<H>>,
    names_buf: Vec<u8>,
    seen: HashSet<Id<H>>,
    pub(super) roots: Vec<Id<H>>,
    tags: Vec<Id<H>>,
    path: Vec<u8>,
    paths: Vec<Vec<u8>>,
    patterns: Option<std::sync::Arc<fori_repo::Pathspec>>,
    bytes: Vec<u8>,
    names: bool,
    count: bool,
    total: usize,
}
impl<H: HashKind> Objects<H> {
    pub(super) fn prepare(
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        list: &Listing<'_>,
        negative: &[Id<H>],
        history: &mut History<'_, H>,
    ) -> Result<Self> {
        if list.sides && list.count {
            return Err(Error::invalid("marked counting and '--objects' cannot be used together"));
        }
        let mut result = Self {
            max_depth: usize::try_from(ctx.repo.config.integer("core.maxtreedepth", 2048)?)
                .map_err(|_| Error::invalid("exceeded maximum allowed tree depth"))?,
            selection: list.selection,
            pending: Vec::new(),
            names_buf: Vec::new(),
            seen: HashSet::new(),
            roots: Vec::new(),
            tags: Vec::new(),
            path: Vec::new(),
            paths: list.walk.paths.clone(),
            patterns: list.patterns.clone(),
            bytes: Vec::new(),
            names: !list.no_names,
            count: true,
            total: 0,
        };
        let mut buf = Vec::new();
        let mut inverted = false;
        for &arg in &list.revs {
            if arg == b"--not" {
                inverted = !inverted;
                continue;
            }
            // The commit walk peels range ends, but --objects must also
            // retain the tag objects named by the positive side(s).
            if !arg.starts_with(b":/")
                && !arg.starts_with(b"-")
                && let Some(at) = arg.windows(2).position(|p| p == b"..")
            {
                let (left, rest) = arg.split_at(at);
                let symmetric = rest.starts_with(b"...");
                let right = rest.get(if symmetric { 3 } else { 2 }..).unwrap_or_default();
                for (name, excluded) in [(left, inverted == symmetric), (right, inverted)] {
                    if !name.is_empty() {
                        result.tag_end(ctx, store, name, excluded, &mut buf)?;
                    }
                }
                continue;
            }
            if let Some(name) = arg.strip_prefix(b"^") {
                result.tag_end(ctx, store, name, !inverted, &mut buf)?;
                continue;
            }
            if inverted {
                continue;
            }
            match arg {
                b"--all" | b"--tags" => {
                    let refs = revision::refs::<H>(&ctx.repo.layout)?;
                    ranges::ref_pages(&*refs, b"refs/tags/", |page| {
                        for row in page.rows() {
                            result.tags.push(row.id);
                        }
                        Ok(())
                    })?;
                }
                _ if !arg.starts_with(b"-") && !arg.windows(2).any(|p| p == b"..") && !arg.starts_with(b":/") => {
                    result.tags.push(revision::resolve(ctx, arg)?.id)
                }
                _ => {}
            }
        }
        if !negative.is_empty() {
            let mut walk = history.walk(negative, Default::default())?;
            let mut page = Page::default();
            while walk.read_page(Need::Bodies, 64, &mut page)? {
                for (_, raw) in page.bodies() {
                    result.tree(store, Commit::<H>::parse(raw)?.tree, &mut buf)?;
                }
            }
        }
        result.total = 0;
        result.count = list.count || list.quiet;
        Ok(result)
    }
    fn tag_end(
        &mut self,
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        name: &[u8],
        excluded: bool,
        buf: &mut Vec<u8>,
    ) -> Result<()> {
        let mut id = revision::resolve::<H>(ctx, name)?.id;
        if !excluded {
            self.tags.push(id);
            return Ok(());
        }
        while !self.seen.contains(&id) && store.header(&id)?.0 == ObjectKind::Tag {
            self.seen.insert(id);
            store.read(&id, buf)?;
            id = Tag::<H>::parse(buf)?.target;
        }
        Ok(())
    }
    fn record(&mut self, id: Id<H>, kind: ObjectKind, size: u64) {
        if self.selection.is_some_and(|filter| filter.excludes(kind, size)) {
            return;
        }
        self.total = self.total.saturating_add(1);
        if !self.count {
            self.bytes.extend_from_slice(id.hex().as_bytes());
            if self.names {
                self.bytes.push(b' ');
                self.bytes.extend_from_slice(self.path.split(|&b| b == b'\n').next().unwrap_or_default());
            }
            self.bytes.push(b'\n');
        }
    }
    fn descend(&mut self, store: &ObjectStore<H>, id: Id<H>, depth: usize, buf: &mut Vec<u8>) -> Result<()> {
        if !self.seen.insert(id) {
            return Ok(());
        }
        if depth > self.max_depth {
            return Err(Error::invalid("exceeded maximum allowed tree depth"));
        }
        self.record(id, ObjectKind::Tree, 0);
        if store.read(&id, buf)? != ObjectKind::Tree {
            return Err(Error::corrupt("expected tree"));
        }
        // Keep siblings on a flat stack. No Rust recursion, and just one
        // reusable object buffer even when core.maxTreeDepth is very high.
        let first = self.pending.len();
        let base = self.path.len();
        for row in TreeIter::<H>::new(buf) {
            let e = row?;
            if e.item.mode == 0o160000 {
                continue;
            }
            let start = self.names_buf.len();
            self.names_buf.extend_from_slice(e.name);
            self.pending.push(Pending { item: e.item, name: start..self.names_buf.len(), base, depth });
        }
        if let Some(children) = self.pending.get_mut(first..) {
            children.reverse();
        }
        Ok(())
    }
    fn tree(&mut self, store: &ObjectStore<H>, id: Id<H>, buf: &mut Vec<u8>) -> Result<()> {
        self.path.clear();
        self.names_buf.clear();
        self.descend(store, id, 0, buf)?;
        while let Some(e) = self.pending.pop() {
            let base = e.base;
            self.path.truncate(base);
            if base != 0 {
                self.path.push(b'/');
            }
            self.path.extend_from_slice(self.names_buf.get(e.name.clone()).ok_or_else(|| Error::corrupt("tree name"))?);
            if self.names_buf.len() == e.name.end {
                self.names_buf.truncate(e.name.start);
            }
            if let Some(patterns) = &self.patterns
                && !patterns.matches(&self.path, None)?
            {
                self.path.truncate(base);
                continue;
            }
            if !self.paths.is_empty()
                && !self.paths.iter().any(|p| {
                    p.is_empty()
                        || p == &self.path
                        || self.path.strip_prefix(p.as_slice()).is_some_and(|tail| tail.starts_with(b"/"))
                        || e.item.mode == 0o040000
                            && p.strip_prefix(self.path.as_slice()).is_some_and(|tail| tail.starts_with(b"/"))
                })
            {
                self.path.truncate(base);
                continue;
            }
            if e.item.mode == 0o040000 {
                self.descend(store, e.item.id, e.depth.saturating_add(1), buf)?;
                continue;
            } else if self.seen.insert(e.item.id) {
                let size = match self.selection {
                    Some(Filter::BlobLimit(0)) => continue,
                    Some(Filter::BlobLimit(_)) => store.header(&e.item.id)?.1,
                    Some(Filter::Type(kind)) if kind != ObjectKind::Blob => continue,
                    _ if !store.contains(&e.item.id)? => return Err(Error::corrupt("missing blob")),
                    _ => 0,
                };
                self.record(e.item.id, ObjectKind::Blob, size);
            }
            self.path.truncate(base);
        }
        Ok(())
    }
    pub(super) fn finish(mut self, store: &ObjectStore<H>, ctx: &mut Context<'_>) -> Result<usize> {
        let mut buf = Vec::new();
        for mut id in std::mem::take(&mut self.tags) {
            while !self.seen.contains(&id) && store.header(&id)?.0 == ObjectKind::Tag {
                self.seen.insert(id);
                store.read(&id, &mut buf)?;
                let tag = Tag::<H>::parse(&buf)?;
                self.path.extend_from_slice(tag.name);
                self.record(id, ObjectKind::Tag, 0);
                self.path.clear();
                id = tag.target;
            }
        }
        for root in std::mem::take(&mut self.roots) {
            let result = self.tree(store, root, &mut buf);
            ctx.out.write_all(&self.bytes).map_err(output_error)?;
            result?;
            self.bytes.clear();
        }
        ctx.out.write_all(&self.bytes).map_err(output_error)?;
        Ok(self.total)
    }
}
