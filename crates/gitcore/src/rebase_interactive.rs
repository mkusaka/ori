//! Edits the todo list of an interactive rebase. Ported from
//! rebase-interactive.c.

use crate::commit_slab::CommitSlab;
use crate::cstdlib::StrCase;
use crate::editor::launch_sequence_editor;
use crate::environment::{DEFAULT_ABBREV, comment_line_str};
use crate::gettext::{Translated, translated};
use crate::object_name::repo_find_unique_abbrev;
use crate::path::file_exists;
use crate::repository::{Repository, the_repository};
use crate::sequencer::{
    ReplayOpts, TODO_LIST_APPEND_TODO_HELP, TODO_LIST_SHORTEN_IDS, TodoList, rebase_path_dropped, rebase_path_todo,
    rebase_path_todo_backup,
};
use crate::strbuf::{add_commented_lines, commented_addf, read_file, stripspace};
use crate::usage::b;
use crate::wrapper::{unlink, write_file_buf};

const EDIT_TODO_LIST_ADVICE: &str = "You can fix this with 'git rebase --edit-todo' \
    and then run 'git rebase --continue'.\n\
    Or you can abort the rebase with 'git rebase --abort'.\n";

#[derive(Clone, Copy, PartialEq, Eq)]
enum MissingCommitCheckLevel {
    Ignore,
    Warn,
    Error,
}

fn get_missing_commit_check_level() -> MissingCommitCheckLevel {
    let Some(value) = the_repository().config_get_value("rebase.missingcommitscheck") else {
        return MissingCommitCheckLevel::Ignore;
    };
    let Some(value) = value else {
        warning!("missing value for option rebase.missingCommitsCheck. Ignoring.");
        return MissingCommitCheckLevel::Ignore;
    };
    match &value[..] {
        v if v.strcaseeq(b"ignore") => MissingCommitCheckLevel::Ignore,
        v if v.strcaseeq(b"warn") => MissingCommitCheckLevel::Warn,
        v if v.strcaseeq(b"error") => MissingCommitCheckLevel::Error,
        _ => {
            warning!("unrecognized setting {} for option rebase.missingCommitsCheck. Ignoring.", b(&value));
            MissingCommitCheckLevel::Ignore
        }
    }
}

pub fn append_todo_help(
    command_count: usize,
    shortrevisions: Option<&[u8]>,
    shortonto: Option<&[u8]>,
    buf: &mut Vec<u8>,
) {
    let comment = comment_line_str();
    let edit_todo = if let (Some(shortrevisions), Some(shortonto)) = (shortrevisions, shortonto) {
        buf.push(b'\n');
        let header = trn!(
            command_count as u64,
            "Rebase {} onto {} ({} command)",
            "Rebase {} onto {} ({} commands)",
            b(shortrevisions),
            b(shortonto),
            command_count
        );
        commented_addf(buf, &comment, format_args!("{}", header));
        false
    } else {
        true
    };

    let mut add = |msg: Translated| add_commented_lines(buf, &msg.0, &comment);
    add(tr!("
Commands:
p, pick <commit> = use commit
r, reword <commit> = use commit, but edit the commit message
e, edit <commit> = use commit, but stop for amending
s, squash <commit> = use commit, but meld into previous commit
f, fixup [-C | -c] <commit> = like \"squash\" but keep only the previous
                   commit's log message, unless -C is used, in which case
                   keep only this commit's message; -c is same as -C but
                   opens the editor
x, exec <command> = run command (the rest of the line) using shell
b, break = stop here (continue rebase later with 'git rebase --continue')
d, drop <commit> = remove commit
l, label <label> = label current HEAD with a name
t, reset <label> = reset HEAD to a label
m, merge [-C <commit> | -c <commit>] <label> [# <oneline>]
        create a merge commit using the original merge commit's
        message (or the oneline, if no original merge commit was
        specified); use -c <commit> to reword the commit message
u, update-ref <ref> = track a placeholder for the <ref> to be updated
                      to this position in the new commits. The <ref> is
                      updated at the end of the rebase

These lines can be re-ordered; they are executed from top to bottom.
"));

    add(if get_missing_commit_check_level() == MissingCommitCheckLevel::Error {
        tr!("\nDo not remove any line. Use 'drop' explicitly to remove a commit.\n")
    } else {
        tr!("\nIf you remove a line here THAT COMMIT WILL BE LOST.\n")
    });

    add(if edit_todo {
        tr!("\nYou are editing the todo file of an ongoing interactive rebase.\n\
         To continue rebase after editing, run:\n    git rebase --continue\n\n")
    } else {
        tr!("\nHowever, if you remove everything, the rebase will be aborted.\n\n")
    });
}

/// Lets the user edit `todo_list`, and parses the result into `new_todo`. For a
/// new rebase, `names` has the short names of the revisions and of the new base.
/// Returns -1 if writing fails, -2 if the editor fails, -3 if the list is empty
/// and -4 if it is not valid.
pub fn edit_todo_list(
    r: &'static Repository,
    opts: &ReplayOpts,
    todo_list: &mut TodoList,
    new_todo: &mut TodoList,
    names: Option<(&[u8], &[u8])>,
    flags: u32,
) -> i32 {
    let todo_file = rebase_path_todo();
    let todo_backup = rebase_path_todo_backup();
    let dropped = rebase_path_dropped();
    let (shortrevisions, shortonto) = names.unzip();
    // The todo list could not be parsed, or commits had been dropped.
    let (mut invalid, mut was_dropped) = (false, false);

    // If the user is editing the todo list, we first try to parse
    // it.  If there is an error, we do not return, because the user
    // might want to fix it in the first place.
    if names.is_none() {
        invalid = todo_list.parse_insn_buffer(r, opts) != 0;
        was_dropped = file_exists(&dropped);
    }
    let incorrect = invalid || was_dropped;

    let help = flags | TODO_LIST_APPEND_TODO_HELP;
    if todo_list.write_to_file(r, &todo_file, shortrevisions, shortonto, None, help | TODO_LIST_SHORTEN_IDS) != 0 {
        return error_errno!("could not write '{}'", b(&todo_file));
    }

    if !incorrect
        && todo_list.write_to_file(r, &todo_backup, shortrevisions, shortonto, None, help & !TODO_LIST_SHORTEN_IDS) < 0
    {
        return error!("could not write '{}'.", b(&todo_backup));
    }

    if launch_sequence_editor(&todo_file, Some(&mut new_todo.buf), &[]) != 0 {
        return -2;
    }

    stripspace(&mut new_todo.buf, Some(&comment_line_str()));
    if names.is_some() && new_todo.buf.is_empty() {
        return -3;
    }

    if new_todo.parse_insn_buffer(r, opts) != 0 {
        eprintf!("{}", translated(EDIT_TODO_LIST_ADVICE));
        return -4;
    }

    if incorrect {
        if todo_list_check_against_backup(r, opts, new_todo) != 0 {
            write_file_buf(&dropped, b"");
            return -4;
        }

        if !invalid {
            unlink(&dropped);
        }
    } else if todo_list_check(todo_list, new_todo) != 0 {
        write_file_buf(&dropped, b"");
        return -4;
    }

    // See if branches need to be added or removed from the update-refs
    // file based on the new todo list.
    new_todo.filter_update_refs(r);

    0
}

/// Check if the user dropped some commits by mistake
/// Behaviour determined by rebase.missingCommitsCheck.
/// Check if there is an unrecognized command or a
/// bad SHA-1 in a command.
fn todo_list_check(old_todo: &TodoList, new_todo: &TodoList) -> i32 {
    let check_level = get_missing_commit_check_level();
    if check_level == MissingCommitCheckLevel::Ignore {
        return 0;
    }

    // Mark the commits in git-rebase-todo as seen
    let mut commit_seen = CommitSlab::<bool>::new();
    for commit in new_todo.items.iter().filter_map(|item| item.commit) {
        *commit_seen.at(commit) = true;
    }

    // Find commits in git-rebase-todo.backup yet unseen
    let mut missing = Vec::new();
    for item in old_todo.items.iter().rev() {
        if let Some(commit) = item.commit
            && !std::mem::replace(commit_seen.at(commit), true)
        {
            let abbrev = repo_find_unique_abbrev(the_repository(), &commit.object.oid, DEFAULT_ABBREV.get());
            addf!(missing, " - {} {}\n", abbrev, b(old_todo.arg(item)));
        }
    }

    // Warn about missing commits
    if missing.is_empty() {
        return 0;
    }

    // Make the list user-friendly and display
    eprintf!(_("Warning: some commits may have been dropped accidentally.\nDropped commits (newer to older):\n"));
    eprintf!("{}", b(&missing));

    eprintf!(_("To avoid this message, use \"drop\" to explicitly remove a commit.\n\n\
         Use 'git config rebase.missingCommitsCheck' to change the level of warnings.\n\
         The possible behaviours are: ignore, warn, error.\n\n"));

    eprintf!("{}", translated(EDIT_TODO_LIST_ADVICE));

    i32::from(check_level == MissingCommitCheckLevel::Error)
}

pub fn todo_list_check_against_backup(r: &'static Repository, opts: &ReplayOpts, todo_list: &TodoList) -> i32 {
    let mut backup = TodoList::default();
    if read_file(&mut backup.buf, &rebase_path_todo_backup()) > 0 {
        backup.parse_insn_buffer(r, opts);
        return todo_list_check(&backup, todo_list);
    }
    0
}
