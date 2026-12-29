use crate::{Peel, RefName};
use fori_core::{Error, HashKind, Id, Result};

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

/// A rejected row in a non-atomic fetch. Other rows retain their locks.
#[derive(Debug, Eq, PartialEq)]
pub enum Rejection {
    Locked(std::path::PathBuf),
    NameConflict(Vec<u8>),
}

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

pub trait RefStore<H: HashKind> {
    fn read_batch(&self, query: crate::Query<'_>, page: &mut crate::RefPage<H>) -> Result<crate::Next>;
    fn prepare<'a>(&self, tx: crate::Transaction<'a, H>) -> Result<PreparedUpdate<'a>>;
    /// Non-atomic fetch may reject individual locked direct destinations.
    /// A stack-wide lock failure still rejects the whole transaction.
    fn prepare_partial<'a>(&self, tx: crate::Transaction<'a, H>) -> Result<(PreparedUpdate<'a>, Vec<Rejection>)> {
        Ok((self.prepare(tx)?, Vec::new()))
    }
    /// Sorted log names for this worktree and the shared store, independent of live refs.
    fn reflog_names(&self) -> Result<Vec<Vec<u8>>>;
    fn reflog_exists(&self, name: RefName<'_>) -> Result<bool>;
    fn prune_log(&self, name: RefName<'_>, cut: crate::LogCut<H>, rewrite: bool) -> Result<()>;
    /// Also install the last retained log entry as the direct ref under the same lock.
    /// Empty logs and symbolic references leave the ref unchanged.
    fn prune_log_update(&self, name: RefName<'_>, cut: crate::LogCut<H>, rewrite: bool) -> Result<()>;
    fn reflog(&self, name: RefName<'_>) -> Result<crate::Reflog<H>>;
    fn read(&self, name: RefName<'_>) -> Result<Option<Target<H>>>;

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
