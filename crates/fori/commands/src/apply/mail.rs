use super::{Options, Target, execute, options, parse};
use crate::{Context, ExitStatus, stage::Snapshot};
use fori_core::{Error, HashKind, Result};
use std::collections::HashSet;

/// Validate every mail in the series before am owns state. Content matching
/// happens later: each image depends on the preceding message's result.
pub(crate) struct MailPatch<'a> {
    opts: Options,
    patches: Vec<parse::Patch<'a>>,
}
impl<'a> MailPatch<'a> {
    pub(crate) fn check<H: HashKind>(ctx: &Context<'_>, raw: &'a [u8]) -> Result<Self> {
        let (mut opts, _) = options(&ctx.repo.config, &[])?;
        opts.target = Target::Both;
        let patches = parse::parse(raw, &opts)?;
        let index = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        let store = ctx.objects::<H>()?;
        super::preflight(ctx, &opts, &patches, &index, &store)?;
        let mut cursor = index.index.cursor();
        let mut touched = HashSet::new();
        for patch in &patches {
            if patch.copy {
                return Err(Error::unsupported("am copy"));
            }
            for name in patch.old.iter().chain(patch.new.iter().filter(|s| Some(*s) != patch.old.as_ref())) {
                if !touched.insert(name) || name.rsplit(|&b| b == b'/').next() == Some(b".gitattributes".as_slice()) {
                    return Err(Error::unsupported("am overlapping paths or attributes"));
                }
                if let Some(entry) = cursor.get(name, 0)?
                    && (entry.flags.intent_to_add
                        || entry.flags.skip_worktree
                        || !matches!(entry.mode, 0o100644 | 0o100755))
                {
                    return Err(Error::unsupported("am index entry"));
                }
            }
        }
        Ok(Self { opts, patches })
    }
    pub(crate) fn apply<H: HashKind>(self, ctx: &Context<'_>) -> Result<ExitStatus> {
        execute::<H>(ctx, self.opts, &self.patches)
    }
}
