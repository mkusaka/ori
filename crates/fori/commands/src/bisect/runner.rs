use super::{
    Context, Error, ExitStatus, HashKind, Id, RefName, Result, SessionStep, describe, file, midpoint, output_error,
    ranges, refs, sequence, session, step, switch, unsupported,
};
use std::{
    collections::BTreeSet,
    ffi::OsStr,
    os::unix::{ffi::OsStrExt, process::ExitStatusExt},
    process::Command,
};

// Git quote.c:sq_quote_buf escapes ! even inside single quotes for shells
// that implement history expansion. The same string goes to stdout and sh.
pub(super) fn quoted(args: &[&[u8]]) -> Vec<u8> {
    let mut command = Vec::new();
    for arg in args {
        if !command.is_empty() {
            command.push(b' ');
        }
        command.push(b'\'');
        for &b in *arg {
            if matches!(b, b'\'' | b'!') {
                command.extend_from_slice(&[b'\'', b'\\', b, b'\'']);
            } else {
                command.push(b);
            }
        }
        command.push(b'\'');
    }
    command
}

fn execute(ctx: &mut Context<'_>, command: &[u8]) -> Result<u8> {
    ctx.out.write_all(b"running ").map_err(output_error)?;
    ctx.line(command)?;
    ctx.out.flush().map_err(output_error)?;
    let mut child = Command::new("/bin/sh");
    child.current_dir(ctx.repo.layout.worktree.as_ref().unwrap_or(&ctx.cwd));
    if let Some(dir) = &ctx.git_dir {
        child.env("GIT_DIR", dir);
    }
    let status =
        child.arg("-c").arg(OsStr::from_bytes(command)).status().map_err(|err| Error::io("run", "/bin/sh", err))?;
    let code = status.code().unwrap_or_else(|| 128i32.saturating_add(status.signal().unwrap_or_default()));
    Ok(u8::try_from(code).unwrap_or(255))
}

fn visit<H: HashKind>(ctx: &mut Context<'_>, id: Id<H>, checkout: bool) -> Result<()> {
    let mut summary = Vec::new();
    describe(&ctx.objects::<H>()?, id, &mut summary)?;
    if checkout && switch::bisect(ctx, id.hex().as_bytes(), switch::Bisect::Preview)? != ExitStatus::Success {
        return Err(Error::invalid("cannot verify bisect revision"));
    }
    let refs = refs::store::<H>(ctx)?;
    sequence::operation_head(ctx, &*refs, b"BISECT_EXPECTED_REV", Some(id))?;
    if checkout {
        if switch::bisect(ctx, id.hex().as_bytes(), switch::Bisect::Move)? != ExitStatus::Success {
            return Err(Error::invalid("cannot check out bisect revision"));
        }
    } else {
        sequence::operation_head(ctx, &*refs, b"BISECT_HEAD", Some(id))?;
    }
    ctx.out.write_all(&summary).map_err(output_error)
}

pub(super) fn run<H: HashKind>(ctx: &mut Context<'_>, args: &[&[u8]]) -> Result<ExitStatus> {
    let auto = match session::Reset::option(args.first().copied().unwrap_or_default()) {
        Ok(value) => value,
        Err(err) => return super::option_error(err),
    };
    let args = if auto.is_some() { args.get(1..).unwrap_or_default() } else { args };
    if args.is_empty() {
        eprintln!("error: 'git bisect run' failed: no command provided.");
        return Ok(ExitStatus::Failure);
    }
    if !ctx.overrides.is_empty()
        || file(ctx, "BISECT_START")?.is_empty()
        || !file(ctx, "BISECT_NAMES")?.trim_ascii().is_empty()
    {
        return Err(unsupported());
    }
    let raw = file(ctx, "BISECT_TERMS")?;
    let terms = session::Session::parse(b"next", &[], &raw, |_| Ok(false))?;
    let refs = refs::store::<H>(ctx)?;
    let prefix = format!("refs/bisect/{}-", terms.good);
    let mut good = Vec::new();
    ranges::ref_pages(&*refs, prefix.as_bytes(), |page| {
        good.extend(page.rows().map(|row| row.id));
        Ok(())
    })?;
    if good.is_empty() {
        return Err(unsupported());
    }
    let bad =
        refs.resolve(RefName::new(format!("refs/bisect/{}", terms.bad).as_bytes())?)?.id.ok_or_else(unsupported)?;
    let first_parent = ctx.repo.layout.git_dir.join("BISECT_FIRST_PARENT").exists();
    midpoint(ctx, &ctx.objects()?, bad, &good, first_parent, &BTreeSet::new())?;
    let head = refs.resolve(RefName::new(b"BISECT_HEAD")?)?.id;
    let checkout = head.is_none();
    if checkout
        && (ctx.repo.config.boolean("submodule.recurse", false)?
            || ctx.repo.config.boolean("core.sparsecheckout", false)?)
    {
        return Err(unsupported());
    }
    drop(refs);
    if let Some(auto) = auto {
        if !checkout {
            return super::incompatible_reset();
        }
        sequence::state(ctx, "BISECT_RESET_WHEN_FOUND", auto.contents())?;
    }
    let command = quoted(args);
    let label = String::from_utf8_lossy(&command);
    // Once a user command has run it must never be retried as a fallback.
    let after_command = |err: Error| match err.reason() {
        fori_core::Reason::Unsupported(_) => Error::invalid(format!("cannot continue bisect run: {err}")),
        _ => err,
    };
    let mut checked = false;
    loop {
        let code = execute(ctx, &command)?;
        if !checked && matches!(code, 126 | 127) {
            checked = true;
            let refs = refs::store::<H>(ctx)?;
            let mut known = None;
            ranges::ref_pages(&*refs, prefix.as_bytes(), |page| {
                known = known.or_else(|| page.rows().next().map(|row| row.id));
                Ok(())
            })?;
            let name = RefName::new(if checkout { b"HEAD" } else { b"BISECT_HEAD" })?;
            let current = refs.resolve(name)?.id.ok_or_else(|| Error::invalid("missing bisect revision"))?;
            let known = known.ok_or_else(|| Error::invalid("missing known good revision"))?;
            drop(refs);
            visit(ctx, known, checkout).map_err(after_command)?;
            let control = execute(ctx, &command);
            visit(ctx, current, checkout).map_err(after_command)?;
            let control = control?;
            if control >= 128 {
                eprintln!("error: unable to verify {label} on '{}' revision", terms.good);
                return Ok(ExitStatus::Failure);
            }
            if control == code {
                eprintln!("error: bogus exit code {code} for '{}' revision", terms.good);
                return Ok(ExitStatus::Failure);
            }
        }
        let mark = match code {
            0 => terms.good.as_bytes(),
            125 => b"skip",
            128.. => {
                eprintln!("error: bisect run failed: exit code {code} from {label} is < 0 or >= 128");
                return Ok(ExitStatus::Code(code));
            }
            _ => terms.bad.as_bytes(),
        };
        if file(ctx, "BISECT_START")?.is_empty() {
            eprintln!(
                "error: bisect run failed: 'git bisect {}' exited with error code -1",
                String::from_utf8_lossy(mark)
            );
            return Ok(ExitStatus::Failure);
        }
        let mut finished = false;
        let status = step::<H>(ctx, &[mark], SessionStep::Run(&mut finished)).map_err(after_command)?;
        if status == ExitStatus::Code(2) {
            eprintln!("error: bisect run cannot continue any more");
        }
        if finished {
            ctx.line(format!("bisect found first '{}' commit", terms.bad).as_bytes())?;
        }
        if finished || status != ExitStatus::Success {
            return Ok(status);
        }
    }
}

#[test]
fn quotes_each_argument() {
    assert_eq!(quoted(&[b"cmd", b"", b"a'b", b"!", b"$@"]), br#"'cmd' '' 'a'\''b' ''\!'' '$@'"#);
}
