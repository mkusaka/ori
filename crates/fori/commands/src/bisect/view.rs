use super::{Context, Error, ExitStatus, HashKind, RefName, Result, file, ranges, refs, replay, session, unsupported};
use std::{
    ffi::OsString,
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::PermissionsExt,
    },
    process::{Command, Stdio},
};

fn graphical() -> bool {
    ["DISPLAY", "SESSIONNAME", "MSYSTEM", "SECURITYSESSIONID"].iter().any(|name| std::env::var_os(name).is_some())
        && std::env::var_os("PATH").is_some_and(|paths| {
            std::env::split_paths(&paths).any(|dir| {
                dir.join("gitk").metadata().is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
            })
        })
}

pub(super) fn show<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let raw = file(ctx, "BISECT_TERMS")?;
    let terms = session::Session::parse(b"next", &[], &raw, |_| Ok(false))?;
    let refs = refs::store::<H>(ctx)?;
    let mut good = false;
    let prefix = format!("refs/bisect/{}-", terms.good);
    ranges::ref_pages(&*refs, prefix.as_bytes(), |page| {
        good |= page.rows().next().is_some();
        Ok(())
    })?;
    let bad = format!("refs/bisect/{}", terms.bad);
    if !good || refs.resolve(RefName::new(bad.as_bytes())?)?.id.is_none() {
        eprintln!("error: need both '{}' and '{}' revisions", terms.good, terms.bad);
        return Ok(ExitStatus::Failure);
    }
    let (tool, rest) = match args.split_first() {
        None if graphical() => (b"gitk".as_slice(), args),
        None => (b"log".as_slice(), args),
        Some((arg, _)) if arg.as_bytes().starts_with(b"-") => (b"log".as_slice(), args),
        Some((arg, rest)) => (arg.as_bytes(), rest),
    };
    let mut options = rest.to_vec();
    options.extend([OsString::from("--bisect"), OsString::from("--")]);
    let names = file(ctx, "BISECT_NAMES")?;
    options.extend(replay::unquote(names.trim_ascii())?.into_iter().map(OsString::from_vec));
    match tool {
        b"log" => crate::log::run(ctx, &options),
        b"gitk" | b"tig" if ctx.overrides.is_empty() => {
            let tool = std::ffi::OsStr::from_bytes(tool);
            let status = Command::new(tool)
                .current_dir(ctx.repo.layout.worktree.as_ref().unwrap_or(&ctx.cwd))
                .stdin(Stdio::null())
                .args(&options)
                .status()
                .map_err(|err| Error::io("run", tool, err))?;
            Ok(ExitStatus::Code(status.code().and_then(|n| u8::try_from(n).ok()).unwrap_or(1)))
        }
        _ => Err(unsupported()),
    }
}
