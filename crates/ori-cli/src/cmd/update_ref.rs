use std::ffi::OsString;
use std::io::{self, Read};

use ori_core::refs::{ExpectedValue, RefChange, RefValue};
use ori_core::repo::Repository;
use ori_core::{Error, ObjectId, Result};

use super::plumbing::resolve_object_name;

const USAGE: &str = "usage: git update-ref [<options>] -d <ref> [<old-oid>]\n   or: git update-ref [<options>] <ref> <new-oid> [<old-oid>]\n   or: git update-ref [<options>] --stdin [-z]";

pub fn run(args: &[OsString]) -> Result<()> {
    let mut message = None;
    let mut no_deref = false;
    let mut create_reflog = false;
    let mut suppress_auto_reflog = false;
    let mut delete = false;
    let mut stdin = false;
    let mut nul = false;
    let mut batch_updates = false;
    let mut positional = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].to_string_lossy();
        match arg.as_ref() {
            "-m" | "--message" => {
                i += 1;
                message = Some(
                    args.get(i)
                        .ok_or_else(|| usage("option requires a message"))?
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            "--no-deref" => no_deref = true,
            "--create-reflog" => {
                create_reflog = true;
                suppress_auto_reflog = false;
            }
            "--no-create-reflog" => {
                create_reflog = false;
                suppress_auto_reflog = true;
            }
            "-d" | "--delete" => delete = true,
            "--stdin" => stdin = true,
            "-z" => nul = true,
            "--batch-updates" => batch_updates = true,
            "-h" | "--help" => return Err(Error::UsageHelp(format!("{USAGE}\n"))),
            "--" => positional.extend(args[i + 1..].iter().cloned()),
            _ if arg.starts_with('-') => return Err(usage(format!("unknown option `{arg}'"))),
            _ => positional.push(args[i].clone()),
        }
        i += 1;
    }
    if stdin {
        if !positional.is_empty() {
            return Err(usage(
                "--stdin cannot be combined with positional arguments",
            ));
        }
        let mut input = Vec::new();
        io::stdin().read_to_end(&mut input)?;
        let repo = Repository::discover()?;
        let commands = parse_stdin(&input, nul, &repo, no_deref)?;
        if batch_updates {
            // Atomic behavior is safer than partially applying a rejected batch.
        }
        execute_stdin(
            &repo,
            commands,
            message.as_deref(),
            create_reflog,
            suppress_auto_reflog,
        )?;
        return Ok(());
    }
    if positional.is_empty() {
        return Err(Error::Usage(format!("{USAGE}\n")));
    }
    let names = positional
        .iter()
        .map(|arg| arg.to_str().ok_or_else(|| usage("non-UTF-8 ref name")))
        .collect::<Result<Vec<_>>>()?;
    let repo = Repository::discover()?;
    let (name, new_value, expected) = if delete {
        if names.is_empty() || names.len() > 2 {
            return Err(Error::Usage(format!("{USAGE}\n")));
        }
        let expected = match names.get(1) {
            Some(value) => parse_expected(value, &repo)?,
            None => ExpectedValue::Exists,
        };
        (names[0], None, expected)
    } else {
        if names.len() < 2 || names.len() > 3 {
            return Err(Error::Usage(format!("{USAGE}\n")));
        }
        let new = parse_oid(names[1], &repo)?;
        let expected = match names.get(2) {
            Some(value) => parse_expected(value, &repo)?,
            None => ExpectedValue::Any,
        };
        let value = (!new.is_null()).then_some(RefValue::Oid(new));
        (names[0], value, expected)
    };
    let mut change = RefChange {
        name: name.to_owned(),
        new_value,
        expected,
        verify_only: false,
        no_deref,
        create_reflog,
    };
    if delete && change.expected == ExpectedValue::Any {
        change.expected = ExpectedValue::Exists;
    }
    repo.apply_ref_transaction_mode(&[change], message.as_deref(), suppress_auto_reflog)
}

#[derive(Debug)]
enum StdinCommand {
    Update(RefChange),
    Start,
    Prepare,
    Commit,
    Abort,
}

fn parse_stdin(
    data: &[u8],
    nul: bool,
    repo: &Repository,
    default_no_deref: bool,
) -> Result<Vec<StdinCommand>> {
    let records = if nul {
        let mut records = Vec::new();
        let mut current = Vec::new();
        let mut boundary = false;
        if !data.is_empty() {
            for field in data.split(|byte| *byte == 0) {
                if field.is_empty() {
                    if current.is_empty() {
                        if boundary {
                            return Err(Error::fatal("empty command in input"));
                        }
                    } else {
                        records.push(std::mem::take(&mut current));
                        boundary = true;
                    }
                } else {
                    current.push(String::from_utf8_lossy(field).into_owned());
                    boundary = false;
                }
            }
        }
        if !current.is_empty() {
            records.push(current);
        }
        records
    } else {
        data.split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .map(parse_quoted_line)
            .collect::<Result<Vec<_>>>()?
    };
    let mut commands = Vec::new();
    let mut next_no_deref = false;
    for record in records {
        let Some(first) = record.first() else {
            continue;
        };
        let (command, inline) = first
            .split_once(' ')
            .map_or((first.as_str(), None), |(a, b)| (a, Some(b)));
        let mut args = Vec::new();
        if let Some(value) = inline {
            args.push(value.to_owned());
        }
        args.extend(record.iter().skip(1).cloned());
        if matches!(command, "start" | "prepare" | "commit" | "abort") {
            if !args.is_empty() {
                return Err(usage(format!("invalid {command} command")));
            }
            commands.push(match command {
                "start" => StdinCommand::Start,
                "prepare" => StdinCommand::Prepare,
                "commit" => StdinCommand::Commit,
                _ => StdinCommand::Abort,
            });
            continue;
        }
        if command == "option" {
            if args.first().map(String::as_str) != Some("no-deref") {
                return Err(usage(format!(
                    "unknown option: {}",
                    args.first().map(String::as_str).unwrap_or("")
                )));
            }
            next_no_deref = true;
            continue;
        }
        let require = match command {
            "update" | "create" | "symref-update" | "symref-create" => 2,
            "delete" | "verify" | "symref-delete" | "symref-verify" => 1,
            _ => return Err(usage(format!("unknown command: {command}"))),
        };
        if args.len() < require {
            return Err(usage("missing argument in --stdin input"));
        }
        if matches!(command, "symref-delete" | "symref-verify")
            && !default_no_deref
            && !next_no_deref
        {
            return Err(Error::fatal(format!(
                "{command}: cannot operate with deref mode"
            )));
        }
        let refname = args[0].clone();
        let optional = args.get(require).filter(|s| !s.is_empty());
        let mut change = match command {
            "update" => {
                let oid = parse_oid(&args[1], repo)?;
                let expected = optional
                    .map(|s| parse_expected(s, repo))
                    .transpose()?
                    .unwrap_or(ExpectedValue::Any);
                RefChange {
                    name: refname,
                    new_value: (!oid.is_null()).then_some(RefValue::Oid(oid)),
                    expected,
                    verify_only: false,
                    no_deref: false,
                    create_reflog: false,
                }
            }
            "create" => {
                let oid = parse_oid(&args[1], repo)?;
                if oid.is_null() {
                    return Err(usage("zero value is not allowed for create"));
                }
                RefChange {
                    name: refname,
                    new_value: Some(RefValue::Oid(oid)),
                    expected: ExpectedValue::Missing,
                    verify_only: false,
                    no_deref: false,
                    create_reflog: false,
                }
            }
            "delete" => {
                let expected = optional
                    .map(|s| parse_expected(s, repo))
                    .transpose()?
                    .unwrap_or(ExpectedValue::Exists);
                if expected == ExpectedValue::Missing {
                    return Err(usage("zero value is not allowed for delete"));
                }
                RefChange {
                    name: refname,
                    new_value: None,
                    expected,
                    verify_only: false,
                    no_deref: false,
                    create_reflog: false,
                }
            }
            "verify" => {
                let expected = optional
                    .map(|s| parse_expected(s, repo))
                    .transpose()?
                    .unwrap_or(ExpectedValue::Exists);
                RefChange {
                    name: refname,
                    new_value: None,
                    expected,
                    verify_only: true,
                    no_deref: false,
                    create_reflog: false,
                }
            }
            "symref-create" => RefChange {
                name: refname,
                new_value: Some(RefValue::Symbolic(args[1].clone())),
                expected: ExpectedValue::Missing,
                verify_only: false,
                no_deref: true,
                create_reflog: false,
            },
            "symref-update" => {
                let mut expected = ExpectedValue::Any;
                if let Some(kind) = args.get(2) {
                    if kind == "ref" {
                        expected = ExpectedValue::Symbolic(
                            args.get(3)
                                .ok_or_else(|| usage("missing old symbolic target"))?
                                .clone(),
                        );
                    } else if kind == "oid" {
                        expected = parse_expected(
                            args.get(3).ok_or_else(|| usage("missing old object id"))?,
                            repo,
                        )?;
                    } else {
                        return Err(usage("expected `ref` or `oid` after symref-update"));
                    }
                }
                RefChange {
                    name: refname,
                    new_value: Some(RefValue::Symbolic(args[1].clone())),
                    expected,
                    verify_only: false,
                    no_deref: true,
                    create_reflog: false,
                }
            }
            "symref-delete" | "symref-verify" => {
                let expected = optional
                    .map(|s| ExpectedValue::Symbolic(s.clone()))
                    .unwrap_or(ExpectedValue::Exists);
                RefChange {
                    name: refname,
                    new_value: None,
                    expected,
                    verify_only: command == "symref-verify",
                    no_deref: true,
                    create_reflog: false,
                }
            }
            _ => unreachable!(),
        };
        change.no_deref |= default_no_deref || std::mem::take(&mut next_no_deref);
        commands.push(StdinCommand::Update(change));
    }
    Ok(commands)
}

fn execute_stdin(
    repo: &Repository,
    commands: Vec<StdinCommand>,
    message: Option<&str>,
    create_reflog: bool,
    suppress_auto_reflog: bool,
) -> Result<()> {
    let explicit = commands.iter().any(|c| matches!(c, StdinCommand::Start));
    let mut pending = Vec::new();
    let mut open = false;
    let mut prepared = false;
    let mut aborted = false;
    for command in commands {
        match command {
            StdinCommand::Update(mut change) => {
                if prepared {
                    return Err(Error::fatal("prepared transactions can only be closed"));
                }
                change.create_reflog |= create_reflog;
                pending.push(change);
            }
            StdinCommand::Start => {
                if prepared {
                    return Err(Error::fatal("prepared transactions can only be closed"));
                }
                if open {
                    return Err(Error::fatal("transaction is already open"));
                }
                open = true;
                aborted = false;
                println!("start: ok");
            }
            StdinCommand::Prepare => {
                if prepared {
                    return Err(Error::fatal("transaction is already prepared"));
                }
                open = true;
                prepared = true;
                println!("prepare: ok");
            }
            StdinCommand::Commit => {
                repo.apply_ref_transaction_mode(&pending, message, suppress_auto_reflog)?;
                pending.clear();
                open = false;
                prepared = false;
                aborted = false;
                println!("commit: ok");
            }
            StdinCommand::Abort => {
                if aborted && !open {
                    return Err(Error::fatal("transaction is closed"));
                }
                pending.clear();
                open = false;
                prepared = false;
                aborted = true;
                println!("abort: ok");
            }
        }
    }
    if !pending.is_empty() && !explicit && !open {
        repo.apply_ref_transaction_mode(&pending, message, suppress_auto_reflog)?;
    }
    Ok(())
}

fn parse_oid(value: &str, repo: &Repository) -> Result<ObjectId> {
    if value.len() == repo.hash.size() * 2 && value.bytes().all(|b| b == b'0') {
        Ok(ObjectId::null(repo.hash))
    } else {
        resolve_object_name(repo, value)
    }
}

fn parse_expected(value: &str, repo: &Repository) -> Result<ExpectedValue> {
    if value.is_empty() || (value.len() == repo.hash.size() * 2 && value.bytes().all(|b| b == b'0'))
    {
        Ok(ExpectedValue::Missing)
    } else {
        Ok(ExpectedValue::Oid(parse_oid(value, repo)?))
    }
}

fn parse_quoted_line(line: &[u8]) -> Result<Vec<String>> {
    let text = std::str::from_utf8(line).map_err(|_| usage("invalid UTF-8 in --stdin input"))?;
    let mut fields = Vec::new();
    let mut word = String::new();
    let mut quoted = false;
    let mut escaped = false;
    let mut started = false;
    for ch in text.chars() {
        if escaped {
            word.push(match ch {
                'n' => '\n',
                't' => '\t',
                '"' => '"',
                '\\' => '\\',
                other => other,
            });
            escaped = false;
            started = true;
        } else if quoted && ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            quoted = !quoted;
            started = true;
        } else if ch.is_whitespace() && !quoted {
            if started {
                fields.push(std::mem::take(&mut word));
                started = false;
            }
        } else {
            word.push(ch);
            started = true;
        }
    }
    if quoted || escaped {
        return Err(usage("unterminated quote in --stdin input"));
    }
    if started {
        fields.push(word);
    }
    if fields.is_empty() {
        return Err(usage("empty command in --stdin input"));
    }
    Ok(fields)
}

fn usage(message: impl Into<String>) -> Error {
    Error::Usage(format!("error: {}\n{USAGE}", message.into()))
}
