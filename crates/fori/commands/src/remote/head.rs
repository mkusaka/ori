use crate::{
    Context, ExitStatus, config, effects,
    transfer::{self, map::Listing},
};
use fori_core::{Format, HashKind, Reason, Result, Sha1, Sha256};
use fori_refs::{Change, Edit, Expected, Follow, RefName, Target};

enum Selection<'a> {
    Delete,
    Branch(&'a [u8]),
    Auto,
}

pub(super) fn run<'a>(ctx: &mut Context<'_>, args: impl Iterator<Item = &'a [u8]>) -> Result<ExitStatus> {
    let mut auto = false;
    let mut delete = false;
    let mut options = true;
    let mut positional = Vec::new();
    for arg in args {
        match arg {
            b"--" if options => options = false,
            b"-a" | b"--auto" if options => auto = true,
            b"-d" | b"--delete" if options => delete = true,
            b"--no-auto" if options => auto = false,
            b"--no-delete" if options => delete = false,
            [b'-', ..] if options => return Ok(ExitStatus::Usage),
            _ => positional.push(arg),
        }
    }
    let (name, mode) = match (positional.as_slice(), auto, delete) {
        ([name], true, false) => (*name, Selection::Auto),
        ([name], false, true) => (*name, Selection::Delete),
        ([name, branch], false, false) => (*name, Selection::Branch(branch)),
        _ => return Ok(ExitStatus::Usage),
    };
    super::validate(name)?;
    match ctx.repo.layout.format {
        Format::Sha1 => update::<Sha1>(ctx, name, mode),
        Format::Sha256 => update::<Sha256>(ctx, name, mode),
    }
}

fn advertised<H: HashKind>(ctx: &Context<'_>, name: &[u8]) -> Result<Option<Vec<u8>>> {
    let remote = transfer::config::fetch_remote(&ctx.repo.config, Some(&ctx.repo.layout), Some(name))?;
    let peer = transfer::open_remote(&ctx.repo.config, transfer::setup_dir(&ctx.repo.layout, &ctx.cwd), &remote)?;
    let (list, session) = Listing::<H>::read(peer)?;
    session.finish().map_err(transfer::transport_error)?;
    let mut branches = list.head_branches().filter_map(|branch| branch.strip_prefix(b"refs/heads/"));
    let Some(first) = branches.next() else {
        eprintln!("error: Cannot determine remote HEAD");
        return Ok(None);
    };
    if let Some(second) = branches.next() {
        eprintln!("error: Multiple remote HEAD branches. Please choose one explicitly with:");
        for branch in [first, second].into_iter().chain(branches) {
            eprintln!("  git remote set-head {} {}", String::from_utf8_lossy(name), String::from_utf8_lossy(branch));
        }
        return Ok(None);
    }
    Ok(Some(first.to_vec()))
}

fn update<H: HashKind>(ctx: &mut Context<'_>, remote: &[u8], mode: Selection<'_>) -> Result<ExitStatus> {
    let prefix = [b"refs/remotes/".as_slice(), remote, b"/"].concat();
    let head = [prefix.as_slice(), b"HEAD"].concat();
    let name = RefName::qualified(&head)?;
    let auto;
    let branch = match mode {
        Selection::Delete => None,
        Selection::Branch(branch) => Some(branch),
        Selection::Auto => {
            let Some(found) = advertised::<H>(ctx, remote)? else { return Ok(ExitStatus::Failure) };
            auto = found;
            Some(auto.as_slice())
        }
    };
    let refs = effects::refs::store::<H>(ctx)?;
    let previous = refs.read(name)?;
    let expected = match &previous {
        None => Expected::Missing,
        Some(Target::Symbolic(old)) => Expected::Symbolic(RefName::qualified(old)?),
        Some(Target::Direct(id, _)) => Expected::Id(*id),
    };
    let destination;
    let (change, message): (_, &[u8]) = if let Some(branch) = branch {
        destination = [prefix.as_slice(), branch].concat();
        let target = RefName::qualified(&destination)?;
        if refs.resolve(target)?.id.is_none() || target == name {
            eprintln!("error: Not a valid ref: {}", String::from_utf8_lossy(&destination));
            return Ok(ExitStatus::Failure);
        }
        (Change::Symbolic(target), b"remote set-head")
    } else {
        if previous.is_none() {
            return Ok(ExitStatus::Success);
        }
        (Change::Delete, b"")
    };
    let edit = Edit { name, expected, change, follow: Follow::NoDeref, message };
    if let Err(error) = effects::refs::publish(ctx, &*refs, &[edit], false) {
        if matches!(error.reason(), Reason::Unsupported(_)) {
            return Err(error);
        }
        let action = if branch.is_some() { "set up" } else { "delete" };
        eprintln!("error: {error}\nerror: Could not {action} {}", String::from_utf8_lossy(&head));
        return Ok(ExitStatus::Failure);
    }
    let Some(branch) = branch else { return Ok(ExitStatus::Success) };
    if matches!(mode, Selection::Auto) {
        ctx.line(&description(remote, branch, &prefix, previous))?;
    }
    let key = [b"remote.".as_slice(), remote, b".followremotehead"].concat();
    if ctx.repo.config.entries().rev().find(|(_, k, _)| *k == key).is_some_and(|(_, _, value)| value == Some(b"always"))
    {
        config::set_local(ctx, &key, Some(b"warn"))?;
    }
    Ok(ExitStatus::Success)
}

// Git builtin/remote.c:report_set_head_auto. Keep ref names as bytes.
fn description<H: HashKind>(remote: &[u8], branch: &[u8], prefix: &[u8], old: Option<Target<H>>) -> Vec<u8> {
    let mut out = [b"'".as_slice(), remote, b"/HEAD' "].concat();
    match old {
        None => out.extend_from_slice(b"is now created and points to '"),
        Some(Target::Direct(id, _)) => {
            out.extend_from_slice(b"was detached at '");
            out.extend_from_slice(id.hex().as_bytes());
            out.extend_from_slice(b"' and now points to '");
        }
        Some(Target::Symbolic(old)) => match old.strip_prefix(prefix) {
            Some(name) if name == branch => out.extend_from_slice(b"is unchanged and points to '"),
            Some(name) => {
                out.extend_from_slice(b"has changed from '");
                out.extend_from_slice(name);
                out.extend_from_slice(b"' and now points to '");
            }
            None => {
                out.extend_from_slice(b"used to point to '");
                out.extend_from_slice(&old);
                out.extend_from_slice(b"' (which is not a remote branch), but now points to '");
            }
        },
    }
    out.extend_from_slice(branch);
    out.push(b'\'');
    out
}
