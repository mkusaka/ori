//! Display requests at the start of a subcommand parser, not among its operands.
use super::{ExitStatus, OsStrExt, OsString, Result, Write, output_error};

// Completion follows declaration order, not synopsis order. Even a table with
// only subcommands terminates short usage with a blank line.
fn group(name: &[u8], all: bool) -> Option<(&'static str, &'static str)> {
    let words = match name {
        b"bisect" => "reset terms start next log replay skip visualize view run",
        b"bundle" => "create verify list-heads unbundle",
        b"commit-graph" => "verify write",
        b"history" => "drop fixup reword split squash",
        b"maintenance" => "run start stop register unregister is-needed",
        b"reflog" => "show list exists write delete drop expire",
        b"repo" => "info structure",
        b"sparse-checkout" => "list init set add reapply clean disable check-rules",
        b"submodule--helper" => {
            "migrate-gitdir-configs gitdir clone add update foreach init status sync deinit summary push-check absorbgitdirs set-url set-branch create-branch get-default-remote"
        }
        b"worktree" => "add prune list lock unlock move remove repair",
        b"multi-pack-index" => {
            return Some((
                "repack write compact verify expire --object-dir= --progress --no-object-dir -- --no-progress",
                "\n    --[no-]object-dir <directory>
                          object directory containing set of packfile and pack-index pairs
    --[no-]progress       force progress reporting\n",
            ));
        }
        b"notes" => {
            return Some((
                "--ref= list add copy append edit show merge remove prune get-ref --no-ref",
                "\n    --[no-]ref <notes-ref>\n                          use notes from <notes-ref>\n",
            ));
        }
        b"remote" => {
            return Some((
                if all {
                    "--verbose add rename rm remove set-head set-branches get-url set-url show prune update --no-verbose"
                } else {
                    "--verbose add rename remove set-head set-branches get-url set-url show prune update --no-verbose"
                },
                "\n    -v, --[no-]verbose    be verbose; must be placed before a subcommand\n",
            ));
        }
        b"refs" => {
            return Some((
                "migrate verify optimize list exists create delete update rename",
                "\nReference database
    migrate               migrate the reference database to a different format
    verify                verify the consistency of the reference database
    optimize              optimize the reference database

Reading references
    list                  list references
    exists                check whether a reference exists

Writing references
    create                create a new reference
    delete                delete a reference
    update                update an existing reference
    rename                rename a reference\n",
            ));
        }
        _ => return None,
    };
    Some((words, ""))
}

pub(crate) fn options(name: &[u8]) -> Option<&'static str> {
    group(name, false).map(|(_, options)| options)
}

// Implemented actions already render help in their own option parsers.
fn maintenance(action: &[u8], all: bool) -> Option<(&'static str, Option<&'static str>)> {
    Some(match action {
        b"run" => {
            ("--auto --detach --schedule= --quiet --task= --no-auto -- --no-detach --no-schedule --no-quiet", None)
        }
        b"is-needed" => ("--auto --task= --no-auto", None),
        b"register" => ("--config-file= --no-config-file", None),
        b"unregister" => (
            if all {
                "--config-file= --force --no-config-file -- --no-force"
            } else {
                "--config-file= --no-config-file"
            },
            None,
        ),
        b"start" => (
            "--scheduler=",
            Some(
                "start [--scheduler=<scheduler>]

    --scheduler <scheduler>
                          scheduler to trigger git maintenance run",
            ),
        ),
        b"stop" => ("", Some("stop")),
        _ => return None,
    })
}

pub(crate) fn display_flag(flag: &[u8], lone: bool) -> bool {
    matches!(flag, [b'-', b'h', ..] | b"--help-all" | b"--help")
        || lone && matches!(flag, b"--git-completion-helper" | b"--git-completion-helper-all")
}

pub(crate) fn display(out: &mut dyn Write, name: &[u8], args: &[OsString]) -> Option<Result<ExitStatus>> {
    let (action, flags) = match args {
        [action, rest @ ..] if name == b"maintenance" && !action.as_bytes().starts_with(b"-") => {
            (Some(action.as_bytes()), rest)
        }
        _ => (None, args),
    };
    let flag = flags.first()?.as_bytes();
    if !display_flag(flag, flags.len() == 1) {
        return None;
    }
    let all = flag == b"--git-completion-helper-all";
    let (words, usage) = match action {
        Some(action) => maintenance(action, all)?,
        None => (group(name, all)?.0, None),
    };
    let result = if all || flag == b"--git-completion-helper" {
        writeln!(out, "{words}")
    } else if action.is_some() {
        writeln!(out, "usage: git maintenance {}\n", usage?)
    } else {
        return Some(super::usage(out, name));
    };
    Some(result.map(|()| ExitStatus::Success).map_err(output_error))
}
