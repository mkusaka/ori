use crate::{Peel, RefName};
use fori_core::{Error, HashKind, Id, Result};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Target<H: HashKind> {
    Direct(Id<H>, Peel<H>),
    Symbolic(Vec<u8>),
}

#[derive(Debug, Eq, PartialEq)]
pub struct Resolved<H: HashKind> {
    /// Terminal name, even when the branch is unborn.
    pub name: Vec<u8>,
    pub id: Option<Id<H>>,
    pub peel: Peel<H>,
}

pub type References<H> = BTreeMap<Vec<u8>, Target<H>>;

#[must_use = "dropping the transaction aborts it"]
pub enum PreparedUpdate<'a> {
    Files(crate::Prepared<'a>),
    Table(crate::TablePrepared<'a>),
}
impl PreparedUpdate<'_> {
    pub fn commit(self) -> Result<()> {
        match self {
            Self::Files(p) => p.commit(),
            Self::Table(p) => p.commit(),
        }
    }
    pub fn abort(self) {
        drop(self);
    }
}

pub(crate) fn live_refs<H: HashKind>(store: &impl RefStore<H>, mut refs: References<H>) -> Result<References<H>> {
    let mut failure = None;
    refs.retain(|name, target| {
        if let Target::Direct(id, _) = target {
            return !id.is_null();
        }
        match RefName::new(name).and_then(|name| store.resolve(name)) {
            Ok(resolved) => resolved.id.is_some_and(|id| !id.is_null()),
            Err(e) if e.is_not_found() || matches!(e.reason(), fori_core::Reason::Corrupt(_)) => false,
            Err(e) => {
                failure = Some(e);
                false
            }
        }
    });
    if let Some(e) = failure {
        return Err(e);
    }
    Ok(refs)
}

pub trait RefStore<H: HashKind> {
    fn read_batch(&self, query: crate::Query<'_>, page: &mut crate::RefPage<H>) -> Result<crate::Next>;
    fn prepare<'a>(&self, tx: crate::Transaction<'a, H>) -> Result<PreparedUpdate<'a>>;
    fn reflog(&self, name: RefName<'_>) -> Result<crate::Reflog<H>>;
    fn read(&self, name: RefName<'_>) -> Result<Option<Target<H>>>;
    /// Ordered live references under refs/, retaining symbolic target names.
    fn scan(&self, prefix: &[u8]) -> Result<References<H>>;

    fn resolve(&self, name: RefName<'_>) -> Result<Resolved<H>> {
        let mut current = name.as_bytes().to_vec();
        // Git counts the final direct read towards SYMREF_MAXDEPTH.
        for _ in 0..5 {
            match self.read(RefName::new(&current)?)? {
                Some(Target::Symbolic(next)) => current = next,
                Some(Target::Direct(id, peel)) => return Ok(Resolved { name: current, id: Some(id), peel }),
                None => return Ok(Resolved { name: current, id: None, peel: Peel::Unknown }),
            }
        }
        Err(Error::corrupt("too many symbolic reference levels"))
    }
}
