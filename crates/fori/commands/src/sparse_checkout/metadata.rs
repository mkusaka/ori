pub(super) use crate::effects::sparse::Update;
use crate::{Context, effects::sparse::File};
use fori_core::{Error, Result};
impl Update {
    pub(super) fn configure(ctx: &Context<'_>, enabled: bool, cone: bool, sparse: Option<bool>) -> Result<Self> {
        let layout = &ctx.repo.layout;
        let mut config = Vec::new();
        if !ctx.repo.config.boolean("extensions.worktreeconfig", false)? {
            if ctx.repo.config.raw("core.worktree").is_some()
                || ctx.repo.config.boolean("core.bare", false)?
                || layout.git_dir != layout.common_dir
            {
                return Err(Error::unsupported("worktree config migration"));
            }
            config.push(File::config(layout.common_dir.join("config"), &[(b"extensions.worktreeConfig", true)])?);
        }
        let mut pairs =
            vec![(b"core.sparseCheckout".as_slice(), enabled), (b"core.sparseCheckoutCone", enabled && cone)];
        if sparse.is_some() || !enabled {
            pairs.push((b"index.sparse", enabled && sparse.unwrap_or(false)));
        }
        config.push(File::config(layout.git_dir.join("config.worktree"), &pairs)?);
        Ok(Self::plan(config, !enabled))
    }
}
