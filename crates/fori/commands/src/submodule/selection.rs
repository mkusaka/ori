//! User pathspecs are relative to the invocation directory. Active patterns
//! are rooted at the superproject and apply only after per-module overrides.
use crate::Context;
use fori_core::{Error, Result};
use fori_repo::Pathspec;
use std::{ffi::OsString, os::unix::ffi::OsStringExt};

pub(crate) struct Selection {
    requested: Pathspec,
    hits: Vec<bool>,
    pub active_paths: Option<Pathspec>,
}
impl Selection {
    pub(crate) fn new(ctx: &Context<'_>, paths: &[OsString]) -> Result<Self> {
        let requested = ctx.repo.config.pathspec(&ctx.repo.layout.prefix, paths)?;
        if requested.needs_attributes() {
            return Err(Error::unsupported("attribute submodule pathspec"));
        }
        // Exclusions restrict the union, but need not match an entry themselves.
        let hits = requested.exclusions();
        let mut active = Vec::new();
        for value in ctx.repo.config.all("submodule.active") {
            active.push(OsString::from_vec(
                value.ok_or_else(|| Error::invalid("missing submodule.active pathspec"))?.to_vec(),
            ));
        }
        let active_paths = if active.is_empty() {
            None
        } else {
            let spec = ctx.repo.config.pathspec(b"", &active)?;
            if spec.needs_attributes() {
                return Err(Error::unsupported("attribute submodule.active pathspec"));
            }
            Some(spec)
        };
        Ok(Self { requested, hits, active_paths })
    }
    pub(super) fn selected(&mut self, path: &[u8], gitlink: bool) -> Result<bool> {
        self.requested.mark_matches_entry(path, gitlink, None, &mut self.hits)?;
        self.requested.matches_entry(path, gitlink, None)
    }
    pub(super) fn active(&self, ctx: &Context<'_>, name: &[u8], path: &[u8]) -> Result<bool> {
        let name = std::str::from_utf8(name).map_err(|_| Error::unsupported("non-UTF-8 module name"))?;
        let key = format!("submodule.{name}.active");
        let config = &ctx.repo.config;
        if config.raw(&key).is_some() {
            config.boolean(&key, false)
        } else if let Some(spec) = &self.active_paths {
            spec.matches(path, None)
        } else {
            Ok(config.raw(&format!("submodule.{name}.url")).is_some())
        }
    }
    // Validate all operands before resolving URLs, refreshing a child index or moving a gitdir.
    pub(super) fn gitlinks<H: fori_core::HashKind>(
        &mut self,
        index: &fori_index::Image<H>,
        paths: &[OsString],
    ) -> Result<Option<Vec<fori_index::Slot>>> {
        let mut links = Vec::new();
        for slot in index.slots() {
            let entry = index.entry(slot)?;
            if entry.mode == 0o040000 {
                return Err(Error::unsupported("sparse submodule index"));
            }
            let gitlink = entry.mode == 0o160000;
            if self.selected(entry.path, gitlink)? && gitlink {
                links.push(slot);
            }
        }
        Ok(self.matched(paths)?.then_some(links))
    }
    pub(super) fn matched(&self, paths: &[OsString]) -> Result<bool> {
        let mut ok = true;
        for (matched, arg) in self.hits.iter().copied().zip(paths) {
            if !matched {
                crate::work_path::unmatched(arg)?;
                ok = false;
            }
        }
        Ok(ok)
    }
}
