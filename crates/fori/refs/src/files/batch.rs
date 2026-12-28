use super::{Files, loose};
use crate::{Next, PackedRefs, Peel, Query, RefName, RefPage, Scope, Target};
use fori_core::{Error, HashKind, Id, Reason, Result};

// No packed lookup until every loose candidate and symbolic chain has been
// observed. A concurrent pack publishes the replacement before pruning.
enum Pending<H: HashKind> {
    Direct(Id<H>, Peel<H>),
    Packed,
    Alias { first: Vec<u8>, terminal: Option<Vec<u8>>, value: Option<(Id<H>, Peel<H>)> },
    Broken,
}
impl<H: HashKind> Pending<H> {
    fn emit(self, key: &[u8], packed: &PackedRefs<'_, H>, page: &mut RefPage<H>) -> Result<Next> {
        let lookup = |name: &[u8]| -> Result<Option<_>> { Ok(packed.get(RefName::new(name)?).map(|r| (r.id, r.peel))) };
        match self {
            Self::Direct(id, peel) => page.resolved(key, None, id, peel),
            Self::Packed => match lookup(key)? {
                Some((id, peel)) => page.resolved(key, None, id, peel),
                None => Ok(Next::Done),
            },
            Self::Alias { first, terminal, value } => {
                let result = match value {
                    Some(pair) => Some(pair),
                    None => lookup(terminal.as_deref().unwrap_or(&first))?,
                };
                match result {
                    Some((id, peel)) => page.resolved(key, Some(&first), id, peel),
                    None => Ok(Next::Done),
                }
            }
            Self::Broken => Ok(Next::Done),
        }
    }
}
impl<H: HashKind> Files<H> {
    fn pending(&self, raw: Option<Target<H>>) -> Result<Pending<H>> {
        let first = match raw {
            Some(Target::Direct(id, peel)) => return Ok(Pending::Direct(id, peel)),
            None => return Ok(Pending::Broken),
            Some(Target::Symbolic(first)) => first,
        };
        let mut terminal: Option<Vec<u8>> = None;
        for _ in 0..4 {
            let name = RefName::new(terminal.as_deref().unwrap_or(&first))?;
            match loose(&self.path(name, false)?)? {
                Some(Target::Direct(id, peel)) => {
                    return Ok(Pending::Alias { first, terminal: None, value: Some((id, peel)) });
                }
                Some(Target::Symbolic(next)) => terminal = Some(next),
                None if name.split_scope().0 == Scope::Shared => {
                    return Ok(Pending::Alias { first, terminal, value: None });
                }
                None => return Ok(Pending::Broken),
            }
        }
        Ok(Pending::Broken)
    }
    pub(super) fn batch(&self, query: Query<'_>, page: &mut RefPage<H>) -> Result<Next> {
        page.clear();
        let (prefix, after) = match query {
            Query::Candidates(names) => return self.candidates(names, page),
            Query::Prefix { prefix, after } => (prefix, after),
        };
        let mut names = Vec::new();
        let mut rows = Vec::new();
        let mut add = |name: &[u8], value| {
            if after.is_none_or(|a| name > a) {
                let start = names.len();
                names.extend_from_slice(name);
                rows.push((start..names.len(), self.pending(value)));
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
        for (span, target) in rows {
            let key = names.get(span).ok_or_else(|| Error::invalid("invalid reference span"))?;
            while let Some(r) = packed.next_if(|r| r.name.as_bytes() < key) {
                if page.resolved(r.name.as_bytes(), None, r.id, r.peel)? == Next::More {
                    return Ok(Next::More);
                }
            }
            packed.next_if(|r| r.name.as_bytes() == key);
            match target {
                Err(e) if e.is_not_found() || matches!(e.reason(), Reason::Corrupt(_)) => continue,
                raw => {
                    if raw?.emit(key, &records, page)? == Next::More {
                        return Ok(Next::More);
                    }
                }
            }
        }
        for r in packed {
            if page.resolved(r.name.as_bytes(), None, r.id, r.peel)? == Next::More {
                return Ok(Next::More);
            }
        }
        Ok(Next::Done)
    }
    fn candidates(&self, names: &[RefName<'_>], page: &mut RefPage<H>) -> Result<Next> {
        let mut rows = Vec::with_capacity(names.len());
        let mut need_packed = false;
        for &name in names {
            let raw = loose(&self.path(name, false)?)?;
            let pending = if raw.is_none() && name.split_scope().0 == Scope::Shared {
                Pending::Packed
            } else {
                self.pending(raw)?
            };
            need_packed |= matches!(pending, Pending::Packed | Pending::Alias { value: None, .. });
            rows.push(pending);
        }
        let data = if need_packed { self.packed()? } else { Vec::new() };
        let packed = PackedRefs::parse(&data)?;
        for (name, row) in names.iter().zip(rows) {
            if row.emit(name.as_bytes(), &packed, page)? == Next::More {
                return Ok(Next::More);
            }
        }
        Ok(Next::Done)
    }
}
