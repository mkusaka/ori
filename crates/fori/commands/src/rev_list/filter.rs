use crate::{Context, cat_file::Filter, revision};
use fori_core::{Error, Format, HashKind, ObjectKind, Result, Sha1, Sha256};
use fori_net::protocol::{BlobFilter, FilterPart};
use fori_repo::Ignore;

pub(super) fn trace_part(spec: &[u8]) {
    let encoded = fori_net::protocol::encode_filter_part(spec);
    crate::trace::legacy(format_args!("Add to combine filter-spec: {encoded}"));
}

#[derive(Default)]
pub(super) struct Rules {
    pub depth: Option<usize>,
    pub sparse: Vec<Ignore>,
    predicates: Vec<Filter>,
    parts: usize,
}

pub(crate) use fori_net::protocol::each_filter;

impl Rules {
    pub(super) fn add(&mut self, ctx: &Context<'_>, spec: &[u8]) -> Result<()> {
        each_filter(spec, |part| self.part(ctx, part))
    }

    fn part(&mut self, ctx: &Context<'_>, spec: &[u8]) -> Result<()> {
        for part in BlobFilter::parts(spec) {
            self.parts += 1;
            match part
                .map_err(|e| if spec.starts_with(b"tree:") { Error::invalid("expected 'tree:<depth>'") } else { e })?
            {
                FilterPart::Tree(n) => self.depth = Some(self.depth.map_or(n, |prior| prior.min(n))),
                FilterPart::Type(kind) => self.predicates.push(Filter::Type(kind)),
                FilterPart::BlobLimit(size) => self.predicates.push(Filter::BlobLimit(size)),
                FilterPart::Sparse(name) => self.sparse.push(match ctx.repo.layout.format {
                    Format::Sha1 => sparse::<Sha1>(ctx, &name)?,
                    Format::Sha256 => sparse::<Sha256>(ctx, &name)?,
                }),
            }
        }
        Ok(())
    }

    pub(super) fn combined(&self) -> bool {
        self.parts > 1
    }

    pub(super) fn accepts(&self, kind: ObjectKind, size: u64) -> bool {
        !self.predicates.iter().any(|f| f.excludes(kind, size))
    }

    // Type and blob predicates mark a tree seen on its first path even
    // when the depth predicate skipped it. Depth alone allows re-emission.
    pub(super) fn first_path(&self) -> bool {
        self.depth.is_some() && !self.predicates.is_empty()
    }

    // Git list-objects-filter.c: filter_object_type hides rows without reporting omissions.
    pub(super) fn omits_blob(&self, size: u64) -> bool {
        self.predicates.iter().any(|f| matches!(f, Filter::BlobLimit(limit) if size >= *limit))
    }

    pub(super) fn needs_size(&self) -> bool {
        self.predicates.iter().any(|f| matches!(f, Filter::BlobLimit(_)))
    }

    pub(super) fn matches(&self, path: &[u8]) -> bool {
        self.sparse.iter().all(|rules| {
            let mut name = path;
            loop {
                if let Some(rule) = rules.direct(name, name.len() != path.len()) {
                    return rule.ignored;
                }
                let Some(end) = name.iter().rposition(|&b| b == b'/') else { return false };
                name = &name[..end];
            }
        })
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
