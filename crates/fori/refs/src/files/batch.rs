use super::{Files, loose};
use crate::{Next, PackedRefs, Query, RefName, RefPage, Scope, Target};
use fori_core::{Error, HashKind, Result};

impl<H: HashKind> Files<H> {
    pub(super) fn batch(&self, query: Query<'_>, page: &mut RefPage<H>) -> Result<Next> {
        page.clear();
        let bytes = std::cell::OnceCell::new();
        let mut packed = None;
        let lookup = |name: RefName<'_>| {
            let raw = loose(&self.path(name, false)?)?;
            if raw.is_some() || name.split_scope().0 != Scope::Shared {
                return Ok(raw);
            }
            if packed.is_none() {
                let data = bytes.get_or_init({
                    let data = self.packed()?;
                    || data
                });
                packed = Some(PackedRefs::<H>::parse(data)?);
            }
            Ok(packed.as_ref().and_then(|p| p.get(name)).map(|r| Target::Direct(r.id, r.peel)))
        };
        let (prefix, after) = match query {
            Query::Candidates(names) => return page.candidates(names, lookup),
            Query::Prefix { prefix, after } => (prefix, after),
        };
        // Collect loose names first: a concurrent pack publishes before pruning.
        let mut names = Vec::new();
        let mut rows = Vec::new();
        let mut add = |name: &[u8], value| {
            if after.is_none_or(|a| name > a) {
                let start = names.len();
                names.extend_from_slice(name);
                rows.push((start..names.len(), value));
            }
        };
        self.visit(prefix, false, &mut add)?;
        if self.git != self.common {
            self.visit(prefix, true, &mut add)?;
        }
        rows.sort_unstable_by(|a, b| names.get(a.0.clone()).cmp(&names.get(b.0.clone())));
        let data = self.packed()?;
        let records = PackedRefs::<H>::parse(&data)?;
        let mut packed = records
            .scan(prefix)
            .filter(|r| {
                r.name.split_scope().0 == Scope::Shared
                    && r.name.as_bytes().starts_with(b"refs/")
                    && after.is_none_or(|a| r.name.as_bytes() > a)
            })
            .peekable();
        let mut lookup = |name: RefName<'_>| {
            let raw = loose(&self.path(name, false)?)?;
            if raw.is_some() || name.split_scope().0 != Scope::Shared {
                return Ok(raw);
            }
            Ok(records.get(name).map(|r| Target::Direct(r.id, r.peel)))
        };
        for (span, target) in rows {
            let key = names.get(span).ok_or_else(|| Error::invalid("invalid reference span"))?;
            while let Some(r) = packed.next_if(|r| r.name.as_bytes() < key) {
                if page.push(r.name.as_bytes(), &Target::Direct(r.id, r.peel), &mut lookup)? == Next::More {
                    return Ok(Next::More);
                }
            }
            packed.next_if(|r| r.name.as_bytes() == key);
            if let Some(raw) = target
                && page.push(key, &raw, &mut lookup)? == Next::More
            {
                return Ok(Next::More);
            }
        }
        for r in packed {
            if page.push(r.name.as_bytes(), &Target::Direct(r.id, r.peel), &mut lookup)? == Next::More {
                return Ok(Next::More);
            }
        }
        Ok(Next::Done)
    }
}
