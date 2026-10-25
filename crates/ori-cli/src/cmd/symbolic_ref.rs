use std::ffi::OsString;

use ori_core::refs::{ExpectedValue, RefChange, RefValue, valid_refname};
use ori_core::repo::Repository;
use ori_core::{Error, Result};

const USAGE: &str = "usage: git symbolic-ref [-m <reason>] <name> <ref>\n   or: git symbolic-ref [-q] [--short] [--no-recurse] <name>\n   or: git symbolic-ref --delete [-q] <name>";

pub fn run(args: &[OsString]) -> Result<()> {
    let mut quiet = false;
    let mut short = false;
    let mut recurse = true;
    let mut delete = false;
    let mut message = None;
    let mut names = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let text = args[i]
            .to_str()
            .ok_or_else(|| usage("invalid symbolic-ref argument"))?;
        match text {
            "-q" | "--quiet" => quiet = true,
            "--short" => short = true,
            "--recurse" => recurse = true,
            "--no-recurse" => recurse = false,
            "-d" | "--delete" => delete = true,
            "-m" | "--message" => {
                i += 1;
                message = Some(
                    args.get(i)
                        .ok_or_else(|| usage("option requires a message"))?
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            "--" => names.extend(
                args[i + 1..]
                    .iter()
                    .map(|arg| arg.to_string_lossy().into_owned()),
            ),
            _ if text.starts_with('-') => {
                return Err(usage(format!(
                    "unknown option `{}`",
                    text.trim_start_matches('-')
                )));
            }
            _ => names.push(text.to_owned()),
        }
        i += 1;
    }
    let Some(name) = names.first() else {
        return Err(Error::Usage(format!("{USAGE}\n")));
    };
    let repo = Repository::discover()?;
    if delete {
        if names.len() != 1 {
            return Err(Error::Usage(format!("{USAGE}\n")));
        }
        let change = RefChange {
            name: name.clone(),
            new_value: None,
            expected: ExpectedValue::Exists,
            verify_only: false,
            no_deref: true,
            create_reflog: false,
        };
        return match repo.apply_ref_transaction(&[change], message.as_deref()) {
            Ok(()) => Ok(()),
            Err(_) => Err(Error::Exit(1, String::new())),
        };
    }
    if names.len() == 2 {
        let target = &names[1];
        if !target.starts_with("refs/") || !valid_refname(target, false, false) {
            return Err(Error::fatal(
                "refusing to create a symbolic ref with a non-fully qualified name",
            ));
        }
        let change = RefChange {
            name: name.clone(),
            new_value: Some(RefValue::Symbolic(target.clone())),
            expected: ExpectedValue::Any,
            verify_only: false,
            no_deref: true,
            create_reflog: false,
        };
        return repo.apply_ref_transaction(&[change], message.as_deref());
    }
    if names.len() != 1 {
        return Err(Error::Usage(format!("{USAGE}\n")));
    }
    let Some(mut target) = repo.read_ref_value(name)? else {
        return Err(if quiet {
            Error::Exit(1, String::new())
        } else {
            Error::Exit(1, format!("fatal: ref {name} is not a symbolic ref"))
        });
    };
    let RefValue::Symbolic(mut value) = target else {
        return Err(if quiet {
            Error::Exit(1, String::new())
        } else {
            Error::Exit(1, format!("fatal: ref {name} is not a symbolic ref"))
        });
    };
    if recurse {
        for _ in 0..16 {
            match repo.read_ref_value(&value)? {
                Some(RefValue::Symbolic(next)) => value = next,
                _ => break,
            }
        }
    }
    if short {
        value = value
            .strip_prefix("refs/heads/")
            .unwrap_or(&value)
            .to_owned();
    }
    println!("{value}");
    target = RefValue::Symbolic(value);
    let _ = target;
    Ok(())
}

fn usage(message: impl Into<String>) -> Error {
    Error::Usage(format!("error: {}\n{USAGE}", message.into()))
}
