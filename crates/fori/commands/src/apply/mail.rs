use super::{Options, Target, execute, options, parse};
use crate::{Context, ExitStatus, stage::Snapshot};
use fori_core::{Error, HashKind, Result};
use std::collections::HashSet;

pub(crate) enum MailResult {
    Direct(ExitStatus),
    ThreeWay(ExitStatus),
}

/// Validate every mail in the series before am owns state. Content matching
/// happens later: each image depends on the preceding message's result.
pub(crate) struct MailPatch<'a> {
    opts: Options,
    fallback: Option<Options>,
    patches: Vec<parse::Patch<'a>>,
}
impl<'a> MailPatch<'a> {
    pub(crate) fn check<H: HashKind>(ctx: &Context<'_>, raw: &'a [u8]) -> Result<Self> {
        Self::prepare::<H>(ctx, raw, false, false)
    }
    pub(crate) fn for_am<H: HashKind>(ctx: &Context<'_>, raw: &'a [u8], three: bool) -> Result<Self> {
        Self::prepare::<H>(ctx, raw, three, true)
    }
    fn prepare<H: HashKind>(ctx: &Context<'_>, raw: &'a [u8], three: bool, resumable: bool) -> Result<Self> {
        let (mut opts, _) = options(&ctx.repo.config, &[])?;
        opts.target = Target::Both;
        let mut fallback = if three {
            opts.quiet = true;
            Some(options(&ctx.repo.config, &["--3way".into()])?.0)
        } else {
            None
        };
        // A nonempty mail part with no diff fails at application, leaving am resumable.
        let parser = fallback.as_mut().unwrap_or(&mut opts);
        parser.allow_empty = resumable;
        let patches = parse::parse(raw, parser)?;
        parser.allow_empty = false;
        let index = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        let store = ctx.objects::<H>()?;
        super::preflight(ctx, &opts, &patches, &index, &store)?;
        if let Some(fallback) = &fallback {
            super::preflight(ctx, fallback, &patches, &index, &store)?;
        }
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
        Ok(Self { opts, fallback, patches })
    }
    pub(crate) fn apply<H: HashKind>(self, ctx: &Context<'_>) -> Result<ExitStatus> {
        match self.apply_mail::<H>(ctx, b"")? {
            MailResult::Direct(status) | MailResult::ThreeWay(status) => Ok(status),
        }
    }
    pub(crate) fn apply_mail<H: HashKind>(self, ctx: &Context<'_>, subject: &[u8]) -> Result<MailResult> {
        if self.patches.is_empty() {
            eprintln!("error: No valid patches in input (allow with \"--allow-empty\")");
            return Ok(MailResult::Direct(ExitStatus::Failure));
        }
        let status = execute::<H>(ctx, self.opts, &self.patches)?;
        if status == ExitStatus::Failure
            && let Some(mut opts) = self.fallback
        {
            opts.mail_subject = Some(subject.to_vec());
            opts.quiet = true;
            return execute::<H>(ctx, opts, &self.patches).map(MailResult::ThreeWay);
        }
        Ok(MailResult::Direct(status))
    }
}
