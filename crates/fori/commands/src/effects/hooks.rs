//! The event determines arguments, input, editor environment and veto policy.
use crate::Context;
use fori_core::{Result, child};
use fori_refs::Phase;
use fori_repo::Hooks;
use std::{ffi::OsStr, os::unix::ffi::OsStrExt, path::Path, process::Command};

pub(crate) enum Hook<'a> {
    Explicit(crate::hook::Event<'a>, &'a [&'a OsStr], Option<&'a Path>),
    PreAutoGc,
    ApplyPatchMessage(&'a OsStr),
    PreApplyPatch,
    PostApplyPatch,
    PreCommit(&'a Path),
    PrePush(&'a OsStr, &'a OsStr, &'a [u8]),
    PrepareMessage(&'a Path, &'a OsStr),
    SquashMessage(&'a Path, &'a OsStr),
    ResolutionMessage(&'a Path, &'a OsStr),
    Draft(&'a Path, &'a OsStr, bool),
    ReuseMessage(&'a Path, &'a OsStr, &'a OsStr),
    CommitMessage(&'a Path, &'a OsStr),
    Reference(Phase, &'a [u8]),
    PostIndex(bool, bool),
    PostCheckout(&'a str, &'a str, bool),
    WorktreeCheckout(&'a str, &'a str),
    PostCommit,
    PostMerge(bool, &'a [u8]),
    PreMergeCommit(bool),
    PrepareMergeMessage(&'a OsStr, bool),
    MergeMessage(&'a OsStr, bool),
    Rewrite(&'a [u8]),
    PreRebase(&'a OsStr, Option<&'a OsStr>),
    Rebased(&'a [u8]),
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    Absent,
    Passed,
    Veto,
}
impl Context<'_> {
    pub(crate) fn hook(&self, event: Hook<'_>) -> Result<Outcome> {
        Ok(self.hook_status(event)?.0)
    }

    pub(crate) fn hook_status(&self, event: Hook<'_>) -> Result<(Outcome, u8)> {
        self.run_hooks(event, false)
    }
    pub(crate) fn commit_hook(&self, event: Hook<'_>, editing: bool) -> Result<Outcome> {
        Ok(self.run_hooks(event, editing)?.0)
    }
    fn run_hooks(&self, event: Hook<'_>, editing: bool) -> Result<(Outcome, u8)> {
        let flag = |b| OsStr::new(if b { "1" } else { "0" });
        let editing = editing
            || matches!(
                event,
                Hook::PreMergeCommit(true) | Hook::PrepareMergeMessage(_, true) | Hook::MergeMessage(_, true)
            );
        let merge_index = Some(self.repo.layout.index_file.as_path());
        let (name, args, index, input, veto): (&str, &[&OsStr], Option<&Path>, Option<&[u8]>, bool) = match event {
            Hook::Explicit(event, args, _) => (event.name(), args, None, None, true),
            Hook::PreAutoGc => ("pre-auto-gc", &[], None, None, true),
            Hook::ApplyPatchMessage(path) => ("applypatch-msg", &[path], None, None, true),
            Hook::PreApplyPatch => ("pre-applypatch", &[], None, None, true),
            Hook::PostApplyPatch => ("post-applypatch", &[], None, None, false),
            Hook::PreCommit(p) => ("pre-commit", &[], Some(p), None, true),
            Hook::PrePush(name, url, data) => ("pre-push", &[name, url], None, Some(data), true),
            Hook::PrepareMessage(p, m) => ("prepare-commit-msg", &[m, OsStr::new("message")], Some(p), None, true),
            Hook::SquashMessage(p, m) => ("prepare-commit-msg", &[m, OsStr::new("squash")], Some(p), None, true),
            Hook::ResolutionMessage(p, m) => ("prepare-commit-msg", &[m, OsStr::new("merge")], Some(p), None, true),
            Hook::Draft(p, m, false) => ("prepare-commit-msg", &[m], Some(p), None, true),
            Hook::Draft(p, m, true) => ("prepare-commit-msg", &[m, OsStr::new("template")], Some(p), None, true),
            Hook::ReuseMessage(p, m, rev) => {
                ("prepare-commit-msg", &[m, OsStr::new("commit"), rev], Some(p), None, true)
            }
            Hook::CommitMessage(p, m) => ("commit-msg", &[m], Some(p), None, true),
            Hook::PostCommit => ("post-commit", &[], Some(&self.repo.layout.index_file), None, false),
            Hook::PostMerge(squash, _) => ("post-merge", &[flag(squash)], None, None, false),
            Hook::PreMergeCommit(_) => ("pre-merge-commit", &[], merge_index, None, true),
            Hook::PrepareMergeMessage(m, _) => {
                ("prepare-commit-msg", &[m, OsStr::new("merge")], merge_index, None, true)
            }
            Hook::MergeMessage(m, _) => ("commit-msg", &[m], merge_index, None, true),
            Hook::Rewrite(data) => ("post-rewrite", &[OsStr::new("amend")], None, Some(data), false),
            Hook::PreRebase(base, None) => ("pre-rebase", &[base], None, None, true),
            Hook::PreRebase(base, Some(branch)) => ("pre-rebase", &[base, branch], None, None, true),
            Hook::Rebased(data) => ("post-rewrite", &[OsStr::new("rebase")], None, Some(data), false),
            Hook::PostIndex(work, skip) => ("post-index-change", &[flag(work), flag(skip)], None, None, false),
            Hook::PostCheckout(old, new, branch) => {
                ("post-checkout", &[OsStr::new(old), OsStr::new(new), flag(branch)], None, None, true)
            }
            Hook::WorktreeCheckout(old, new) => {
                ("post-checkout", &[OsStr::new(old), OsStr::new(new), flag(true)], None, None, true)
            }
            Hook::Reference(phase, data) => (
                "reference-transaction",
                &[OsStr::new(match phase {
                    Phase::Preparing => "preparing",
                    Phase::Prepared => "prepared",
                    Phase::Committed => "committed",
                    Phase::Aborted => "aborted",
                })],
                None,
                Some(data),
                matches!(phase, Phase::Preparing | Phase::Prepared),
            ),
        };
        let layout = &self.repo.layout;
        let hooks = Hooks::new(&self.repo)?;
        let root = layout.worktree.as_deref().unwrap_or(&layout.git_dir);
        let worktree = matches!(event, Hook::WorktreeCheckout(..));
        let action = if let Hook::PostMerge(_, action) = event { Some(action) } else { None };
        Dispatch { name, args, input, veto, event }.run(root, hooks, |cmd| {
            self.repo.child_env(cmd);
            if let Some(action) = action {
                cmd.env("GIT_REFLOG_ACTION", OsStr::from_bytes(action));
            }
            if worktree {
                cmd.env_remove("GIT_DIR").env_remove("GIT_WORK_TREE");
            }
            if let Some([name, email, date]) = &self.author_env {
                cmd.env("GIT_AUTHOR_NAME", name).env("GIT_AUTHOR_EMAIL", email).env("GIT_AUTHOR_DATE", date);
            }
            if let Some(index) = index {
                let file = if index == layout.index_file { index.strip_prefix(root).unwrap_or(index) } else { index };
                cmd.env("GIT_INDEX_FILE", file);
                if !editing {
                    cmd.env("GIT_EDITOR", ":");
                }
            }
        })
    }
}

impl crate::Standalone<'_> {
    pub(crate) fn explicit_hook(
        &self,
        name: crate::hook::Event<'_>,
        args: &[&OsStr],
        file: Option<&Path>,
    ) -> Result<(Outcome, u8)> {
        let event = Hook::Explicit(name, args, file);
        Dispatch { name: name.name(), args, event, input: None, veto: true }.run(
            &self.cwd,
            Hooks::standalone(&self.config)?,
            |_| {},
        )
    }
}

struct Dispatch<'a> {
    name: &'a str,
    args: &'a [&'a OsStr],
    input: Option<&'a [u8]>,
    veto: bool,
    event: Hook<'a>,
}

impl Dispatch<'_> {
    fn run(self, root: &Path, hooks: Hooks<'_>, prepare: impl Fn(&mut Command)) -> Result<(Outcome, u8)> {
        let Self { name, args, input, veto, event } = self;
        let parallel = hooks.jobs(name) > 1;
        if matches!(event, Hook::Explicit(..)) && parallel {
            return Err(fori_core::Error::unsupported("parallel hook run"));
        }
        let mut outcome = Outcome::Absent;
        let mut status = 0u8;
        let mut region = None;
        let mut run = |mut cmd: Command, shell: bool| -> Result<()> {
            region.get_or_insert_with(|| fori_core::trace::region("hook", name));
            let class = fori_core::trace::ChildClass::Hook { name, shell };
            prepare(&mut cmd);
            cmd.args(args).current_dir(root);
            let result = if let Hook::Explicit(_, _, Some(file)) = event {
                // Each hook reads the entire file independently, including when
                // its predecessor closed stdin early. Do not buffer the file.
                use fori_core::Error;
                let stdin = std::fs::File::open(file).map_err(|e| Error::io("open", file, e))?;
                let stderr =
                    rustix::io::dup(std::io::stderr()).map_err(|e| Error::io("duplicate", "stderr", e.into()))?;
                child::status(cmd.stdin(stdin).stdout(stderr), class)
                    .map(child::exit_code)
                    .map_err(|e| Error::io("run", cmd.get_program(), e))
            } else if let Hook::PrePush(_, _, data) = event
                && !parallel
            {
                child::pre_push(cmd, data, class)
            } else {
                child::run_hook(cmd, input, class)
            };
            let code = match result {
                Ok(code) => code,
                Err(e) if matches!(event, Hook::Explicit(..)) => {
                    let fori_core::Reason::Io { action: "run", path, source } = e.reason() else { return Err(e) };
                    if source.kind() == std::io::ErrorKind::NotFound {
                        eprintln!("fatal: cannot exec '{}': No such file or directory", path.display());
                    } else {
                        eprintln!("error: cannot exec '{}': {source}", path.display());
                    }
                    1
                }
                Err(e) => return Err(e),
            };
            // Git hook.c combines the exit codes of all hooks for this event.
            status |= u8::try_from(code).unwrap_or(1);
            if code != 0 && veto {
                outcome = Outcome::Veto;
            } else if outcome == Outcome::Absent {
                outcome = Outcome::Passed;
            }
            Ok(())
        };
        // Git runs the entire list, preserving a refusal across later successes.
        for command in hooks.configured(name)? {
            let mut cmd = Command::new("/bin/sh");
            let mut script = command.to_owned();
            if !args.is_empty() {
                script.push(" \"$@\"");
            }
            cmd.arg("-c").arg(script).arg(command);
            run(cmd, true)?;
        }
        if let Some(path) = hooks.find(name) {
            run(Command::new(path.strip_prefix(root).unwrap_or(&path)), false)?;
        }
        // Explicit invocation distinguishes a disabled hook from no hook.
        if matches!(event, Hook::Explicit(..))
            && outcome == Outcome::Absent
            && (hooks.names(name).next().is_some() || hooks.traditional(name).is_some())
        {
            outcome = Outcome::Passed;
        }
        Ok((outcome, status))
    }
}

impl Context<'_> {
    pub(crate) fn post_index_change(&self, workdir: bool, skip: bool) -> Result<()> {
        if let Err(e) = self.hook(Hook::PostIndex(workdir, skip)) {
            use std::io::Write;
            let _ = writeln!(std::io::stderr(), "error: {e}");
        }
        Ok(())
    }
}
