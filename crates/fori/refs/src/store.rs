use crate::{Peel, RefName};
use fori_core::{Error, HashKind, Id, Result};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Target<H: HashKind> {
    Direct(Id<H>, Peel<H>),
    Symbolic(Vec<u8>),
}

pub(crate) fn opened(path: &std::path::Path) {
    if let Some(send) = fori_core::trace::refs_sink() {
        let path = path.strip_prefix(std::env::current_dir().unwrap_or_default()).unwrap_or(path);
        let display = if path.as_os_str().is_empty() { std::path::Path::new(".") } else { path };
        send(format_args!("ref_store for {}", display.display()));
    }
}

pub(crate) fn observed<H: HashKind>(name: RefName<'_>, target: Option<Target<H>>, packed: bool) -> Option<Target<H>> {
    if let Some(send) = fori_core::trace::refs_sink() {
        let name = String::from_utf8_lossy(name.as_bytes());
        match &target {
            Some(Target::Symbolic(sym)) => send(format_args!(
                "read_raw_ref: {name}: {} (=> {}) type 1: 0",
                Id::<H>::null(),
                String::from_utf8_lossy(sym)
            )),
            Some(Target::Direct(id, _)) => {
                send(format_args!("read_raw_ref: {name}: {id} (=> {name}) type {}: 0", if packed { 2 } else { 0 }))
            }
            None => send(format_args!("read_raw_ref: {name}: -1 (errno 2)")),
        }
    }
    target
}

impl<H: HashKind> Target<H> {
    /// A loose ref read during discovery can be consumed without opening it again.
    pub fn from_discovery(name: RefName<'_>, raw: &[u8]) -> Result<Option<Self>> {
        Ok(observed(name, Some(crate::parse_loose(raw)?), false))
    }
}

pub(crate) fn prepared(_: &PreparedUpdate<'_>) {
    if let Some(send) = fori_core::trace::refs_sink() {
        send(format_args!("transaction_prepare: 0 \"\""));
    }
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
        fori_core::check_interrupt();
        let result = match self {
            Self::Files(p) => p.commit(),
            Self::Table(p) => p.commit(),
        };
        if let Some(send) = fori_core::trace::refs_sink() {
            send(format_args!("finish: {}", if result.is_ok() { 0 } else { -1 }));
        }
        result
    }
    /// A fatal input syntax error terminates the protocol without an abort
    /// notification. Still release all prepared resources through normal drop.
    pub fn discard_input(self) {
        match self {
            Self::Files(p) => p.discard_input(),
            Self::Table(p) => p.discard_input(),
        }
    }
    pub fn abort(self) {
        drop(self);
    }
}

pub type LogVisitor<'a, H> = dyn FnMut(&[u8], &crate::Reflog<H>) -> Result<()> + 'a;

pub trait RefStore<H: HashKind> {
    fn read_batch(&self, query: crate::Query<'_>, page: &mut crate::RefPage<H>) -> Result<crate::Next>;
    /// One ordered display scan. The consumer may take the page. Use read_batch
    /// instead when each continuation must observe a fresh generation.
    fn display_pages(&self, prefix: &[u8], consume: &mut dyn FnMut(&mut crate::RefPage<H>) -> Result<()>)
    -> Result<()>;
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
    /// Plan ordinary expiry from the image protected by the backend's writer locks.
    fn expire_log(&self, _name: RefName<'_>, _plan: &mut crate::LogPlanner<'_, H>) -> Result<()> {
        Err(Error::unsupported("locked reflog expiry"))
    }
    /// Also install the last retained log entry as the direct ref under the same lock.
    /// Empty logs and symbolic references leave the ref unchanged.
    fn prune_log_update(&self, name: RefName<'_>, cut: crate::LogCut<H>, rewrite: bool) -> Result<()>;
    fn reflog(&self, name: RefName<'_>) -> Result<crate::Reflog<H>>;
    /// Visit sorted logs for diagnostics. Publication and retirement callers
    /// must use the generation checks of their own read/lock protocol.
    fn display_reflogs(&self, visit: &mut LogVisitor<'_, H>) -> Result<()> {
        for name in self.reflog_names()? {
            let log = self.reflog(RefName::new(&name)?)?;
            visit(&name, &log)?;
        }
        Ok(())
    }
    /// Read a log for edit planning without accepting display-only redirects.
    fn reflog_for_edit(&self, name: RefName<'_>) -> Result<crate::Reflog<H>> {
        self.reflog(name)
    }
    /// Verify the newest entries, with expected IDs in chronological order.
    fn reflog_tail_mismatch(&self, name: RefName<'_>, expected: &[Id<H>]) -> Result<Option<Id<H>>> {
        let log = self.reflog_for_edit(name)?;
        let mut entries = log.checked_entries().rev();
        for &id in expected.iter().rev() {
            if entries.next().transpose()?.is_none_or(|entry| entry.new != id) {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }
    fn read(&self, name: RefName<'_>) -> Result<Option<Target<H>>>;
    /// Observe an edit destination before locking, with the writer's path restrictions.
    fn read_for_update(&self, name: RefName<'_>) -> Result<Option<Target<H>>> {
        self.read(name)
    }

    /// First raw child under any of these refs, excluding only exact planned
    /// removals. For writer preflight, never a substitute for locked checks.
    fn first_descendant(
        &self,
        _names: &[RefName<'_>],
        _removed: &std::collections::BTreeSet<&[u8]>,
    ) -> Result<Option<Vec<u8>>> {
        Err(Error::unsupported("raw reference descendant check"))
    }

    /// Raw presence in input order, including dangling symbolic refs. Unlike
    /// resolved candidate pages, a missing target does not mean a missing ref.
    fn present(&self, names: &[RefName<'_>]) -> Result<Vec<bool>> {
        names.iter().map(|&name| Ok(self.read(name)?.is_some())).collect()
    }

    fn resolve(&self, name: RefName<'_>) -> Result<Resolved<H>> {
        Resolved::follow(name, self.read(name)?, |next| self.read(next))
    }

    /// A single read-only query. Table stores can pin a stack and seek the
    /// relevant reference blocks rather than decoding its reflog history.
    fn resolve_for_display(&self, name: RefName<'_>) -> Result<Resolved<H>> {
        self.resolve(name)
    }
}

pub(crate) fn descendant_prefixes(names: &[RefName<'_>]) -> Result<Vec<Vec<u8>>> {
    let mut prefixes = Vec::with_capacity(names.len());
    for name in names {
        let bytes = name.as_bytes();
        if !bytes.starts_with(b"refs/") {
            return Err(Error::invalid("expected a reference under refs/"));
        }
        prefixes.push([bytes, b"/"].concat());
    }
    prefixes.sort_unstable();
    // Disjoint intervals allow one predecessor lookup per loose or packed key.
    prefixes.dedup_by(|next, previous| next.starts_with(previous));
    Ok(prefixes)
}

impl<H: HashKind> Resolved<H> {
    /// Continue from an already observed first record, counting that read
    /// towards SYMREF_MAXDEPTH. Keep the symbolic target as the owned name.
    pub fn follow(
        name: RefName<'_>,
        mut target: Option<Target<H>>,
        mut read: impl FnMut(RefName<'_>) -> Result<Option<Target<H>>>,
    ) -> Result<Self> {
        let mut current = None;
        for depth in 1..=5 {
            match target {
                Some(Target::Symbolic(next)) => {
                    if depth == 5 {
                        break;
                    }
                    target = read(RefName::new(&next)?)?;
                    current = Some(next);
                }
                terminal => {
                    let (id, peel) = match terminal {
                        Some(Target::Direct(id, peel)) => (Some(id), peel),
                        _ => (None, Peel::Unknown),
                    };
                    return Ok(Self { name: current.unwrap_or_else(|| name.as_bytes().to_vec()), id, peel });
                }
            }
        }
        Err(Error::corrupt("too many symbolic reference levels"))
    }
}
