use crate::{Context, cat_file::Filter, revision};
use fori_core::{Error, Format, HashKind, ObjectKind, Result, Sha1, Sha256};
use fori_net::protocol::{BlobFilter, FilterPart};
use fori_repo::Ignore;

#[derive(Default)]
pub(super) struct Filters {
    depth: Option<usize>,
    predicates: Vec<Filter>,
    patterns: Vec<Ignore>,
    non_cone: bool,
    cone: bool,
}

impl Filters {
    pub(super) fn add(&mut self, ctx: &Context<'_>, raw: &[u8]) -> Result<()> {
        for part in BlobFilter::parts(raw) {
            match part? {
                FilterPart::Tree(n) => self.depth = Some(self.depth.map_or(n, |old| old.min(n))),
                FilterPart::Type(kind) => self.predicates.push(Filter::Type(kind)),
                FilterPart::BlobLimit(n) => self.predicates.push(Filter::BlobLimit(n)),
                FilterPart::Sparse(spec) => self.add_patterns(ctx, &spec)?,
            }
        }
        Ok(())
    }

    fn add_patterns(&mut self, ctx: &Context<'_>, spec: &[u8]) -> Result<()> {
        let data = match ctx.repo.layout.format {
            Format::Sha1 => patterns::<Sha1>(ctx, spec)?,
            Format::Sha256 => patterns::<Sha256>(ctx, spec)?,
        };
        self.non_cone |= data.split(|&b| b == b'\n').any(|line| {
            !matches!(line, b"" | b"/*" | b"!/*/")
                && !(line.starts_with(b"/") && line.ends_with(b"/") && !line.iter().any(|b| b"*?[\\".contains(b)))
        });
        let mut rules = Ignore::new(ctx.repo.config.boolean("core.ignorecase", false)?);
        rules.push(b"", Default::default(), &data);
        self.patterns.push(rules);
        Ok(())
    }

    pub(super) fn path_walk(&mut self) -> Result<()> {
        if self.non_cone || self.patterns.len() > 1 {
            return Err(Error::unsupported("complex sparse path walk"));
        }
        self.cone = self.sparse();
        Ok(())
    }

    pub(super) fn blobless(&self) -> bool {
        self.depth.is_none() && !self.sparse() && matches!(self.predicates.as_slice(), [Filter::BlobLimit(0)])
    }

    pub(super) fn sparse(&self) -> bool {
        !self.patterns.is_empty()
    }

    // Type and size predicates mark each object seen on the first path,
    // even if a simultaneous tree-depth predicate omits that occurrence.
    pub(super) fn first_path(&self) -> bool {
        self.depth.is_some() && !self.predicates.is_empty()
    }

    pub(super) fn within(&self, depth: usize) -> bool {
        self.depth.is_none_or(|limit| depth < limit)
    }

    pub(super) fn accepts(&self, kind: ObjectKind, size: u64) -> bool {
        !self.predicates.iter().any(|f| f.excludes(kind, size))
    }

    pub(super) fn needs_size(&self) -> bool {
        self.predicates.iter().any(|p| matches!(p, Filter::BlobLimit(_)))
    }

    pub(super) fn matches(&self, path: &[u8]) -> bool {
        if self.cone && !path.contains(&b'/') {
            return true;
        }
        self.patterns.iter().all(|rules| {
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

fn patterns<H: HashKind>(ctx: &Context<'_>, spec: &[u8]) -> Result<Vec<u8>> {
    let store = ctx.objects::<H>()?;
    let id = revision::resolve_in(ctx, spec, &store)
        .map_err(|error| match error.reason() {
            fori_core::Reason::Invalid(_) | fori_core::Reason::Missing(_) => {
                Error::invalid(format!("unable to access sparse blob in '{}'", String::from_utf8_lossy(spec)))
            }
            _ => error,
        })?
        .id;
    let mut data = Vec::new();
    if store.read(&id, &mut data)? != ObjectKind::Blob {
        return Err(Error::invalid(format!("unable to parse sparse filter data in {}", String::from_utf8_lossy(spec))));
    }
    Ok(data)
}
