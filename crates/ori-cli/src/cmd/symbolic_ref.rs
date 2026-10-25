use ori_core::refs::{ExpectedValue, RefChange, RefValue, valid_refname};
use ori_core::repo::Repository;
use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};

pub(super) const USAGE: &str = "usage: git symbolic-ref [-m <reason>] <name> <ref>\n   or: git symbolic-ref [-q] [--short] [--no-recurse] <name>\n   or: git symbolic-ref --delete [-q] <name>";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('q'), "quiet", false, "quiet"),
    Opt::boolean(None, "short", false, "shorten the refname"),
    Opt::boolean(None, "recurse", true, "dereference symbolic refs"),
    Opt::boolean(Some('d'), "delete", false, "delete the symbolic ref"),
    Opt::string(
        Some('m'),
        "message",
        "reason",
        false,
        "set the reflog message",
    ),
    Opt::boolean(Some('h'), "help", false, "show the help"),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    let quiet = parsed.is_set("quiet");
    let short = parsed.is_set("short");
    let recurse = parsed.boolean("recurse").unwrap_or(true);
    let delete = parsed.is_set("delete");
    let message = parsed
        .value("message")
        .map(|value| value.to_string_lossy().into_owned());
    let names = parsed
        .arguments
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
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
