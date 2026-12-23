//! `git update-ref`. Ported from builtin/update-ref.c.

use crate::config::repo_config;
use crate::ctype::isspace;
use crate::environment::git_default_config;
use crate::hash::ObjectId;
use crate::object_name::{GET_OID_SKIP_AMBIGUITY_CHECK, repo_get_oid_with_flags};
use crate::parse_options::*;
use crate::quote::unquote_c_style;
use crate::refs::*;
use crate::repository::{Repository, the_repository};
use crate::stdio::{flush_stdout, stdin};
use crate::strbuf::{getwholeline, until_nul};
use crate::usage::{b, set_c_format};
use std::cell::{Cell, RefCell};

const USAGE: &[&str] = &[
    "git update-ref [<options>] -d <refname> [<old-oid>]",
    "git update-ref [<options>]    <refname> <new-oid> [<old-oid>]",
    "git update-ref [<options>] --stdin [-z] [--batch-updates]",
];

fn get_oid(name: &[u8]) -> Option<ObjectId> {
    repo_get_oid_with_flags(the_repository(), name, GET_OID_SKIP_AMBIGUITY_CHECK).ok()
}

/// What the options select for all commands of the standard input.
struct Settings<'a> {
    line_termination: u8,
    default_flags: u32,
    create_reflog_flag: u32,
    msg: Option<&'a [u8]>,
    /// Individual updates are allowed to fail without causing update-ref to
    /// exit. This is set when using the '--batch-updates' flag.
    allow_update_failures: bool,
}

/// The arguments of a command. Reading at the end gives NUL, like the
/// terminator of the string in C.
struct Input<'a> {
    settings: &'a Settings<'a>,
    /// The flags of the next update.
    update_flags: &'a mut u32,
    next: &'a [u8],
}

impl Input<'_> {
    fn peek(&self) -> u8 {
        self.next.first().copied().unwrap_or(0)
    }

    /// The rest of the input as `%s` prints it.
    fn rest(&self) -> &[u8] {
        self.next.split(|&c| c == 0).next().unwrap_or_default()
    }

    /// Parses one whitespace- or NUL-terminated, possibly C-quoted argument.
    /// Dies if there is an error in how the argument is C-quoted. This is only
    /// used if not -z.
    fn parse_arg(&mut self) -> Vec<u8> {
        if self.peek() == b'"' {
            let Some((arg, next)) = unquote_c_style(self.next) else {
                die!("badly quoted argument: {}", b(self.rest()));
            };
            if next.first().is_some_and(|&c| c != 0 && !isspace(c)) {
                die!("unexpected character after quoted argument: {}", b(self.rest()));
            }
            self.next = next;
            return until_nul(&arg).to_vec();
        }
        let len = self.next.iter().position(|&c| c == 0 || isspace(c)).unwrap_or(self.next.len());
        let (arg, next) = self.next.split_at(len);
        self.next = next;
        arg.to_vec()
    }

    /// The next argument up to its terminator, `None` if it is empty.
    fn parse_value(&mut self) -> Option<Vec<u8>> {
        let arg = if self.settings.line_termination != 0 {
            // Without -z, use the next argument.
            self.parse_arg()
        } else {
            // With -z, use everything up to the next NUL.
            let arg = self.rest().to_vec();
            self.next = &self.next[arg.len()..];
            arg
        };
        Some(arg).filter(|arg| !arg.is_empty())
    }

    /// Parses the reference name immediately after "command SP". `None` if it
    /// is missing. Dies if the C-quoting is malformed or the name is invalid.
    fn parse_refname(&mut self) -> Option<Vec<u8>> {
        let ref_ = self.parse_value()?;
        if !check_refname_format(&ref_, REFNAME_ALLOW_ONELEVEL) {
            die!(raw "invalid ref format: {}", b(&ref_));
        }
        Some(ref_)
    }

    /// Skips the delimiter before another argument; false if there is none.
    fn skip_delimiter(&mut self) -> bool {
        if self.settings.line_termination != 0 {
            // Without -z, consume SP and use next argument.
            match self.peek() {
                0 | b'\n' => return false,
                b' ' => {}
                _ => die!("expected SP but got: {}", b(self.rest())),
            }
        } else if self.peek() != 0 {
            // With -z, read the next NUL-terminated line.
            return false;
        }
        self.next = self.next.get(1..).unwrap_or_default();
        true
    }

    fn parse_next_refname(&mut self) -> Option<Vec<u8>> {
        if self.skip_delimiter() { self.parse_refname() } else { None }
    }

    fn parse_next_arg(&mut self) -> Option<Vec<u8>> {
        if self.skip_delimiter() { self.parse_value() } else { None }
    }

    /// Parses an argument separator followed by the next argument, if any, and
    /// converts it to an object name. `None` if there is no argument at all
    /// (not even the empty string). Dies if the value is provided but cannot be
    /// converted.
    ///
    /// For backwards compatibility, `allow_empty` accepts an empty string for
    /// update's <new-oid> in binary mode to be equivalent to specifying zeros.
    fn parse_next_oid(&mut self, command: &str, refname: &[u8], old: bool, allow_empty: bool) -> Option<ObjectId> {
        let what = if old { "<old-oid>" } else { "<new-oid>" };
        let eof = || -> ! {
            set_c_format(format_args!("%s %s: unexpected end of input when reading {what}"));
            die!("{} {}: unexpected end of input when reading {}", command, b(refname), what);
        };
        let null = the_repository().hash_algo().null_oid();
        if self.next.is_empty() {
            eof();
        }
        let arg;
        if self.settings.line_termination != 0 {
            // Without -z, consume SP and use next argument.
            match self.peek() {
                0 | b'\n' => return None,
                b' ' => self.next = &self.next[1..],
                _ => die!("{} {}: expected SP but got: {}", command, b(refname), b(self.rest())),
            }
            // Without -z, an empty value means all zeros.
            arg = self.parse_arg();
            if arg.is_empty() {
                return Some(null);
            }
        } else {
            // With -z, read the next NUL-terminated line.
            if self.peek() != 0 {
                die!("{} {}: expected NUL but got: {}", command, b(refname), b(self.rest()));
            }
            self.next = &self.next[1..];
            if self.next.is_empty() {
                eof();
            }
            match self.parse_value() {
                Some(value) => arg = value,
                None if allow_empty => {
                    // With -z, treat an empty value as all zeros.
                    warning!("{} {}: missing <new-oid>, treating as zero", command, b(refname));
                    return Some(null);
                }
                // With -z, an empty non-required value means unspecified.
                None => return None,
            }
        }
        let oid = get_oid(&arg);
        if oid.is_none() {
            set_c_format(format_args!("%s %s: invalid {what}: %s"));
            die!("{} {}: invalid {}: {}", command, b(refname), what, b(&arg));
        }
        oid
    }

    /// Dies unless the command is complete.
    fn finish(&self, command: &str, refname: &[u8]) {
        if self.peek() != self.settings.line_termination {
            set_c_format(format_args!("{command} %s: extra input: %s"));
            die!("{} {}: extra input: {}", command, b(refname), b(self.rest()));
        }
    }

    fn refname(&mut self, command: &str) -> Vec<u8> {
        self.parse_refname().unwrap_or_else(|| {
            set_c_format(format_args!("{command}: missing <ref>"));
            die!("{}: missing <ref>", command)
        })
    }

    fn new_target(&mut self, command: &str, refname: &[u8]) -> Vec<u8> {
        self.parse_next_refname().unwrap_or_else(|| {
            set_c_format(format_args!("{command} %s: missing <new-target>"));
            die!("{} {}: missing <new-target>", command, b(refname))
        })
    }

    /// The flags of an update that may create a reflog. They only apply to one
    /// command.
    fn take_flags(&mut self) -> u32 {
        std::mem::replace(self.update_flags, self.settings.default_flags)
    }
}

fn print_rejected_ref(rejected: &RejectedUpdate<'_>) {
    if !rejected.details.is_empty() {
        error!("{}", b(rejected.details));
    }
    let value = |oid: Option<&ObjectId>, target: Option<&[u8]>| match (oid, target) {
        (Some(oid), _) => oid.to_string().into_bytes(),
        (None, target) => target.unwrap_or(b"(null)").to_vec(),
    };
    printf!(
        "rejected {} {} {} {}\n",
        b(rejected.refname),
        b(&value(rejected.new_oid, rejected.new_target)),
        b(&value(rejected.old_oid, rejected.old_target)),
        rejected.err.msg()
    );
}

/// Handles errors of a queued update. If we're using batched updates, we want
/// to only die for generic errors and print the remaining to the user.
fn handle_ref_transaction_error(
    settings: &Settings<'_>,
    refname: &[u8],
    new: Option<RefValue<'_>>,
    old: Option<RefValue<'_>>,
    result: RefResult,
    details: &[u8],
) {
    let Err(err) = result else { return };
    if err == RefTransactionError::Generic || !settings.allow_update_failures {
        die!("{}", b(details));
    }
    print_rejected_ref(&RejectedUpdate {
        refname,
        old_oid: old.and_then(RefValue::oid),
        new_oid: new.and_then(RefValue::oid),
        old_target: old.and_then(RefValue::target),
        new_target: new.and_then(RefValue::target),
        err,
        details,
    });
}

// The following functions parse the corresponding command. They die with an
// explanatory message if there are any parsing problems. All of them handle
// either text or binary format input.

type ParseCmdFn = fn(&mut Option<RefTransaction>, &mut Input<'_>);

fn active(transaction: &mut Option<RefTransaction>) -> &mut RefTransaction {
    transaction.as_mut().unwrap_or_else(|| BUG!("no transaction"))
}

fn queue_update(
    transaction: &mut Option<RefTransaction>,
    input: &mut Input<'_>,
    refname: &[u8],
    new: RefValue<'_>,
    old: Option<RefValue<'_>>,
) {
    let mut err = Vec::new();
    let flags = input.take_flags() | input.settings.create_reflog_flag;
    let result = active(transaction).update(refname, Some(new), old, flags, input.settings.msg, &mut err);
    handle_ref_transaction_error(input.settings, refname, Some(new), old, result, &err);
}

fn parse_cmd_update(transaction: &mut Option<RefTransaction>, input: &mut Input<'_>) {
    let refname = input.refname("update");
    let Some(new_oid) = input.parse_next_oid("update", &refname, false, true) else {
        die!("update {}: missing <new-oid>", b(&refname));
    };
    let old_oid = input.parse_next_oid("update", &refname, true, false);
    input.finish("update", &refname);
    queue_update(transaction, input, &refname, RefValue::Oid(&new_oid), old_oid.as_ref().map(RefValue::Oid));
}

fn parse_cmd_symref_update(transaction: &mut Option<RefTransaction>, input: &mut Input<'_>) {
    let refname = input.refname("symref-update");
    let new_target = input.new_target("symref-update", &refname);
    let mut old_oid = None;
    let mut old_target = None;
    if let Some(old_arg) = input.parse_next_arg() {
        let Some(value) = input.parse_next_arg() else {
            die!("symref-update {}: expected old value", b(&refname));
        };
        match &old_arg[..] {
            b"oid" => {
                old_oid = get_oid(&value);
                if old_oid.is_none() {
                    die!("symref-update {}: invalid oid: {}", b(&refname), b(&value));
                }
            }
            b"ref" => {
                if !check_refname_format(&value, REFNAME_ALLOW_ONELEVEL) {
                    die!("symref-update {}: invalid ref: {}", b(&refname), b(&value));
                }
                old_target = Some(value);
            }
            _ => die!("symref-update {}: invalid arg '{}' for old value", b(&refname), b(&old_arg)),
        }
    }
    input.finish("symref-update", &refname);
    let old = old_oid.as_ref().map(RefValue::Oid).or(old_target.as_deref().map(RefValue::Target));
    queue_update(transaction, input, &refname, RefValue::Target(&new_target), old);
}

fn queue_create(transaction: &mut Option<RefTransaction>, input: &mut Input<'_>, refname: &[u8], new: RefValue<'_>) {
    let mut err = Vec::new();
    let flags = input.take_flags() | input.settings.create_reflog_flag;
    let result = active(transaction).create(refname, new, flags, input.settings.msg, &mut err);
    handle_ref_transaction_error(input.settings, refname, Some(new), None, result, &err);
}

fn parse_cmd_create(transaction: &mut Option<RefTransaction>, input: &mut Input<'_>) {
    let refname = input.refname("create");
    let Some(new_oid) = input.parse_next_oid("create", &refname, false, false) else {
        die!("create {}: missing <new-oid>", b(&refname));
    };
    if new_oid.is_null() {
        die!("create {}: zero <new-oid>", b(&refname));
    }
    input.finish("create", &refname);
    queue_create(transaction, input, &refname, RefValue::Oid(&new_oid));
}

fn parse_cmd_symref_create(transaction: &mut Option<RefTransaction>, input: &mut Input<'_>) {
    let refname = input.refname("symref-create");
    let new_target = input.new_target("symref-create", &refname);
    input.finish("symref-create", &refname);
    queue_create(transaction, input, &refname, RefValue::Target(&new_target));
}

fn queue_delete(
    transaction: &mut Option<RefTransaction>,
    input: &mut Input<'_>,
    refname: &[u8],
    old: Option<RefValue<'_>>,
) {
    let mut err = Vec::new();
    if active(transaction).delete(refname, old, input.take_flags(), input.settings.msg, &mut err).is_err() {
        die!("{}", b(&err));
    }
}

fn parse_cmd_delete(transaction: &mut Option<RefTransaction>, input: &mut Input<'_>) {
    let refname = input.refname("delete");
    let old_oid = input.parse_next_oid("delete", &refname, true, false);
    if old_oid.is_some_and(|oid| oid.is_null()) {
        die!("delete {}: zero <old-oid>", b(&refname));
    }
    input.finish("delete", &refname);
    queue_delete(transaction, input, &refname, old_oid.as_ref().map(RefValue::Oid));
}

fn parse_cmd_symref_delete(transaction: &mut Option<RefTransaction>, input: &mut Input<'_>) {
    if *input.update_flags & REF_NO_DEREF == 0 {
        die!("symref-delete: cannot operate with deref mode");
    }
    let refname = input.refname("symref-delete");
    let old_target = input.parse_next_refname();
    input.finish("symref-delete", &refname);
    queue_delete(transaction, input, &refname, old_target.as_deref().map(RefValue::Target));
}

fn queue_verify(transaction: &mut Option<RefTransaction>, input: &mut Input<'_>, refname: &[u8], old: RefValue<'_>) {
    let mut err = Vec::new();
    if active(transaction).verify(refname, old, input.take_flags(), &mut err).is_err() {
        die!("{}", b(&err));
    }
}

fn parse_cmd_verify(transaction: &mut Option<RefTransaction>, input: &mut Input<'_>) {
    let refname = input.refname("verify");
    let old_oid = input
        .parse_next_oid("verify", &refname, true, false)
        .unwrap_or_else(|| the_repository().hash_algo().null_oid());
    input.finish("verify", &refname);
    queue_verify(transaction, input, &refname, RefValue::Oid(&old_oid));
}

fn parse_cmd_symref_verify(transaction: &mut Option<RefTransaction>, input: &mut Input<'_>) {
    if *input.update_flags & REF_NO_DEREF == 0 {
        die!("symref-verify: cannot operate with deref mode");
    }
    let refname = input.refname("symref-verify");
    // old_ref is optional, if not provided, we need to ensure that the ref
    // doesn't exist.
    let old_target = input.parse_next_refname();
    let null = the_repository().hash_algo().null_oid();
    input.finish("symref-verify", &refname);
    let old = old_target.as_deref().map_or(RefValue::Oid(&null), RefValue::Target);
    queue_verify(transaction, input, &refname, old);
}

fn report_ok(command: &str) {
    printf!("{}: ok\n", command);
    flush_stdout();
}

fn parse_cmd_option(_transaction: &mut Option<RefTransaction>, input: &mut Input<'_>) {
    match input.next.strip_prefix(b"no-deref") {
        Some(rest) if rest.first().copied().unwrap_or(0) == input.settings.line_termination => {
            *input.update_flags |= REF_NO_DEREF;
        }
        _ => die!("option unknown: {}", b(input.rest())),
    }
}

fn finish_control(command: &str, input: &Input<'_>) {
    if input.peek() != input.settings.line_termination {
        set_c_format(format_args!("{command}: extra input: %s"));
        die!("{}: extra input: {}", command, b(input.rest()));
    }
}

fn parse_cmd_start(_transaction: &mut Option<RefTransaction>, input: &mut Input<'_>) {
    finish_control("start", input);
    report_ok("start");
}

fn parse_cmd_prepare(transaction: &mut Option<RefTransaction>, input: &mut Input<'_>) {
    finish_control("prepare", input);
    let mut err = Vec::new();
    if active(transaction).prepare(&mut err).is_err() {
        die!("prepare: {}", b(&err));
    }
    report_ok("prepare");
}

fn parse_cmd_abort(transaction: &mut Option<RefTransaction>, input: &mut Input<'_>) {
    finish_control("abort", input);
    let mut err = Vec::new();
    if transaction.take().is_some_and(|t| t.abort(&mut err).is_err()) {
        die!("abort: {}", b(&err));
    }
    report_ok("abort");
}

fn parse_cmd_commit(transaction: &mut Option<RefTransaction>, input: &mut Input<'_>) {
    finish_control("commit", input);
    let mut err = Vec::new();
    if active(transaction).commit(&mut err).is_err() {
        die!("commit: {}", b(&err));
    }
    active(transaction).for_each_rejected_update(print_rejected_ref);
    report_ok("commit");
    *transaction = None;
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum UpdateRefsState {
    /// Non-transactional state open for updates.
    Open,
    /// A transaction has been started.
    Started,
    /// References are locked and ready for commit.
    Prepared,
    /// Transaction has been committed or closed.
    Closed,
}

struct ParseCmd {
    prefix: &'static str,
    func: ParseCmdFn,
    args: u32,
    state: UpdateRefsState,
}

const fn command(prefix: &'static str, func: ParseCmdFn, args: u32, state: UpdateRefsState) -> ParseCmd {
    ParseCmd { prefix, func, args, state }
}

static COMMANDS: [ParseCmd; 13] = [
    command("update", parse_cmd_update, 3, UpdateRefsState::Open),
    command("create", parse_cmd_create, 2, UpdateRefsState::Open),
    command("delete", parse_cmd_delete, 2, UpdateRefsState::Open),
    command("verify", parse_cmd_verify, 2, UpdateRefsState::Open),
    command("symref-update", parse_cmd_symref_update, 4, UpdateRefsState::Open),
    command("symref-create", parse_cmd_symref_create, 2, UpdateRefsState::Open),
    command("symref-delete", parse_cmd_symref_delete, 2, UpdateRefsState::Open),
    command("symref-verify", parse_cmd_symref_verify, 2, UpdateRefsState::Open),
    command("option", parse_cmd_option, 1, UpdateRefsState::Open),
    command("start", parse_cmd_start, 0, UpdateRefsState::Started),
    command("prepare", parse_cmd_prepare, 0, UpdateRefsState::Prepared),
    command("abort", parse_cmd_abort, 0, UpdateRefsState::Closed),
    command("commit", parse_cmd_commit, 0, UpdateRefsState::Closed),
];

fn update_refs_stdin(flags: u32, settings: &Settings<'_>) {
    let term = settings.line_termination;
    let begin = || get_main_ref_store(the_repository()).transaction_begin(flags);
    let mut transaction = Some(begin());
    let mut state = UpdateRefsState::Open;
    let mut update_flags = settings.default_flags;
    let mut line = Vec::new();
    let read_line = |line: &mut Vec<u8>| getwholeline(line, &mut stdin(), term);

    // Read each line and dispatch its command.
    while read_line(&mut line) {
        let first = line.first().copied().unwrap_or(0);
        let text = || line.split(|&c| c == 0).next().unwrap_or_default().to_vec();
        if first == term {
            die!(raw "empty command in input");
        } else if isspace(first) {
            die!("whitespace before command: {}", b(&text()));
        }

        let cmd = COMMANDS.iter().find(|cmd| {
            // If the command has arguments, verify that it's followed by a
            // space. Otherwise, it shall be followed by a line terminator.
            let end = if cmd.args != 0 { b' ' } else { term };
            line.strip_prefix(cmd.prefix.as_bytes()).is_some_and(|rest| rest.first().copied().unwrap_or(0) == end)
        });
        let Some(cmd) = cmd else { die!(raw "unknown command: {}", b(&text())) };

        // Read additional arguments if NUL-terminated. Do not raise an error in
        // case there is an early EOF to let the command handle missing
        // arguments with a proper error message.
        if term == 0 {
            for _ in 1..cmd.args {
                let mut more = Vec::new();
                if !read_line(&mut more) {
                    break;
                }
                line.append(&mut more);
            }
        }

        match state {
            UpdateRefsState::Open | UpdateRefsState::Started => {
                if state == UpdateRefsState::Started && cmd.state == UpdateRefsState::Started {
                    die!("cannot restart ongoing transaction");
                }
                // Do not downgrade a transaction to a non-transaction.
                state = state.max(cmd.state);
            }
            UpdateRefsState::Prepared => {
                if cmd.state != UpdateRefsState::Closed {
                    die!("prepared transactions can only be closed");
                }
                state = cmd.state;
            }
            UpdateRefsState::Closed => {
                if cmd.state != UpdateRefsState::Started {
                    die!("transaction is closed");
                }
                // Open a new transaction if we're currently closed and get a
                // "start".
                state = cmd.state;
                transaction = Some(begin());
            }
        }

        let args = line.get(cmd.prefix.len() + usize::from(cmd.args != 0)..).unwrap_or_default();
        (cmd.func)(&mut transaction, &mut Input { settings, update_flags: &mut update_flags, next: args });
    }

    let mut err = Vec::new();
    match state {
        UpdateRefsState::Open => {
            // Commit by default if no transaction was requested.
            if active(&mut transaction).commit(&mut err).is_err() {
                die!("{}", b(&err));
            }
            active(&mut transaction).for_each_rejected_update(print_rejected_ref);
        }
        UpdateRefsState::Started | UpdateRefsState::Prepared => {
            // If using a transaction, we want to abort it.
            if transaction.take().is_some_and(|t| t.abort(&mut err).is_err()) {
                die!("{}", b(&err));
            }
        }
        // Otherwise no need to do anything, the transaction was closed already.
        UpdateRefsState::Closed => {}
    }
}

pub fn cmd_update_ref(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let msg: RefCell<OptString> = RefCell::default();
    let delete = Cell::new(false);
    let no_deref = Cell::new(false);
    let end_null = Cell::new(false);
    let read_stdin = Cell::new(false);
    let create_reflog = Cell::new(false);
    let flags = Cell::new(0u32);
    let options = [
        opt_string(b'm', "", &msg, "reason", "reason of the update"),
        opt_bool(b'd', "", &delete, "delete the reference"),
        opt_bool(0, "no-deref", &no_deref, "update <refname> not the one it points to"),
        opt_bool(b'z', "", &end_null, "stdin has NUL-terminated arguments"),
        opt_bool(0, "stdin", &read_stdin, "read updates from stdin"),
        opt_bool(0, "create-reflog", &create_reflog, "create a reflog"),
        opt_bit(b'0', "batch-updates", &flags, "batch reference updates", REF_TRANSACTION_ALLOW_FAILURE),
    ];
    repo_config(Some(the_repository()), &mut git_default_config);
    parse_options(&mut args, prefix, &options, USAGE, 0);
    let msg = msg.borrow();
    if msg.as_ref().is_some_and(Vec::is_empty) {
        die!("Refusing to perform update with empty message.");
    }

    let default_flags = if no_deref.get() { REF_NO_DEREF } else { 0 };
    let create_reflog_flag = if create_reflog.get() { REF_FORCE_CREATE_REFLOG } else { 0 };
    let allow_update_failures = flags.get() & REF_TRANSACTION_ALLOW_FAILURE != 0;
    if read_stdin.get() {
        if delete.get() || !args.is_empty() {
            usage_with_options(USAGE, &options);
        }
        let settings = Settings {
            line_termination: if end_null.get() { 0 } else { b'\n' },
            default_flags,
            create_reflog_flag,
            msg: msg.as_deref(),
            allow_update_failures,
        };
        update_refs_stdin(flags.get(), &settings);
        return 0;
    } else if allow_update_failures {
        die!("--batch-updates can only be used with --stdin");
    }
    if end_null.get() {
        usage_with_options(USAGE, &options);
    }

    let (refname, value, oldval) = match (&args[..], delete.get()) {
        ([refname], true) => (refname, None, None),
        ([refname, oldval], true) => (refname, None, Some(oldval)),
        ([refname, value], false) => (refname, Some(value), None),
        ([refname, value, oldval], false) => (refname, Some(value), Some(oldval)),
        _ => usage_with_options(USAGE, &options),
    };
    let oid = value.map(|value| get_oid(value).unwrap_or_else(|| die!("{}: not a valid SHA1", b(value))));
    let oldoid = oldval.map(|oldval| {
        if oldval.is_empty() {
            // The empty string implies that the reference must not already
            // exist.
            return the_repository().hash_algo().null_oid();
        }
        get_oid(oldval).unwrap_or_else(|| die!("{}: not a valid old SHA1", b(oldval)))
    });

    let refs = get_main_ref_store(the_repository());
    match oid {
        // For purposes of backwards compatibility, we treat the null object ID
        // as "don't care" here.
        None => refs.delete_ref(msg.as_deref(), refname, oldoid.as_ref().filter(|oid| !oid.is_null()), default_flags),
        Some(oid) => refs.update_ref(
            msg.as_deref(),
            refname,
            &oid,
            oldoid.as_ref(),
            default_flags | create_reflog_flag,
            ActionOnErr::Die,
        ),
    }
}
