//! Maintenance is best-effort after publication. Never retry a completed commit.
use crate::Context;
use fori_core::{HashKind, Result};
use std::{fs, io::Write, os::unix::ffi::OsStrExt};

pub(super) struct Auto {
    loose: usize,
    packs: usize,
    graph: bool,
}
impl Auto {
    pub(super) fn settings(ctx: &Context<'_>) -> Result<Option<Self>> {
        let c = &ctx.repo.config;
        if !c.boolean("maintenance.auto", true)? {
            return Ok(None);
        }
        let gc = c.boolean("maintenance.gc.enabled", true)?;
        let loose = if gc { usize::try_from(c.integer("gc.auto", 6700)?).unwrap_or(0) } else { 0 };
        let packs = if loose > 0 { usize::try_from(c.integer("gc.autopacklimit", 50)?).unwrap_or(0) } else { 0 };
        let graph = c.boolean("maintenance.commit-graph.enabled", false)?
            && matches!(c.integer("maintenance.commit-graph.auto", 100)?, n if n < 0 || n == 1);
        Ok(Some(Self { loose: loose.div_ceil(256), packs, graph }))
    }
    pub(super) fn notify<H: HashKind>(&self, ctx: &Context<'_>) {
        let root = &ctx.repo.layout.objects_dir;
        // Git odb/source-files.c:too_many_packs and too_many_loose_objects.
        let packs = || {
            self.packs > 0
                && fs::read_dir(root.join("pack")).is_ok_and(|entries| {
                    entries
                        .flatten()
                        .filter(|e| {
                            let name = e.file_name();
                            let bytes = name.as_bytes();
                            bytes.starts_with(b"pack-")
                                && bytes.ends_with(b".pack")
                                && !e.path().with_extension("keep").exists()
                        })
                        .nth(self.packs)
                        .is_some()
                })
        };
        let loose = || {
            self.loose > 0
                && fs::read_dir(root.join("17")).is_ok_and(|entries| {
                    entries
                        .flatten()
                        .filter(|e| {
                            let name = e.file_name();
                            let bytes = name.as_bytes();
                            bytes.len() + 2 == 2 * H::LEN && bytes.iter().all(u8::is_ascii_hexdigit)
                        })
                        .nth(self.loose)
                        .is_some()
                })
        };
        if self.graph
            && let Err(err) = crate::maintenance::after_commit(ctx)
        {
            let _ = writeln!(std::io::stderr(), "warning: commit-graph maintenance failed: {err}");
        }
        if packs() || loose() {
            let _ = writeln!(std::io::stderr(), "warning: automatic maintenance is due but not supported by fori yet");
        }
    }
}
