use std::ffi::OsString;
use std::fs;

use ori_core::config::Config;
use ori_core::ident::{IdentityRole, build_identity};
use ori_core::object::{GitObject, ObjectKind};
use ori_core::refs::{ExpectedValue, RefChange, RefValue, valid_refname};
use ori_core::repo::Repository;
use ori_core::wildmatch::{WM_CASEFOLD, wildmatch_str};
use ori_core::{Error, Result};

use super::plumbing::resolve_object_name;

pub fn run(args: &[OsString]) -> Result<()> {
    let mut list = false;
    let mut delete = false;
    let mut force = false;
    let mut annotate = false;
    let mut verify = false;
    let mut create_reflog = false;
    let mut ignore_case = false;
    let mut message = None;
    let mut format = None;
    let mut sorts = Vec::new();
    let mut lines = 0usize;
    let mut positional = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].to_string_lossy();
        match arg.as_ref() {
            "-l" | "--list" => list = true,
            "-d" | "--delete" => delete = true,
            "-f" | "--force" => force = true,
            "-a" | "--annotate" => annotate = true,
            "-m" | "--message" => {
                i += 1;
                message = Some(
                    args.get(i)
                        .ok_or_else(|| usage("missing tag message"))?
                        .to_string_lossy()
                        .into_owned(),
                );
                annotate = true;
            }
            "-n" => {
                list = true;
                lines = 1;
            }
            "-i" | "--ignore-case" => {
                list = true;
                ignore_case = true;
            }
            "-v" | "--verify" => verify = true,
            "--create-reflog" => create_reflog = true,
            "--format" => {
                list = true;
                i += 1;
                format = Some(
                    args.get(i)
                        .ok_or_else(|| usage("--format requires a value"))?
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            "--sort" => {
                i += 1;
                sorts.push(
                    args.get(i)
                        .ok_or_else(|| usage("--sort requires a value"))?
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            "--color" | "--no-color" | "--omit-empty" | "-e" | "--no-sign" => (),
            "-s" | "--sign" | "-u" | "--local-user" | "-F" | "--file" => {
                return Err(Error::fatal(
                    "signed tags and tag message files are not supported by this build",
                ));
            }
            "--merged" | "--no-merged" | "--contains" | "--no-contains" | "--points-at" => {
                return Err(Error::fatal(
                    "tag reachability filtering is not supported by this build",
                ));
            }
            "--" => {
                positional.extend(
                    args[i + 1..]
                        .iter()
                        .map(|v| v.to_string_lossy().into_owned()),
                );
                break;
            }
            _ if arg.starts_with("-n") && arg.len() > 2 => {
                list = true;
                lines = arg[2..].parse().unwrap_or(1);
            }
            _ if arg.starts_with("--format=") => {
                list = true;
                format = Some(arg[9..].to_owned());
            }
            _ if arg.starts_with("--sort=") => sorts.push(arg[7..].to_owned()),
            _ if arg.starts_with("--color=") => (),
            _ if arg.starts_with("--merged=")
                || arg.starts_with("--no-merged=")
                || arg.starts_with("--contains=")
                || arg.starts_with("--no-contains=")
                || arg.starts_with("--points-at=") =>
            {
                return Err(Error::fatal(
                    "tag reachability filtering is not supported by this build",
                ));
            }
            _ if arg.starts_with('-') => return Err(usage(format!("unknown option `{arg}'"))),
            _ => positional.push(arg.into_owned()),
        }
        i += 1;
    }
    let repo = Repository::discover()?;
    if (delete && (annotate || message.is_some() || list || verify))
        || (list && (annotate || message.is_some() || force))
        || ((annotate || force) && positional.is_empty())
    {
        return Err(usage("incompatible tag modes"));
    }
    if delete {
        return delete_tags(&repo, &positional);
    }
    if verify {
        return Err(Error::fatal(
            "tag signature verification is not supported by this build",
        ));
    }
    if list || positional.is_empty() {
        return list_tags(
            &repo,
            &positional,
            lines,
            format.as_deref(),
            ignore_case,
            &sorts,
        );
    }
    if positional.len() > 2 {
        return Err(usage("too many arguments"));
    }
    let name = &positional[0];
    if name == "HEAD" || !valid_refname(&format!("refs/tags/{name}"), false, false) {
        return Err(Error::fatal(format!("'{name}' is not a valid tag name")));
    }
    let refname = format!("refs/tags/{name}");
    let exists = repo.ref_exists(&refname)?;
    if exists && !force {
        return Err(Error::fatal(format!("tag '{name}' already exists")));
    }
    let target_name = positional.get(1).map(String::as_str).unwrap_or("HEAD");
    let target = resolve_object_name(&repo, target_name)?;
    let target_object = repo.read_object(&target)?;
    let oid = if annotate || message.is_some() {
        let config = Config::read_all(Some(&repo))?;
        let identity = build_identity(
            IdentityRole::Committer,
            |key| std::env::var(key).ok(),
            |key| config.value(key).map(str::to_owned),
            || std::env::var("HOSTNAME").ok(),
        )?;
        let mut data = format!(
            "object {target}\ntype {}\ntag {name}\ntagger {}\n\n",
            target_object.kind.as_str(),
            identity.to_string_lossy()
        )
        .into_bytes();
        let mut msg = message.clone().unwrap_or_default();
        while msg.ends_with('\n') {
            msg.pop();
        }
        data.extend_from_slice(msg.as_bytes());
        data.push(b'\n');
        repo.write_object(&GitObject {
            kind: ObjectKind::Tag,
            data,
        })?
    } else {
        target
    };
    let change = RefChange {
        name: refname,
        new_value: Some(RefValue::Oid(oid)),
        expected: if exists {
            ExpectedValue::Any
        } else {
            ExpectedValue::Missing
        },
        verify_only: false,
        no_deref: true,
        create_reflog,
    };
    repo.apply_ref_transaction(&[change], message.as_deref())
}

fn list_tags(
    repo: &Repository,
    patterns: &[String],
    lines: usize,
    format: Option<&str>,
    ignore_case: bool,
    sorts: &[String],
) -> Result<()> {
    if let Some(format) = format {
        let mut args = vec![
            OsString::from(format!("--format={format}")),
            OsString::from("refs/tags"),
        ];
        args.extend(
            sorts
                .iter()
                .map(|sort| OsString::from(format!("--sort={sort}"))),
        );
        args.extend(patterns.iter().map(OsString::from));
        return super::for_each_ref::run_args(&args);
    }
    let config_sorts = if sorts.is_empty() {
        Config::read_all(Some(repo))?
            .get_all("tag.sort")
            .into_iter()
            .map(|entry| entry.value_or_true().to_owned())
            .collect::<Vec<_>>()
    } else {
        sorts.to_vec()
    };
    for sort in &config_sorts {
        super::for_each_ref::validate_sort_spec(sort)?;
    }
    let flags = if ignore_case { WM_CASEFOLD } else { 0 };
    let mut refs = repo
        .enumerate_refs()?
        .into_iter()
        .filter_map(|(name, oid)| {
            name.strip_prefix("refs/tags/")
                .map(|short| (short.to_owned(), oid))
        })
        .collect::<Vec<_>>();
    refs.retain(|(name, _)| {
        patterns.is_empty() || patterns.iter().any(|p| wildmatch_str(p, name, flags))
    });
    if config_sorts.is_empty() {
        refs.sort_by(|a, b| {
            if ignore_case {
                a.0.to_lowercase()
                    .cmp(&b.0.to_lowercase())
                    .then_with(|| a.0.cmp(&b.0))
            } else {
                a.0.cmp(&b.0)
            }
        });
    } else {
        let refs = &mut refs;
        let full_refs = refs
            .iter()
            .map(|(short, oid)| (format!("refs/tags/{short}"), *oid))
            .collect::<Vec<_>>();
        let mut full_refs = full_refs;
        super::for_each_ref::sort_ref_rows(repo, &mut full_refs, &config_sorts);
        let order = full_refs
            .into_iter()
            .map(|(name, _)| name.strip_prefix("refs/tags/").unwrap_or(&name).to_owned())
            .collect::<Vec<_>>();
        refs.sort_by_key(|(short, _)| order.iter().position(|n| n == short).unwrap_or(usize::MAX));
    }
    for (name, oid) in refs {
        if lines == 0 {
            println!("{name}");
            continue;
        }
        let object = repo.read_object(&oid).ok();
        let text = object
            .as_ref()
            .map(|o| String::from_utf8_lossy(&o.data).into_owned())
            .unwrap_or_default();
        let message = if object.as_ref().is_some_and(|o| o.kind == ObjectKind::Tag) {
            text.split_once("\n\n")
                .map(|(_, body)| body.trim().to_owned())
                .unwrap_or_default()
        } else {
            super::branch::commit_subject(text.as_bytes())
        };
        let subject = message.lines().take(lines).collect::<Vec<_>>().join(" ");
        println!("{name:<15} {subject}");
    }
    Ok(())
}

fn delete_tags(repo: &Repository, names: &[String]) -> Result<()> {
    if names.is_empty() {
        return Ok(());
    }
    for name in names {
        let refname = format!("refs/tags/{name}");
        let Some(RefValue::Oid(oid)) = repo.read_ref_value(&refname)? else {
            return Err(Error::fatal(format!("tag '{name}' not found")));
        };
        repo.apply_ref_transaction(
            &[RefChange {
                name: refname.clone(),
                new_value: None,
                expected: ExpectedValue::Oid(oid),
                verify_only: false,
                no_deref: true,
                create_reflog: false,
            }],
            None,
        )?;
        let _ = fs::remove_file(repo.common_dir.join("logs").join(&refname));
        println!(
            "Deleted tag '{name}' (was {})",
            oid.to_string().chars().take(7).collect::<String>()
        );
    }
    Ok(())
}
fn usage(message: impl Into<String>) -> Error {
    Error::Usage(format!(
        "error: {}\nusage: git tag [-a] [-f] [-m <msg>] <tagname> [<object>]",
        message.into()
    ))
}
