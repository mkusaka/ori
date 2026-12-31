use crate::{Config, Repository, Scope};
use fori_core::{Error, Result};
use rustix::fs::{Access, AtFlags, CWD, accessat};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ffi::OsStr,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Debug, Default)]
pub(crate) struct Warnings {
    config: AtomicBool,
    ignored: Mutex<HashSet<Vec<u8>>>,
}

fn warning(parts: &[&[u8]]) {
    let mut line = b"warning: ".to_vec();
    for part in parts {
        line.extend_from_slice(part);
    }
    line.push(b'\n');
    let _ = io::stderr().lock().write_all(&line);
}

struct Registration<'a> {
    name: &'a [u8],
    scope: Scope,
    // Disabled registrations stay visible to list but have no runnable command.
    command: Option<&'a OsStr>,
}

type Events<'a> = HashMap<&'a [u8], Vec<Registration<'a>>>;

#[derive(Default)]
struct Registrations<'a> {
    events: Events<'a>,
    order: Vec<&'a [u8]>,
    positions: HashMap<&'a [u8], BTreeMap<&'a [u8], usize>>,
}

impl<'a> Registrations<'a> {
    fn assign(&mut self, name: &'a [u8], event: &'a [u8], scope: Scope) -> Result<()> {
        if event.is_empty() {
            if let Some(bindings) = self.positions.remove(name) {
                for (event, index) in bindings {
                    self.remove(event, index)?;
                }
            }
            return Ok(());
        }
        if let Some(&index) = self.positions.get(name).and_then(|bindings| bindings.get(event)) {
            self.remove(event, index)?;
        }
        let entries = self.events.entry(event).or_insert_with(|| {
            self.order.push(event);
            Vec::new()
        });
        self.positions.entry(name).or_default().insert(event, entries.len());
        entries.push(Registration { name, scope, command: None });
        Ok(())
    }

    // Git's unsorted_string_list_remove fills a hole with this event's last
    // entry. Keep its reverse index current for later overrides and resets.
    fn remove(&mut self, event: &[u8], index: usize) -> Result<()> {
        let invalid = || Error::invalid("inconsistent hook registration");
        let entries = self.events.get_mut(event).ok_or_else(invalid)?;
        if index >= entries.len() {
            return Err(invalid());
        }
        entries.swap_remove(index);
        if let Some(moved) = entries.get(index) {
            let slot = self.positions.get_mut(moved.name).and_then(|bindings| bindings.get_mut(event));
            *slot.ok_or_else(invalid)? = index;
        }
        Ok(())
    }
}

fn ignored_advice(mut path: &[u8]) {
    if let Some(rest) = path.strip_prefix(b"./") {
        path = rest;
        while let Some(rest) = path.strip_prefix(b"/") {
            path = rest;
        }
    }
    let message = [
        b"The '".as_slice(),
        path,
        b"' hook was ignored because it's not set as executable.\n",
        b"You can disable this warning with `git config set advice.ignoredHook false`.",
    ]
    .concat();
    let mut err = io::stderr().lock();
    for line in message.split(|&b| b == b'\n') {
        let _ = err.write_all(if line.is_empty() { b"hint:" } else { b"hint: " });
        let _ = err.write_all(line);
        let _ = err.write_all(b"\n");
    }
}

pub struct Hooks<'a> {
    directory: Option<PathBuf>,
    advice: Option<&'a Repository>,
    disabled: HashSet<&'a [u8]>,
    events: Events<'a>,
    disabled_events: HashSet<&'a [u8]>,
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
// Only the two boolean fields accept a valueless hook.<name>.<field>.
fn needs_value(key: &[u8]) -> bool {
    key.contains(&b'.') && !key.ends_with(b".enabled") && !key.ends_with(b".parallel")
}

fn job_count(value: i32) -> Option<usize> {
    match value {
        -1 => Some(std::thread::available_parallelism().map_or(1, usize::from)),
        1.. => Some(value as usize),
        _ => None,
    }
}

// Unlike the in-repository cache, Git's standalone fallback reads the last
// value of each applicable key as a required integer, even for an absent hook.
fn standalone_jobs(config: &Config, event: &str) -> Result<usize> {
    let mut jobs = 1;
    for key in ["hook.jobs", &format!("hook.{event}.jobs")] {
        let Some(raw) = config.raw(key) else { continue };
        let raw = raw.unwrap_or_default();
        let invalid = |why: &str| {
            let file = config
                .entries()
                .rev()
                .find(|(_, k, _)| *k == key.as_bytes())
                .and_then(|(source, _, _)| source.file.as_ref())
                .map(|path| format!(" in file {}", path.display()))
                .unwrap_or_default();
            let value = String::from_utf8_lossy(raw);
            Error::invalid(format!("bad numeric config value '{value}' for '{key}'{file}: {why}"))
        };
        let n = crate::config::checked_integer(raw).map_err(|error| invalid(error.reason()))?;
        let n = i32::try_from(n).map_err(|_| invalid("out of range"))?;
        if let Some(count) = job_count(n) {
            jobs = count;
        } else {
            eprintln!("warning: {key} must be a positive integer or -1, ignoring: {n}");
        }
    }
    Ok(jobs)
}

impl<'a> Hooks<'a> {
    /// Explicit custom events must still be a single hook-directory entry.
    /// Listing accepts opaque bytes but still checks every decoded character, even after invalid UTF-8.
    pub fn valid_name(name: impl AsRef<[u8]>) -> bool {
        let name = name.as_ref();
        !matches!(name, b"" | b"." | b"..")
            && name.utf8_chunks().all(|chunk| {
                chunk.valid().chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | ':' | '+' | '@'))
            })
    }
    pub fn is_known(event: &str) -> bool {
        event_name(event.as_bytes())
    }
    /// Each sequential group member represents a fresh push, not a new URL.
    pub fn begin_push_member(repo: &Repository) {
        repo.hook_warnings.config.store(false, Ordering::Relaxed);
        repo.hook_warnings.ignored.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
    pub fn new(repo: &'a Repository) -> Result<Self> {
        // Diagnose each declaration on the first real load, not once per hook phase.
        Self::repository(repo, !repo.hook_warnings.config.swap(true, Ordering::Relaxed))
    }
    /// A skipped pre-push hook must not defer configuration errors until after
    /// publication. Leave warnings to the real tracking transaction.
    pub fn check_tracking_config(repo: &'a Repository) -> Result<()> {
        Self::repository(repo, false).map(|_| ())
    }
    fn repository(repo: &'a Repository, warn: bool) -> Result<Self> {
        let layout = &repo.layout;
        let directory = match repo.config.path("core.hookspath")? {
            Some(path) => layout.worktree.as_ref().unwrap_or(&layout.git_dir).join(path),
            None => layout.common_dir.join("hooks"),
        };
        Self::load(Some(directory), &repo.config, Some(repo), None, warn)
    }
    /// Without a repository, `hook list` reads only system and global configuration.
    pub fn standalone(config: &'a Config) -> Result<Self> {
        Self::load(None, config, None, None, true)
    }
    pub fn standalone_run(config: &'a Config, event: &str, requested: usize) -> Result<Self> {
        Self::load(None, config, None, Some((event, requested)), true)
    }
    fn load(
        directory: Option<PathBuf>,
        config: &'a Config,
        repo: Option<&'a Repository>,
        standalone_run: Option<(&str, usize)>,
        warn: bool,
    ) -> Result<Self> {
        let mut registrations = Registrations::default();
        let mut commands = HashMap::new();
        let mut disabled = HashSet::new();
        let mut jobs = HashMap::new();
        let mut job_names = Vec::new();
        let mut parallel = HashSet::new();
        for (index, (source, key, v)) in config.entries().enumerate() {
            let Some(key) = key.strip_prefix(b"hook.") else { continue };
            if repo.is_none() && standalone_run.is_none() && !matches!(source.scope, Scope::Global | Scope::System) {
                continue;
            }
            if v.is_none() && needs_value(key) {
                let key = String::from_utf8_lossy(key);
                eprintln!("error: missing value for 'hook.{key}'");
                if let (Some(file), Some(line)) = (&source.file, config.entry_line(index)) {
                    let path = repo
                        .and_then(|r| r.layout.worktree.as_ref())
                        .and_then(|root| file.strip_prefix(root).ok())
                        .unwrap_or(file);
                    return Err(Error::invalid(format!(
                        "bad config variable 'hook.{key}' in file '{}' at line {line}",
                        path.display()
                    )));
                }
                return Err(Error::invalid(format!("unable to parse 'hook.{key}' from command-line config")));
            }
            if key == b"jobs" || key.ends_with(b".jobs") {
                // A bare global hook.jobs leaves the previous count in effect.
                let Some(value) = v else { continue };
                let event = key.strip_suffix(b".jobs").unwrap_or_default();
                let parsed = crate::config::integer(value).ok().and_then(|n| i32::try_from(n).ok());
                let Some(count) = parsed.and_then(job_count) else {
                    if !warn {
                        continue;
                    }
                    let constraint = if parsed.is_some() { "a positive integer or -1" } else { "an integer" };
                    warning(&[b"hook.", key, b" must be ", constraint.as_bytes(), b", ignoring: '", value, b"'"]);
                    continue;
                };
                if jobs.insert(event, count).is_none() && !event.is_empty() {
                    job_names.push(event);
                }
                continue;
            }
            let Some(dot) = memchr::memrchr(b'.', key) else { continue };
            let (name, field) = key.split_at(dot);
            match (field, v) {
                (b".event", Some(event)) => {
                    if !event.is_empty() {
                        if event_name(name) {
                            let label = String::from_utf8_lossy(name);
                            return Err(Error::invalid(format!(
                                "hook friendly-name '{label}' collides with a known event name; please choose a different friendly-name"
                            )));
                        }
                        if warn && name == event {
                            warning(&[
                                b"hook friendly-name '",
                                name,
                                b"' is the same as its event; this may cause ambiguity with hook.",
                                name,
                                b".enabled",
                            ]);
                        }
                    }
                    registrations.assign(name, event, source.scope)?;
                }
                (b".command", Some(command)) => {
                    commands.insert(name, OsStr::from_bytes(command));
                }
                (b".enabled", _) => match crate::config::boolean(v) {
                    Ok(false) => {
                        disabled.insert(name);
                    }
                    Ok(true) => {
                        disabled.remove(name);
                    }
                    Err(_) => (),
                },
                (b".parallel", _) => match crate::config::boolean(v) {
                    Ok(true) => {
                        parallel.insert(name);
                    }
                    Ok(false) => {
                        parallel.remove(name);
                    }
                    Err(_) if !warn => (),
                    Err(_) => {
                        warning(&[b"hook.", key, b" must be a boolean, ignoring: '", v.unwrap_or_default(), b"'"]);
                    }
                },
                _ => (),
            }
        }
        let Registrations { events, order, positions } = registrations;
        // Classify after all assignments: a friendly name disables just that
        // command, not a same-named event or its traditional executable.
        let friendly =
            |name: &[u8]| commands.contains_key(name) || parallel.contains(name) || positions.contains_key(name);
        let disabled_events = disabled.iter().copied().filter(|name| !friendly(name)).collect();
        for name in job_names {
            if warn && friendly(name) {
                warning(&[
                    b"hook.",
                    name,
                    b".jobs is set but '",
                    name,
                    b"' looks like a hook friendly-name, not an event name; hook.<event>.jobs uses the event name (e.g. hook.post-receive.jobs), so this setting will be ignored",
                ]);
            }
        }
        // Outside a repository Git discards the temporary jobs cache. Keep
        // the serial overrides below, but not a shadowed positive setting.
        if standalone_run.is_some() {
            jobs.clear();
        }
        let mut hooks = Self { directory, advice: repo, disabled, disabled_events, jobs, events, parallel };
        for event in order {
            for entry in hooks.events.get_mut(event).into_iter().flatten() {
                let name = entry.name;
                if !hooks.parallel.contains(name) {
                    hooks.jobs.insert(event, 1);
                }
                let disabled = hooks.disabled.contains(name);
                let Some(cmd) = commands.get(name) else {
                    if disabled {
                        if warn {
                            warning(&[b"disabled hook '", name, b"' has no command configured"]);
                        }
                        continue;
                    }
                    let name = String::from_utf8_lossy(name);
                    return Err(Error::invalid(format!(
                        "'hook.{name}.command' must be configured or 'hook.{name}.event' must be removed; aborting."
                    )));
                };
                if !disabled && !hooks.disabled_events.contains(event) {
                    entry.command = Some(*cmd);
                }
            }
        }
        if let Some((event, 0)) = standalone_run {
            hooks.jobs.insert(b"", standalone_jobs(config, event)?);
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
        // --no-verify skips pre-push, but a tracking transaction still loads all hooks.
        if config.entries().any(|(_, key, v)| v.is_none() && key.strip_prefix(b"hook.").is_some_and(needs_value)) {
            Self::new(repo)?;
        }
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
            let mut hooks = Self::repository(repo, false)?;
            // Count the executable without issuing advice for a phase that may never run.
            hooks.advice = None;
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
        if !serial && self.jobs(event) > 1 && self.explicit_commands(event).next().is_some() {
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
                    warning(&[
                        b"hook '",
                        name,
                        b"' is not marked as parallel=true, running in parallel anyway due to -j",
                        requested.to_string().as_bytes(),
                    ]);
                }
            }
        }
        requested
    }
    pub fn explicit_commands<'s>(&'s self, event: &'s str) -> impl Iterator<Item = &'a OsStr> + 's {
        self.events.get(event.as_bytes()).into_iter().flatten().filter_map(|entry| entry.command)
    }
    /// Includes disabled entries, in the same order used for execution.
    pub fn names(&self, event: impl AsRef<[u8]>) -> impl Iterator<Item = (&'a [u8], Scope)> + '_ {
        self.events.get(event.as_ref()).into_iter().flatten().map(|entry| (entry.name, entry.scope))
    }
    pub fn disabled(&self, name: &[u8]) -> bool {
        self.disabled.contains(name)
    }
    pub fn event_disabled(&self, event: impl AsRef<[u8]>) -> bool {
        self.disabled_events.contains(event.as_ref())
    }
    pub fn find(&self, name: &str) -> Option<PathBuf> {
        if self.event_disabled(name) {
            return None;
        }
        self.traditional(name)
    }
    pub fn traditional(&self, name: &str) -> Option<PathBuf> {
        self.lookup(name.as_bytes(), false).ok().flatten()
    }
    /// `hook list` does not load the default advice settings used by `hook run`.
    pub fn listed(&self, name: impl AsRef<[u8]>) -> Result<bool> {
        Ok(self.lookup(name.as_ref(), true)?.is_some())
    }
    fn lookup(&self, name: &[u8], listing: bool) -> Result<Option<PathBuf>> {
        let Some(directory) = &self.directory else { return Ok(None) };
        if !Self::valid_name(name) {
            return Ok(None);
        }
        let p = directory.join(OsStr::from_bytes(name));
        if !p.is_file() {
            return Ok(None);
        }
        match accessat(CWD, &p, Access::EXEC_OK, AtFlags::empty()) {
            Ok(()) => return Ok(Some(p)),
            Err(rustix::io::Errno::ACCESS) => (),
            Err(_) => return Ok(None),
        }
        // Several phases can look up the same hook during one transaction.
        let Some(repo) = self.advice else { return Ok(None) };
        if crate::env_bool("GIT_ADVICE", true)?
            && (listing || repo.config.boolean("advice.ignoredhook", true).unwrap_or(true))
            && repo.hook_warnings.ignored.lock().is_ok_and(|mut names| names.insert(name.to_owned()))
        {
            // Git substitutes the configured directory before the slash in hooks/<name>.
            let path = match repo.config.path("core.hookspath").ok().flatten() {
                Some(dir) => [dir.as_os_str().as_bytes(), b"/", name].concat(),
                None => p
                    .strip_prefix(repo.layout.worktree.as_ref().unwrap_or(&repo.layout.git_dir))
                    .unwrap_or(&p)
                    .as_os_str()
                    .as_bytes()
                    .to_vec(),
            };
            ignored_advice(&path);
        }
        Ok(None)
    }
}
