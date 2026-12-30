use super::omitted::Omitted;
use crate::{Context, cat_file::Filter, revision};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256};
use fori_net::protocol::{BlobFilter, FilterPart};
use fori_repo::Ignore;
use std::collections::HashSet;

pub(super) fn trace_part(spec: &[u8]) {
    let encoded = fori_net::protocol::encode_filter_part(spec);
    crate::trace::legacy(format_args!("Add to combine filter-spec: {encoded}"));
}

enum Rule {
    Tree(usize),
    Sparse(Ignore),
    Predicate(Filter),
}

#[derive(Default)]
pub(super) struct Rules {
    parts: Vec<Rule>,
    combined: bool,
}

pub(crate) use fori_net::protocol::each_filter;

impl Rules {
    pub(super) fn add(&mut self, ctx: &Context<'_>, spec: &[u8]) -> Result<()> {
        self.combined |= !self.parts.is_empty() || spec.starts_with(b"combine:");
        each_filter(spec, |part| self.part(ctx, part))
    }

    fn part(&mut self, ctx: &Context<'_>, spec: &[u8]) -> Result<()> {
        for part in BlobFilter::parts(spec) {
            self.parts.push(
                match part.map_err(|e| {
                    if spec.starts_with(b"tree:") { Error::invalid("expected 'tree:<depth>'") } else { e }
                })? {
                    FilterPart::Tree(n) => Rule::Tree(n),
                    FilterPart::Type(kind) => Rule::Predicate(Filter::Type(kind)),
                    FilterPart::BlobLimit(size) => Rule::Predicate(Filter::BlobLimit(size)),
                    FilterPart::Sparse(name) => Rule::Sparse(match ctx.repo.layout.format {
                        Format::Sha1 => sparse::<Sha1>(ctx, &name)?,
                        Format::Sha256 => sparse::<Sha256>(ctx, &name)?,
                    }),
                },
            );
        }
        Ok(())
    }

    pub(super) fn bitmap(&self) -> bool {
        let mut depth = None;
        for part in &self.parts {
            match part {
                Rule::Tree(n) => depth = Some(depth.map_or(*n, |prior: usize| prior.min(*n))),
                Rule::Sparse(_) => return false,
                Rule::Predicate(_) => (),
            }
        }
        depth.unwrap_or(0) == 0
    }

    pub(super) fn activate<H: HashKind>(self, print: bool) -> Selection<H> {
        let combined = self.combined;
        let sparse = self.parts.iter().filter(|p| matches!(p, Rule::Sparse(_))).count();
        let paths = sparse != 0 || self.parts.iter().any(|p| matches!(p, Rule::Tree(_)));
        let parts = self
            .parts
            .into_iter()
            .map(|rule| Part {
                rule,
                seen: HashSet::new(),
                skip_below: None,
                omitted: print.then(if combined { Omitted::subfilter } else { Omitted::new }),
            })
            .collect();
        Selection { parts, combined, sparse, paths, provided: false, root: 0 }
    }
}

pub(super) struct Selection<H: HashKind> {
    parts: Vec<Part<H>>,
    pub sparse: usize,
    pub paths: bool,
    combined: bool,
    provided: bool,
    root: usize,
}

// Git list-objects-filter.c:process_subfilter keeps seen, omitted and skipped
// subtrees independent. Only the final show decision is an intersection.
struct Part<H: HashKind> {
    rule: Rule,
    seen: HashSet<Id<H>>,
    skip_below: Option<usize>,
    omitted: Option<Omitted<H>>,
}

impl<H: HashKind> Part<H> {
    fn skipped(&mut self, depth: usize) -> bool {
        if self.skip_below.is_some_and(|limit| depth > limit) {
            return true;
        }
        self.skip_below = None;
        false
    }
}

impl<H: HashKind> Selection<H> {
    pub(super) fn accepts(&self, kind: ObjectKind) -> bool {
        self.parts.iter().all(|p| !matches!(p.rule, Rule::Predicate(Filter::Type(want)) if want != kind))
    }

    pub(super) fn start(&mut self, path: &[u8], provided: bool) {
        // No ancestor above a named root entered the sparse filter's directory stack.
        self.root = if provided { path.len() } else { path.iter().rposition(|&b| b == b'/').unwrap_or(0) };
        self.provided = provided;
        for part in &mut self.parts {
            part.skip_below = None;
        }
    }

    pub(super) fn depth(&self, depth: usize) -> usize {
        depth.saturating_sub(usize::from(self.provided))
    }

    pub(super) fn tree(&mut self, id: Id<H>, depth: usize, previous: Option<usize>) -> (bool, bool) {
        // Sparse rules share Git's FILTER_SHOWN_BUT_REVISIT mark on the tree.
        let mut show = self.sparse < 2;
        let mut descend = self.parts.is_empty();
        for part in &mut self.parts {
            if part.skipped(depth) {
                show = false;
                continue;
            }
            let mut skip = false;
            match part.rule {
                Rule::Tree(limit) => {
                    if previous.is_some_and(|best| best <= depth) {
                        show = false;
                        skip = true;
                    } else if depth >= limit {
                        show = false;
                        skip = part.omitted.as_ref().is_none_or(|ids| ids.contains(&id));
                        if let Some(ids) = &mut part.omitted {
                            ids.insert(id);
                        }
                    } else if let Some(ids) = &mut part.omitted {
                        ids.remove(&id);
                    }
                }
                Rule::Predicate(Filter::Type(ObjectKind::Commit | ObjectKind::Tag)) => {
                    show = false;
                    skip = true;
                }
                Rule::Sparse(_) | Rule::Predicate(_) => show &= previous.is_none(),
            }
            if skip {
                part.skip_below = Some(depth);
            } else {
                descend = true;
            }
        }
        (show && self.accepts(ObjectKind::Tree), descend)
    }

    pub(super) fn blob(
        &mut self,
        id: Id<H>,
        depth: usize,
        path: &[u8],
        mut size: impl FnMut() -> Result<Option<u64>>,
    ) -> Result<bool> {
        let mut show = true;
        for part in &mut self.parts {
            if part.skipped(depth) || part.seen.contains(&id) {
                show = false;
                continue;
            }
            let include = match &part.rule {
                Rule::Tree(limit) => depth < *limit,
                Rule::Sparse(rules) => matches(rules, path, self.root),
                Rule::Predicate(Filter::Type(want)) => *want == ObjectKind::Blob,
                Rule::Predicate(Filter::BlobLimit(0)) => false,
                Rule::Predicate(Filter::BlobLimit(limit)) => size()?.is_none_or(|n| n < *limit),
            };
            if self.combined && (include || matches!(part.rule, Rule::Predicate(_))) {
                part.seen.insert(id);
            }
            if let Some(ids) = &mut part.omitted {
                if include {
                    ids.remove(&id);
                } else if !matches!(part.rule, Rule::Predicate(Filter::Type(_))) {
                    ids.insert(id);
                }
            }
            show &= include;
        }
        Ok(show)
    }

    pub(super) fn omissions(mut self) -> Option<Omitted<H>> {
        if !self.combined {
            return self.parts.pop()?.omitted;
        }
        let mut union = Omitted::new();
        for part in self.parts {
            for &id in part.omitted?.iter() {
                union.insert(id);
            }
        }
        Some(union)
    }
}

fn matches(rules: &Ignore, path: &[u8], root: usize) -> bool {
    let mut name = path;
    loop {
        if let Some(rule) = rules.direct(name, name.len() != path.len()) {
            return rule.ignored;
        }
        let Some(end) = name.iter().rposition(|&b| b == b'/') else { return false };
        if end <= root {
            return false;
        }
        name = &name[..end];
    }
}

fn sparse<H: HashKind>(ctx: &Context<'_>, name: &[u8]) -> Result<Ignore> {
    let store = ctx.objects::<H>()?;
    let id = revision::resolve_in(ctx, name, &store)?.id;
    let mut data = Vec::new();
    if store.read(&id, &mut data)? != ObjectKind::Blob {
        return Err(Error::invalid("sparse filter requires a blob"));
    }
    let mut rules = Ignore::new(ctx.repo.config.boolean("core.ignorecase", false)?);
    rules.push(b"", Default::default(), &data);
    Ok(rules)
}
