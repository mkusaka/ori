use crate::{Context, cat_file::Filter, revision};
use fori_core::{Error, Format, HashKind, ObjectKind, Result, Sha1, Sha256};
use fori_net::protocol::{BlobFilter, FilterPart};
use fori_repo::Ignore;

fn reserved(byte: u8) -> bool {
    byte <= b' ' || b"~`!@#$^&*()[]{}\\;'\",<>?".contains(&byte)
}

pub(super) fn trace_part(spec: &[u8]) {
    use std::fmt::Write;
    let mut encoded = String::new();
    for &b in spec {
        if reserved(b) || matches!(b, b'%' | b'+') || !b.is_ascii() {
            let _ = write!(encoded, "%{b:02x}");
        } else {
            encoded.push(char::from(b));
        }
    }
    crate::trace::legacy(format_args!("Add to combine filter-spec: {encoded}"));
}

#[derive(Default)]
pub(super) struct Rules {
    pub depth: Option<usize>,
    pub sparse: Vec<Ignore>,
    predicates: Vec<Filter>,
}

pub(crate) fn each_filter(spec: &[u8], mut visit: impl FnMut(&[u8]) -> Result<()>) -> Result<()> {
    fn parse(spec: &[u8], nesting: usize, visit: &mut dyn FnMut(&[u8]) -> Result<()>) -> Result<()> {
        if let Some(combined) = spec.strip_prefix(b"combine:") {
            if nesting >= 32 {
                return Err(Error::unsupported("filter nesting exceeds 32 levels"));
            }
            if combined.is_empty() {
                return Err(Error::invalid("expected something after combine:"));
            }
            for part in combined.split(|&b| b == b'+').filter(|part| !part.is_empty()) {
                if let Some(&byte) = part.iter().find(|&&b| reserved(b)) {
                    return Err(Error::invalid(format!("must escape char in sub-filter-spec: '{}'", char::from(byte))));
                }
                let mut bytes = Vec::new();
                let mut rest = part;
                while let Some((&b, tail)) = rest.split_first() {
                    rest = tail;
                    if b != b'%' {
                        bytes.push(b);
                        continue;
                    }
                    let Some((hex, tail)) = rest.split_first_chunk::<2>() else {
                        return Err(Error::invalid("invalid filter escape"));
                    };
                    let value = std::str::from_utf8(hex)
                        .ok()
                        .and_then(|s| u8::from_str_radix(s, 16).ok())
                        .filter(|&n| n != 0)
                        .ok_or_else(|| Error::invalid("invalid filter escape"))?;
                    bytes.push(value);
                    rest = tail;
                }
                parse(&bytes, nesting + 1, visit)?;
            }
            Ok(())
        } else {
            visit(spec)
        }
    }
    parse(spec, 0, &mut visit)
}

impl Rules {
    pub(super) fn add(&mut self, ctx: &Context<'_>, spec: &[u8]) -> Result<()> {
        each_filter(spec, |part| self.part(ctx, part))
    }

    fn part(&mut self, ctx: &Context<'_>, spec: &[u8]) -> Result<()> {
        for part in BlobFilter::parts(spec) {
            match part
                .map_err(|e| if spec.starts_with(b"tree:") { Error::invalid("expected 'tree:<depth>'") } else { e })?
            {
                FilterPart::Tree(n) => self.depth = Some(self.depth.map_or(n, |prior| prior.min(n))),
                FilterPart::Type(kind) => self.predicates.push(Filter::Type(kind)),
                FilterPart::BlobLimit(size) => self.predicates.push(Filter::BlobLimit(size)),
                FilterPart::Sparse(name) => self.sparse.push(match ctx.repo.layout.format {
                    Format::Sha1 => sparse::<Sha1>(ctx, name)?,
                    Format::Sha256 => sparse::<Sha256>(ctx, name)?,
                }),
            }
        }
        Ok(())
    }

    pub(super) fn accepts(&self, kind: ObjectKind, size: u64) -> bool {
        !self.predicates.iter().any(|f| f.excludes(kind, size))
    }

    // Type and blob predicates mark a tree seen on its first path even
    // when the depth predicate skipped it. Depth alone allows re-emission.
    pub(super) fn first_path(&self) -> bool {
        self.depth.is_some() && !self.predicates.is_empty()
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
