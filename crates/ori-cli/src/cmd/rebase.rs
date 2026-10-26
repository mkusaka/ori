use std::fs;
use std::process::Command;

use ori_core::commit::head_branch;
use ori_core::config::{Config, write_lockfile};
use ori_core::ident::{Identity, IdentityRole, build_identity};
use ori_core::merge::{self, MergeOptions};
use ori_core::object::typed::Commit;
use ori_core::refs::{ExpectedValue, RefChange, RefValue};
use ori_core::repo::Repository;
use ori_core::sequencer::{SequencerState, StateLayout, TodoAction, TodoItem, TodoList};
use ori_core::{Error, ObjectId, Result};

use super::options::{DeclarativeOption as Opt, OptionKind, ParsedArgs, ParsedOption};

pub(super) const USAGE: &str = "usage: git rebase [-i] [options] [--exec <cmd>] [--onto <newbase> | --keep-base] [<upstream> [<branch>]]\n   or: git rebase [-i] [options] [--exec <cmd>] [--onto <newbase>] --root [<branch>]\n   or: git rebase --continue | --abort | --skip | --edit-todo";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::string(
        None,
        "onto",
        "revision",
        true,
        "rebase onto given branch instead of upstream",
    ),
    Opt::boolean(
        None,
        "keep-base",
        true,
        "use the merge-base of upstream and branch as the current base",
    ),
    Opt::boolean(None, "no-verify", false, "allow pre-rebase hook to run"),
    Opt::boolean(None, "verify", false, "opposite of --no-verify"),
    Opt::boolean(Some('q'), "quiet", true, "be quiet. implies --no-stat"),
    Opt::boolean(
        Some('v'),
        "verbose",
        true,
        "display a diffstat of what changed upstream",
    ),
    Opt::boolean(
        Some('n'),
        "no-stat",
        false,
        "do not show diffstat of what changed upstream",
    ),
    Opt::boolean(None, "stat", false, "opposite of --no-stat"),
    Opt::string_list(None, "trailer", "trailer", true, "add custom trailer(s)"),
    Opt::boolean(
        None,
        "signoff",
        true,
        "add a Signed-off-by trailer to each commit",
    ),
    Opt::boolean(
        None,
        "committer-date-is-author-date",
        true,
        "make committer date match author date",
    ),
    Opt::boolean(
        None,
        "reset-author-date",
        true,
        "ignore author date and use current date",
    ),
    Opt::new(
        Some('C'),
        None,
        OptionKind::Integer {
            unit_suffixes: false,
        },
        false,
        Some("n"),
        "passed to 'git apply'",
    ),
    Opt::boolean(
        None,
        "ignore-whitespace",
        true,
        "ignore changes in whitespace",
    ),
    Opt::string(None, "whitespace", "action", false, "passed to 'git apply'").hidden(),
    Opt::boolean(None, "keep-empty", false, "keep commits that become empty").hidden(),
    Opt::boolean(
        Some('f'),
        "force-rebase",
        true,
        "cherry-pick all commits, even if unchanged",
    ),
    Opt::boolean(
        None,
        "no-ff",
        false,
        "cherry-pick all commits, even if unchanged",
    ),
    Opt::boolean(None, "ff", false, "opposite of --no-ff"),
    Opt::boolean(None, "continue", false, "continue"),
    Opt::boolean(None, "skip", false, "skip current patch and continue"),
    Opt::boolean(
        None,
        "abort",
        false,
        "abort and check out the original branch",
    ),
    Opt::boolean(None, "quit", false, "abort but keep HEAD where it is"),
    Opt::boolean(
        None,
        "edit-todo",
        false,
        "edit the todo list during an interactive rebase",
    ),
    Opt::boolean(
        None,
        "show-current-patch",
        false,
        "show the patch file being applied or merged",
    ),
    Opt::boolean(None, "apply", false, "use apply strategies to rebase"),
    Opt::boolean(
        Some('m'),
        "merge",
        false,
        "use merging strategies to rebase",
    ),
    Opt::boolean(
        Some('i'),
        "interactive",
        false,
        "let the user edit the list of commits to rebase",
    ),
    Opt::boolean(
        None,
        "rerere-autoupdate",
        true,
        "update the index with reused conflict resolution if possible",
    ),
    Opt::string(
        None,
        "empty",
        "drop|keep|stop",
        false,
        "how to handle commits that become empty",
    ),
    Opt::boolean(
        None,
        "autosquash",
        true,
        "move commits that begin with squash!/fixup! under -i",
    ),
    Opt::boolean(
        None,
        "update-refs",
        true,
        "update branches that point to commits being rebased",
    ),
    Opt::optional(Some('S'), "gpg-sign", "key-id", true, "GPG-sign commits"),
    Opt::boolean(
        None,
        "autostash",
        true,
        "automatically stash/stash pop before and after",
    ),
    Opt::string_list(
        Some('x'),
        "exec",
        "exec",
        true,
        "add exec lines after each commit of the editable list",
    ),
    Opt::optional(
        Some('r'),
        "rebase-merges",
        "mode",
        true,
        "try to rebase merges instead of skipping them",
    ),
    Opt::boolean(
        None,
        "fork-point",
        true,
        "use 'merge-base --fork-point' to refine upstream",
    ),
    Opt::string(
        Some('s'),
        "strategy",
        "strategy",
        true,
        "use the given merge strategy",
    ),
    Opt::string_list(
        Some('X'),
        "strategy-option",
        "option",
        true,
        "pass the argument through to the strategy",
    ),
    Opt::boolean(
        None,
        "root",
        true,
        "rebase all reachable commits up to the root(s)",
    ),
    Opt::boolean(
        None,
        "reschedule-failed-exec",
        true,
        "automatically re-schedule any `exec` that fails",
    ),
    Opt::boolean(
        None,
        "reapply-cherry-picks",
        true,
        "apply all changes, even those already present upstream",
    ),
];

pub fn run(args: ParsedArgs) -> Result<()> {
    if args.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    let repo = Repository::discover()?;
    let is_control_operation = ["continue", "skip", "abort", "quit", "edit-todo"]
        .iter()
        .any(|name| args.is_set(name));
    if is_control_operation || args.is_set("apply") || args.value("whitespace").is_some() {
        return run_rebase(args, &repo);
    }
    let config = Config::read_all(Some(&repo))?;
    let autostash = args.boolean("autostash").unwrap_or_else(|| {
        config
            .value("rebase.autostash")
            .is_some_and(ori_core::config::is_true)
    });
    if !autostash {
        return run_rebase(args, &repo);
    }
    let status = repo.status_snapshot("all", false)?;
    let dirty = status
        .items
        .iter()
        .any(|item| item.index_status != ' ' || item.worktree_status != ' ');
    if !dirty {
        return run_rebase(args, &repo);
    }
    let mut stash_args = ParsedArgs::default();
    stash_args.options.push(ParsedOption {
        name: "message".to_owned(),
        value: Some("autostash".into()),
        negated: false,
    });
    let (stash, _) = super::stash::create_stash(&repo, &stash_args, false)?;
    println!("Created autostash: {}", short_oid(stash));
    let head = repo.resolve_ref("HEAD")?;
    super::dispatch(
        "reset",
        &["--hard".into(), "--quiet".into(), head.to_hex().into()],
    )?;

    let result = run_rebase(args, &repo);
    let defer_error =
        matches!(&result, Err(Error::Exit(_, message)) if message == "error: nothing to do\n");
    if let Err(error) = &result
        && !defer_error
    {
        let message = error.to_string();
        if !message.is_empty() {
            eprint!("{message}");
            if !message.ends_with('\n') {
                eprintln!();
            }
        }
    }
    match super::stash::apply_autostash(&repo, stash) {
        Ok(true) => {
            if result.is_ok() {
                println!("Applied autostash.");
            } else {
                eprintln!("Applied autostash.");
            }
        }
        Ok(false) => eprintln!(
            "Your local changes are stashed, however applying them\nresulted in conflicts.  You can either resolve the conflicts\nand then discard the stash with \"git stash drop\", or, if you\ndo not want to resolve them now, run \"git reset --hard\" and\napply the local changes later by running \"git stash pop\"."
        ),
        Err(error) => return Err(error),
    }
    if defer_error && let Err(error) = &result {
        let message = error.to_string();
        eprint!("{message}");
        if !message.ends_with('\n') {
            eprintln!();
        }
    }
    match result {
        Ok(()) => Ok(()),
        Err(error) => Err(Error::Exit(error.exit_code(), String::new())),
    }
}

fn validate_apply_context_options(args: &ParsedArgs, repo: &Repository) -> Result<()> {
    let config = Config::read_all(Some(repo))?;
    let rebase_merges = args.boolean("rebase-merges").unwrap_or_else(|| {
        config
            .value("rebase.rebaseMerges")
            .is_some_and(ori_core::config::is_true)
    });
    let update_refs = args.boolean("update-refs").unwrap_or_else(|| {
        config
            .value("rebase.updateRefs")
            .is_some_and(ori_core::config::is_true)
    });
    let incompatible = [
        (args.is_set("merge"), "--merge"),
        (args.value("strategy").is_some(), "--strategy"),
        (
            !args.values("strategy-option").is_empty(),
            "--strategy-option",
        ),
        (args.is_set("autosquash"), "--autosquash"),
        (args.is_set("interactive"), "--interactive"),
        (!args.values("exec").is_empty(), "--exec"),
        (args.is_set("keep-empty"), "--keep-empty"),
        (args.value("empty").is_some(), "--empty"),
        (
            args.boolean("reapply-cherry-picks").is_some(),
            "--reapply-cherry-picks",
        ),
        (rebase_merges, "--rebase-merges; use --no-rebase-merges"),
        (update_refs, "--update-refs; use --no-update-refs"),
    ];
    if let Some((_, option)) = incompatible.iter().find(|(set, _)| *set) {
        return Err(Error::fatal(format!(
            "--apply is incompatible with {option}"
        )));
    }
    Ok(())
}

fn run_rebase(args: ParsedArgs, repo: &Repository) -> Result<()> {
    let mode_count = ["continue", "skip", "abort", "quit", "edit-todo"]
        .iter()
        .filter(|n| args.is_set(n))
        .count();
    if mode_count > 1 {
        return Err(Error::Usage(format!("{USAGE}\n")));
    }
    if args.is_set("continue") {
        return continue_rebase(repo);
    }
    if args.is_set("skip") {
        return skip_rebase(repo);
    }
    if args.is_set("abort") {
        return abort_rebase(repo);
    }
    if args.is_set("quit") {
        return quit_rebase(repo);
    }
    if args.is_set("edit-todo") {
        return edit_todo(repo);
    }
    if args.value("C").is_some() {
        validate_apply_context_options(&args, repo)?;
    }
    if args.value("whitespace").is_some() {
        return Err(Error::fatal(
            "the apply rebase backend is not supported by this build",
        ));
    }
    if args.is_set("apply") {
        return Err(Error::fatal(
            "the apply rebase backend is not supported by this build",
        ));
    }
    if args.is_set("show-current-patch") {
        let current = fs::read_to_string(repo.git_dir.join("REBASE_HEAD"))
            .map_err(|_| Error::fatal("no rebase in progress"))?;
        let oid = ObjectId::from_hex(repo.hash, current.trim())?;
        let patch = ori_core::sequencer::commit_patch(repo, oid)?;
        use std::io::Write;
        std::io::stdout().lock().write_all(&patch)?;
        return Ok(());
    }
    if repo.git_dir.join("rebase-merge").exists() || repo.git_dir.join("rebase-apply").exists() {
        return Err(Error::fatal("A rebase is already in progress."));
    }
    let autostash_enabled = match args.boolean("autostash") {
        Some(enabled) => enabled,
        None => Config::read_all(Some(repo))?
            .value("rebase.autostash")
            .is_some_and(ori_core::config::is_true),
    };
    if !autostash_enabled {
        let status = repo.status_snapshot("all", false)?;
        if status.items.iter().any(|item| {
            !item.untracked && (item.index_status != ' ' || item.worktree_status != ' ')
        }) {
            return Err(Error::Exit(1, "error: cannot rebase: You have unstaged changes.\nerror: Please commit or stash them.\n".to_owned()));
        }
    }
    if args.is_set("interactive")
        && let Some(format) = Config::read_all(Some(repo))?.value("rebase.instructionFormat")
        && !format.is_empty()
        && !format.contains('%')
        && super::history_commands::resolve_pretty_format(repo, format).is_err()
    {
        return Err(Error::fatal(format!("invalid --pretty format: # {format}")));
    }
    let mut head = repo.resolve_ref("HEAD")?;
    let mut branch = head_branch(repo).unwrap_or_else(|| "detached HEAD".into());
    if !args.is_set("root")
        && let Some(branch_arg) = args.arguments.get(1).and_then(|arg| arg.to_str())
    {
        let branch_ref = if let Some(name) = branch_arg.strip_prefix("refs/heads/") {
            let full_name = format!("refs/heads/{name}");
            repo.ref_exists(&full_name)?.then_some(full_name)
        } else if branch_arg.starts_with("refs/") {
            None
        } else {
            let full_name = format!("refs/heads/{branch_arg}");
            repo.ref_exists(&full_name)?.then_some(full_name)
        };
        let branch_name = branch_ref
            .as_deref()
            .and_then(|name| name.strip_prefix("refs/heads/"));
        let branch_head = resolve(repo, branch_arg)?;
        let current_branch = head_branch(repo);
        if head != branch_head || current_branch.as_deref() != branch_name {
            let current_tree = ori_core::revision::read_commit(repo, head)?.tree;
            let branch_tree = ori_core::revision::read_commit(repo, branch_head)?.tree;
            if current_tree != branch_tree {
                let result = merge::merge_tree_ids(
                    repo,
                    current_tree,
                    current_tree,
                    branch_tree,
                    &MergeOptions {
                        allow_unrelated_histories: true,
                        ..MergeOptions::default()
                    },
                )?;
                apply_rebase_result(repo, &result)?;
            }
            if let Some(branch_ref) = &branch_ref {
                repo.set_symbolic_head(branch_ref)?;
            } else {
                repo.set_detached_head(branch_head)?;
            }
        }
        head = branch_head;
        branch = branch_name.unwrap_or("detached HEAD").to_owned();
    }
    let (upstream, newbase, root, hook_upstream) = if args.is_set("root") {
        (
            None,
            args.value("onto")
                .map(|v| resolve(repo, &v.to_string_lossy()))
                .transpose()?,
            true,
            None,
        )
    } else {
        let configured_upstream = if args.arguments.is_empty() && branch != "detached HEAD" {
            let config = Config::read_all(Some(repo))?;
            config
                .value(&format!("branch.{branch}.merge"))
                .map(str::to_owned)
        } else {
            None
        };
        let upstream_arg = args
            .arguments
            .first()
            .and_then(|s| s.to_str())
            .or(configured_upstream.as_deref())
            .ok_or_else(|| Error::fatal("No upstream configured for branch"))?;
        let upstream = resolve(repo, upstream_arg)?;
        let default_onto = if args.is_set("keep-base") {
            ori_core::revision::merge_bases(repo, &[head, upstream])?
                .first()
                .copied()
                .unwrap_or(upstream)
        } else {
            upstream
        };
        let onto = args
            .value("onto")
            .map(|v| resolve(repo, &v.to_string_lossy()))
            .transpose()?
            .unwrap_or(default_onto);
        (
            Some(upstream),
            Some(onto),
            false,
            Some(upstream_arg.to_owned()),
        )
    };
    if let Some(upstream) = hook_upstream.as_deref() {
        run_pre_rebase_hook(
            repo,
            &args,
            upstream,
            args.arguments
                .get(1)
                .map(|branch| branch.to_string_lossy())
                .as_deref()
                .unwrap_or(""),
        )?;
    }
    let onto = newbase.unwrap_or_else(|| ObjectId::null(repo.hash));
    let commits = collect_commits(repo, head, upstream, root)?;
    let onto_tree = if root {
        repo.write_object(&ori_core::object::GitObject {
            kind: ori_core::object::ObjectKind::Tree,
            data: Vec::new(),
        })?
    } else {
        ori_core::revision::read_commit(repo, onto)?.tree
    };
    let current_tree = ori_core::revision::read_commit(repo, head)?.tree;
    if current_tree != onto_tree {
        let result = merge::merge_tree_ids(
            repo,
            current_tree,
            current_tree,
            onto_tree,
            &MergeOptions {
                allow_unrelated_histories: true,
                ..MergeOptions::default()
            },
        )?;
        apply_rebase_result(repo, &result)?;
    }
    repo.set_detached_head(onto)?;
    write_lockfile(
        &repo.git_dir.join("ORIG_HEAD"),
        format!("{head}\n").as_bytes(),
    )?;
    let mut items = commits
        .iter()
        .map(|oid| {
            let commit = ori_core::revision::read_commit(repo, *oid)?;
            Ok(TodoItem {
                action: TodoAction::Pick,
                commit: Some(*oid),
                commit_text: None,
                arguments: Vec::new(),
                comment: Some(subject(&commit.message).into_bytes()),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let execs = args.values("exec");
    if !execs.is_empty() {
        let picks = std::mem::take(&mut items);
        for pick in picks {
            items.push(pick);
            for command in &execs {
                items.push(TodoItem {
                    action: TodoAction::Exec,
                    commit: None,
                    commit_text: None,
                    arguments: command.to_string_lossy().as_bytes().to_vec(),
                    comment: None,
                });
            }
        }
    }
    if args.is_set("autosquash") {
        autosquash(&mut items, repo)?;
    }
    let mut todo = TodoList::default();
    todo.items = items;
    let mut state = SequencerState {
        todo,
        done: TodoList::default(),
        head: Some(head),
        onto: Some(onto),
        original_head: Some(head),
        head_name: Some(if branch == "detached HEAD" {
            "detached HEAD".into()
        } else {
            format!("refs/heads/{branch}")
        }),
        interactive: args.is_set("interactive"),
        end: commits.len(),
        ..SequencerState::default()
    };
    state.write(repo, StateLayout::RebaseMerge)?;
    if args.is_set("interactive") {
        if let Err(error) = invoke_sequence_editor(repo) {
            abort_rebase(repo)?;
            return Err(error);
        }
        state = SequencerState::read_rebase_merge(repo)?;
        state.todo.resolve_commits(repo)?;
        if state.todo.items.is_empty() {
            abort_rebase(repo)?;
            return Err(Error::Exit(1, "error: nothing to do\n".to_owned()));
        }
    }
    let result = run_todo(repo, state);
    if result.is_ok() {
        remove_rebase_state(repo)?;
    }
    result
}

fn run_pre_rebase_hook(
    repo: &Repository,
    args: &ParsedArgs,
    upstream: &str,
    branch: &str,
) -> Result<()> {
    let should_run = args
        .options
        .iter()
        .rev()
        .find_map(|option| match option.name.as_str() {
            "no-verify" => Some(false),
            "verify" => Some(true),
            _ => None,
        })
        .unwrap_or(true);
    if !should_run {
        return Ok(());
    }
    let hook = repo.git_dir.join("hooks/pre-rebase");
    if !hook.is_file() {
        return Ok(());
    }
    let status = Command::new(hook)
        .arg(upstream)
        .arg(branch)
        .current_dir(
            repo.worktree
                .as_deref()
                .ok_or_else(|| Error::fatal("this operation must be run in a work tree"))?,
        )
        .status()?;
    if !status.success() {
        return Err(Error::Exit(1, String::new()));
    }
    Ok(())
}

fn run_todo(repo: &Repository, mut state: SequencerState) -> Result<()> {
    let mut processed = state.done.items.len();
    while !state.todo.items.is_empty() {
        let item = state.todo.items.remove(0);
        match item.action {
            TodoAction::Drop => {
                processed += 1;
                state.done.items.push(item);
                state.write(repo, StateLayout::RebaseMerge)?;
                continue;
            }
            TodoAction::Exec => {
                let command = String::from_utf8_lossy(&item.arguments).into_owned();
                let root = repo
                    .worktree
                    .as_deref()
                    .ok_or_else(|| Error::fatal("this operation must be run in a work tree"))?;
                let status = Command::new("sh")
                    .arg("-c")
                    .arg(&command)
                    .current_dir(root)
                    .status()?;
                if !status.success() {
                    state.todo.items.insert(0, item);
                    state.write(repo, StateLayout::RebaseMerge)?;
                    return Err(Error::Exit(
                        1,
                        format!("warning: execution failed: {command}\n"),
                    ));
                }
                state.done.items.push(item);
                state.write(repo, StateLayout::RebaseMerge)?;
                continue;
            }
            TodoAction::Pick
            | TodoAction::Reword
            | TodoAction::Edit
            | TodoAction::Squash
            | TodoAction::Fixup => {}
            _ => {
                return Err(Error::fatal(
                    "rebase todo action is not supported by this build",
                ));
            }
        }
        let oid = item
            .commit
            .ok_or_else(|| Error::fatal("missing commit in rebase todo"))?;
        let source = ori_core::revision::read_commit(repo, oid)?;
        let head = repo.resolve_ref("HEAD")?;
        let result =
            ori_core::sequencer::apply_pick(repo, head, oid, None, &MergeOptions::default())?;
        apply_rebase_result(repo, &result)?;
        if !result.is_clean() {
            let config = Config::read_all(Some(repo))?;
            let autoupdate = config
                .value("rerere.autoupdate")
                .is_some_and(ori_core::config::is_true);
            for path in ori_core::rerere::handle_conflicts(repo, autoupdate)? {
                eprintln!("Recorded preimage for '{}'", String::from_utf8_lossy(&path));
            }
        }
        write_lockfile(
            &repo.git_dir.join("AUTO_MERGE"),
            format!("{}\n", result.tree).as_bytes(),
        )?;
        if !result.is_clean() {
            state.current = Some(oid);
            state.message = Some(source.message.clone());
            state.msgnum = processed + 1;
            state.end = state.done.items.len() + state.todo.items.len() + 1;
            state.todo.items.insert(0, item);
            state.write(repo, StateLayout::RebaseMerge)?;
            return Err(Error::Exit(1, String::new()));
        }
        commit_rebased(repo, &source, result.index.clone(), &item)?;
        state.done.items.push(item);
        processed += 1;
        state.current = None;
        state.write(repo, StateLayout::RebaseMerge)?;
    }
    finish(repo, &state)?;
    Ok(())
}

fn continue_rebase(repo: &Repository) -> Result<()> {
    let mut state = SequencerState::read_rebase_merge(repo)?;
    state.todo.resolve_commits(repo)?;
    if let Some(current) = state.current {
        let index = repo.read_index()?;
        if index.entries.iter().any(|entry| entry.stage() != 0) {
            return Err(Error::fatal(
                "You must edit all merge conflicts and then mark them as resolved using git add",
            ));
        }
        let source = ori_core::revision::read_commit(repo, current)?;
        ori_core::rerere::record_resolutions(repo)?;
        commit_rebased(
            repo,
            &source,
            index,
            &TodoItem {
                action: TodoAction::Pick,
                commit: Some(current),
                commit_text: None,
                arguments: Vec::new(),
                comment: None,
            },
        )?;
        state.current = None;
        if let Some(item) = state.todo.items.first().cloned() {
            state.done.items.push(item);
            state.todo.items.remove(0);
        }
        state.write(repo, StateLayout::RebaseMerge)?;
    }
    run_todo(repo, state)
}

fn skip_rebase(repo: &Repository) -> Result<()> {
    let mut state = SequencerState::read_rebase_merge(repo)?;
    state.todo.resolve_commits(repo)?;
    reset_to(repo, repo.resolve_ref("HEAD")?)?;
    state.current = None;
    if !state.todo.items.is_empty() {
        state.todo.items.remove(0);
    }
    state.write(repo, StateLayout::RebaseMerge)?;
    run_todo(repo, state)
}

fn abort_rebase(repo: &Repository) -> Result<()> {
    let state = SequencerState::read_rebase_merge(repo)?;
    let original = state
        .original_head
        .ok_or_else(|| Error::fatal("No rebase in progress?"))?;
    reset_to(repo, original)?;
    if let Some(name) = state
        .head_name
        .as_deref()
        .and_then(|n| n.strip_prefix("refs/heads/"))
    {
        repo.set_symbolic_head(&format!("refs/heads/{name}"))?;
    }
    remove_rebase_state(repo)
}
fn quit_rebase(repo: &Repository) -> Result<()> {
    remove_rebase_state(repo)
}
fn edit_todo(repo: &Repository) -> Result<()> {
    invoke_sequence_editor(repo)
}

fn finish(repo: &Repository, state: &SequencerState) -> Result<()> {
    let new_head = repo.resolve_ref("HEAD")?;
    if let Some(name) = state
        .head_name
        .as_deref()
        .and_then(|n| n.strip_prefix("refs/heads/"))
    {
        let old = repo
            .read_ref_value(&format!("refs/heads/{name}"))
            .ok()
            .flatten();
        let expected = match old {
            Some(RefValue::Oid(oid)) => ExpectedValue::Oid(oid),
            _ => ExpectedValue::Any,
        };
        repo.apply_ref_transaction(
            &[RefChange {
                name: format!("refs/heads/{name}"),
                new_value: Some(RefValue::Oid(new_head)),
                expected,
                verify_only: false,
                no_deref: true,
                create_reflog: true,
            }],
            Some("rebase (finish)"),
        )?;
        repo.set_symbolic_head(&format!("refs/heads/{name}"))?;
    }
    remove_rebase_state(repo)
}

fn commit_rebased(
    repo: &Repository,
    source: &Commit,
    index: ori_core::index::Index,
    item: &TodoItem,
) -> Result<()> {
    let config = Config::read_all(Some(repo))?;
    let committer = identity(&config, IdentityRole::Committer)?;
    let head = repo.resolve_ref("HEAD")?;
    let mut message = source.message.clone();
    let mut author = source.author.clone();
    let mut parents = vec![head];
    match item.action {
        TodoAction::Reword => {
            let edit_path = repo.git_dir.join("COMMIT_EDITMSG");
            write_lockfile(&edit_path, &message)?;
            super::commit::run_editor(&config, &edit_path)?;
            let edited = fs::read(&edit_path)?;
            message = super::commit::clean_message(
                &edited,
                "strip",
                true,
                config.value("core.commentchar").unwrap_or("#"),
            );
            if message.iter().all(u8::is_ascii_whitespace) {
                return Err(Error::Exit(
                    1,
                    "Aborting commit due to empty commit message.\n".into(),
                ));
            }
        }
        TodoAction::Fixup | TodoAction::Squash => {
            let previous = ori_core::revision::read_commit(repo, head)?;
            parents = previous.parents.clone();
            author = previous.author.clone();
            if item.action == TodoAction::Squash {
                message = previous.message.clone();
                let source_body = if subject(&source.message).starts_with("squash! ") {
                    source
                        .message
                        .iter()
                        .position(|byte| *byte == b'\n')
                        .map(|newline| &source.message[newline + 1..])
                        .unwrap_or_default()
                } else {
                    &source.message
                };
                let source_body = trim_message_newlines(source_body);
                if !source_body.is_empty() {
                    let existing_message = trim_message_newlines(&message);
                    let mut combined = existing_message.to_vec();
                    combined.extend_from_slice(b"\n\n");
                    combined.extend_from_slice(source_body);
                    message = combined;
                }
            } else {
                message = previous.message;
            }
        }
        _ => {}
    }
    repo.commit_index(
        &index,
        parents,
        author,
        committer,
        Vec::new(),
        message,
        "rebase",
    )?;
    Ok(())
}

fn collect_commits(
    repo: &Repository,
    head: ObjectId,
    upstream: Option<ObjectId>,
    root: bool,
) -> Result<Vec<ObjectId>> {
    let excluded = if root {
        std::collections::BTreeSet::new()
    } else {
        ori_core::revision::reachable_commits(
            repo,
            &[upstream.ok_or_else(|| Error::fatal("missing upstream"))?],
            false,
        )?
        .into_keys()
        .collect()
    };
    let mut output = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    fn visit(
        repo: &Repository,
        oid: ObjectId,
        excluded: &std::collections::BTreeSet<ObjectId>,
        seen: &mut std::collections::BTreeSet<ObjectId>,
        output: &mut Vec<ObjectId>,
    ) -> Result<()> {
        if excluded.contains(&oid) || !seen.insert(oid) {
            return Ok(());
        }
        let commit = ori_core::revision::read_commit(repo, oid)?;
        for parent in commit.parents {
            visit(repo, parent, excluded, seen, output)?;
        }
        output.push(oid);
        Ok(())
    }
    visit(repo, head, &excluded, &mut seen, &mut output)?;
    Ok(output)
}
fn resolve(repo: &Repository, text: &str) -> Result<ObjectId> {
    ori_core::revision::resolve(repo, &format!("{text}^{{commit}}"))
}

fn invoke_sequence_editor(repo: &Repository) -> Result<()> {
    let config = Config::read_all(Some(repo))?;
    let editor = std::env::var("GIT_SEQUENCE_EDITOR")
        .ok()
        .or_else(|| config.value("sequence.editor").map(str::to_owned))
        .or_else(|| std::env::var("GIT_EDITOR").ok())
        .or_else(|| config.value("core.editor").map(str::to_owned))
        .or_else(|| std::env::var("EDITOR").ok())
        .unwrap_or_else(|| ":".into());
    let todo = repo.git_dir.join("rebase-merge/git-rebase-todo");
    let status = Command::new("sh")
        .arg("-c")
        .arg(format!("{editor} \"$1\"", editor = editor))
        .arg("sh")
        .arg(&todo)
        .status()?;
    if !status.success() {
        return Err(Error::Exit(
            1,
            format!("error: there was a problem with the editor '{editor}'\n"),
        ));
    }
    Ok(())
}
fn autosquash(items: &mut Vec<TodoItem>, repo: &Repository) -> Result<()> {
    let mut index = 0;
    while index < items.len() {
        let commit = items[index]
            .commit
            .ok_or_else(|| Error::fatal("invalid autosquash todo"))?;
        let message = ori_core::revision::read_commit(repo, commit)?.message;
        let title = subject(&message);
        let (action, target) = if let Some(target) = title.strip_prefix("fixup! ") {
            (TodoAction::Fixup, target)
        } else if let Some(target) = title.strip_prefix("squash! ") {
            (TodoAction::Squash, target)
        } else {
            index += 1;
            continue;
        };
        let target_oid = ori_core::revision::resolve(repo, target).ok();
        let mut target_prefixes = vec![target];
        let mut nested_target = target;
        while let Some(rest) = nested_target
            .strip_prefix("fixup! ")
            .or_else(|| nested_target.strip_prefix("squash! "))
        {
            target_prefixes.push(rest);
            nested_target = rest;
        }
        if let Some(at) = items.iter().take(index).position(|item| {
            item.commit.is_some_and(|oid| {
                target_oid == Some(oid)
                    || ori_core::revision::read_commit(repo, oid).is_ok_and(|c| {
                        let title = subject(&c.message);
                        target_prefixes
                            .iter()
                            .any(|prefix| title.starts_with(prefix))
                    })
            })
        }) {
            let mut item = items.remove(index);
            let at = at.min(items.len());
            item.action = action;
            let mut insert_at = at + 1;
            while insert_at < items.len()
                && matches!(
                    items[insert_at].action,
                    TodoAction::Fixup | TodoAction::Squash
                )
            {
                insert_at += 1;
            }
            items.insert(insert_at, item);
        } else {
            index += 1;
        }
    }
    Ok(())
}
fn apply_rebase_result(repo: &Repository, result: &ori_core::merge::MergeResult) -> Result<()> {
    let root = repo
        .worktree
        .as_deref()
        .ok_or_else(|| Error::fatal("this operation must be run in a work tree"))?;
    let status = repo.status_snapshot("all", false)?;
    let mut blocked = result
        .worktree_updates
        .iter()
        .filter_map(|update| {
            update.entry.as_ref()?;
            let is_untracked = status
                .items
                .iter()
                .any(|item| item.untracked && item.path == update.path);
            let exists =
                std::fs::symlink_metadata(ori_core::worktree::worktree_path(root, &update.path))
                    .is_ok();
            (is_untracked && exists).then(|| update.path.clone())
        })
        .collect::<Vec<_>>();
    if !blocked.is_empty() {
        blocked.sort();
        blocked.dedup();
        let mut message = String::from(
            "error: The following untracked working tree files would be overwritten by checkout:\n",
        );
        for path in blocked {
            message.push_str(&format!("\t{}\n", String::from_utf8_lossy(&path)));
        }
        message.push_str("Please move or remove them before you switch branches.\nAborting\n");
        return Err(Error::Exit(1, message));
    }
    merge::apply_worktree_updates(repo, result)
}

fn reset_to(repo: &Repository, target: ObjectId) -> Result<()> {
    let current = repo.resolve_ref("HEAD").ok();
    if let Some(current) = current {
        let from = ori_core::revision::read_commit(repo, current)?.tree;
        let to = ori_core::revision::read_commit(repo, target)?.tree;
        let result = merge::merge_tree_ids(
            repo,
            from,
            from,
            to,
            &MergeOptions {
                allow_unrelated_histories: true,
                ..MergeOptions::default()
            },
        )?;
        merge::apply_worktree_updates_preserving_untracked(repo, &result)?;
        let config = Config::read_all(Some(repo))?;
        repo.update_head(
            target,
            &identity(&config, IdentityRole::Committer)?,
            "rebase --abort",
        )?;
    } else {
        repo.set_detached_head(target)?;
    }
    Ok(())
}
fn remove_rebase_state(repo: &Repository) -> Result<()> {
    for name in ["rebase-merge", "rebase-apply"] {
        fs::remove_dir_all(repo.git_dir.join(name)).ok();
    }
    fs::remove_file(repo.git_dir.join("REBASE_HEAD")).ok();
    Ok(())
}
fn identity(config: &Config, role: IdentityRole) -> Result<Identity> {
    build_identity(
        role,
        |key| std::env::var(key).ok(),
        |key| config.value(key).map(str::to_owned),
        || std::env::var("HOSTNAME").ok(),
    )
}
fn short_oid(oid: ObjectId) -> String {
    oid.to_hex()[..7].to_owned()
}

fn trim_message_newlines(mut message: &[u8]) -> &[u8] {
    while message.first() == Some(&b'\n') {
        message = &message[1..];
    }
    while message.last() == Some(&b'\n') {
        message = &message[..message.len() - 1];
    }
    message
}

fn subject(message: &[u8]) -> String {
    String::from_utf8_lossy(message.split(|b| *b == b'\n').next().unwrap_or_default())
        .trim()
        .to_owned()
}
