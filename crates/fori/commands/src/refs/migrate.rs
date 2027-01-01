use crate::{
    Context, ExitStatus,
    effects::{
        migration::{Migration, Snapshot},
        refs,
    },
};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_repo::{Hooks, RefStorage};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};
pub(super) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let (mut dry, mut logs, mut target) = (false, true, None);
    let mut args = args.iter().map(|a| a.as_bytes());
    while let Some(arg) = args.next() {
        match arg {
            b"--dry-run" => dry = true,
            b"--no-reflog" => logs = false,
            b"--reflog" => logs = true,
            b"--ref-storage-format" | b"--ref-format" => target = args.next(),
            _ => {
                let Some(value) =
                    arg.strip_prefix(b"--ref-storage-format=").or_else(|| arg.strip_prefix(b"--ref-format="))
                else {
                    if arg.starts_with(b"-") {
                        return Err(Error::unsupported("reference migration option"));
                    }
                    eprintln!("usage: too many arguments");
                    return Ok(ExitStatus::Usage);
                };
                target = Some(value);
            }
        }
    }
    let Some(target) = target else {
        eprintln!("usage: missing --ref-storage-format=<format>");
        return Ok(ExitStatus::Usage);
    };
    if target.contains(&b':') {
        return Err(Error::unsupported("reference storage URI migration"));
    }
    let storage = match target {
        b"files" => RefStorage::Files,
        b"reftable" => RefStorage::Reftable,
        _ => {
            eprintln!("error: unknown ref storage format '{}'", String::from_utf8_lossy(target));
            return Ok(ExitStatus::Negative);
        }
    };
    if storage == ctx.repo.layout.ref_storage {
        existing_stages(&ctx.repo.layout.common_dir);
        eprintln!("error: repository already uses '{}' format", String::from_utf8_lossy(target));
        return Ok(ExitStatus::Negative);
    }
    if ctx.repo.layout.git_dir != ctx.repo.layout.common_dir || crate::worktree::stable_registrations(ctx)?.len() > 1 {
        eprintln!("error: migrating repositories with worktrees is not supported yet");
        return Ok(ExitStatus::Negative);
    }
    let hooks = Hooks::new(&ctx.repo)?;
    if hooks.find("reference-transaction").is_some() || hooks.configured("reference-transaction")?.next().is_some() {
        return Err(Error::unsupported("migration with reference hooks"));
    }
    if ctx.storage()?.shared_repository != 0 {
        return Err(Error::unsupported("migration of shared repository"));
    }
    match ctx.repo.layout.format {
        Format::Sha1 => migrate::<Sha1>(ctx, storage, logs, dry),
        Format::Sha256 => migrate::<Sha256>(ctx, storage, logs, dry),
    }
}

// A retry may find a partially retired store. Never infer ownership or
// remove a previous stage: it could also be a deliberate dry run.
fn existing_stages(root: &std::path::Path) {
    let entries = match fori_core::directory_names(root) {
        Ok(entries) => entries,
        Err(e) => return eprintln!("warning: cannot list migration paths: {e}"),
    };
    for name in entries {
        if name.as_bytes().starts_with(b"ref_migration.") {
            eprintln!("warning: existing migration path: {}", root.join(name).display());
        }
    }
}

fn migrate<H: HashKind>(ctx: &mut Context<'_>, storage: RefStorage, logs: bool, dry: bool) -> Result<ExitStatus> {
    let root = &ctx.repo.layout.common_dir;
    let tables = storage == RefStorage::Reftable;
    let before = Snapshot::inspect(root, tables).inspect_err(|_| existing_stages(root))?;
    let backend = refs::tables::<H>(ctx)?;
    let image = if tables { backend.from_files(&refs::files(ctx)?, logs)? } else { backend.to_files(logs)? };
    match before.stage::<H>(ctx, image, dry).inspect_err(|_| existing_stages(root))? {
        Migration::Install(ready) => ready.install()?,
        Migration::DryRun(dir) => {
            let display = if ctx.repo.dot_git_here() { dir.strip_prefix(&ctx.cwd).unwrap_or(&dir) } else { &dir };
            ctx.line(
                format!("Finished dry-run migration of refs, the result can be found at '{}'", display.display())
                    .as_bytes(),
            )?;
        }
    }
    Ok(ExitStatus::Success)
}
