//! Decide whether to schedule maintenance before starting the commit. Once
//! published, a housekeeping failure cannot turn the commit into a retry.
use crate::Context;
use fori_core::Result;
use std::io::Write;

pub(super) struct Auto {
    detach: bool,
}
impl Auto {
    pub(super) fn settings(ctx: &Context<'_>) -> Result<Option<Self>> {
        let cfg = &ctx.repo.config;
        if !cfg.boolean("maintenance.auto", true)? {
            return Ok(None);
        }
        let detach = if cfg.raw("maintenance.autodetach").is_some() {
            cfg.boolean("maintenance.autodetach", true)?
        } else {
            cfg.boolean("gc.autodetach", true)?
        };
        Ok(Some(Self { detach }))
    }

    pub(super) fn notify<H: fori_core::HashKind>(self, ctx: &mut Context<'_>) {
        if crate::maintenance::automatic::<H>(ctx, self.detach).is_err() {
            let _ = writeln!(std::io::stderr(), "warning: automatic maintenance failed");
        }
    }
}
