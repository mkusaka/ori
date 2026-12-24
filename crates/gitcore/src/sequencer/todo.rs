//! The list of what is left to do.

use super::*;
use crate::commit::{find_commit_subject, lookup_commit_reference_by_name};
use crate::commit_slab::CommitSlab;
use crate::log_tree::{get_name_decoration, load_branch_decorations};
use crate::pretty::format_subject;
use crate::rebase_interactive::append_todo_help;
use crate::refs::{DecorationType, REFNAME_ALLOW_ONELEVEL, check_refname_format};
use std::collections::HashMap;

// Bits for the "flags" member of TodoItem
pub(super) const TODO_EDIT_MERGE_MSG: u32 = 1 << 0;
pub(crate) const TODO_REPLACE_FIXUP_MSG: u32 = 1 << 1;
pub(super) const TODO_EDIT_FIXUP_MSG: u32 = 1 << 2;

pub const TODO_LIST_KEEP_EMPTY: u32 = 1 << 0;
pub const TODO_LIST_SHORTEN_IDS: u32 = 1 << 1;
pub const TODO_LIST_ABBREVIATE_CMDS: u32 = 1 << 2;
pub const TODO_LIST_REBASE_MERGES: u32 = 1 << 3;
/// When rebasing merges, commits that do have the base commit as ancestor
/// ("cousins") are *not* rebased onto the new base by default. If those
/// commits should be rebased onto the new base, this flag needs to be passed.
pub const TODO_LIST_REBASE_COUSINS: u32 = 1 << 4;
pub const TODO_LIST_APPEND_TODO_HELP: u32 = 1 << 5;
/// When generating a script that rebases merges with `--root` *and* with
/// `--onto`, we do not want to re-generate the root commits.
pub const TODO_LIST_ROOT_WITH_ONTO: u32 = 1 << 6;
pub const TODO_LIST_REAPPLY_CHERRY_PICKS: u32 = 1 << 7;
pub const TODO_LIST_WARN_SKIPPED_CHERRY_PICKS: u32 = 1 << 8;

impl TodoCommand {
    /// `command_to_string()`
    pub(super) fn to_bytes(self) -> Vec<u8> {
        match TODO_COMMANDS.get(self as usize) {
            Some((.., name)) => name.as_bytes().to_vec(),
            None if self == TodoCommand::Comment => comment_line_str(),
            None => die!("unknown command: {}", self as i32),
        }
    }

    pub(super) fn is_noop(self) -> bool {
        TodoCommand::Noop <= self
    }

    pub(super) fn is_fixup(self) -> bool {
        matches!(self, TodoCommand::Fixup | TodoCommand::Squash)
    }

    /// Does this command create a (non-merge) commit?
    pub(super) fn is_pick_or_similar(self) -> bool {
        self <= TodoCommand::Squash
    }
}

/// `struct todo_item`
#[derive(Clone, Copy, Debug)]
pub struct TodoItem {
    pub command: TodoCommand,
    pub commit: Option<CommitRef>,
    pub(crate) flags: u32,
    pub(super) arg_len: usize,
    /// The offset of the command in the buffer
    pub(super) offset_in_buf: usize,
    /// The offset of its argument in the buffer
    pub(super) arg_offset: usize,
}

impl TodoItem {
    pub(super) fn new(command: TodoCommand) -> TodoItem {
        TodoItem { command, commit: None, flags: 0, arg_len: 0, offset_in_buf: 0, arg_offset: 0 }
    }
}

/// `struct todo_list`
#[derive(Default)]
pub struct TodoList {
    pub buf: Vec<u8>,
    pub items: Vec<TodoItem>,
    pub(super) current: usize,
    pub(super) done_nr: usize,
    pub(super) total_nr: usize,
}

fn check_label_or_ref_arg(command: TodoCommand, arg: &[u8]) -> i32 {
    if command == TodoCommand::Label {
        // '#' is not a valid label as the merge command uses it to
        // separate merge parents from the commit subject.
        if arg == b"#" || !check_refname_format(arg, REFNAME_ALLOW_ONELEVEL) {
            return error!("'{}' is not a valid label", b(arg));
        }
    } else {
        if !check_refname_format(arg, REFNAME_ALLOW_ONELEVEL) {
            return error!("'{}' is not a valid refname", b(arg));
        }
        if !check_refname_format(arg, 0) {
            return error!("update-ref requires a fully qualified refname e.g. refs/heads/{}", b(arg));
        }
    }
    0
}

fn check_merge_commit_insn(command: TodoCommand) -> i32 {
    let advice = match command {
        TodoCommand::Pick => {
            tr!("'pick' does not take a merge commit. If you wanted to\n\
             replay the merge, use 'merge -C' on the commit.")
        }
        TodoCommand::Reword => {
            tr!("'reword' does not take a merge commit. If you wanted to\n\
             replay the merge and reword the commit message, use\n\
             'merge -c' on the commit")
        }
        TodoCommand::Edit => {
            tr!("'edit' does not take a merge commit. If you wanted to\n\
             replay the merge, use 'merge -C' on the commit, and then\n\
             'break' to give the control back to you so that you can\n\
             do 'git commit --amend && git rebase --continue'.")
        }
        TodoCommand::Fixup | TodoCommand::Squash => {
            return error!("cannot squash merge commit into another commit");
        }
        TodoCommand::Merge | TodoCommand::Drop => return 0,
        _ => BUG!("unexpected todo_command"),
    };
    error!("'{}' does not accept merge commits", b(&command.to_bytes()));
    advise_if_enabled!(Advice::RebaseTodoError, "{}", advice);
    -1
}

/// The length of the blanks at the start.
fn blanks(s: &[u8]) -> usize {
    s.iter().take_while(|&&c| matches!(c, b' ' | b'\t')).count()
}

/// Parses the line of `buf` from `bol` to `eol`. Returns 0 on success.
fn parse_insn_line(
    r: &'static Repository,
    opts: &ReplayOpts,
    item: &mut TodoItem,
    buf: &[u8],
    mut bol: usize,
    eol: usize,
) -> i32 {
    item.flags = 0;

    // left-trim
    bol += blanks(&buf[bol..]);

    let Some((command, len)) = sequencer_parse_todo_command(&buf[bol..]) else {
        let rest = &buf[bol..];
        let end = rest.iter().position(|c| b" \t\r\n".contains(c)).unwrap_or(rest.len());
        return error!("invalid command '{}'", b(&rest[..end]));
    };
    item.command = command;
    bol += len;

    let set_arg = |item: &mut TodoItem, bol: usize| {
        item.arg_offset = bol;
        // An object name may include a carriage return before the end; it is
        // not found then.
        item.arg_len = eol.saturating_sub(bol);
    };

    if command == TodoCommand::Comment {
        set_arg(item, bol);
        return 0;
    }

    // Eat up extra spaces/ tabs before object name
    let padding = blanks(&buf[bol..]);
    bol += padding;

    if matches!(command, TodoCommand::Noop | TodoCommand::Break) {
        if bol != eol {
            return error!("{} does not accept arguments: '{}'", b(&command.to_bytes()), b(&buf[bol..]));
        }
        set_arg(item, bol);
        return 0;
    }

    if padding == 0 {
        return error!("missing arguments for {}", b(&command.to_bytes()));
    }

    if matches!(command, TodoCommand::Exec | TodoCommand::Label | TodoCommand::Reset | TodoCommand::UpdateRef) {
        set_arg(item, bol);
        if matches!(command, TodoCommand::Label | TodoCommand::UpdateRef) {
            return check_label_or_ref_arg(command, &buf[bol..eol]);
        }
        return 0;
    }

    let option = match buf[bol..] {
        [b'-', option @ (b'C' | b'c'), ..] if matches!(command, TodoCommand::Fixup | TodoCommand::Merge) => {
            bol += 2;
            bol += blanks(&buf[bol..]);
            Some(option)
        }
        _ => None,
    };
    match (command, option) {
        (TodoCommand::Fixup, Some(b'C')) => item.flags |= TODO_REPLACE_FIXUP_MSG,
        (TodoCommand::Fixup, Some(_)) => item.flags |= TODO_EDIT_FIXUP_MSG,
        (TodoCommand::Merge, Some(b'c')) => item.flags |= TODO_EDIT_MERGE_MSG,
        (TodoCommand::Merge, None) => {
            item.flags |= TODO_EDIT_MERGE_MSG;
            set_arg(item, bol);
            return 0;
        }
        _ => {}
    }

    let rest = &buf[bol..];
    let name = &rest[..rest.iter().position(|c| b" \t\n".contains(c)).unwrap_or(rest.len())];
    let commit_oid = repo_get_oid(r, name);
    if commit_oid.is_none() {
        error!("could not parse '{}'", b(name)); // return later
    }

    bol += name.len();
    bol += blanks(&buf[bol..]);
    set_arg(item, bol);

    let Some(commit_oid) = commit_oid else { return -1 };
    item.commit = lookup_commit_reference(r, &commit_oid);
    let Some(commit) = item.commit else { return -1 };
    if opts.is_rebase_i() && list_count(commit.parents()) > 1 {
        return check_merge_commit_insn(command);
    }
    0
}

/// Like `strbuf::read_file()`, but reports errors.
pub(super) fn read_file_or_whine(sb: &mut Vec<u8>, path: &[u8]) -> isize {
    let fd = open(path, libc::O_RDONLY, 0);
    if fd < 0 {
        return error_errno!("could not open '{}'", b(path)) as isize;
    }
    let len = crate::strbuf::read(sb, fd, 0);
    close(fd);
    if len < 0 {
        return error!("could not read '{}'.", b(path)) as isize;
    }
    len
}

impl TodoList {
    /// `todo_item_get_arg()`, up to the end of the argument.
    pub fn arg(&self, item: &TodoItem) -> &[u8] {
        &self.buf[item.arg_offset..item.arg_offset + item.arg_len]
    }

    /// `todo_list_parse_insn_buffer()`: finds the items in the buffer.
    pub fn parse_insn_buffer(&mut self, r: &'static Repository, opts: &ReplayOpts) -> i32 {
        let mut res = 0;
        let mut fixup_okay = file_exists(&rebase_path_done());

        self.items.clear();
        self.current = 0;
        self.total_nr = 0;

        let buf = std::mem::take(&mut self.buf);
        let text = until_nul(&buf);
        let mut p = 0;
        while p < text.len() {
            let mut eol = text[p..].iter().position(|&c| c == b'\n').map_or(text.len(), |len| p + len);
            let next_p = if eol < text.len() { eol + 1 } else { eol };
            if p != eol && text[eol - 1] == b'\r' {
                eol -= 1; // strip Carriage Return
            }

            let mut item = TodoItem::new(TodoCommand::Comment);
            item.offset_in_buf = p;
            if parse_insn_line(r, opts, &mut item, text, p, eol) != 0 {
                res = error!("invalid line {}: {}", self.items.len() + 1, b(&text[p..eol]));
                item.command = TodoCommand::Invalid;
                item.arg_offset = p;
                item.arg_len = eol - p;
                item.commit = None;
            }
            self.items.push(item);

            if item.command != TodoCommand::Comment {
                self.total_nr += 1;
            }

            if fixup_okay {
                // do nothing
            } else if item.command.is_fixup() {
                res = error!("cannot '{}' without a previous commit", b(&item.command.to_bytes()));
            } else if !item.command.is_noop() {
                fixup_okay = true;
            }
            p = next_p;
        }
        self.buf = buf;
        res
    }

    pub fn count_commands(&self) -> usize {
        self.items.iter().filter(|item| item.command != TodoCommand::Comment).count()
    }

    /// `get_item_line_offset()`
    pub(super) fn line_offset(&self, index: usize) -> usize {
        self.items.get(index).map_or(self.buf.len(), |item| item.offset_in_buf)
    }

    /// `get_item_line()`, up to the next line.
    pub(super) fn line(&self, index: usize) -> &[u8] {
        &self.buf[self.line_offset(index)..self.line_offset(index + 1)]
    }

    /// `todo_list_write_total_nr()`
    pub(super) fn write_total_nr(&self) {
        if let Some(mut f) = fopen_write_or_warn(&rebase_path_msgtotal(), false) {
            f.printf(format_args!("{}\n", self.total_nr));
            f.close();
        }
    }

    /// `read_populate_todo()`
    pub(super) fn read_populate(&mut self, r: &'static Repository, opts: &ReplayOpts) -> i32 {
        let todo_file = opts.todo_path();

        self.buf.clear();
        if read_file_or_whine(&mut self.buf, &todo_file) < 0 {
            return -1;
        }

        if self.parse_insn_buffer(r, opts) != 0 {
            if opts.is_rebase_i() {
                return error!("please fix this using 'git rebase --edit-todo'.");
            }
            return error!("unusable instruction sheet: '{}'", b(&todo_file));
        }

        if self.items.is_empty() && (!opts.is_rebase_i() || !file_exists(&rebase_path_done())) {
            return error!("no commits parsed.");
        }

        if opts.is_rebase_i() {
            let mut done = TodoList::default();
            self.done_nr = if read_file(&mut done.buf, &rebase_path_done()) > 0 && done.parse_insn_buffer(r, opts) == 0
            {
                done.count_commands()
            } else {
                0
            };
            self.total_nr = self.done_nr + self.count_commands();
            self.write_total_nr();
        } else if opts.action == ReplayAction::Pick {
            if self.items.iter().any(|item| item.command != TodoCommand::Pick) {
                return error!("cannot cherry-pick during a revert.");
            }
        } else if self.items.iter().any(|item| item.command != TodoCommand::Revert) {
            return error!("cannot revert during a cherry-pick.");
        }
        0
    }

    /// `save_todo()`
    pub(super) fn save(&self, opts: &ReplayOpts, reschedule: bool) -> i32 {
        let todo_path = opts.todo_path();
        let mut todo_lock = LockFile::new();

        // rebase -i writes "git-rebase-todo" without the currently executing
        // command, appending it to "done" instead.
        let next = self.current + usize::from(opts.is_rebase_i() && !reschedule);

        let fd = todo_lock.hold(the_repository(), &todo_path, 0);
        if fd < 0 {
            return error_errno!("could not lock '{}'", b(&todo_path));
        }
        if !write_in_full(fd, &self.buf[self.line_offset(next)..]) {
            return error_errno!("could not write to '{}'", b(&todo_path));
        }
        if !todo_lock.commit() {
            return error!("failed to finalize '{}'", b(&todo_path));
        }

        if opts.is_rebase_i() && !reschedule && next > 0 {
            let done = rebase_path_done();
            let fd = open(&done, libc::O_CREAT | libc::O_WRONLY | libc::O_APPEND, 0o666);
            if fd < 0 {
                return 0;
            }
            let mut ret = 0;
            if !write_in_full(fd, self.line(next - 1)) {
                ret = error_errno!("could not write to '{}'", b(&done));
            }
            if close(fd) < 0 {
                ret = error_errno!("failed to finalize '{}'", b(&done));
            }
            return ret;
        }
        0
    }

    pub(super) fn is_final_fixup(&self) -> bool {
        self.items[self.current].command.is_fixup()
            && !self.items[self.current + 1..]
                .iter()
                .map(|item| item.command)
                .find(|command| !command.is_noop())
                .is_some_and(TodoCommand::is_fixup)
    }

    pub(super) fn peek_command(&self, offset: usize) -> Option<TodoCommand> {
        self.items.iter().skip(self.current + offset).map(|item| item.command).find(|command| !command.is_noop())
    }

    /// Add commands after pick and (series of) squash/fixup commands
    /// in the todo list.
    pub(super) fn add_exec_commands(&mut self, commands: &[Vec<u8>]) {
        let mut base_items = Vec::new();
        for command in commands {
            let mut item = TodoItem::new(TodoCommand::Exec);
            item.offset_in_buf = self.buf.len();
            item.arg_offset = self.buf.len();
            item.arg_len = command.len();
            base_items.push(item);
            self.buf.extend_from_slice(command);
            self.buf.push(b'\n');
        }

        // Insert <commands> after every pick. Here, fixup/squash chains
        // are considered part of the pick, so we insert the commands *after*
        // those chains if there are any.
        //
        // As we insert the exec commands immediately after rearranging
        // any fixups and before the user edits the list, a fixup chain
        // can never contain comments (any comments are empty picks that
        // have been commented out because the user did not specify
        // --keep-empty).  So, it is safe to insert an exec command
        // without looking at the command following a comment.
        let mut insert = false;
        let mut items = Vec::new();
        for item in std::mem::take(&mut self.items) {
            if insert && !item.command.is_fixup() {
                items.extend_from_slice(&base_items);
                insert = false;
            }
            items.push(item);
            if matches!(item.command, TodoCommand::Pick | TodoCommand::Merge) {
                insert = true;
            }
        }

        // insert or append final <commands>
        if insert {
            items.extend_from_slice(&base_items);
        }
        self.items = items;
    }

    /// `todo_list_to_strbuf()`: the first `num` items, or all.
    pub(super) fn to_buf(&self, r: &'static Repository, num: Option<usize>, flags: u32) -> Vec<u8> {
        let mut buf = Vec::new();
        let max = num.filter(|&num| num > 0).unwrap_or(usize::MAX);
        for item in self.items.iter().take(max) {
            // if the item is not a command write it and continue
            if item.command >= TodoCommand::Comment {
                buf.extend_from_slice(self.arg(item));
                buf.push(b'\n');
                continue;
            }

            // add command to the buffer
            match TODO_COMMANDS[item.command as usize].1 {
                Some(cmd) if flags & TODO_LIST_ABBREVIATE_CMDS != 0 => buf.push(cmd),
                _ => buf.extend_from_slice(&item.command.to_bytes()),
            }

            // add commit id
            if let Some(commit) = item.commit {
                let option = match item.command {
                    TodoCommand::Fixup if item.flags & TODO_EDIT_FIXUP_MSG != 0 => " -c",
                    TodoCommand::Fixup if item.flags & TODO_REPLACE_FIXUP_MSG != 0 => " -C",
                    TodoCommand::Merge if item.flags & TODO_EDIT_MERGE_MSG != 0 => " -c",
                    TodoCommand::Merge => " -C",
                    _ => "",
                };
                let oid = if flags & TODO_LIST_SHORTEN_IDS != 0 {
                    short_commit_name(r, commit)
                } else {
                    commit.object.oid.to_string()
                };
                addf!(buf, "{} {}", option, oid);
            }

            // add all the rest
            if item.arg_len != 0 {
                buf.push(b' ');
                buf.extend_from_slice(self.arg(item));
            }
            buf.push(b'\n');
        }
        buf
    }

    /// `todo_list_write_to_file()`
    pub fn write_to_file(
        &self,
        r: &'static Repository,
        file: &[u8],
        shortrevisions: Option<&[u8]>,
        shortonto: Option<&[u8]>,
        num: Option<usize>,
        flags: u32,
    ) -> i32 {
        let mut buf = self.to_buf(r, num, flags);
        if flags & TODO_LIST_APPEND_TODO_HELP != 0 {
            append_todo_help(self.count_commands(), shortrevisions, shortonto, &mut buf);
        }
        write_message(&buf, file, false)
    }

    /// skip picking commits whose parents are unchanged
    pub(super) fn skip_unnecessary_picks(&mut self, r: &'static Repository, base_oid: &mut ObjectId) -> i32 {
        let mut skipped = self.items.len();
        for (i, item) in self.items.iter().enumerate() {
            if item.command >= TodoCommand::Noop {
                continue;
            }
            let Some(commit) = item.commit.filter(|_| item.command == TodoCommand::Pick) else {
                skipped = i;
                break;
            };
            if commit.parse(r) != 0 {
                return error!("could not parse commit '{}'", commit.object.oid);
            }
            // Neither a root commit nor a merge commit.
            let mut parents = list_iter(commit.parents());
            match (parents.next(), parents.next()) {
                (Some(parent), None) if parent.object.oid == *base_oid => *base_oid = commit.object.oid,
                _ => {
                    skipped = i;
                    break;
                }
            }
        }
        if skipped > 0 {
            let done_path = rebase_path_done();
            if self.write_to_file(r, &done_path, None, None, Some(skipped), 0) != 0 {
                error_errno!("could not write to '{}'", b(&done_path));
                return -1;
            }

            self.items.drain(..skipped);
            self.current = 0;
            self.done_nr += skipped;

            let next = self.peek_command(0);
            if next.is_some_and(TodoCommand::is_fixup) {
                record_in_rewritten(base_oid, next);
            }
        }
        0
    }

    /// For each 'pick' command, find out if the commit has a decoration in
    /// refs/heads/. If so, then add a 'label for-update-refs/' command.
    pub(super) fn add_update_ref_commands(&mut self) -> i32 {
        let mut refs_to_oids = StringList::default();
        let mut items = Vec::with_capacity(2 * self.items.len() + 1);

        load_branch_decorations();

        for item in &self.items {
            items.push(*item);
            if let Some(commit) = item.commit {
                add_decorations_to_list(commit, &mut items, &mut self.buf, &mut refs_to_oids);
            }
        }

        let res = write_update_refs_state(&refs_to_oids);
        if res == 0 {
            self.items = items;
        }
        res
    }

    /// Parse the update-refs file for the current rebase, then remove the
    /// refs that do not appear in the todo_list (and have not had updated
    /// values stored) and add refs that are in the todo_list but not
    /// represented in the update-refs file.
    ///
    /// If there are changes to the update-refs list, then write the new state
    /// to disk.
    pub fn filter_update_refs(&self, r: &'static Repository) {
        let mut update_refs = sequencer_get_update_refs_state(r.git_dir()).unwrap_or_else(|refs| refs);
        let given: Vec<_> = self
            .items
            .iter()
            .filter(|item| item.command == TodoCommand::UpdateRef)
            .map(|item| self.arg(item))
            .collect();

        // For each item in the update_refs list, if it has no updated
        // value and does not appear in the todo_list, then remove it
        // from the update_refs list.
        let before = update_refs.len();
        update_refs.items.retain(|item| {
            // OID already stored as updated.
            item.util.is_some_and(|rec| !rec.after.is_null()) || given.contains(&item.string.as_slice())
        });
        let mut updated = update_refs.len() != before;

        // For each todo_item, check if its ref is in the update_refs list.
        // If not, then add it as an un-updated ref.
        for refname in given {
            if !update_refs.unsorted_has_string(refname) {
                update_refs.insert(refname).util = Some(UpdateRefRecord::new(refname));
                updated = true;
            }
        }

        if updated {
            write_update_refs_state(&update_refs);
        }
    }

    /// `todo_list_rearrange_squash()`: rearrange the todo list that has both
    /// "pick commit-id msg" and "pick commit-id fixup!/squash! msg" in it so that
    /// the latter is put immediately after the former, and change "pick" to
    /// "fixup"/"squash".
    ///
    /// Note that if the config has specified a custom instruction format, each log
    /// message will have to be retrieved from the commit (as the oneline in the
    /// script cannot be trusted) in order to normalize the autosquash arrangement.
    pub fn rearrange_squash(&mut self) -> i32 {
        let r = the_repository();
        let nr = self.items.len();
        let mut rearranged = false;
        let mut commit_todo = CommitSlab::<Option<usize>>::new();
        // Maps onelines to the respective todo list index.
        let mut subject2item = HashMap::<Vec<u8>, usize>::new();
        // If any items need to be rearranged, the next[i] value will indicate
        // which item was moved directly after the i'th.
        //
        // In that case, tail[i] will indicate the index of the latest item to
        // be moved to appear after the i'th.
        let mut next = vec![None; nr];
        let mut tail = vec![None; nr];
        let mut subjects: Vec<Option<Vec<u8>>> = Vec::with_capacity(nr);
        for i in 0..nr {
            let item = self.items[i];
            let Some(commit) = item.commit.filter(|_| item.command != TodoCommand::Drop) else {
                subjects.push(None);
                continue;
            };

            if item.command.is_fixup() {
                return error!("the script was already rearranged.");
            }

            commit.parse(r);
            let commit_buffer = repo_logmsg_reencode(r, commit, Some(b"UTF-8")).0;
            let mut subject = Vec::new();
            format_subject(Some(&mut subject), find_commit_subject(&commit_buffer).0, b" ");

            let mut i2 = None;
            if let Some(mut p) = skip_fixupish(&subject) {
                loop {
                    p = &p[p.iter().take_while(|&&c| isspace(c)).count()..];
                    match skip_fixupish(p) {
                        Some(rest) => p = rest,
                        None => break,
                    }
                }

                i2 = subject2item.get(p).copied(); // found by title
                if i2.is_none() && !p.contains(&b' ') {
                    // found by commit name
                    i2 = lookup_commit_reference_by_name(p).and_then(|commit2| *commit_todo.at(commit2));
                }
                if i2.is_none() {
                    // copy can be a prefix of the commit subject
                    i2 = subjects.iter().position(|subject| subject.as_ref().is_some_and(|s| s.starts_with(p)));
                }
            }
            if let Some(i2) = i2 {
                rearranged = true;
                let item = &mut self.items[i];
                item.command = if subject.starts_with(b"fixup!") {
                    TodoCommand::Fixup
                } else if subject.starts_with(b"amend!") {
                    item.flags = TODO_REPLACE_FIXUP_MSG;
                    TodoCommand::Fixup
                } else {
                    TodoCommand::Squash
                };
                let after = tail[i2].unwrap_or(i2);
                next[i] = next[after];
                next[after] = Some(i);
                tail[i2] = Some(i);
            } else {
                subject2item.entry(subject.clone()).or_insert(i);
            }
            subjects.push(Some(subject));

            *commit_todo.at(commit) = Some(i);
        }

        if rearranged {
            let mut items = Vec::with_capacity(nr);
            // Initially, all commands are 'pick's. If it is a
            // fixup or a squash now, we have rearranged it.
            for i in (0..nr).filter(|&i| !self.items[i].command.is_fixup()) {
                items.extend(std::iter::successors(Some(i), |&cur| next[cur]).map(|cur| self.items[cur]));
            }
            assert_eq!(items.len(), nr);
            self.items = items;
        }
        0
    }
}

fn skip_fixupish(subject: &[u8]) -> Option<&[u8]> {
    [&b"fixup! "[..], b"amend! ", b"squash! "].iter().find_map(|prefix| subject.strip_prefix(*prefix))
}

impl UpdateRefRecord {
    /// `init_update_ref_record()`
    fn new(refname: &[u8]) -> UpdateRefRecord {
        let r = the_repository();
        let null = r.hash_algo().null_oid();
        // This may fail, but that's fine, we will keep the null OID.
        UpdateRefRecord { before: get_main_ref_store(r).read_ref(refname).unwrap_or(null), after: null }
    }
}

fn add_decorations_to_list(
    commit: CommitRef,
    items: &mut Vec<TodoItem>,
    buf: &mut Vec<u8>,
    refs_to_oids: &mut StringList<UpdateRefRecord>,
) {
    let head_ref = get_main_ref_store(the_repository())
        .resolve_ref_unsafe(b"HEAD", RESOLVE_REF_READING)
        .ok()
        .map(|head| head.name);
    for decoration in get_name_decoration(commit.obj()) {
        // If the branch is the current HEAD, then it will be
        // updated by the default rebase behavior.
        // Exclude it from the list of refs to update,
        // as well as any non-branch decorations.
        // Non-branch decorations may be present if the pretty format
        // includes "%d", which would have loaded all refs
        // into the global decoration table.
        if head_ref.as_ref() == Some(&decoration.name) || decoration.decoration_type != DecorationType::RefLocal {
            continue;
        }

        let base_offset = buf.len();
        // If the branch is checked out, then leave a comment instead.
        let command = if let Some(path) = branch_checked_out(&decoration.name) {
            commented_addf(
                buf,
                &comment_line_str(),
                format_args!("Ref {} checked out at '{}'\n", b(&decoration.name), b(&path)),
            );
            TodoCommand::Comment
        } else {
            buf.extend_from_slice(&decoration.name);
            buf.push(b'\n');
            refs_to_oids.insert(&decoration.name[..]).util = Some(UpdateRefRecord::new(&decoration.name));
            TodoCommand::UpdateRef
        };

        let mut item = TodoItem::new(command);
        item.offset_in_buf = base_offset;
        item.arg_offset = base_offset;
        item.arg_len = buf.len() - base_offset;
        items.push(item);
    }
}

pub fn write_update_refs_state(refs_to_oids: &StringList<UpdateRefRecord>) -> i32 {
    let r = the_repository();
    let path = [r.git_dir(), b"/rebase-merge/update-refs"].concat();
    if refs_to_oids.is_empty() {
        if unlink(&path) != 0 && errno() != libc::ENOENT {
            return error_errno!("could not unlink: {}", b(&path));
        }
        return 0;
    }

    if safe_create_leading_directories(Some(r), &path).is_err() {
        return error!("unable to create leading directories of {}", b(&path));
    }

    let mut lock = LockFile::new();
    if lock.hold(r, &path, 0) < 0 {
        return error!("another 'rebase' process appears to be running; '{}.lock' already exists", b(&path));
    }

    let fp = lock.fdopen();
    for item in refs_to_oids.iter() {
        if let Some(rec) = item.util {
            fp.write(&item.string);
            fp.printf(format_args!("\n{}\n{}\n", rec.before, rec.after));
        }
    }
    if lock.commit() { 0 } else { -1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(commands: &[TodoCommand]) -> TodoList {
        TodoList { items: commands.iter().map(|&command| TodoItem::new(command)).collect(), ..TodoList::default() }
    }

    #[test]
    fn exec_goes_after_fixup_chains() {
        use TodoCommand::*;
        let mut todo = list(&[Pick, Fixup, Squash, Label, Merge]);
        todo.add_exec_commands(&[b"a".to_vec(), b"bc".to_vec()]);
        let commands: Vec<_> = todo.items.iter().map(|item| item.command).collect();
        assert_eq!(commands, [Pick, Fixup, Squash, Exec, Exec, Label, Merge, Exec, Exec]);
        assert_eq!(todo.arg(&todo.items[4]), b"bc");
        assert_eq!(todo.buf, b"a\nbc\n");
    }

    #[test]
    fn final_fixups() {
        use TodoCommand::*;
        let mut todo = list(&[Fixup, Comment, Fixup, Drop, Pick]);
        assert!(!todo.is_final_fixup());
        todo.current = 2;
        assert!(todo.is_final_fixup());
        assert_eq!(todo.peek_command(1), Some(Pick));
        todo.current = 4;
        assert!(!todo.is_final_fixup());
        assert_eq!(todo.peek_command(1), None);
    }
}
