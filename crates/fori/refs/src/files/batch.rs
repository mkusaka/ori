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
    Unresolved,
}
impl<H: HashKind> Pending<H> {
    fn emit(self, key: &[u8], packed: &PackedRefs<'_, H>, page: &mut RefPage<H>) -> Result<Next> {
        let lookup = |name: &[u8]| -> Result<Option<_>> { Ok(packed.get(RefName::new(name)?).map(|r| (r.id, r.peel))) };
        match self {
            Self::Direct(id, peel) => page.resolved(key, None, id, peel, false),
            Self::Packed => match lookup(key)? {
                Some((id, peel)) => page.resolved(key, None, id, peel, true),
                None => Ok(Next::Done),
            },
            Self::Alias { first, terminal, value } => {
                let last = terminal.as_deref().unwrap_or(&first);
                let result = match value {
                    Some(pair) => Some(pair),
                    None => lookup(last)?,
                };
                match result {
                    Some((id, peel)) => page.resolved(key, Some((&first, last)), id, peel, value.is_none()),
                    None => {
                        page.report_dangling(key);
                        Ok(Next::Done)
                    }
                }
            }
            Self::Unresolved => {
                // Retain the broken-name signal for integrity and publication checks.
                page.report_dangling(key);
                page.report_broken(key);
                Ok(Next::Done)
            }
            Self::Broken => {
                page.report_broken(key);
                Ok(Next::Done)
            }
        }
    }
}
impl<H: HashKind> Files<H> {
    pub(super) fn presence(
        &self,
        names: &[RefName<'_>],
        packed_image: impl FnOnce() -> Result<Vec<u8>>,
    ) -> Result<Vec<bool>> {
        // As with resolved candidates, a concurrent pack may prune loose refs
        // only after publishing their replacements. Read the packed image last.
        let mut missing = std::collections::HashSet::new();
        let mut values = Vec::with_capacity(names.len());
        for &name in names {
            let raw = self.read_loose(name)?;
            if raw.is_none() && name.split_scope().0 == Scope::Shared {
                missing.insert(name);
            }
            values.push(raw);
        }
        let data = (!missing.is_empty()).then(packed_image).transpose()?;
        let packed =
            PackedRefs::select(data.as_deref().unwrap_or_default(), Some(&self.common), |n| missing.contains(&n))?;
        Ok(names
            .iter()
            .zip(values)
            .map(|(&name, raw)| {
                let lookup = raw.is_none();
                let target = raw.or_else(|| packed.get(name).map(|r| Target::Direct(r.id, r.peel)));
                crate::store::observed(name, target, lookup).is_some()
            })
            .collect())
    }

    fn pending(&self, raw: Option<Target<H>>) -> Result<Pending<H>> {
        let first = match raw {
            Some(Target::Direct(id, peel)) => return Ok(Pending::Direct(id, peel)),
            None => return Ok(Pending::Broken),
            Some(Target::Symbolic(first)) => first,
        };
        let mut terminal: Option<Vec<u8>> = None;
        for _ in 0..4 {
            let name = RefName::new(terminal.as_deref().unwrap_or(&first))
                .map_err(|_| Error::corrupt("broken symbolic reference"))?;
            match loose(&self.path(name, false)?)? {
                Some(Target::Direct(id, peel)) => {
                    return Ok(Pending::Alias { first, terminal, value: Some((id, peel)) });
                }
                Some(Target::Symbolic(next)) => terminal = Some(next),
                None if name.split_scope().0 == Scope::Shared => {
                    return Ok(Pending::Alias { first, terminal, value: None });
                }
                None => return Ok(Pending::Unresolved),
            }
        }
        Ok(Pending::Unresolved)
    }
    pub(super) fn batch(&self, query: Query<'_>, page: &mut RefPage<H>) -> Result<Next> {
        self.observe(query, page, || self.packed())
    }
    pub(super) fn observe<B: std::ops::Deref<Target = [u8]>>(
        &self,
        query: Query<'_>,
        page: &mut RefPage<H>,
        packed_image: impl FnOnce() -> Result<B>,
    ) -> Result<Next> {
        page.clear(query);
        let (prefix, after) = match query {
            Query::Candidates(names) => return self.candidates(names, page, packed_image),
            Query::Prefix { prefix, after } => (prefix, after),
        };
        let mut names = Vec::new();
        let mut rows = Vec::new();
        let mut unresolved = false;
        let mut add = |name: &[u8], value| {
            if after.is_none_or(|a| name > a) {
                let start = names.len();
                names.extend_from_slice(name);
                let target = self.pending(value);
                unresolved |= matches!(target, Ok(Pending::Alias { value: None, .. }));
                rows.push((start..names.len(), target));
            }
        };
        if prefix.is_empty() && after.is_none_or(|last| last < b"refs/".as_slice()) {
            // Root refs are private to this worktree, even with shared packed refs.
            for file in
                fori_core::directory_names(&self.git).map_err(|e| Error::io("list root references", &self.git, e))?
            {
                let raw = file.as_encoded_bytes();
                if RefName::new(raw).is_ok_and(RefName::is_root) {
                    match loose(&self.git.join(&file)) {
                        Ok(Some(value)) => add(raw, Some(value)),
                        Ok(None) => (),
                        Err(e) if matches!(e.reason(), Reason::Corrupt(_)) => add(raw, None),
                        Err(e) => return Err(e),
                    }
                }
            }
        }
        self.visit(prefix, false, &mut add)?;
        if self.git != self.common {
            self.visit(prefix, true, &mut add)?;
        }
        rows.sort_unstable_by(|a, b| names.get(a.0.clone()).cmp(&names.get(b.0.clone())));
        let data = packed_image()?;
        // An absent namespace (usually refs/replace/) needs no merge. Still
        // observe the packed image last, even when no loose name matched.
        if rows.is_empty() && data.is_empty() {
            return Ok(Next::Done);
        }
        // An unresolved loose alias can point outside the prefix or behind the cursor.
        let records = if unresolved || (after.is_none() && matches!(prefix, b"" | b"refs/")) {
            PackedRefs::<H>::parse_in(&data, Some(&self.common))?
        } else {
            PackedRefs::<H>::select(&data, Some(&self.common), |name| {
                name.as_bytes().starts_with(prefix) && after.is_none_or(|a| name.as_bytes() > a)
            })?
        };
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
                if page.resolved(r.name.as_bytes(), None, r.id, r.peel, true)? == Next::More {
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
            if page.resolved(r.name.as_bytes(), None, r.id, r.peel, true)? == Next::More {
                return Ok(Next::More);
            }
        }
        Ok(Next::Done)
    }
    fn candidates<B: std::ops::Deref<Target = [u8]>>(
        &self,
        names: &[RefName<'_>],
        page: &mut RefPage<H>,
        packed_image: impl FnOnce() -> Result<B>,
    ) -> Result<Next> {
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
        let data = need_packed.then(packed_image).transpose()?;
        let packed = PackedRefs::parse_in(data.as_deref().unwrap_or_default(), Some(&self.common))?;
        for (name, row) in names.iter().zip(rows) {
            if row.emit(name.as_bytes(), &packed, page)? == Next::More {
                return Ok(Next::More);
            }
        }
        Ok(Next::Done)
    }
}

#[cfg(test)]
#[path = "../../tests/support/presence.rs"]
mod presence;

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    fn migration<H: HashKind>() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("fori-ref-migration-{}-{}", std::process::id(), H::LEN));
        fs::create_dir(&root)?;
        let store = Files::<H>::new(&root, &root);
        fs::create_dir_all(root.join("refs/heads"))?;
        fs::write(root.join("refs/heads/alias"), b"ref: refs/heads/x\n")?;
        let id = Id::<H>::parse("ab".repeat(H::LEN).as_bytes())?;
        let candidates = [RefName::new(b"refs/heads/missing")?, RefName::new(b"refs/heads/x")?];
        let mut page = RefPage::default();
        for query in [Query::Candidates(&candidates), Query::Prefix { prefix: b"refs/heads/alias", after: None }] {
            let x = root.join("refs/heads/x");
            fs::write(&x, format!("{}\n", id.hex().as_str()))?;
            let mut migrated = false;
            store.observe(query, &mut page, || {
                let old = store.packed()?;
                store.pack_refs(|_| Ok(None))?;
                migrated = true;
                Ok(old)
            })?;
            assert!(migrated && !x.exists());
            assert_eq!(page.rows().map(|r| r.id).collect::<Vec<_>>(), [id]);
            fs::remove_file(root.join("packed-refs"))?;
        }
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn pack_between_packed_snapshot_and_return_keeps_later_candidate_and_alias()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        migration::<fori_core::Sha1>()?;
        migration::<fori_core::Sha256>()
    }
}
