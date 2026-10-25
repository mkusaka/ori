use std::io::{self, BufRead, Write};

use ori_core::refs::{ExpectedValue, RefChange, RefTransaction, RefTransactionPhase, RefValue};
use ori_core::repo::Repository;
use ori_core::{Error, ObjectId, Result};

use super::options::{DeclarativeOption as Opt, OptionKind, ParsedArgs};
use super::plumbing::resolve_object_name;

pub(super) const USAGE: &str = "usage: git update-ref [<options>] -d <ref> [<old-oid>]\n   or: git update-ref [<options>] <ref> <new-oid> [<old-oid>]\n   or: git update-ref [<options>] --stdin [-z]";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::string(
        Some('m'),
        "message",
        "message",
        false,
        "reason for the update",
    ),
    Opt::boolean(None, "no-deref", false, "do not dereference symrefs"),
    Opt::boolean(None, "create-reflog", true, "create a reflog"),
    Opt::boolean(Some('d'), "delete", false, "delete the reference"),
    Opt::boolean(None, "stdin", false, "read updates from stdin"),
    Opt::new(
        Some('z'),
        None,
        OptionKind::Boolean,
        false,
        None,
        "separate records with NUL",
    ),
    Opt::boolean(
        None,
        "batch-updates",
        false,
        "allow partial updates from stdin",
    ),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    let message = parsed
        .value("message")
        .map(|value| value.to_string_lossy().into_owned());
    let no_deref = parsed.is_set("no-deref");
    let create_reflog = parsed.boolean("create-reflog").unwrap_or(false);
    let suppress_auto_reflog = parsed.boolean("create-reflog") == Some(false);
    let delete = parsed.is_set("delete");
    let stdin = parsed.is_set("stdin");
    let nul = parsed.is_set("z");
    let batch_updates = parsed.is_set("batch-updates");
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    if std::env::var_os("GIT_QUARANTINE_PATH").is_some() {
        return Err(Error::fatal(
            "ref updates forbidden inside quarantine environment",
        ));
    }
    let positional = parsed.arguments;
    if stdin {
        if !positional.is_empty() {
            return Err(usage(
                "--stdin cannot be combined with positional arguments",
            ));
        }
        let repo = Repository::discover()?;
        if batch_updates {
            // Atomic behavior is safer than partially applying a rejected batch.
        }
        let stdin = io::stdin();
        let stdout = io::stdout();
        execute_stdin(
            &repo,
            stdin.lock(),
            stdout.lock(),
            nul,
            StdinOptions {
                default_no_deref: no_deref,
                message: message.as_deref(),
                create_reflog,
                suppress_auto_reflog,
            },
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
        .map_err(|error| {
            let detail = error.to_string();
            let detail = detail.strip_prefix("fatal: ").unwrap_or(&detail);
            if detail.starts_with("cannot lock ref ") {
                Error::fatal(format!("update_ref failed for ref '{name}': {detail}"))
            } else {
                error
            }
        })
}

#[derive(Debug)]
enum StdinCommand {
    Update(RefChange),
    Start,
    Prepare,
    Commit,
    Abort,
}

struct StdinParser<R> {
    input: R,
    nul: bool,
    pending_nul_field: Option<String>,
}

impl<R: BufRead> StdinParser<R> {
    fn new(input: R, nul: bool) -> Self {
        Self {
            input,
            nul,
            pending_nul_field: None,
        }
    }

    fn next_command(
        &mut self,
        repo: &Repository,
        default_no_deref: bool,
        next_no_deref: &mut bool,
    ) -> Result<Option<StdinCommand>> {
        let Some(record) = self.next_record()? else {
            return Ok(None);
        };
        parse_stdin_record(&record, repo, default_no_deref, next_no_deref)
    }

    fn next_record(&mut self) -> Result<Option<Vec<String>>> {
        if self.nul {
            self.next_nul_record()
        } else {
            loop {
                let mut line = Vec::new();
                if self.input.read_until(b'\n', &mut line)? == 0 {
                    return Ok(None);
                }
                if line.last() == Some(&b'\n') {
                    line.pop();
                }
                if line.is_empty() {
                    continue;
                }
                return parse_quoted_line(&line).map(Some);
            }
        }
    }

    fn next_nul_record(&mut self) -> Result<Option<Vec<String>>> {
        let first = loop {
            let Some(field) = self.read_nul_field()? else {
                return Ok(None);
            };
            if !field.is_empty() {
                break field;
            }
        };
        let command = first
            .split_once(' ')
            .map_or(first.as_str(), |(command, _)| command)
            .to_owned();
        let mut record = vec![first];
        let mut arg_count = usize::from(record[0].contains(' '));
        let required = match command.as_str() {
            "update" | "create" | "symref-update" | "symref-create" => 2,
            "delete" | "verify" | "symref-delete" | "symref-verify" => 1,
            "option" => 1,
            _ => 0,
        };
        while arg_count < required {
            let Some(field) = self.read_nul_field()? else {
                break;
            };
            if is_stdin_command_field(&field) {
                self.pending_nul_field = Some(field);
                break;
            }
            record.push(field);
            arg_count += 1;
        }
        if command == "symref-update" && arg_count >= required {
            if let Some(field) = self.read_nul_field()? {
                if field == "ref" || field == "oid" {
                    record.push(field);
                    if let Some(value) = self.read_nul_field()? {
                        if is_stdin_command_field(&value) {
                            self.pending_nul_field = Some(value);
                        } else {
                            record.push(value);
                        }
                    }
                } else if is_stdin_command_field(&field) {
                    self.pending_nul_field = Some(field);
                } else {
                    record.push(field);
                }
            }
        } else if matches!(
            command.as_str(),
            "update" | "delete" | "verify" | "symref-delete" | "symref-verify"
        ) && arg_count >= required
            && let Some(field) = self.read_nul_field()?
        {
            if is_stdin_command_field(&field) {
                self.pending_nul_field = Some(field);
            } else {
                record.push(field);
            }
        }
        Ok(Some(record))
    }

    fn read_nul_field(&mut self) -> Result<Option<String>> {
        if let Some(field) = self.pending_nul_field.take() {
            return Ok(Some(field));
        }
        let mut field = Vec::new();
        if self.input.read_until(0, &mut field)? == 0 {
            return Ok(None);
        }
        if field.last() == Some(&0) {
            field.pop();
        }
        Ok(Some(String::from_utf8_lossy(&field).into_owned()))
    }
}

fn is_stdin_command_field(field: &str) -> bool {
    let command = field.split_once(' ').map_or(field, |(command, _)| command);
    matches!(
        command,
        "update"
            | "create"
            | "delete"
            | "verify"
            | "symref-update"
            | "symref-create"
            | "symref-delete"
            | "symref-verify"
            | "option"
            | "start"
            | "prepare"
            | "commit"
            | "abort"
    )
}

fn parse_stdin_record(
    record: &[String],
    repo: &Repository,
    default_no_deref: bool,
    next_no_deref: &mut bool,
) -> Result<Option<StdinCommand>> {
    let Some(first) = record.first() else {
        return Ok(None);
    };
    let (command, inline) = first
        .split_once(' ')
        .map_or((first.as_str(), None), |(command, value)| {
            (command, Some(value))
        });
    let mut args = Vec::new();
    if let Some(value) = inline {
        args.push(value.to_owned());
    }
    args.extend(record.iter().skip(1).cloned());
    if matches!(command, "start" | "prepare" | "commit" | "abort") {
        if !args.is_empty() {
            return Err(usage(format!("invalid {command} command")));
        }
        return Ok(Some(match command {
            "start" => StdinCommand::Start,
            "prepare" => StdinCommand::Prepare,
            "commit" => StdinCommand::Commit,
            _ => StdinCommand::Abort,
        }));
    }
    if command == "option" {
        if args.first().map(String::as_str) != Some("no-deref") {
            return Err(usage(format!(
                "unknown option: {}",
                args.first().map(String::as_str).unwrap_or("")
            )));
        }
        *next_no_deref = true;
        return Ok(None);
    }
    let require = match command {
        "update" | "create" | "symref-update" | "symref-create" => 2,
        "delete" | "verify" | "symref-delete" | "symref-verify" => 1,
        _ => return Err(usage(format!("unknown command: {command}"))),
    };
    if args.len() < require {
        return Err(usage("missing argument in --stdin input"));
    }
    if matches!(command, "symref-delete" | "symref-verify") && !default_no_deref && !*next_no_deref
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
        "symref-create" => {
            if args[1].is_empty() {
                return Err(usage("missing symbolic ref target"));
            }
            RefChange {
                name: refname,
                new_value: Some(RefValue::Symbolic(args[1].clone())),
                expected: ExpectedValue::Missing,
                verify_only: false,
                no_deref: true,
                create_reflog: false,
            }
        }
        "symref-update" => {
            if args[1].is_empty() {
                return Err(usage("missing symbolic ref target"));
            }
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
        "symref-delete" => {
            let expected = optional
                .map(|s| ExpectedValue::Symbolic(s.clone()))
                .unwrap_or(ExpectedValue::Exists);
            RefChange {
                name: refname,
                new_value: None,
                expected,
                verify_only: false,
                no_deref: true,
                create_reflog: false,
            }
        }
        "symref-verify" => {
            let expected = args
                .get(require)
                .filter(|s| !s.is_empty())
                .map(|s| ExpectedValue::Symbolic(s.clone()))
                .unwrap_or(ExpectedValue::Missing);
            RefChange {
                name: refname,
                new_value: None,
                expected,
                verify_only: true,
                no_deref: true,
                create_reflog: false,
            }
        }
        _ => unreachable!(),
    };
    change.no_deref |= default_no_deref || std::mem::take(next_no_deref);
    Ok(Some(StdinCommand::Update(change)))
}

struct StdinOptions<'a> {
    default_no_deref: bool,
    message: Option<&'a str>,
    create_reflog: bool,
    suppress_auto_reflog: bool,
}

fn execute_stdin<R: BufRead, W: Write>(
    repo: &Repository,
    input: R,
    mut output: W,
    nul: bool,
    options: StdinOptions<'_>,
) -> Result<()> {
    let mut parser = StdinParser::new(input, nul);
    let mut next_no_deref = false;
    let mut pending = Vec::new();
    let mut transaction: Option<RefTransaction<'_>> = None;
    let mut explicit = false;
    let message = options.message;
    let suppress_auto_reflog = options.suppress_auto_reflog;
    while let Some(command) =
        parser.next_command(repo, options.default_no_deref, &mut next_no_deref)?
    {
        match command {
            StdinCommand::Update(mut change) => {
                if let Some(tx) = transaction.as_mut() {
                    match tx.phase() {
                        RefTransactionPhase::Open => {
                            change.create_reflog |= options.create_reflog;
                            tx.queue(change)?;
                            continue;
                        }
                        RefTransactionPhase::Prepared => {
                            return Err(Error::fatal("prepared transactions can only be closed"));
                        }
                        RefTransactionPhase::Committed | RefTransactionPhase::Aborted => (),
                    }
                }
                change.create_reflog |= options.create_reflog;
                pending.push(change);
            }
            StdinCommand::Start => {
                if let Some(tx) = transaction.as_ref() {
                    match tx.phase() {
                        RefTransactionPhase::Open => {
                            return Err(Error::fatal("transaction is already open"));
                        }
                        RefTransactionPhase::Prepared => {
                            return Err(Error::fatal("prepared transactions can only be closed"));
                        }
                        RefTransactionPhase::Committed | RefTransactionPhase::Aborted => (),
                    }
                }
                begin_stdin_transaction(
                    repo,
                    &mut transaction,
                    &mut pending,
                    message,
                    suppress_auto_reflog,
                )?;
                explicit = true;
                write_status(&mut output, "start")?;
            }
            StdinCommand::Prepare => {
                if transaction
                    .as_ref()
                    .is_some_and(|tx| tx.phase() == RefTransactionPhase::Prepared)
                {
                    return Err(Error::fatal("transaction is already prepared"));
                }
                if transaction.as_ref().is_none_or(|tx| {
                    matches!(
                        tx.phase(),
                        RefTransactionPhase::Committed | RefTransactionPhase::Aborted
                    )
                }) {
                    begin_stdin_transaction(
                        repo,
                        &mut transaction,
                        &mut pending,
                        message,
                        suppress_auto_reflog,
                    )?;
                }
                transaction.as_mut().unwrap().prepare().map_err(|error| {
                    let detail = error.to_string();
                    let detail = detail.strip_prefix("fatal: ").unwrap_or(&detail);
                    Error::fatal(format!("prepare: {detail}"))
                })?;
                write_status(&mut output, "prepare")?;
            }
            StdinCommand::Commit => {
                if transaction.as_ref().is_none_or(|tx| {
                    matches!(
                        tx.phase(),
                        RefTransactionPhase::Committed | RefTransactionPhase::Aborted
                    )
                }) {
                    begin_stdin_transaction(
                        repo,
                        &mut transaction,
                        &mut pending,
                        message,
                        suppress_auto_reflog,
                    )?;
                }
                let tx = transaction.as_mut().unwrap();
                if tx.phase() == RefTransactionPhase::Open {
                    tx.prepare()?;
                }
                tx.commit()?;
                write_status(&mut output, "commit")?;
            }
            StdinCommand::Abort => {
                if transaction
                    .as_ref()
                    .is_some_and(|tx| tx.phase() == RefTransactionPhase::Aborted)
                {
                    return Err(Error::fatal("transaction is closed"));
                }
                pending.clear();
                if transaction
                    .as_ref()
                    .is_none_or(|tx| tx.phase() == RefTransactionPhase::Committed)
                {
                    begin_stdin_transaction(
                        repo,
                        &mut transaction,
                        &mut pending,
                        message,
                        suppress_auto_reflog,
                    )?;
                }
                transaction.as_mut().unwrap().abort()?;
                write_status(&mut output, "abort")?;
            }
        }
    }
    if !explicit && !pending.is_empty() {
        repo.apply_ref_transaction_mode(&pending, options.message, options.suppress_auto_reflog)?;
    }
    Ok(())
}

fn begin_stdin_transaction<'repo>(
    repo: &'repo Repository,
    transaction: &mut Option<RefTransaction<'repo>>,
    pending: &mut Vec<RefChange>,
    message: Option<&str>,
    suppress_auto_reflog: bool,
) -> Result<()> {
    let mut new_transaction = RefTransaction::new(repo, message, suppress_auto_reflog);
    for change in pending.drain(..) {
        new_transaction.queue(change)?;
    }
    *transaction = Some(new_transaction);
    Ok(())
}

fn write_status(output: &mut impl Write, command: &str) -> Result<()> {
    writeln!(output, "{command}: ok")?;
    output.flush()?;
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
