use super::tracking::{self, Mode, Tracking};
use crate::{
    Context, ranges,
    revision::{self, Revision, ambiguity::Hint},
};
use fori_core::{Error, HashKind, Id, ObjectKind, Reason, Result};
use fori_odb::ObjectStore;

pub(super) struct Start<H: HashKind> {
    pub commit: Id<H>,
    pub tracking: Option<Tracking>,
    upstream: Option<Vec<u8>>,
    origins: Vec<revision::Origin<H>>,
}

// Check the selected references, not the history walk, peel or path lookup.
pub(crate) fn check_origins<H: HashKind>(
    ctx: &Context<'_>,
    origins: &[revision::Origin<H>],
    reason: &str,
) -> Result<()> {
    let mut marks = origins.iter().flat_map(|base| crate::branch::branch_marks(&base.arg)).peekable();
    if marks.peek().is_some()
        && !super::deletion::unchanged(ctx, &Default::default(), true, true, marks.any(|(_, push, _)| push))?
    {
        return Err(Error::invalid(reason));
    }
    for base in origins {
        let (now, ambiguous) = revision::parse_named::<H>(ctx, &base.arg, base.hint, false, &mut false)
            .map_err(|e| if revision::is_missing(&e) { Error::invalid(reason) } else { e })?;
        if now.id != base.id || now.name != base.name || ambiguous != base.ambiguous {
            return Err(Error::invalid(reason));
        }
    }
    Ok(())
}

pub(super) fn disable_hint(ctx: &Context<'_>) -> &'static str {
    if ctx.repo.config.raw("advice.setupstreamfailure").is_none() {
        "\nhint: Disable this message with \"git config set --global advice.setUpstreamFailure false\""
    } else {
        ""
    }
}

fn unknown(ctx: &Context<'_>, start: &[u8], mode: Mode) -> Error {
    let name = String::from_utf8_lossy(start);
    if mode != Mode::Direct {
        return Error::invalid(format!("not a valid object name: '{name}'"));
    }
    let mut message = format!("the requested upstream branch '{name}' does not exist");
    match ctx.repo.config.boolean("advice.setupstreamfailure", true) {
        Err(e) => return e,
        Ok(false) => (),
        Ok(true) => {
            message.push_str(concat!("\nhint:\nhint: If you are planning on basing your work on an upstream\n",
            "hint: branch that already exists at the remote, you may need to\nhint: run \"git fetch\" to retrieve it.\nhint:\n",
            "hint: If you are planning to push out a new local branch that\nhint: will track its remote counterpart, you may want to use\n",
            "hint: \"git push -u\" to set the upstream config as you push."));
            message.push_str(disable_hint(ctx));
        }
    }
    Error::invalid(message)
}

fn commit<H: HashKind>(objects: &ObjectStore<H>, id: Id<H>) -> Result<Option<Id<H>>> {
    match fori_history::peel(objects, id, fori_history::Peel::Tags, &mut Vec::new()) {
        Ok((target, ObjectKind::Commit)) => return Ok(Some(target)),
        Ok((_, kind)) => eprintln!("error: object {id} is a {}, not a commit", kind.name()),
        Err(e) if matches!(e.reason(), Reason::Missing(_)) => (),
        Err(e) => return Err(e),
    }
    Ok(None)
}

impl<H: HashKind> Start<H> {
    pub(super) fn read(ctx: &Context<'_>, branch: &[u8], start: &[u8], mode: Mode) -> Result<Self> {
        let objects = ctx.objects::<H>()?;
        let invalid = || unknown(ctx, start, mode);
        let mut origins = Vec::new();
        let mut parse = |arg: &[u8], hint| {
            if let Some(pattern) = arg.strip_prefix(b":/") {
                revision::search(ctx, &objects, None, pattern)
                    .map(|id| (Revision { id, name: None, mode: None }, false))
            } else {
                revision::parse_watched(ctx, arg, hint, &mut origins)
            }
            .map_err(|e| if revision::is_missing(&e) { invalid() } else { e })
        };
        let source = if let Some(pos) = start.windows(3).position(|part| part == b"...") {
            let mut endpoint = |arg: &[u8]| {
                let (rev, _) = parse(if arg.is_empty() { b"HEAD" } else { arg }, Hint::Committish)?;
                commit(&objects, rev.id)?.ok_or_else(invalid)
            };
            let (left, suffix) = start.split_at(pos);
            let first = endpoint(left)?;
            let second = endpoint(suffix.strip_prefix(b"...").ok_or_else(invalid)?)?;
            let bases = ranges::history(ctx, &objects)?.merge_bases(first, &[second])?;
            let [base] = bases.as_slice() else { return Err(invalid()) };
            Revision { id: *base, name: None, mode: None }
        } else {
            let (rev, ambiguous) = parse(start, Hint::Any)?;
            // A revision expression can have an ambiguous base without itself naming a ref.
            if ambiguous && rev.name.is_some() {
                return Err(Error::invalid(format!("ambiguous object name: '{}'", String::from_utf8_lossy(start))));
            }
            rev
        };
        let tracking = tracking::resolved(&ctx.repo.config, branch, start, mode, source.name.as_deref())?;
        let commit = commit(&objects, source.id)?
            .ok_or_else(|| Error::invalid(format!("not a valid branch point: '{}'", String::from_utf8_lossy(start))))?;
        Ok(Self { upstream: source.name, commit, tracking, origins })
    }

    pub(super) fn upstream(&self) -> Option<&[u8]> {
        self.upstream.as_deref()
    }

    pub(super) fn check(&self, ctx: &Context<'_>) -> Result<()> {
        check_origins(ctx, &self.origins, "branch starting point changed during creation")
    }
}
