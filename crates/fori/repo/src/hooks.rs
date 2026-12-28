use crate::{Config, Repository};
use fori_core::{Error, Result};
use rustix::fs::{Access, AtFlags, CWD, accessat};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    os::unix::ffi::OsStrExt,
    path::PathBuf,
};

pub struct Hooks<'a> {
    directory: PathBuf,
    disabled: HashSet<&'a [u8]>,
    commands: Vec<(&'a [u8], &'a OsStr)>,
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
    pub fn new(repo: &'a Repository) -> Result<Self> {
        let layout = &repo.layout;
        let directory = match repo.config.path("core.hookspath")? {
            Some(path) => layout.worktree.as_ref().unwrap_or(&layout.git_dir).join(path),
            None => layout.common_dir.join("hooks"),
        };
        Self::load(directory, &repo.config)
    }
    fn load(directory: PathBuf, config: &'a Config) -> Result<Self> {
        let mut events = Vec::new();
        let mut commands = HashMap::new();
        let mut disabled = HashSet::new();
        for (_, key, v) in config.entries() {
            let Some(key) = key.strip_prefix(b"hook.") else { continue };
            let Some(dot) = memchr::memrchr(b'.', key) else { continue };
            let (name, field) = key.split_at(dot);
            match field {
                b".event" => {
                    let event = v.ok_or_else(|| Error::invalid("missing hook event"))?;
                    // A repeated assignment moves the hook to the end, an empty one
                    // removes it from every event.
                    events.retain(|&(n, e)| n != name || !event.is_empty() && e != event);
                    if !event.is_empty() {
                        if event_name(name) {
                            return Err(Error::invalid("hook name collides with an event"));
                        }
                        events.push((name, event))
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
                b".parallel" if crate::config::boolean(v).unwrap_or(false) => {
                    return Err(Error::unsupported("parallel hook execution"));
                }
                _ => (),
            }
        }
        let mut hooks = Self { directory, disabled, commands: Vec::new() };
        for (name, event) in events {
            if hooks.disabled.contains(name) {
                continue;
            }
            let cmd = commands.get(name).ok_or_else(|| Error::invalid("configured hook has no command"))?;
            if !hooks.disabled.contains(event) {
                hooks.commands.push((event, *cmd))
            }
        }
        Ok(hooks)
    }
    /// Run these in order before the traditional executable, passing the same arguments and stdin.
    pub fn configured<'s>(&'s self, event: &'s str) -> Result<impl Iterator<Item = &'a OsStr> + 's> {
        Ok(self.commands.iter().filter_map(move |&(e, cmd)| (e == event.as_bytes()).then_some(cmd)))
    }
    pub fn find(&self, name: &str) -> Option<PathBuf> {
        if name.is_empty()
            || self.disabled.contains(name.as_bytes())
            || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        {
            return None;
        }
        let p = self.directory.join(name);
        (p.is_file() && accessat(CWD, &p, Access::EXEC_OK, AtFlags::empty()).is_ok()).then_some(p)
    }
}
