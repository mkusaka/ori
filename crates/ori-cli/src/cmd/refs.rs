use std::ffi::OsString;

use ori_core::refs::{ExpectedValue, RefChange, RefValue, valid_refname};
use ori_core::repo::Repository;
use ori_core::{Error, Result};

use super::plumbing::resolve_object_name;

pub fn run(args: &[OsString]) -> Result<()> {
    let Some(subcommand) = args.first().and_then(|s| s.to_str()) else {
        return Err(usage("subcommand is required"));
    };
    match subcommand {
        "list" => super::for_each_ref::run_args(&args[1..]),
        "exists" => {
            if args.len() != 2 {
                return Err(usage("refs exists requires a refname"));
            }
            let name = args[1].to_str().ok_or_else(|| usage("invalid refname"))?;
            match Repository::discover()?.ref_exists(name)? {
                true => Ok(()),
                false => Err(Error::Exit(2, String::new())),
            }
        }
        "verify" => {
            let strict = args.iter().any(|a| a == "--strict");
            let _verbose = args.iter().any(|a| a == "--verbose");
            let repo = Repository::discover()?;
            for arg in args[1..]
                .iter()
                .filter(|a| *a != "--strict" && *a != "--verbose")
            {
                let name = arg.to_str().ok_or_else(|| usage("invalid refname"))?;
                if !valid_refname(name, false, false) || repo.read_ref_value(name)?.is_none() {
                    if strict {
                        return Err(Error::fatal(format!("invalid ref: {name}")));
                    }
                    return Err(Error::Exit(1, String::new()));
                }
            }
            Ok(())
        }
        "optimize" => super::pack_refs::run_args(&args[1..]),
        "create" | "update" | "delete" => write_ref(subcommand, &args[1..]),
        "rename" => rename(&args[1..]),
        _ => Err(usage(format!("unknown subcommand `{subcommand}'"))),
    }
}

fn write_ref(operation: &str, args: &[OsString]) -> Result<()> {
    let mut no_deref = false;
    let mut create_reflog = false;
    let mut message = None;
    let mut positional = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].to_string_lossy();
        match arg.as_ref() {
            "--no-deref" => no_deref = true,
            "--create-reflog" => create_reflog = true,
            "--message" | "-m" => {
                i += 1;
                message = Some(
                    args.get(i)
                        .ok_or_else(|| usage("missing message"))?
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            _ if arg.starts_with('-') => return Err(usage(format!("unknown option `{arg}'"))),
            _ => positional.push(arg.into_owned()),
        }
        i += 1;
    }
    let repo = Repository::discover()?;
    if positional.is_empty() {
        return Err(usage("missing refname"));
    }
    let new_value = if operation == "delete" {
        None
    } else {
        let raw = positional
            .get(1)
            .ok_or_else(|| usage("missing new value"))?;
        let oid = resolve_object_name(&repo, raw)?;
        Some(RefValue::Oid(oid))
    };
    let expected = if operation == "create" {
        ExpectedValue::Missing
    } else if let Some(old) = positional.get(2) {
        ExpectedValue::Oid(resolve_object_name(&repo, old)?)
    } else if operation == "delete" {
        ExpectedValue::Exists
    } else {
        ExpectedValue::Any
    };
    let change = RefChange {
        name: positional[0].clone(),
        new_value,
        expected,
        verify_only: false,
        no_deref,
        create_reflog,
    };
    repo.apply_ref_transaction(&[change], message.as_deref())
}

fn rename(args: &[OsString]) -> Result<()> {
    let values = args.iter().filter_map(|a| a.to_str()).collect::<Vec<_>>();
    if values.len() != 2 {
        return Err(usage("refs rename requires old and new refnames"));
    }
    let repo = Repository::discover()?;
    let old = repo
        .read_ref_value(values[0])?
        .ok_or_else(|| Error::fatal(format!("ref '{}' does not exist", values[0])))?;
    let oid = match old {
        RefValue::Oid(oid) => oid,
        RefValue::Symbolic(target) => repo.resolve_ref(&target)?,
    };
    repo.apply_ref_transaction(
        &[
            RefChange {
                name: values[0].to_owned(),
                new_value: None,
                expected: ExpectedValue::Oid(oid),
                verify_only: false,
                no_deref: true,
                create_reflog: false,
            },
            RefChange {
                name: values[1].to_owned(),
                new_value: Some(RefValue::Oid(oid)),
                expected: ExpectedValue::Missing,
                verify_only: false,
                no_deref: true,
                create_reflog: false,
            },
        ],
        None,
    )
}

fn usage(message: impl Into<String>) -> Error {
    Error::Usage(format!(
        "error: {}\nusage: git refs <subcommand>",
        message.into()
    ))
}
