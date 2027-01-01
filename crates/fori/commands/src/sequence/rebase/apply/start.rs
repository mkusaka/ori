//! Preflight every mail before detaching. Only clean patches with no
//! three-way output can use the ordinary checkout path.
use super::{Journal, Session, pick_log, publish};
use crate::{
    Context, ExitStatus,
    effects::sequence as state,
    pretty::Person,
    sequence::{
        Ready, Replay, message,
        rebase::{self, Chain, Outcome},
    },
    switch,
};
use fori_core::{Error, HashKind, Id, Result};
use fori_history::Commit;

pub(super) struct Mail {
    script: Vec<u8>,
    pub(super) author: Vec<u8>,
    patch: Vec<u8>,
}

pub(in crate::sequence::rebase) struct Series {
    mails: Vec<Mail>,
    envelopes: Vec<Vec<u8>>,
    quiet: bool,
    signing: Option<Vec<u8>>,
}

impl Series {
    pub(in crate::sequence::rebase) fn prepare<H: HashKind>(
        ctx: &mut Context<'_>,
        machine: &Replay<'_, H>,
        chain: &Chain<H>,
        ids: &[Id<H>],
        request: &rebase::Request<'_>,
    ) -> Result<Self> {
        let quiet = request.quiet;
        for event in ["applypatch-msg", "pre-applypatch", "post-applypatch"] {
            if rebase::has_hook(ctx, event)? {
                return Err(Error::unsupported("apply rebase hooks"));
            }
        }
        let mut budget = crate::bounded::Budget::new(128 << 20);
        let mut mails = Vec::new();
        let mut buf = Vec::new();
        let mut envelopes = Vec::new();
        let mut picks = ids.iter().enumerate().peekable();
        while let Some((i, &id)) = picks.next() {
            let mut raw = crate::format_patch::rebase_mail(ctx, id)?;
            // The separator between messages belongs to the preceding mail.
            if picks.peek().is_some() {
                raw.push(b'\n');
            }
            budget.charge(raw.len())?;
            envelopes.push(raw);
            let Some(pick) = chain.picks.get(i) else { continue };
            if matches!(pick.commit, Outcome::Empty(_)) {
                return Err(Error::unsupported("empty apply patch"));
            }
            let mail = Mail::prepare(ctx, machine, id, &pick.plan, quiet, &mut buf, &mut budget)?;
            if matches!(pick.commit, Outcome::Drop) {
                mail.check_redundant(machine, &pick.plan)?;
            }
            mails.push(mail);
        }
        Ok(Self { mails, envelopes, quiet, signing: request.signing.clone() })
    }
}

impl Mail {
    pub(super) fn prepare<H: HashKind>(
        ctx: &Context<'_>,
        machine: &Replay<'_, H>,
        id: Id<H>,
        step: &super::plan::Prepared<H>,
        quiet: bool,
        buf: &mut Vec<u8>,
        budget: &mut crate::bounded::Budget,
    ) -> Result<Self> {
        machine.objects.read(&id, buf)?;
        let original = Commit::<H>::parse(buf)?;
        if !step.merged.plan.clean() && !quiet {
            super::conflict::check(machine, step, original.tree)?;
        } else if !step.merged.plan.clean() {
            return Err(Error::unsupported("apply rebase requires three-way resolution"));
        }
        let author = original
            .headers()
            .find_map(|h| h.value(b"author"))
            .ok_or_else(|| Error::corrupt("missing rebase author"))?
            .to_vec();
        let script = Self::script(buf)?;
        let mut patch = Vec::new();
        crate::diff_tree::LogDiff::parse(
            ctx,
            &["-p".into(), "--full-index".into(), "--no-renames".into(), "--default-prefix".into()],
        )?
        .render(machine.objects, machine.minimum, Some(step.base), original.tree, &mut patch)?;
        budget.charge(patch.len())?;
        Ok(Self { script, author, patch })
    }

    pub(super) fn script(buf: &[u8]) -> Result<Vec<u8>> {
        let person = Person::parse(buf, b"author ");
        let mut date = Vec::new();
        crate::for_each_ref::object::date_value(person.date, b"default", &mut date)?;
        let mut script = Vec::new();
        for (key, value) in [("NAME", person.name), ("EMAIL", person.email), ("DATE", date.as_slice())] {
            script.extend_from_slice(format!("GIT_AUTHOR_{key}='").as_bytes());
            for &c in value {
                if c == b'\'' {
                    script.extend_from_slice(b"'\\''");
                } else {
                    script.push(c);
                }
            }
            script.extend_from_slice(b"'\n");
        }
        Ok(script)
    }

    pub(super) fn check_redundant<H: HashKind>(
        &self,
        machine: &Replay<'_, H>,
        step: &super::plan::Prepared<H>,
    ) -> Result<()> {
        if self.patch.is_empty() || !machine.opts.patch.is_empty() || !step.output.is_empty() {
            return Err(Error::unsupported("empty or transformed apply patch"));
        }
        Ok(())
    }

    pub(super) fn stage<H: HashKind>(
        &self,
        journal: &mut Journal<'_>,
        ctx: &Context<'_>,
        machine: &Replay<'_, H>,
        id: Id<H>,
        text: &[u8],
        number: usize,
    ) -> Result<()> {
        journal.current(number)?;
        journal.save(ctx, "author-script", &self.script)?;
        journal.save(ctx, "final-commit", text)?;
        journal.save(ctx, "original-commit", format!("{id}\n").as_bytes())?;
        state::set_operation(ctx, machine.objects, machine.refs, b"REBASE_HEAD", id)?;
        journal.current(number)?;
        journal.save(ctx, "patch", &self.patch)
    }
}

impl Series {
    fn open<H: HashKind>(
        &self,
        journal: &mut Journal<'_>,
        ctx: &Context<'_>,
        onto: Id<H>,
        signoff: bool,
    ) -> Result<()> {
        for (i, raw) in self.envelopes.iter().enumerate() {
            journal.save(ctx, &format!("{:04}", i.saturating_add(1)), raw)?;
        }
        for name in ["quoted-cr", "scissors"] {
            journal.save(ctx, name, b"")?;
        }
        journal.save(ctx, "sign", if signoff { b"t\n" } else { b"f\n" })?;
        for name in ["keep", "messageid"] {
            journal.save(ctx, name, b"f\n")?;
        }
        for name in ["threeway", "utf8"] {
            journal.save(ctx, name, b"t\n")?;
        }
        journal.save(ctx, "quiet", if self.quiet { b"t\n" } else { b"f\n" })?;
        journal.save(ctx, "abort-safety", format!("{onto}\n").as_bytes())?;
        journal.save(ctx, "next", b"1\n")?;
        journal.save(ctx, "last", format!("{}\n", self.envelopes.len()).as_bytes())
    }
}

impl<H: HashKind> Session<'_, H> {
    pub(in crate::sequence::rebase) fn start(
        self,
        ctx: &mut Context<'_>,
        machine: &Replay<'_, H>,
        action: &[u8],
        (series, mut journal): (Series, Journal<'_>),
        chain: Chain<H>,
        notes: crate::notes::rewrite::Rewrite,
    ) -> Result<ExitStatus> {
        let Self { branch, original, onto, before: Ready { mut tip, mut tree }, saved, .. } = self;
        let mut rewritten = Vec::new();
        journal.verify()?;
        journal.save(ctx, "rebasing", b"")?;
        journal.save(ctx, "apply-opt", &crate::am::encode_options(&machine.opts.patch))?;
        series.open(&mut journal, ctx, onto, machine.opts.signoff)?;
        if let Some(auto) = machine.opts.rerere_auto {
            journal.save(ctx, "rerere-autoupdate", if auto { b"t\n" } else { b"f\n" })?;
        }
        // As in Git's rebase, only a stopped am leaves the outer header.
        let signing = series.signing;
        let header = |journal: &mut Journal<'_>, ctx: &Context<'_>| -> Result<()> {
            if machine.opts.signoff {
                journal.save(ctx, "signoff", b"--signoff\n")?;
            }
            if let Some(key) = &signing {
                journal.save(ctx, "gpg_sign_opt", &[b"-S".as_slice(), key, b"\n"].concat())?;
            }
            if let Some(auto) = machine.opts.rerere_auto {
                journal.save(
                    ctx,
                    "allow_rerere_autoupdate",
                    if auto { b"--rerere-autoupdate\n" } else { b"--no-rerere-autoupdate\n" },
                )?;
            }
            if series.quiet {
                journal.save(ctx, "quiet", b"")?;
            }
            journal.save(ctx, "head-name", &[branch, b"\n"].concat())?;
            journal.save(ctx, "orig-head", format!("{original}\n").as_bytes())?;
            journal.save(ctx, "onto", format!("{onto}\n").as_bytes())
        };
        for (i, (pick, mail)) in chain.picks.into_iter().zip(series.mails).enumerate() {
            let id = pick.source;
            let step = pick.plan;
            let number = i.saturating_add(1);
            mail.stage(&mut journal, ctx, machine, id, &step.text, number)?;
            if !series.quiet {
                ctx.line(&[b"Applying: ".as_slice(), message::subject(&step.text)].concat())?;
            }
            step.install(machine.objects, &chain.pending)?;
            if !step.merged.plan.clean() {
                header(&mut journal, ctx)?;
                return super::conflict::stop(&mut journal, ctx, machine, tree, &step, id, number);
            }
            if matches!(pick.commit, Outcome::Drop) {
                super::conflict::already_applied(&mut journal, ctx, machine, &step, id, series.quiet)?;
                super::advance(&mut journal, ctx, machine, number, tip, Some(id), None)?;
                continue;
            }
            if !switch::transition(
                ctx,
                machine.objects,
                Some(tree),
                step.merged.root,
                (switch::Operation::ApplyPatch, switch::Ignored::Preserve),
                true,
            )? {
                return Ok(ExitStatus::Failure);
            }
            super::conflict::clean(ctx, machine, &step, series.quiet)?;
            tree = step.merged.root;
            journal.current(number)?;
            let Some(next) = publish(ctx, machine, &pick_log(action, &step.text), tip, tree, &mail.author, &step.text)?
            else {
                header(&mut journal, ctx)?;
                return Ok(ExitStatus::Failure);
            };
            tip = next;
            super::advance(&mut journal, ctx, machine, number, tip, Some(id), Some((id, &mut rewritten)))?;
        }
        journal.verify()?;
        if !rewritten.is_empty() {
            notes.publish(ctx, machine.refs, machine.objects, &rewritten, "Notes added by 'git notes copy'")?;
            self.post_rewrite(ctx, &rewritten, &journal)?;
        }
        rebase::finish_branch(ctx, machine.refs, action, branch, original, onto, tip)?;
        super::update(ctx, machine.refs, b"REBASE_HEAD", super::Expected::Missing, super::Change::Delete, b"")?;
        state::finish_merge(ctx, machine.refs)?;
        let restore = saved.map(|receipt| crate::pull::autostash::Saved::resume(ctx, receipt.id)).transpose()?;
        self.finish(ctx, machine.refs, tip, restore, journal)
    }
}
