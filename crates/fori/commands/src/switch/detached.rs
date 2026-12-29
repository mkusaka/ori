//! Detached-HEAD diagnostics. Compute before taking the index lock, but do
//! not print a warning about leaving a commit if unpacking was refused.
use super::{Context, Destination, HashKind, Id, ObjectStore, Options, RefStore, Resolved, Result, revision};
use crate::ranges;
use fori_core::ObjectKind;
use fori_history::{Commit, Peel};
use std::os::unix::ffi::OsStrExt;

#[derive(Default)]
pub(super) struct Messages {
    pub previous: Vec<u8>,
    pub current: Vec<u8>,
}

struct Display<'a, H: HashKind> {
    objects: &'a ObjectStore<H>,
    width: usize,
    advice: bool,
    ellipsis: bool,
    buf: Vec<u8>,
}

impl<H: HashKind> Display<'_, H> {
    fn describe(&mut self, out: &mut Vec<u8>, id: Id<H>, prefix: &[u8], verified: Option<&[u8]>) -> Result<()> {
        out.extend_from_slice(prefix);
        out.extend_from_slice(revision::abbreviated(self.objects, id, &id.hex(), self.width)?);
        if self.ellipsis && prefix != b"  " {
            out.extend_from_slice(b"...");
        }
        let bytes = if let Some(bytes) = verified {
            bytes
        } else {
            self.objects.read(&id, &mut self.buf)?;
            &self.buf
        };
        let commit = Commit::<H>::parse(bytes)?;
        for line in commit.message().trim_ascii_start().split(|&b| b == b'\n') {
            if line.trim_ascii().is_empty() {
                break;
            }
            out.push(b' ');
            out.extend_from_slice(line.trim_ascii_end());
        }
        out.push(b'\n');
        Ok(())
    }

    fn leaving(
        &mut self,
        ctx: &Context<'_>,
        store: &dyn RefStore<H>,
        old: Id<H>,
        new: Id<H>,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        // Do not use --all: it includes the detached HEAD we are testing.
        let mut tips = Vec::new();
        if !new.is_null() {
            tips.push(new);
        }
        ranges::ref_pages(store, b"refs/", |page| {
            for row in page.rows() {
                tips.push(if let fori_refs::Peel::Peeled(id) = row.peel { id } else { row.id });
            }
            Ok(())
        })?;
        if !tips.contains(&old) {
            tips.sort_unstable();
            tips.dedup();
            let mut commits = Vec::new();
            for tip in tips {
                let (id, kind) = fori_history::peel(self.objects, tip, Peel::Tags, &mut self.buf)?;
                if kind == ObjectKind::Commit {
                    commits.push(id);
                }
            }
            let mut history = ranges::history(ctx, self.objects)?;
            let mut count = 0usize;
            let mut shown = Vec::new();
            for id in history.excluding(&[old], &commits, Default::default())? {
                let id = id?;
                if count < 5 {
                    shown.push(id);
                }
                count += 1;
            }
            if count > 0 {
                // Message text and cutoff: builtin/checkout.c, suggest_reattach.
                let plural = if count == 1 { "" } else { "s" };
                out.extend_from_slice(format!("Warning: you are leaving {count} commit{plural} behind, not connected to\nany of your branches:\n\n").as_bytes());
                for id in shown.into_iter().take(if count > 5 { 4 } else { 5 }) {
                    self.describe(out, id, b"  ", None)?;
                }
                if count > 5 {
                    out.extend_from_slice(format!(" ... and {} more.\n", count - 4).as_bytes());
                }
                out.push(b'\n');
                if self.advice {
                    let what = if count == 1 { "it" } else { "them" };
                    out.extend_from_slice(format!("If you want to keep {what} by creating a new branch, this may be a good time\nto do so with:\n\n git branch <new-branch-name> ").as_bytes());
                    out.extend_from_slice(revision::abbreviated(self.objects, old, &old.hex(), self.width)?);
                    out.extend_from_slice(b"\n\n");
                }
                return Ok(());
            }
        }
        self.describe(out, old, b"Previous HEAD position was ", None)
    }
}

pub(super) fn prepare<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    store: &dyn RefStore<H>,
    old: &Resolved<H>,
    target: &Destination<H>,
    opts: &Options<'_>,
    target_body: &[u8],
) -> Result<Messages> {
    let mut messages = Messages::default();
    let leaving = old.id.filter(|&id| old.name == b"HEAD" && id != target.id);
    if opts.quiet || (leaving.is_none() && target.branch.is_some()) {
        return Ok(messages);
    }
    let mut display = Display {
        objects,
        width: revision::minimum(&ctx.repo.config, objects)?,
        advice: ctx.repo.config.boolean("advice.detachedhead", true)?,
        ellipsis: std::env::var_os("GIT_PRINT_SHA1_ELLIPSIS")
            .map(|v| fori_repo::config_boolean(Some(v.as_bytes())))
            .transpose()?
            .unwrap_or(false),
        buf: Vec::new(),
    };
    if let Some(id) = leaving {
        display.leaving(ctx, store, id, target.id, &mut messages.previous)?;
    }
    if target.branch.is_none() {
        if old.name != b"HEAD" && !opts.detach && display.advice {
            messages.current.extend_from_slice(b"Note: switching to '");
            messages.current.extend_from_slice(&target.label);
            // Git advice.c: detach_advice.
            messages.current.extend_from_slice(b"'.\n\nYou are in 'detached HEAD' state. You can look around, make experimental\nchanges and commit them, and you can discard any commits you make in this\nstate without impacting any branches by switching back to a branch.\n\nIf you want to create a new branch to retain commits you create, you may\ndo so (now or later) by using -c with the switch command. Example:\n\n  git switch -c <new-branch-name>\n\nOr undo this operation with:\n\n  git switch -\n\nTurn off this advice by setting config variable advice.detachedHead to false\n\n");
        }
        display.describe(&mut messages.current, target.id, b"HEAD is now at ", Some(target_body))?;
    }
    Ok(messages)
}
