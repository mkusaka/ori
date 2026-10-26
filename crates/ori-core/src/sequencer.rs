//! Shared commit-picking sequencer primitives and Git-compatible todo/state
//! file serialization for cherry-pick, revert, and merge-backend rebase.

use std::fs;
use std::path::{Path, PathBuf};

use crate::hash::HashKind;
use crate::merge::{self, MergeOptions, MergeResult};
use crate::refs::write_ref_lockfile;
use crate::repo::Repository;
use crate::{Error, ObjectId, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TodoAction {
    Pick,
    Reword,
    Edit,
    Squash,
    Fixup,
    Drop,
    Exec,
    Break,
    Label,
    Reset,
    Merge,
    UpdateRef,
}

impl TodoAction {
    fn spelling(self) -> &'static [u8] {
        match self {
            Self::Pick => b"pick",
            Self::Reword => b"reword",
            Self::Edit => b"edit",
            Self::Squash => b"squash",
            Self::Fixup => b"fixup",
            Self::Drop => b"drop",
            Self::Exec => b"exec",
            Self::Break => b"break",
            Self::Label => b"label",
            Self::Reset => b"reset",
            Self::Merge => b"merge",
            Self::UpdateRef => b"update-ref",
        }
    }

    fn abbreviated_spelling(self) -> &'static [u8] {
        match self {
            Self::Pick => b"p",
            Self::Reword => b"r",
            Self::Edit => b"e",
            Self::Squash => b"s",
            Self::Fixup => b"f",
            Self::Drop => b"d",
            Self::Exec => b"x",
            Self::Break => b"b",
            Self::Label => b"l",
            Self::Reset => b"t",
            Self::Merge => b"m",
            Self::UpdateRef => b"update-ref",
        }
    }

    fn parse(action: &[u8]) -> Option<Self> {
        Some(match action {
            b"p" | b"pick" => Self::Pick,
            b"r" | b"reword" => Self::Reword,
            b"e" | b"edit" => Self::Edit,
            b"s" | b"squash" => Self::Squash,
            b"f" | b"fixup" => Self::Fixup,
            b"d" | b"drop" => Self::Drop,
            b"x" | b"exec" => Self::Exec,
            b"b" | b"break" => Self::Break,
            b"l" | b"label" => Self::Label,
            b"t" | b"reset" => Self::Reset,
            b"m" | b"merge" => Self::Merge,
            b"update-ref" => Self::UpdateRef,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TodoItem {
    pub action: TodoAction,
    /// Resolved commit id when a full object name or repository lookup is available.
    pub commit: Option<ObjectId>,
    /// Unresolved abbreviated object name as it appeared in Git's todo file.
    pub commit_text: Option<Vec<u8>>,
    /// Remaining command arguments, including merge switches and labels.
    pub arguments: Vec<u8>,
    /// Optional human-readable comment after `#`.
    pub comment: Option<Vec<u8>>,
}

impl TodoItem {
    pub fn render(&self) -> Vec<u8> {
        self.render_with_abbreviation(false)
    }

    fn render_with_abbreviation(&self, abbreviated: bool) -> Vec<u8> {
        let mut line = if abbreviated {
            self.action.abbreviated_spelling().to_vec()
        } else {
            self.action.spelling().to_vec()
        };
        let commit_is_in_arguments = self.action == TodoAction::Merge
            || (self.action == TodoAction::Fixup
                && (self.arguments.starts_with(b"-C ") || self.arguments.starts_with(b"-c ")));
        if commit_is_in_arguments {
            if !self.arguments.is_empty() {
                line.push(b' ');
                line.extend_from_slice(&self.arguments);
            }
        } else {
            if let Some(commit) = self.commit {
                line.push(b' ');
                let hex = commit.to_hex();
                let bytes = hex.as_bytes();
                line.extend_from_slice(&bytes[..7.min(bytes.len())]);
            } else if let Some(commit_text) = &self.commit_text {
                line.push(b' ');
                line.extend_from_slice(commit_text);
            }
            if !self.arguments.is_empty() {
                if !line.ends_with(b" ") {
                    line.push(b' ');
                }
                line.extend_from_slice(&self.arguments);
            }
        }
        if let Some(comment) = &self.comment {
            if !line.ends_with(b" ") {
                line.push(b' ');
            }
            line.push(b'#');
            if !comment.is_empty() && !comment.starts_with(b" ") {
                line.push(b' ');
            }
            line.extend_from_slice(comment);
        }
        line.push(b'\n');
        line
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TodoList {
    pub items: Vec<TodoItem>,
    source: Option<Vec<u8>>,
    source_items: Option<Vec<TodoItem>>,
}

impl TodoList {
    /// Parse Git's line-oriented interactive rebase/sequencer todo syntax.
    pub fn parse(input: &[u8], hash: HashKind) -> Result<Self> {
        let mut items = Vec::new();
        for line in input.split(|byte| *byte == b'\n') {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            let trimmed = trim_ascii_start(line);
            if trimmed.is_empty() || trimmed.starts_with(b"#") {
                continue;
            }
            let action_end = trimmed
                .iter()
                .position(u8::is_ascii_whitespace)
                .unwrap_or(trimmed.len());
            let action = TodoAction::parse(&trimmed[..action_end]).ok_or_else(|| {
                Error::fatal(format!(
                    "unknown rebase action: {}",
                    String::from_utf8_lossy(&trimmed[..action_end])
                ))
            })?;
            let tail = trim_ascii_start(&trimmed[action_end..]);
            let (arguments, comment) = if action == TodoAction::Exec {
                (tail, None)
            } else {
                split_comment(tail)
            };
            let arguments = trim_ascii_end(arguments).to_vec();
            let parsed = parse_commit_argument(action, &arguments, hash)?;
            items.push(TodoItem {
                action,
                commit: parsed.commit,
                commit_text: parsed.commit_text,
                arguments: parsed.arguments,
                comment,
            });
        }
        Ok(Self {
            source_items: Some(items.clone()),
            items,
            source: Some(input.to_vec()),
        })
    }

    /// Preserve source comments/spacing exactly when parsed input was not
    /// structurally edited; use `render` to serialize the current model.
    pub fn to_bytes(&self) -> Vec<u8> {
        if self
            .source_items
            .as_ref()
            .is_some_and(|original| original == &self.items)
        {
            self.source.clone().unwrap_or_else(|| self.render())
        } else {
            self.render()
        }
    }

    pub fn render(&self) -> Vec<u8> {
        self.render_with_abbreviation(false)
    }

    pub fn render_with_abbreviation(&self, abbreviated: bool) -> Vec<u8> {
        self.items
            .iter()
            .flat_map(|item| item.render_with_abbreviation(abbreviated))
            .collect()
    }

    /// Resolve commit names against a repository before executing todo commands.
    /// Git's own todo files normally contain abbreviated object IDs, but users
    /// may also put revision expressions in an edited interactive todo list.
    pub fn resolve_commits(&mut self, repo: &Repository) -> Result<()> {
        for item in &mut self.items {
            if let Some(name) = item.commit_text.take() {
                let name = std::str::from_utf8(&name)
                    .map_err(|_| Error::fatal("invalid commit in rebase todo"))?;
                let is_abbreviation = (4..repo.hash.size() * 2).contains(&name.len())
                    && name.bytes().all(|byte| byte.is_ascii_hexdigit());
                item.commit = Some(if is_abbreviation {
                    repo.resolve_object_prefix(name)?
                } else {
                    crate::revision::resolve(repo, &format!("{name}^{{commit}}"))?
                });
            }
        }
        self.source = None;
        self.source_items = None;
        Ok(())
    }
}

struct ParsedTodoArgument {
    commit: Option<ObjectId>,
    commit_text: Option<Vec<u8>>,
    arguments: Vec<u8>,
}

fn parse_commit_argument(
    action: TodoAction,
    input: &[u8],
    hash: HashKind,
) -> Result<ParsedTodoArgument> {
    if action == TodoAction::Merge {
        let (switch, tail) = take_word(input);
        if switch == b"-C" || switch == b"-c" {
            let (token, _) = take_word(trim_ascii_start(tail));
            let (commit, commit_text) =
                parse_todo_oid(token, hash, "invalid merge commit in rebase todo")?;
            return Ok(ParsedTodoArgument {
                commit,
                commit_text,
                arguments: input.to_vec(),
            });
        }
    }
    if action == TodoAction::Fixup {
        let (switch, tail) = take_word(input);
        if switch == b"-C" || switch == b"-c" {
            let (token, _) = take_word(trim_ascii_start(tail));
            let (commit, commit_text) =
                parse_todo_oid(token, hash, "invalid fixup commit in rebase todo")?;
            return Ok(ParsedTodoArgument {
                commit,
                commit_text,
                arguments: input.to_vec(),
            });
        }
    }
    let commit_first = matches!(
        action,
        TodoAction::Pick
            | TodoAction::Reword
            | TodoAction::Edit
            | TodoAction::Squash
            | TodoAction::Fixup
            | TodoAction::Drop
    );
    if commit_first {
        let (token, rest) = take_word(input);
        if token.is_empty() {
            return Err(Error::fatal("missing commit in rebase todo"));
        }
        let (commit, commit_text) = parse_todo_oid(token, hash, "invalid commit in rebase todo")?;
        return Ok(ParsedTodoArgument {
            commit,
            commit_text,
            arguments: trim_ascii_start(rest).to_vec(),
        });
    }
    Ok(ParsedTodoArgument {
        commit: None,
        commit_text: None,
        arguments: input.to_vec(),
    })
}

fn parse_todo_oid(
    token: &[u8],
    hash: HashKind,
    message: &str,
) -> Result<(Option<ObjectId>, Option<Vec<u8>>)> {
    let name = std::str::from_utf8(token).map_err(|_| Error::fatal(message))?;
    if name.len() == hash.size() * 2 {
        return Ok((Some(ObjectId::from_hex(hash, name)?), None));
    }
    if (4..hash.size() * 2).contains(&name.len())
        && name.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Ok((None, Some(token.to_vec())));
    }
    if !name.is_empty() {
        return Ok((None, Some(token.to_vec())));
    }
    Err(Error::fatal(message))
}

fn take_word(input: &[u8]) -> (&[u8], &[u8]) {
    let end = input
        .iter()
        .position(u8::is_ascii_whitespace)
        .unwrap_or(input.len());
    (&input[..end], &input[end..])
}
fn trim_ascii_start(input: &[u8]) -> &[u8] {
    input
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .map_or(&input[input.len()..], |at| &input[at..])
}
fn trim_ascii_end(input: &[u8]) -> &[u8] {
    input
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map_or(&input[..0], |at| &input[..=at])
}
fn split_comment(input: &[u8]) -> (&[u8], Option<Vec<u8>>) {
    if let Some(at) = input.iter().position(|byte| *byte == b'#') {
        let comment = input[at + 1..].to_vec();
        (&input[..at], Some(comment))
    } else {
        (input, None)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateLayout {
    Sequencer,
    RebaseMerge,
}

/// State that can be resumed by Git's sequencer or merge-backend rebase.
#[derive(Clone, Debug, Default)]
pub struct SequencerState {
    pub todo: TodoList,
    pub done: TodoList,
    pub head: Option<ObjectId>,
    pub onto: Option<ObjectId>,
    pub original_head: Option<ObjectId>,
    pub head_name: Option<String>,
    pub current: Option<ObjectId>,
    pub message: Option<Vec<u8>>,
    pub interactive: bool,
    pub quiet: bool,
    pub committer_date_is_author_date: bool,
    pub ignore_date: bool,
    pub signoff: bool,
    pub trailers: Vec<Vec<u8>>,
    pub empty_mode: Option<String>,
    pub keep_empty: bool,
    pub reschedule_failed_exec: bool,
    pub reapply_cherry_picks: bool,
    pub force_rebase: bool,
    pub force_rewrite: bool,
    pub abbreviate_commands: bool,
    pub msgnum: usize,
    pub end: usize,
    pub strategy: Option<String>,
    pub strategy_options: Vec<String>,
}

impl SequencerState {
    pub fn write(&self, repo: &Repository, layout: StateLayout) -> Result<PathBuf> {
        let directory = match layout {
            StateLayout::Sequencer => repo.git_dir.join("sequencer"),
            StateLayout::RebaseMerge => repo.git_dir.join("rebase-merge"),
        };
        fs::create_dir_all(&directory)?;
        match layout {
            StateLayout::Sequencer => self.write_sequencer(&directory)?,
            StateLayout::RebaseMerge => self.write_rebase_merge(repo, &directory)?,
        }
        Ok(directory)
    }

    fn write_sequencer(&self, directory: &Path) -> Result<()> {
        write_state(directory, "todo", &self.todo.render())?;
        write_state(directory, "head", &line_oid(self.head))?;
        write_state(directory, "abort-safety", &line_oid(self.original_head))?;
        if let Some(message) = &self.message {
            write_state(directory, "message", message)?;
        } else {
            remove_state(directory, "message")?;
        }
        let mut opts = Vec::new();
        if self.strategy.is_some() || !self.strategy_options.is_empty() {
            opts.extend_from_slice(b"[options]\n");
            if let Some(strategy) = &self.strategy {
                opts.extend_from_slice(format!("\tstrategy = {strategy}\n").as_bytes());
            }
            for option in &self.strategy_options {
                opts.extend_from_slice(format!("\tstrategy-option = {option}\n").as_bytes());
            }
            write_state(directory, "opts", &opts)?;
        } else {
            remove_state(directory, "opts")?;
        }
        Ok(())
    }

    fn write_rebase_merge(&self, repo: &Repository, directory: &Path) -> Result<()> {
        write_state(directory, "head", &line_oid(self.head))?;
        write_state(
            directory,
            "git-rebase-todo",
            &self.todo.render_with_abbreviation(self.abbreviate_commands),
        )?;
        write_state(
            directory,
            "git-rebase-todo.backup",
            &self.todo.render_with_abbreviation(self.abbreviate_commands),
        )?;
        write_state(
            directory,
            "done",
            &self.done.render_with_abbreviation(self.abbreviate_commands),
        )?;
        write_state(
            directory,
            "head-name",
            self.head_name
                .as_deref()
                .unwrap_or("detached HEAD")
                .as_bytes(),
        )?;
        if !self.head_name.as_ref().is_some_and(|n| n.ends_with('\n')) {
            append_newline(directory, "head-name")?;
        }
        write_state(directory, "onto", &line_oid(self.onto))?;
        write_state(directory, "orig-head", &line_oid(self.original_head))?;
        write_state(directory, "msgnum", format!("{}\n", self.msgnum).as_bytes())?;
        write_state(directory, "end", format!("{}\n", self.end).as_bytes())?;
        if let Some(current) = self.current {
            write_state(directory, "stopped-sha", format!("{current}\n").as_bytes())?;
        } else {
            remove_state(directory, "stopped-sha")?;
            remove_state(directory, "author-script")?;
            remove_state(directory, "patch")?;
            remove_path(&repo.git_dir.join("REBASE_HEAD"))?;
        }
        if let Some(message) = &self.message {
            write_state(directory, "message", message)?;
        } else {
            remove_state(directory, "message")?;
        }
        if self.interactive {
            write_state(directory, "interactive", b"")?;
        } else {
            remove_state(directory, "interactive")?;
        }
        let editing = self.interactive
            && self.current.is_none()
            && self
                .done
                .items
                .last()
                .is_some_and(|item| item.action == TodoAction::Edit);
        if editing {
            write_state(directory, "amend", b"")?;
        } else {
            remove_state(directory, "amend")?;
        }
        if self.reschedule_failed_exec {
            remove_state(directory, "no-reschedule-failed-exec")?;
        } else {
            write_state(directory, "no-reschedule-failed-exec", b"")?;
        }
        write_state(directory, "drop_redundant_commits", b"")?;
        for (name, enabled) in [
            ("quiet", self.quiet),
            (
                "committer-date-is-author-date",
                self.committer_date_is_author_date,
            ),
            ("ignore-date", self.ignore_date),
            ("signoff", self.signoff),
            ("keep-empty", self.keep_empty),
            ("reschedule-failed-exec", self.reschedule_failed_exec),
            ("reapply-cherry-picks", self.reapply_cherry_picks),
            ("force-rebase", self.force_rebase),
            ("force-rewrite", self.force_rewrite),
            ("abbreviateCommands", self.abbreviate_commands),
        ] {
            if enabled {
                write_state(directory, name, b"")?;
            } else {
                remove_state(directory, name)?;
            }
        }
        if let Some(empty_mode) = &self.empty_mode {
            write_state(directory, "empty", format!("{empty_mode}\n").as_bytes())?;
        } else {
            remove_state(directory, "empty")?;
        }
        if self.trailers.is_empty() {
            remove_state(directory, "trailers")?;
        } else {
            let trailers = self
                .trailers
                .iter()
                .flat_map(|trailer| trailer.iter().copied().chain(std::iter::once(b'\n')))
                .collect::<Vec<_>>();
            write_state(directory, "trailers", &trailers)?;
        }
        if let Some(current) = self.current {
            write_state(directory, "author-script", &author_script(repo, current)?)?;
            write_state(directory, "patch", &commit_patch(repo, current)?)?;
            write_ref_lockfile(
                &repo.git_dir.join("REBASE_HEAD"),
                format!("{current}\n").as_bytes(),
            )?;
        }
        if let Some(original_head) = self.original_head {
            write_ref_lockfile(
                &repo.git_dir.join("ORIG_HEAD"),
                format!("{original_head}\n").as_bytes(),
            )?;
        }
        if let Some(strategy) = &self.strategy {
            write_state(directory, "strategy", format!("{strategy}\n").as_bytes())?;
        } else {
            remove_state(directory, "strategy")?;
        }
        if !self.strategy_options.is_empty() {
            let mut strategy_options = Vec::new();
            for option in &self.strategy_options {
                strategy_options.push(b'"');
                for byte in option.bytes() {
                    if byte == b'"' || byte == b'\\' {
                        strategy_options.push(b'\\');
                    }
                    strategy_options.push(byte);
                }
                strategy_options.extend_from_slice(b"\"\n");
            }
            write_state(directory, "strategy_opts", &strategy_options)?;
        } else {
            remove_state(directory, "strategy_opts")?;
        }
        Ok(())
    }

    /// Load the current rebase todo and metadata from Git's `rebase-merge`
    /// directory. Missing optional files remain `None`/zero.
    pub fn read_rebase_merge(repo: &Repository) -> Result<Self> {
        let directory = repo.git_dir.join("rebase-merge");
        let read = |name: &str| fs::read(directory.join(name)).ok();
        let oid_file = |name: &str| -> Result<Option<ObjectId>> {
            read(name)
                .map(|b| ObjectId::from_hex(repo.hash, String::from_utf8_lossy(&b).trim()))
                .transpose()
        };
        let todo = read("git-rebase-todo").unwrap_or_default();
        let done = read("done").unwrap_or_default();
        Ok(Self {
            todo: TodoList::parse(&todo, repo.hash)?,
            done: TodoList::parse(&done, repo.hash)?,
            head: oid_file("head")?,
            onto: oid_file("onto")?,
            original_head: oid_file("orig-head")?,
            head_name: read("head-name").map(|b| String::from_utf8_lossy(&b).trim().to_owned()),
            current: oid_file("stopped-sha")?,
            message: read("message"),
            interactive: directory.join("interactive").exists(),
            quiet: directory.join("quiet").exists(),
            committer_date_is_author_date: directory.join("committer-date-is-author-date").exists(),
            ignore_date: directory.join("ignore-date").exists(),
            signoff: directory.join("signoff").exists(),
            trailers: read("trailers")
                .map(|bytes| {
                    bytes
                        .split(|byte| *byte == b'\n')
                        .filter(|line| !line.is_empty())
                        .map(<[u8]>::to_vec)
                        .collect()
                })
                .unwrap_or_default(),
            empty_mode: read("empty")
                .map(|bytes| String::from_utf8_lossy(&bytes).trim().to_owned()),
            keep_empty: directory.join("keep-empty").exists(),
            reschedule_failed_exec: directory.join("reschedule-failed-exec").exists(),
            reapply_cherry_picks: directory.join("reapply-cherry-picks").exists(),
            force_rebase: directory.join("force-rebase").exists(),
            force_rewrite: directory.join("force-rewrite").exists(),
            abbreviate_commands: directory.join("abbreviateCommands").exists(),
            msgnum: read("msgnum")
                .and_then(|b| String::from_utf8_lossy(&b).trim().parse().ok())
                .unwrap_or(0),
            end: read("end")
                .and_then(|b| String::from_utf8_lossy(&b).trim().parse().ok())
                .unwrap_or(0),
            strategy: read("strategy").map(|b| String::from_utf8_lossy(&b).trim().to_owned()),
            strategy_options: read("strategy_opts")
                .map(|bytes| parse_strategy_options(&bytes))
                .unwrap_or_default(),
        })
    }
}

/// Execute one sequenced cherry-pick/revert step as a tree merge. Commit
/// creation and ref movement belong to the command layer.
pub fn apply_pick(
    repo: &Repository,
    head: ObjectId,
    commit: ObjectId,
    mainline: Option<usize>,
    options: &MergeOptions,
) -> Result<MergeResult> {
    merge::pick_commit(repo, head, commit, mainline, options)
}

/// Apply the inverse of a commit to `head` using the same merge engine as a
/// cherry-pick or rebase step.
pub fn apply_revert(
    repo: &Repository,
    head: ObjectId,
    commit: ObjectId,
    mainline: Option<usize>,
    options: &MergeOptions,
) -> Result<MergeResult> {
    merge::revert_commit(repo, head, commit, mainline, options)
}

fn parse_strategy_options(bytes: &[u8]) -> Vec<String> {
    bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| {
            let quoted = line.starts_with(b"\"") && line.ends_with(b"\"") && line.len() >= 2;
            let input = if quoted {
                &line[1..line.len() - 1]
            } else {
                line
            };
            let mut output = Vec::with_capacity(input.len());
            let mut escaped = false;
            for byte in input {
                if escaped {
                    output.push(*byte);
                    escaped = false;
                } else if *byte == b'\\' && quoted {
                    escaped = true;
                } else {
                    output.push(*byte);
                }
            }
            if escaped {
                output.push(b'\\');
            }
            String::from_utf8_lossy(&output).into_owned()
        })
        .collect()
}

fn line_oid(oid: Option<ObjectId>) -> Vec<u8> {
    oid.map_or_else(Vec::new, |id| format!("{id}\n").into_bytes())
}
fn write_state(directory: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    write_ref_lockfile(&directory.join(name), bytes)
}
fn remove_state(directory: &Path, name: &str) -> Result<()> {
    remove_path(&directory.join(name))
}
fn remove_path(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}
fn append_newline(directory: &Path, name: &str) -> Result<()> {
    let path = directory.join(name);
    let mut bytes = fs::read(&path)?;
    bytes.push(b'\n');
    write_ref_lockfile(&path, &bytes)
}

fn author_script(repo: &Repository, commit_id: ObjectId) -> Result<Vec<u8>> {
    let commit = crate::revision::read_commit(repo, commit_id)?;
    let date = commit.author.date;
    let offset = date.offset_minutes.unsigned_abs();
    let sign = if date.offset_minutes < 0 { '-' } else { '+' };
    let date_value = format!(
        "@{} {sign}{:02}{:02}",
        date.timestamp,
        offset / 60,
        offset % 60
    );
    let mut output = Vec::new();
    for (key, value) in [
        (b"GIT_AUTHOR_NAME".as_slice(), commit.author.name.as_slice()),
        (
            b"GIT_AUTHOR_EMAIL".as_slice(),
            commit.author.email.as_slice(),
        ),
        (b"GIT_AUTHOR_DATE".as_slice(), date_value.as_bytes()),
    ] {
        output.extend_from_slice(key);
        output.extend_from_slice(b"=");
        output.extend_from_slice(&shell_quote(value));
        output.push(b'\n');
    }
    Ok(output)
}

fn shell_quote(value: &[u8]) -> Vec<u8> {
    let mut output = vec![b'\''];
    for byte in value {
        if *byte == b'\'' {
            output.extend_from_slice(b"'\\''");
        } else {
            output.push(*byte);
        }
    }
    output.push(b'\'');
    output
}

pub fn commit_patch(repo: &Repository, commit_id: ObjectId) -> Result<Vec<u8>> {
    let commit = crate::revision::read_commit(repo, commit_id)?;
    let new_tree = crate::tree_diff::tree_snapshot(repo, &commit.tree.to_hex())?;
    let old_tree = if let Some(parent) = commit.parents.first() {
        let parent = crate::revision::read_commit(repo, *parent)?;
        crate::tree_diff::tree_snapshot(repo, &parent.tree.to_hex())?
    } else {
        std::collections::BTreeMap::new()
    };
    let mut output = Vec::new();
    for change in crate::tree_diff::compare(&old_tree, &new_tree) {
        let old = change.old.as_ref();
        let new = change.new.as_ref();
        let path = new
            .or(old)
            .map_or(b"".as_slice(), |entry| entry.path.as_slice());
        output.extend_from_slice(b"diff --git a/");
        output.extend_from_slice(old.map_or(path, |entry| entry.path.as_slice()));
        output.extend_from_slice(b" b/");
        output.extend_from_slice(new.map_or(path, |entry| entry.path.as_slice()));
        output.push(b'\n');
        match (old, new) {
            (None, Some(entry)) => {
                output.extend_from_slice(format!("new file mode {:o}\n", entry.mode).as_bytes())
            }
            (Some(entry), None) => {
                output.extend_from_slice(format!("deleted file mode {:o}\n", entry.mode).as_bytes())
            }
            (Some(before), Some(after)) => {
                output.extend_from_slice(b"index ");
                output.extend_from_slice(
                    &before.oid.to_hex().as_bytes()[..7.min(before.oid.to_hex().len())],
                );
                output.push(b'.');
                output.push(b'.');
                output.extend_from_slice(
                    &after.oid.to_hex().as_bytes()[..7.min(after.oid.to_hex().len())],
                );
                output.push(b' ');
                output.extend_from_slice(format!("{:o}", after.mode).as_bytes());
                output.push(b'\n');
            }
            _ => continue,
        }
        output.extend_from_slice(b"--- ");
        if let Some(entry) = old {
            output.extend_from_slice(b"a/");
            output.extend_from_slice(&entry.path);
        } else {
            output.extend_from_slice(b"/dev/null");
        }
        output.push(b'\n');
        output.extend_from_slice(b"+++ ");
        if let Some(entry) = new {
            output.extend_from_slice(b"b/");
            output.extend_from_slice(&entry.path);
        } else {
            output.extend_from_slice(b"/dev/null");
        }
        output.push(b'\n');
        match crate::diff::diff(
            old.map_or(b"".as_slice(), |entry| entry.data.as_slice()),
            new.map_or(b"".as_slice(), |entry| entry.data.as_slice()),
            &crate::diff::DiffOptions::default(),
        ) {
            crate::diff::DiffResult::Text { patch, .. } => output.extend_from_slice(&patch),
            crate::diff::DiffResult::Binary => output.extend_from_slice(b"Binary files differ\n"),
        }
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn todo_preserves_git_abbreviated_object_names() {
        let list = TodoList::parse(b"pick deadbee abbreviated subject\n", HashKind::Sha1).unwrap();
        assert_eq!(list.items[0].commit, None);
        assert_eq!(
            list.items[0].commit_text.as_deref(),
            Some(b"deadbee".as_slice())
        );
        assert_eq!(list.render(), b"pick deadbee abbreviated subject\n");
    }

    #[test]
    fn todo_comments_and_line_endings_parse_without_losing_source_bytes() {
        let input = b"# leading comment\r\npick 0123456789012345678901234567890123456789 subject\r\n\nexec echo # inline\r\n";
        let list = TodoList::parse(input, HashKind::Sha1).unwrap();
        assert_eq!(list.items.len(), 2);
        assert_eq!(list.to_bytes(), input);
        let mut edited = list.clone();
        edited.items[0].comment = Some(b"edited".to_vec());
        assert_eq!(edited.to_bytes(), edited.render());
    }
}
