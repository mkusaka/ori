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
        let enabled = if cfg.raw("maintenance.auto").is_some() {
            cfg.boolean("maintenance.auto", true)?
        } else {
            // An explicit maintenance setting takes precedence over the
            // legacy automatic-collection threshold.
            crate::gc::number(ctx, "gc.auto", 6700)? > 0
        };
        if !enabled {
            return Ok(None);
        }
        let detach = if cfg.raw("maintenance.autodetach").is_some() {
            cfg.boolean("maintenance.autodetach", true)?
        } else {
            cfg.boolean("gc.autodetach", true)?
        };
        Ok(Some(Self { detach }))
    }

    pub(super) fn after_output(&self, ctx: &Context<'_>) -> bool {
        // A post-commit hook can observe maintenance's foreground changes.
        self.detach
            && fori_repo::Hooks::new(&ctx.repo).is_ok_and(|hooks| {
                ["post-commit", "pre-auto-gc", "reference-transaction"].into_iter().all(|name| {
                    hooks.find(name).is_none()
                        && hooks.configured(name).is_ok_and(|mut commands| commands.next().is_none())
                })
            })
    }

    pub(crate) fn notify<H: fori_core::HashKind>(&self, ctx: &mut Context<'_>, quiet: bool) {
        let _phase = fori_core::trace::region("commit", "auto-maintenance");
        if !matches!(crate::maintenance::automatic::<H>(ctx, self.detach, quiet), Ok(crate::ExitStatus::Success)) {
            let _ = writeln!(std::io::stderr(), "warning: automatic maintenance failed");
        }
    }
}
