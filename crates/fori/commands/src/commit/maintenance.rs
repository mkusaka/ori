//! Decide whether to schedule maintenance before starting the commit. Once
//! published, a housekeeping failure cannot turn the commit into a retry.
use crate::Context;
use fori_core::Result;
use std::io::Write;

pub(crate) struct Auto {
    detach: bool,
}
impl Auto {
    pub(crate) fn settings(ctx: &Context<'_>) -> Result<Option<Self>> {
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

    pub(crate) fn notify<H: fori_core::HashKind>(&self, ctx: &mut Context<'_>, quiet: bool) {
        if !matches!(crate::maintenance::automatic::<H>(ctx, self.detach, quiet), Ok(crate::ExitStatus::Success)) {
            let _ = writeln!(std::io::stderr(), "warning: automatic maintenance failed");
        }
    }
}
