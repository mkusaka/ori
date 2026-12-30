use crate::{Config, Repository, Scope};
use fori_core::{Error, Result};
use rustix::fs::{Access, AtFlags, CWD, accessat};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    os::unix::ffi::OsStrExt,
    path::PathBuf,
};

pub struct Hooks<'a> {
    directory: Option<PathBuf>,
    repo: Option<&'a Repository>,
    disabled: HashSet<&'a [u8]>,
    commands: Vec<(&'a [u8], &'a OsStr)>,
    events: Vec<(&'a [u8], &'a [u8], Scope)>,
    jobs: HashMap<&'a [u8], usize>,
    parallel: HashSet<&'a [u8]>,
}
// Event names from Git Documentation/githooks.adoc.
fn event_name(name: &[u8]) -> bool {
    matches!(
        name,
        b"applypatch-msg"
            | b"pre-applypatch"
            | b"post-applypatch"
            | b"pre-commit"
            | b"pre-merge-commit"
            | b"prepare-commit-msg"
            | b"commit-msg"
            | b"post-commit"
            | b"pre-rebase"
            | b"post-checkout"
            | b"post-merge"
            | b"pre-push"
            | b"pre-receive"
            | b"update"
            | b"proc-receive"
            | b"post-receive"
            | b"post-update"
            | b"reference-transaction"
            | b"receive-report"
            | b"push-to-checkout"
            | b"pre-auto-gc"
            | b"post-rewrite"
            | b"sendemail-validate"
            | b"fsmonitor-watchman"
            | b"p4-changelist"
            | b"p4-prepare-changelist"
            | b"p4-post-changelist"
            | b"p4-pre-submit"
            | b"post-index-change"
    )
}
impl<'a> Hooks<'a> {
    pub fn is_known(event: &str) -> bool {
        event_name(event.as_bytes())
    }
    pub fn new(repo: &'a Repository) -> Result<Self> {
        let layout = &repo.layout;
        let directory = match repo.config.path("core.hookspath")? {
            Some(path) => layout.worktree.as_ref().unwrap_or(&layout.git_dir).join(path),
            None => layout.common_dir.join("hooks"),
        };
        Self::load(Some(directory), &repo.config, Some(repo))
    }
    /// Without a repository only configuration can supply hook commands.
    pub fn standalone(config: &'a Config) -> Result<Self> {
        Self::load(None, config, None)
    }
    fn load(directory: Option<PathBuf>, config: &'a Config, repo: Option<&'a Repository>) -> Result<Self> {
        let mut events = Vec::new();
        let mut commands = HashMap::new();
        let mut disabled = HashSet::new();
        let mut jobs = HashMap::new();
        let mut job_names = Vec::new();
        let mut parallel = HashSet::new();
        for (source, key, v) in config.entries() {
            let Some(key) = key.strip_prefix(b"hook.") else { continue };
            if key == b"jobs" || key.ends_with(b".jobs") {
                let event = key.strip_suffix(b".jobs").unwrap_or_default();
                let parsed = v.and_then(|s| crate::config::integer(s).ok()).and_then(|n| i32::try_from(n).ok());
                let count = match parsed {
                    Some(-1) => std::thread::available_parallelism().map_or(1, usize::from),
                    Some(n @ 1..) => n as usize,
                    _ => {
                        let key = String::from_utf8_lossy(key);
                        let value = String::from_utf8_lossy(v.unwrap_or_default());
                        let constraint = if parsed.is_some() { "a positive integer or -1" } else { "an integer" };
                        eprintln!("warning: hook.{key} must be {constraint}, ignoring: '{value}'");
                        continue;
                    }
                };
                if jobs.insert(event, count).is_none() && !event.is_empty() {
                    job_names.push(event);
                }
                continue;
            }
            let Some(dot) = memchr::memrchr(b'.', key) else { continue };
            let (name, field) = key.split_at(dot);
            match field {
                b".event" => {
                    let event = v.ok_or_else(|| Error::invalid("missing hook event"))?;
                    // A repeated assignment moves the hook to the end, an empty one
                    // removes it from every event.
                    events.retain(|&(n, e, _)| n != name || !event.is_empty() && e != event);
                    if !event.is_empty() {
                        if event_name(name) {
                            return Err(Error::invalid("hook name collides with a known event name"));
                        }
                        if name == event {
                            let label = String::from_utf8_lossy(name);
                            eprintln!(
                                "warning: hook friendly-name '{label}' is the same as its event; this may cause ambiguity with hook.{label}.enabled"
                            );
                        }
                        events.push((name, event, source.scope))
                    }
                }
                b".command" => {
                    commands.insert(name, OsStr::from_bytes(v.ok_or_else(|| Error::invalid("missing hook command"))?));
                }
                b".enabled" => match crate::config::boolean(v) {
                    Ok(false) => {
                        disabled.insert(name);
                    }
                    Ok(true) => {
                        disabled.remove(name);
                    }
                    Err(_) => (),
                },
                b".parallel" => match crate::config::boolean(v) {
                    Ok(true) => {
                        parallel.insert(name);
                    }
                    Ok(false) => {
                        parallel.remove(name);
                    }
                    Err(_) => {
                        let name = String::from_utf8_lossy(name);
                        let value = String::from_utf8_lossy(v.unwrap_or_default());
                        eprintln!("warning: hook.{name}.parallel must be a boolean, ignoring: '{value}'");
                    }
                },
                _ => (),
            }
        }
        // `.enabled` alone can name either a command or an event.
        for name in job_names {
            if commands.contains_key(name) || parallel.contains(name) || events.iter().any(|&(n, _, _)| n == name) {
                let label = String::from_utf8_lossy(name);
                eprintln!(
                    "warning: hook.{label}.jobs is set but '{label}' looks like a hook friendly-name, not an event name; hook.<event>.jobs uses the event name (e.g. hook.post-receive.jobs), so this setting will be ignored"
                );
            }
        }
        let mut hooks = Self { directory, repo, disabled, commands: Vec::new(), jobs, events, parallel };
        for &(name, event, _) in &hooks.events {
            if !hooks.parallel.contains(name) {
                hooks.jobs.insert(event, 1);
            }
            let disabled = hooks.disabled.contains(name);
            let Some(cmd) = commands.get(name) else {
                let name = String::from_utf8_lossy(name);
                if disabled {
                    eprintln!("warning: disabled hook '{name}' has no command configured");
                    continue;
                }
                return Err(Error::invalid(format!(
                    "'hook.{name}.command' must be configured or 'hook.{name}.event' must be removed; aborting."
                )));
            };
            if !disabled && !hooks.disabled.contains(event) {
                hooks.commands.push((event, *cmd))
            }
        }
        Ok(hooks)
    }
    pub fn jobs(&self, event: &str) -> usize {
        self.jobs.get(event.as_bytes()).or_else(|| self.jobs.get(b"".as_slice())).copied().unwrap_or(1)
    }
    /// Count enabled commands and the actual executable, not disabled entries.
    pub fn parallel_plan(&self, event: &str, jobs: usize) -> Result<(Option<PathBuf>, usize)> {
        let traditional = self.find(event);
        let count = self.explicit_commands(event).count() + usize::from(traditional.is_some());
        if count.min(jobs) > Self::MAX_ACTIVE {
            return Err(Error::unsupported("more than 32 concurrent hooks"));
        }
        Ok((traditional, count))
    }

    const MAX_ACTIVE: usize = 32;

    /// A tracking update can happen after the receiver has accepted a push.
    /// Reject excessive fan-out before contact, not just at hook dispatch.
    pub fn check_tracking_jobs(repo: &'a Repository) -> Result<()> {
        let config = &repo.config;
        if config.raw("hook.jobs").is_none() && config.raw("hook.reference-transaction.jobs").is_none() {
            return Ok(());
        }
        // One traditional executable can join the configured commands.
        if config
            .entries()
            .filter(|(_, key, value)| {
                key.starts_with(b"hook.") && key.ends_with(b".event") && *value == Some(b"reference-transaction")
            })
            .nth(Self::MAX_ACTIVE - 1)
            .is_some()
        {
            let hooks = Self::new(repo)?;
            let jobs = hooks.jobs("reference-transaction");
            if jobs > Self::MAX_ACTIVE {
                hooks.parallel_plan("reference-transaction", jobs)?;
            }
        }
        Ok(())
    }

    /// Run these in order before the traditional executable, passing the same arguments and stdin.
    pub fn configured<'s>(&'s self, event: &'s str) -> Result<impl Iterator<Item = &'a OsStr> + 's> {
        // Git's run_commit_hook forces these calls to run serially regardless
        // of hook.jobs and the per-command parallel flag.
        let serial = matches!(event, "pre-commit" | "prepare-commit-msg" | "commit-msg" | "post-commit");
        if !serial && self.jobs(event) > 1 && self.commands.iter().any(|(e, _)| *e == event.as_bytes()) {
            return Err(Error::unsupported("parallel hook execution"));
        }
        Ok(self.explicit_commands(event))
    }
    /// Only an explicit `hook run -j` may override the serial default.
    pub fn explicit_jobs(&self, event: &str, requested: usize) -> usize {
        if requested == 0 {
            return self.jobs(event);
        }
        if requested > 1 {
            for (name, _) in self.names(event) {
                if !self.parallel.contains(name) {
                    let name = String::from_utf8_lossy(name);
                    eprintln!(
                        "warning: hook '{name}' is not marked as parallel=true, running in parallel anyway due to -j{requested}"
                    );
                }
            }
        }
        requested
    }
    pub fn explicit_commands<'s>(&'s self, event: &'s str) -> impl Iterator<Item = &'a OsStr> + 's {
        self.commands.iter().filter_map(move |&(e, cmd)| (e == event.as_bytes()).then_some(cmd))
    }
    /// Includes disabled entries, in the same order used for execution.
    pub fn names<'s>(&'s self, event: &'s str) -> impl Iterator<Item = (&'a [u8], Scope)> + 's {
        self.events.iter().filter_map(move |&(name, e, scope)| (e == event.as_bytes()).then_some((name, scope)))
    }
    pub fn disabled(&self, name: &[u8]) -> bool {
        self.disabled.contains(name)
    }
    pub fn find(&self, name: &str) -> Option<PathBuf> {
        if self.disabled(name.as_bytes()) {
            return None;
        }
        self.traditional(name)
    }
    /// Lookup for `hook list`, even when the event is disabled.
    pub fn traditional(&self, name: &str) -> Option<PathBuf> {
        if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
            return None;
        }
        let p = self.directory.as_ref()?.join(name);
        if !p.is_file() {
            return None;
        }
        match accessat(CWD, &p, Access::EXEC_OK, AtFlags::empty()) {
            Ok(()) => return Some(p),
            Err(rustix::io::Errno::ACCESS) => (),
            Err(_) => return None,
        }
        // Several phases can look up the same hook during one transaction.
        let repo = self.repo?;
        if repo.config.boolean("advice.ignoredhook", true).unwrap_or(true)
            && repo.ignored_hooks.lock().ok()?.insert(name.to_owned())
        {
            let path = match repo.config.path("core.hookspath").ok().flatten() {
                Some(dir) => dir.join(name),
                None => p
                    .strip_prefix(repo.layout.worktree.as_ref().unwrap_or(&repo.layout.git_dir))
                    .unwrap_or(&p)
                    .to_owned(),
            };
            eprintln!(
                "hint: The '{}' hook was ignored because it's not set as executable.\nhint: You can disable this warning with `git config set advice.ignoredHook false`.",
                path.display()
            );
        }
        None
    }
}
