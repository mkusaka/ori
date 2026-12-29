//! External-diff protocol (git-difftool--helper.sh). Resolve the launcher
//! before prompting or starting any tools. Paths are arguments, never code.
use crate::{Context, ExitStatus, output_error};
use fori_core::{Error, Result, child};
use fori_repo::Config;
use std::{
    env,
    ffi::{OsStr, OsString},
    io::{self, Read, Write},
    os::fd::AsFd,
    os::unix::ffi::OsStrExt,
    process::Command,
};

struct Session<'a> {
    config: &'a Config,
    repo: Option<&'a fori_repo::Repository>,
    cwd: &'a std::path::Path,
    out: &'a mut dyn Write,
}
impl<'a> From<&'a mut Context<'_>> for Session<'a> {
    fn from(ctx: &'a mut Context<'_>) -> Self {
        Self { config: &ctx.repo.config, repo: Some(&ctx.repo), cwd: &ctx.cwd, out: ctx.out }
    }
}

enum Launcher {
    Custom(OsString),
    External,
    Binary(OsString),
}
pub(crate) struct Tool {
    name: OsString,
    launch: Launcher,
    prompt: bool,
    trust: bool,
}
fn variable(key: &str) -> Option<OsString> {
    env::var_os(key).filter(|s| !s.is_empty())
}
fn setting<'a>(config: &'a Config, name: &OsStr, kind: &[u8]) -> Option<&'a OsStr> {
    for prefix in [b"difftool.".as_slice(), b"mergetool."] {
        let key = [prefix, name.as_bytes(), kind].concat();
        if let Some(value) = config.entries().rev().find_map(|(_, k, v)| (k == key).then_some(v).flatten()) {
            return Some(OsStr::from_bytes(value));
        }
    }
    None
}
fn gui_default(config: &Config) -> Result<bool> {
    if let Some(value) = variable("GIT_MERGETOOL_GUI") {
        return Ok(value == "true");
    }
    let key = if config.raw("difftool.guidefault").is_some() { "difftool.guidefault" } else { "mergetool.guidefault" };
    if config.get(key).is_some_and(|v| v.eq_ignore_ascii_case(b"auto")) {
        return Ok(variable("DISPLAY").is_some());
    }
    config.boolean(key, false)
}
impl Tool {
    pub(crate) fn prepare(
        config: &Config,
        name: Option<&OsStr>,
        extcmd: Option<&OsStr>,
        gui: Option<bool>,
        prompt: Option<bool>,
        trust: bool,
    ) -> Result<Self> {
        let prompt = match prompt {
            Some(value) => value,
            None => {
                let default = if config.raw("difftool.prompt").is_some() {
                    config.boolean("difftool.prompt", true)?
                } else {
                    config.boolean("mergetool.prompt", true)?
                };
                if default {
                    variable("GIT_DIFFTOOL_NO_PROMPT").is_none()
                } else {
                    variable("GIT_DIFFTOOL_PROMPT").is_some()
                }
            }
        };
        let ext = variable("GIT_DIFFTOOL_EXTCMD");
        if let Some(cmd) = extcmd.or(ext.as_deref()).filter(|s| !s.is_empty()) {
            return Ok(Self { name: cmd.to_owned(), launch: Launcher::External, prompt, trust });
        }
        let env_name = variable("GIT_DIFF_TOOL");
        let name = if let Some(name) = name.or(env_name.as_deref()) {
            name
        } else {
            let graphical = match gui {
                Some(v) => v,
                None => gui_default(config)?,
            };
            ["diff.guitool", "merge.guitool", "diff.tool", "merge.tool"]
                .into_iter()
                .skip(if graphical { 0 } else { 2 })
                .filter_map(|k| config.get(k))
                .find(|s| !s.is_empty())
                .map(OsStr::from_bytes)
                .ok_or_else(|| Error::unsupported("automatic difftool discovery"))?
        };
        let launch = if let Some(script) = setting(config, name, b".cmd").filter(|s| !s.is_empty()) {
            Launcher::Custom(script.to_owned())
        } else if matches!(name.as_bytes(), b"tkdiff" | b"vimdiff" | b"gvimdiff" | b"nvimdiff" | b"meld") {
            let default = match name.as_bytes() {
                b"vimdiff" => OsStr::new("vim"),
                b"gvimdiff" => OsStr::new("gvim"),
                b"nvimdiff" => OsStr::new("nvim"),
                _ => name,
            };
            Launcher::Binary(setting(config, name, b".path").filter(|s| !s.is_empty()).unwrap_or(default).to_owned())
        } else {
            return Err(Error::unsupported("unconfigured diff tool"));
        };
        Ok(Self { name: name.to_owned(), launch, prompt, trust })
    }
    pub(crate) fn launch(
        &self,
        ctx: &mut Context<'_>,
        merged: Option<&OsStr>,
        local: &OsStr,
        remote: &OsStr,
        counter: &OsStr,
        total: &OsStr,
    ) -> Result<ExitStatus> {
        let mut session = Session::from(ctx);
        if let Some(root) = session.repo.and_then(|repo| repo.layout.worktree.as_deref()) {
            session.cwd = root;
        }
        self.invoke(&mut session, merged, local, remote, counter, total)
    }
    fn invoke(
        &self,
        ctx: &mut Session<'_>,
        merged: Option<&OsStr>,
        local: &OsStr,
        remote: &OsStr,
        counter: &OsStr,
        total: &OsStr,
    ) -> Result<ExitStatus> {
        if self.prompt
            && let Some(path) = merged
        {
            for s in [
                b"\nViewing (".as_slice(),
                counter.as_bytes(),
                b"/",
                total.as_bytes(),
                b"): '",
                path.as_bytes(),
                b"'\nLaunch '",
                self.name.as_bytes(),
                b"' [Y/n]? ",
            ] {
                ctx.out.write_all(s).map_err(output_error)?;
            }
            ctx.out.flush().map_err(output_error)?;
            let mut answer = Vec::new();
            // The next path may be handled by a different process sharing
            // this descriptor. Never read ahead into its answer.
            let fd = io::stdin().as_fd().try_clone_to_owned().map_err(|e| Error::io("duplicate", "stdin", e))?;
            let mut input = std::fs::File::from(fd);
            loop {
                let mut byte = [0];
                if input.read(&mut byte).map_err(|e| Error::io("read answer", "stdin", e))? == 0 {
                    return Ok(if self.trust { ExitStatus::Failure } else { ExitStatus::Success });
                }
                if byte == *b"\n" {
                    break;
                }
                if answer.len() >= 4096 {
                    return Err(Error::invalid("answer too long"));
                }
                answer.extend_from_slice(&byte);
            }
            if answer.trim_ascii() == b"n" {
                return Ok(ExitStatus::Success);
            }
        }
        let mut cmd = match &self.launch {
            Launcher::Binary(path) => {
                let mut c = Command::new(path);
                if self.name.as_bytes().ends_with(b"vimdiff") {
                    c.args(["-R", "-f", "-d", "-c", "wincmd l", "-c", "cd $GIT_PREFIX"]);
                }
                c.arg(local).arg(remote);
                c
            }
            Launcher::Custom(script) => {
                let mut c = Command::new("/bin/sh");
                c.arg("-c").arg(script).arg("git-difftool--helper").arg(&self.name);
                c
            }
            Launcher::External => {
                let mut script = self.name.clone();
                script.push(" \"$LOCAL\" \"$REMOTE\"");
                let mut c = Command::new("/bin/sh");
                c.arg("-c")
                    .arg(script)
                    .arg("git-difftool--helper")
                    .arg(merged.unwrap_or_default())
                    .arg(local)
                    .arg(remote);
                c
            }
        };
        if let Some(repo) = ctx.repo {
            repo.child_env(&mut cmd);
        }
        cmd.current_dir(ctx.cwd)
            .env("LOCAL", local)
            .env("REMOTE", remote)
            .env("GIT_DIFF_PATH_COUNTER", counter)
            .env("GIT_DIFF_PATH_TOTAL", total);
        if let Some(path) = merged {
            cmd.env("MERGED", path).env("BASE", path);
        }
        ctx.out.flush().map_err(output_error)?;
        let code = match cmd.status() {
            Ok(status) => u8::try_from(child::exit_code(status)).unwrap_or(128),
            Err(e) if e.kind() == io::ErrorKind::NotFound => 127,
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => 126,
            Err(e) => return Err(Error::io("run diff tool", cmd.get_program(), e)),
        };
        Ok(if code >= 126 || code != 0 && self.trust { ExitStatus::Code(code) } else { ExitStatus::Success })
    }
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    dispatch(&mut Session::from(ctx), args)
}
pub(crate) fn standalone(ctx: &mut crate::Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    dispatch(&mut Session { config: &ctx.config, repo: None, cwd: &ctx.cwd, out: ctx.out }, args)
}
fn dispatch(ctx: &mut Session<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let dir = variable("GIT_DIFFTOOL_DIRDIFF").is_some();
    if !dir && args.len() < 7 {
        return Ok(ExitStatus::Success);
    }
    let trust = variable("GIT_DIFFTOOL_TRUST_EXIT_CODE").is_some_and(|s| s == "true");
    let tool = Tool::prepare(ctx.config, None, None, None, None, trust)?;
    let i = variable("GIT_DIFF_PATH_COUNTER").unwrap_or_default();
    let total = variable("GIT_DIFF_PATH_TOTAL").unwrap_or_default();
    if dir {
        let [local, remote] = args else { return Ok(ExitStatus::Usage) };
        return tool.invoke(ctx, None, local, remote, &i, &total);
    }
    let (batches, _) = args.as_chunks::<7>();
    for [name, local, _, _, remote, _, _] in batches {
        let result = tool.invoke(ctx, Some(name), local, remote, &i, &total)?;
        if result != ExitStatus::Success {
            return Ok(result);
        }
    }
    Ok(ExitStatus::Success)
}
