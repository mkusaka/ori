use std::ffi::OsString;

use ori_core::refs::{ExpectedValue, RefChange, RefValue, valid_refname};
use ori_core::repo::Repository;
use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, OptionKind, ParsedArgs, ParsedToken};
use super::plumbing::resolve_object_name;

pub(super) const USAGE: &str = "usage: git refs <subcommand>";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(None, "strict", false, "strictly verify reference names"),
    Opt::boolean(None, "verbose", false, "be verbose"),
    Opt::boolean(None, "no-deref", false, "do not dereference symbolic refs"),
    Opt::boolean(None, "create-reflog", false, "create a reflog"),
    Opt::string(
        Some('m'),
        "message",
        "reason",
        false,
        "reason for the update",
    ),
    Opt::string(
        None,
        "format",
        "format",
        true,
        "format to use for the output",
    ),
    Opt::new(
        None,
        Some("count"),
        OptionKind::Integer {
            unit_suffixes: true,
        },
        true,
        Some("n"),
        "show only <n> matched refs",
    ),
    Opt::string_list(None, "sort", "key", true, "field name to sort on"),
    Opt::string(
        None,
        "points-at",
        "object",
        true,
        "print only refs which point at the object",
    ),
    Opt::string_list(None, "exclude", "pattern", true, "exclude matching refs"),
    Opt::string_list(None, "include", "pattern", false, "include matching refs"),
    Opt::string(
        None,
        "start-after",
        "marker",
        true,
        "start iteration after the marker",
    ),
    Opt::boolean(Some('s'), "shell", true, "quote placeholders for shells"),
    Opt::boolean(Some('p'), "perl", true, "quote placeholders for perl"),
    Opt::boolean(None, "python", true, "quote placeholders for python"),
    Opt::boolean(None, "tcl", true, "quote placeholders for Tcl"),
    Opt::boolean(
        None,
        "ignore-case",
        true,
        "sort and filter case-insensitively",
    ),
    Opt::boolean(
        None,
        "omit-empty",
        true,
        "omit output for empty formatted refs",
    ),
    Opt::boolean(
        None,
        "include-root-refs",
        true,
        "include HEAD and pseudorefs",
    ),
    Opt::optional(
        None,
        "merged",
        "commit",
        false,
        "print only refs merged into commit",
    ),
    Opt::optional(
        None,
        "no-merged",
        "commit",
        false,
        "print only refs not merged into commit",
    ),
    Opt::optional(
        None,
        "contains",
        "commit",
        false,
        "print only refs containing commit",
    ),
    Opt::optional(
        None,
        "no-contains",
        "commit",
        false,
        "print only refs not containing commit",
    ),
    Opt::boolean(None, "all", false, "pack all refs"),
    Opt::boolean(None, "prune", true, "prune loose refs after packing"),
    Opt::boolean(
        None,
        "auto",
        false,
        "pack refs according to repository state",
    ),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    let subcommand = parsed
        .arguments
        .first()
        .and_then(|arg| arg.to_str())
        .ok_or_else(|| usage("subcommand is required"))?;
    match subcommand {
        "list" => super::for_each_ref::run(without_subcommand(&parsed)),
        "optimize" => super::pack_refs::run(without_subcommand(&parsed)),
        "exists" => {
            let names = remaining_args(&parsed);
            if names.len() != 1 {
                return Err(usage("refs exists requires a refname"));
            }
            let name = names[0].to_str().ok_or_else(|| usage("invalid refname"))?;
            match Repository::discover()?.ref_exists(name)? {
                true => Ok(()),
                false => Err(Error::Exit(2, String::new())),
            }
        }
        "verify" => {
            let strict = parsed.is_set("strict");
            let repo = Repository::discover()?;
            for arg in remaining_args(&parsed) {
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
        "create" | "update" | "delete" => write_ref(subcommand, &parsed),
        "rename" => rename(&remaining_args(&parsed)),
        _ => Err(usage(format!("unknown subcommand `{subcommand}'"))),
    }
}

fn without_subcommand(parsed: &ParsedArgs) -> ParsedArgs {
    let mut result = parsed.clone();
    if !result.arguments.is_empty() {
        result.arguments.remove(0);
    }
    let mut removed = false;
    result.ordered.retain(|token| {
        if !removed && matches!(token, ParsedToken::Argument(_)) {
            removed = true;
            false
        } else {
            true
        }
    });
    result
}

fn remaining_args(parsed: &ParsedArgs) -> Vec<OsString> {
    parsed.arguments.iter().skip(1).cloned().collect()
}

fn write_ref(operation: &str, parsed: &ParsedArgs) -> Result<()> {
    let positional = remaining_args(parsed)
        .iter()
        .map(|value| {
            value
                .to_str()
                .map(str::to_owned)
                .ok_or_else(|| usage("invalid ref argument"))
        })
        .collect::<Result<Vec<_>>>()?;
    let message = parsed
        .value("message")
        .map(|value| value.to_string_lossy().into_owned());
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
        Some(RefValue::Oid(resolve_object_name(&repo, raw)?))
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
    repo.apply_ref_transaction(
        &[RefChange {
            name: positional[0].clone(),
            new_value,
            expected,
            verify_only: false,
            no_deref: parsed.is_set("no-deref"),
            create_reflog: parsed.is_set("create-reflog"),
        }],
        message.as_deref(),
    )
}

fn rename(args: &[OsString]) -> Result<()> {
    let values = args
        .iter()
        .map(|arg| arg.to_str().ok_or_else(|| usage("invalid refname")))
        .collect::<Result<Vec<_>>>()?;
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
    Error::Usage(format!("error: {}\n{USAGE}", message.into()))
}
