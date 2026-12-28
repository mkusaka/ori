use super::{Fsck, HashKind, Id, Item, ObjectKind, Resolver, Result, invalid};
use crate::ObjectStore;
use fori_core::Error;
use std::collections::BTreeSet;

#[derive(Clone, Copy, Ord, PartialOrd, Eq, PartialEq)]
pub(super) enum Special {
    Modules,
    Attributes,
}

impl Special {
    pub(super) fn named(name: &[u8]) -> Option<Self> {
        if name.eq_ignore_ascii_case(b".gitmodules") {
            Some(Self::Modules)
        } else if name.eq_ignore_ascii_case(b".gitattributes") {
            Some(Self::Attributes)
        } else {
            None
        }
    }
    fn check(self, policy: &Fsck, bytes: &[u8]) -> Result<()> {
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
impl<H: HashKind> Resolver<'_, H> {
    pub(super) fn check_special(
        &self,
        store: &ObjectStore<H>,
        items: &[Item<H>],
        files: BTreeSet<(Id<H>, Special)>,
        policy: &Fsck,
    ) -> Result<()> {
        let mut loose = Vec::new();
        for (id, special) in files {
            if policy.skipped(&id) {
                continue;
            }
            if let Some(&key) = self.ids.get(&id) {
                if items.get(key).and_then(|i| i.resolved).ok_or_else(invalid)?.1 != ObjectKind::Blob {
                    return Err(invalid());
                }
                special.check(policy, &self.reconstruct(items, key)?)?;
            } else {
                if store.read(&id, &mut loose)? != ObjectKind::Blob {
                    return Err(invalid());
                }
                special.check(policy, &loose)?;
            }
        }
        Ok(())
    }
}
