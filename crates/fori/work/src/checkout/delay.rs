//! Delayed filter responses are scoped to one checkout. Only an original
//! checkout slot, never a pathname supplied by a child, authorizes a write.
use crate::{FilterMeta, SmudgeFilters};
use fori_core::{Error, Result};
use fori_repo::Repository;
use std::collections::BTreeMap;

#[derive(Default)]
pub struct Delayed {
    filters: SmudgeFilters,
    pending: BTreeMap<Vec<u8>, BTreeMap<Vec<u8>, usize>>,
}

impl Delayed {
    pub fn with_filters(filters: SmudgeFilters) -> Self {
        Self { filters, pending: BTreeMap::new() }
    }

    /// Return true if this path must be omitted from the initial write batch.
    pub fn submit(
        &mut self,
        repo: &Repository,
        driver: &[u8],
        name: &[u8],
        meta: FilterMeta<'_>,
        data: &mut Vec<u8>,
        slot: usize,
    ) -> Result<bool> {
        self.filters.0.request_delay(true);
        let result = self.filters.apply(repo, driver, name, meta, data);
        let deferred = self.filters.0.request_delay(false);
        result?;
        if deferred {
            let cmd = repo
                .policies()?
                .conversion
                .driver(driver)
                .and_then(|d| d.process.as_ref())
                .ok_or_else(|| Error::invalid("missing delayed filter command"))?;
            let paths = self.pending.entry(cmd.clone()).or_default();
            if paths.insert(name.to_vec(), slot).is_some() {
                return Err(Error::invalid("duplicate delayed path"));
            }
        }
        Ok(deferred)
    }

    /// Poll each process once per round in command order. Even after the
    /// last path is retrieved Git waits for an explicit empty response.
    pub fn finish(self, retry: impl FnMut(&mut SmudgeFilters, usize) -> Result<()>) -> Result<()> {
        if self.finish_counted(retry)? != 0 {
            return Err(Error::invalid("filter did not return all delayed blobs"));
        }
        Ok(())
    }

    /// Return the number of omitted paths after draining all processes. The
    /// checkout summary excludes these paths and must not publish their stats.
    pub fn finish_counted(self, retry: impl FnMut(&mut SmudgeFilters, usize) -> Result<()>) -> Result<usize> {
        Ok(self.finish_reusing(retry)?.0)
    }

    /// Only after all delayed responses have been consumed is it safe to
    /// use the same filter processes again for index verification.
    pub fn finish_reusing(
        mut self,
        mut retry: impl FnMut(&mut SmudgeFilters, usize) -> Result<()>,
    ) -> Result<(usize, SmudgeFilters)> {
        let mut missing = 0usize;
        while !self.pending.is_empty() {
            let mut next = BTreeMap::new();
            for (cmd, mut paths) in self.pending {
                // Read one unexpected response as well, so the diagnostic
                // can identify the bad pathname without trusting a child to
                // supply a bounded list.
                let mut available = self.filters.0.available(&cmd, paths.len().saturating_add(1))?;
                // Git inserts the response into a sorted string_list before
                // making empty-content requests, not in packet order.
                available.sort_unstable();
                if available.is_empty() {
                    if !paths.is_empty() {
                        for name in paths.keys() {
                            eprintln!("error: '{}' was not filtered properly", String::from_utf8_lossy(name));
                        }
                        missing = missing.saturating_add(paths.len());
                    }
                    continue;
                }
                for name in available {
                    let Some(slot) = paths.remove(&name) else {
                        eprintln!(
                            "error: external filter '{}' signaled that '{}' is now available although it has not been delayed earlier",
                            String::from_utf8_lossy(&cmd),
                            String::from_utf8_lossy(&name)
                        );
                        return Err(Error::invalid("filter returned an unexpected pathname"));
                    };
                    retry(&mut self.filters, slot)?;
                }
                next.insert(cmd, paths);
            }
            self.pending = next;
        }
        Ok((missing, self.filters))
    }
}
