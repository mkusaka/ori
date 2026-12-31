use super::outgoing::Order;
use super::{Fsck, HashKind, Id, Item, ObjectKind, Resolver, Result, invalid};
use fori_core::{Error, Reason};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Ord, PartialOrd, Eq, PartialEq)]
pub(super) enum Special {
    Modules,
    Attributes,
}

impl Special {
    fn wrong_kind(self, policy: &Fsck) -> Result<()> {
        policy.issue(match self {
            Self::Modules => "gitmodulesblob",
            Self::Attributes => "gitattributesblob",
        })
    }
    fn missing(self, policy: &Fsck) -> Result<()> {
        policy.issue(match self {
            Self::Modules => "gitmodulesmissing",
            Self::Attributes => "gitattributesmissing",
        })
    }
    pub(super) fn check(self, policy: &Fsck, bytes: &[u8]) -> Result<()> {
        match self {
            Self::Attributes => {
                // Limits in Git attr.h.
                if bytes.len() > 100 * 1024 * 1024 {
                    return policy.issue("gitattributeslarge");
                }
                let text = bytes.split(|&b| b == 0).next().unwrap_or_default();
                if text.split(|&b| b == b'\n').any(|line| line.len() >= 2048) {
                    return policy.issue("gitattributeslinelength");
                }
            }
            Self::Modules => {
                let parse = policy.modules.ok_or_else(|| Error::unsupported(".gitmodules parser required"))?;
                parse(bytes, policy)?;
            }
        }
        Ok(())
    }
}
pub(super) struct Files<H: HashKind> {
    entries: BTreeMap<(Id<H>, Special), usize>,
    report_modules: bool,
    order: Option<Order>,
}

impl<H: HashKind> Files<H> {
    pub(super) fn new(report_modules: bool) -> Self {
        Self { entries: BTreeMap::new(), report_modules, order: report_modules.then(Order::default) }
    }

    pub(super) fn insert(&mut self, id: Id<H>, file: Special, delta: Option<usize>, count: usize) {
        let next = self.entries.len();
        let row = *self.entries.entry((id, file)).or_insert(next);
        // Git iterates gitmodules_found, not a new set of just the missing IDs.
        if file == Special::Modules
            && let Some(order) = &mut self.order
            && order.record(row, id.as_bytes(), delta, count).is_none()
        {
            self.order = None;
        }
    }
}

impl<H: HashKind> Resolver<'_, H> {
    pub(super) fn check_special(
        &self,
        checks: &mut super::Checks<'_, H>,
        items: &[Item<H>],
        files: Files<H>,
        policy: &Fsck,
        promisor: bool,
    ) -> Result<()> {
        let store = checks.store;
        let mut bytes = Vec::new();
        let mut missing = BTreeMap::new();
        let mut configured = checks.index_pack_promisor;
        let mut promised = promisor;
        for ((id, special), row) in files.entries {
            if policy.skipped(&id) {
                continue;
            }
            if let Some(&key) = self.ids.get(&id) {
                if items.get(key).and_then(|i| i.resolved).ok_or_else(invalid)?.1 != ObjectKind::Blob {
                    special.wrong_kind(policy)?;
                    continue;
                }
                special.check(policy, &self.reconstruct(items, key)?)?;
            } else {
                if store.dirs().next().is_none() {
                    return Err(Error::invalid("cannot perform queued object checks outside of a repository"));
                }
                let result = match checks.inspection {
                    Some(indexes) => store.with_inspection_reader(indexes, |reader| reader.read(&id, &mut bytes)),
                    None => store.read(&id, &mut bytes),
                };
                let verdict = match result {
                    Ok(ObjectKind::Blob) => special.check(policy, &bytes),
                    Ok(_) => special.wrong_kind(policy),
                    Err(e) if matches!(e.reason(), Reason::Missing(_)) => {
                        // A new marker promises its direct children only in a partial repository.
                        // Git consults remote configuration only on the first missing blob.
                        if let Some(has_promisor) = configured.take() {
                            promised = has_promisor()? && promisor;
                        }
                        if promised {
                            continue;
                        }
                        if files.report_modules && special == Special::Modules {
                            if policy.level("gitmodulesmissing") != super::Level::Ignore {
                                missing.insert(row, id);
                            }
                            continue;
                        }
                        special.missing(policy)
                    }
                    Err(e) => return Err(e),
                };
                // fsck_finish accumulates external policy errors while still reporting
                // missing modules. Never defer read errors or installation failures.
                if checks.inspection.is_none() {
                    verdict?;
                } else if checks.queued.is_ok() {
                    checks.queued = verdict;
                }
            }
        }
        if !missing.is_empty() {
            let unsupported = || Error::unsupported("missing .gitmodules report order");
            let mut order = files.order.ok_or_else(unsupported)?;
            order.finish(self, items).ok_or_else(unsupported)?;
            checks.missing_modules.extend(order.rows().filter_map(|row| missing.get(&row).copied()));
        }
        Ok(())
    }
}
