//! User pathspecs are relative to the invocation directory. Active patterns
//! are rooted at the superproject and apply only after per-module overrides.
use crate::Context;
use fori_core::{Error, Result};
use fori_repo::Pathspec;
use std::{
    ffi::OsString,
    os::unix::ffi::{OsStrExt, OsStringExt},
};

pub(super) struct Selection {
    requested: Vec<(Pathspec, bool)>,
    pub active_paths: Option<Pathspec>,
}
impl Selection {
    pub(super) fn new(ctx: &Context<'_>, paths: &[OsString]) -> Result<Self> {
        let mut requested = Vec::new();
        for arg in paths {
            if arg.as_bytes().starts_with(b":") {
                return Err(Error::unsupported("magic submodule pathspec"));
            }
            // A gitlink accepts a trailing slash even though the index
            // records it as a single leaf, not a tree of files.
            let raw = arg.as_bytes();
            let trimmed = raw.strip_suffix(b"/").unwrap_or(raw);
            let spec = Pathspec::parse(&ctx.repo.layout.prefix, &[OsString::from_vec(trimmed.to_vec())])?;
            requested.push((spec, false));
        }
        let mut active = Vec::new();
        for value in ctx.repo.config.all("submodule.active") {
            active.push(OsString::from_vec(
                value.ok_or_else(|| Error::invalid("missing submodule.active pathspec"))?.to_vec(),
            ));
        }
        let active_paths = if active.is_empty() {
            None
        } else {
            let spec = Pathspec::parse(b"", &active)?;
            if spec.needs_attributes() {
                return Err(Error::unsupported("attribute submodule.active pathspec"));
            }
            Some(spec)
        };
        Ok(Self { requested, active_paths })
    }
    pub(super) fn selected(&mut self, path: &[u8]) -> Result<bool> {
        let mut found = self.requested.is_empty();
        for (spec, matched) in &mut self.requested {
            if spec.matches(path, None)? {
                *matched = true;
                found = true;
            }
        }
        Ok(found)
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
    pub(super) fn matched(self, paths: &[OsString]) -> bool {
        let mut ok = true;
        for ((_, matched), arg) in self.requested.into_iter().zip(paths) {
            if !matched {
                eprintln!("error: pathspec '{}' did not match any file(s) known to git", arg.to_string_lossy());
                ok = false;
            }
        }
        ok
    }
    pub(super) fn finish(self) -> Result<()> {
        if self.requested.iter().any(|(_, matched)| !*matched) {
            return Err(Error::unsupported("unmatched submodule pathspec"));
        }
        Ok(())
    }
}
