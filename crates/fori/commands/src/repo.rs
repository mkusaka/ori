//! Repository discovery has already resolved environment overrides and gitfiles.
mod structure;
use crate::{Context, ExitStatus, output_error, rev_parse};
use fori_core::{Error, Format, Result};
use fori_repo::RefStorage;
use std::{ffi::OsString, os::unix::ffi::OsStrExt, path::Path};

// Public field names and order from builtin/repo.c:repo_info_field.
const KEYS: &[&[u8]] = &[
    b"layout.bare",
    b"layout.shallow",
    b"object.format",
    b"objects.storageFormat",
    b"path.commondir.absolute",
    b"path.commondir.relative",
    b"path.gitdir.absolute",
    b"path.gitdir.relative",
    b"path.index.absolute",
    b"path.index.relative",
    b"path.prefix",
    b"path.superprojectworkingtree.absolute",
    b"path.superprojectworkingtree.relative",
    b"path.workingtree.absolute",
    b"path.workingtree.relative",
    b"references.storageFormat",
];

// Usage and option descriptions from builtin/repo.c:cmd_repo_info.
const USAGE:&[u8]=b"usage: git repo info [--format=(lines|nul) | -z] [--all | <key>...]\n   or: git repo info --keys [--format=(lines|nul) | -z]\n\n    --format <format>     output format\n    -z                    synonym for --format=nul\n    --[no-]all            print all keys/values\n    --[no-]keys           show keys\n\n";

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut args = args.iter().map(|a| a.as_bytes());
    match args.next() {
        Some(b"structure") => return structure::run(ctx, args),
        Some(b"info") => (),
        _ => return Err(Error::unsupported("repo subcommand")),
    }
    let mut all = false;
    let mut keys = false;
    let mut format = b"lines".as_slice();
    let mut fields = Vec::new();
    while let Some(arg) = args.next() {
        match arg {
            b"-h" => {
                ctx.out.write_all(USAGE).map_err(output_error)?;
                return Ok(ExitStatus::Success);
            }
            b"--" => {
                fields.extend(args);
                break;
            }
            b"--all" => all = true,
            b"--no-all" => all = false,
            b"--keys" => keys = true,
            b"--no-keys" => keys = false,
            b"-z" => format = b"nul",
            a if a == b"--format" || a.starts_with(b"--format=") => {
                let Some(v) = a.strip_prefix(b"--format=").or_else(|| args.next()) else {
                    return Ok(ExitStatus::Usage);
                };
                if !matches!(v, b"nul" | b"lines" | b"table") {
                    return Err(Error::invalid(format!("invalid format '{}'", String::from_utf8_lossy(v))));
                }
                format = v;
            }
            a if a.starts_with(b"-") => return Err(Error::unsupported("repo info option")),
            a => fields.push(a),
        }
    }
    if keys && (all || !fields.is_empty()) {
        return Err(Error::invalid("--keys cannot be used with a <key> or --all"));
    }
    if format == b"table" {
        return Err(Error::invalid(if keys {
            "--keys can only be used with --format=lines or --format=nul"
        } else {
            "unsupported output format"
        }));
    }
    if all && !fields.is_empty() {
        return Err(Error::invalid("--all and <key> cannot be used together"));
    }
    let fields = if keys || all { KEYS } else { &fields };
    let parent = if !keys && fields.iter().any(|k| k.starts_with(b"path.superprojectworkingtree.") && KEYS.contains(k))
    {
        rev_parse::superproject(ctx)?
    } else {
        None
    };
    let high = ctx.repo.config.boolean("core.quotepath", true)?;
    let nul = format == b"nul";
    let mut result = ExitStatus::Success;
    let mut data = Vec::new();
    for &key in fields {
        if !KEYS.contains(&key) {
            eprintln!("error: key '{}' not found", String::from_utf8_lossy(key));
            result = ExitStatus::Negative;
            continue;
        }
        data.extend_from_slice(key);
        if !keys {
            let val = value(ctx, key, parent.as_deref())?;
            if nul {
                data.push(b'\n');
                data.extend_from_slice(&val);
            } else {
                data.push(b'=');
                fori_diff::quote_path(&mut data, &val, high);
            }
        }
        data.push(if nul { 0 } else { b'\n' });
    }
    ctx.out.write_all(&data).map_err(output_error)?;
    Ok(result)
}

fn value(ctx: &Context<'_>, key: &[u8], parent: Option<&Path>) -> Result<Vec<u8>> {
    let layout = &ctx.repo.layout;
    let flag = |b: bool| if b { b"true".to_vec() } else { b"false".to_vec() };
    Ok(match key {
        b"layout.bare" => flag(layout.worktree.is_none() && ctx.repo.config.boolean("core.bare", true)?),
        b"layout.shallow" => flag(match ctx.repo.local_env("GIT_SHALLOW_FILE") {
            Some(path) => !path.is_empty() && ctx.cwd.join(path).is_file(),
            None => layout.common_dir.join("shallow").is_file(),
        }),
        b"object.format" => match layout.format {
            Format::Sha1 => b"sha1".to_vec(),
            Format::Sha256 => b"sha256".to_vec(),
        },
        b"objects.storageFormat" => b"files".to_vec(),
        b"references.storageFormat" => match layout.ref_storage {
            RefStorage::Files => b"files".to_vec(),
            RefStorage::Reftable => b"reftable".to_vec(),
        },
        b"path.prefix" => layout.prefix.to_vec(),
        _ => {
            let path = if key.starts_with(b"path.gitdir.") {
                Some(layout.git_dir.as_path())
            } else if key.starts_with(b"path.commondir.") {
                Some(layout.common_dir.as_path())
            } else if key.starts_with(b"path.index.") {
                Some(layout.index_file.as_path())
            } else if key.starts_with(b"path.workingtree.") {
                layout.worktree.as_deref()
            } else {
                parent
            };
            match path {
                None => Vec::new(),
                Some(p) if key.ends_with(b".relative") => rev_parse::relative(&ctx.cwd, p),
                Some(p) => p.as_os_str().as_bytes().to_vec(),
            }
        }
    })
}
