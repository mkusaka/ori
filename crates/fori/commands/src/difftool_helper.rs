//! External-diff protocol (git-difftool--helper.sh). Resolve the launcher
//! before prompting or starting any tools. Paths are arguments, never code.
use crate::{Context, ExitStatus, difftool::Options, output_error};
use fori_core::{Error, Result, child};
use fori_repo::Config;
use std::{
    env,
    ffi::{OsStr, OsString},
    io::{self, Read, Write},
    os::fd::AsFd,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    process::Command,
};

struct Session<'a> {
    config: &'a Config,
    repo: Option<&'a fori_repo::Repository>,
    cwd: &'a std::path::Path,
    direct: bool,
    pair: Option<[std::fs::Metadata; 2]>,
    out: &'a mut dyn Write,
}
impl<'a> From<&'a mut Context<'_>> for Session<'a> {
    fn from(ctx: &'a mut Context<'_>) -> Self {
        Self { config: &ctx.repo.config, repo: Some(&ctx.repo), cwd: &ctx.cwd, direct: false, pair: None, out: ctx.out }
    }
}

enum Launcher {
    Custom(OsString),
    External,
    Binary(OsString),
    Unknown,
}
pub(crate) struct Tool {
    name: OsString,
    launch: Launcher,
    prompt: bool,
    explicit_prompt: Option<bool>,
    explicit_tool: bool,
    gui: Option<bool>,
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
    ) -> Result<Option<Self>> {
        let explicit_prompt = prompt;
        let explicit_tool = name.is_some();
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
            return Ok(Some(Self {
                name: cmd.to_owned(),
                launch: Launcher::External,
                prompt,
                explicit_prompt,
                explicit_tool,
                gui,
                trust,
            }));
        }
        let env_name = variable("GIT_DIFF_TOOL");
        let name = if let Some(name) = name.or(env_name.as_deref()) {
            name
        } else {
            let graphical = match gui {
                Some(v) => v,
                None => gui_default(config)?,
            };
            let Some(name) = ["diff.guitool", "merge.guitool", "diff.tool", "merge.tool"]
                .into_iter()
                .skip(if graphical { 0 } else { 2 })
                .filter_map(|k| config.get(k))
                .find(|s| !s.is_empty())
                .map(OsStr::from_bytes)
            else {
                return Ok(None);
            };
            name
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
        } else if explicit_tool && !name.to_str().is_some_and(crate::mergetool::known_tool) {
            Launcher::Unknown
        } else {
            return Err(Error::refused(format_args!(
                "difftool.{}.cmd is not configured",
                name.as_bytes().escape_ascii()
            )));
        };
        Ok(Some(Self { name: name.to_owned(), launch, prompt, explicit_prompt, explicit_tool, gui, trust }))
    }
    pub(crate) fn unconfigured() -> Error {
        Error::refused("difftool: set diff.tool or --tool")
    }
    pub(crate) fn launch(
        &self,
        ctx: &mut Context<'_>,
        merged: Option<&OsStr>,
        local: &OsStr,
        remote: &OsStr,
        counter: &OsStr,
        total: &OsStr,
    ) -> Result<u8> {
        let mut session = Session::from(ctx);
        session.direct = true;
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
    ) -> Result<u8> {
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
                    return Ok(1);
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
                return Ok(0);
            }
        }
        let mut cmd = match &self.launch {
            Launcher::Unknown => {
                let name = self.name.as_bytes().escape_ascii().to_string();
                if merged.is_none() {
                    return Err(Error::invalid(format!("Unknown merge tool {name}")));
                }
                eprintln!("error: difftool.{name}.cmd not set for tool '{name}'");
                return Ok(128);
            }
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
                // The helper sets shell variables, not environment entries. Bind
                // path bytes as positional arguments and restore the tool's $1.
                let mut body = OsString::from("LOCAL=$1; REMOTE=$2; ");
                if merged.is_some() {
                    body.push("BASE=$3; MERGED=$3; ");
                }
                body.push("shift 3; ");
                body.push(script);
                c.arg("-c")
                    .arg(body)
                    .arg("git-difftool--helper")
                    .arg(local)
                    .arg(remote)
                    .arg(merged.unwrap_or_default())
                    .arg(&self.name);
                c
            }
            Launcher::External if merged.is_none() => {
                let mut c = Command::new(&self.name);
                c.arg(local).arg(remote);
                c
            }
            Launcher::External => {
                let mut script = OsString::from("MERGED=$1; LOCAL=$2; REMOTE=$3; ");
                script.push(&self.name);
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
        if ctx.direct {
            if let Some(repo) = ctx.repo {
                repo.child_env(&mut cmd);
                if ctx.pair.is_none() {
                    cmd.env("GIT_DIR", &repo.layout.git_dir).env("GIT_WORK_TREE", ".");
                }
            }
            cmd.env("GIT_EXTERNAL_DIFF", "git-difftool--helper")
                .env("GIT_PAGER", "")
                .env("GIT_DIFFTOOL_TRUST_EXIT_CODE", if self.trust { "true" } else { "false" })
                .env("GIT_DIFF_PATH_COUNTER", counter)
                .env("GIT_DIFF_PATH_TOTAL", total);
            if let Some(prompt) = self.explicit_prompt {
                cmd.env(if prompt { "GIT_DIFFTOOL_PROMPT" } else { "GIT_DIFFTOOL_NO_PROMPT" }, "true");
            }
            if let Some(gui) = self.gui {
                cmd.env("GIT_MERGETOOL_GUI", if gui { "true" } else { "false" });
            }
            if self.explicit_tool {
                cmd.env("GIT_DIFF_TOOL", &self.name);
            }
            if matches!(self.launch, Launcher::External) {
                cmd.env("GIT_DIFFTOOL_EXTCMD", &self.name);
            }
        }
        cmd.current_dir(ctx.cwd);
        if matches!(self.launch, Launcher::External) {
            if let Some(path) = merged {
                cmd.env("BASE", path);
            }
        } else {
            let prefix =
                ctx.repo.filter(|_| ctx.pair.is_some()).map(|repo| repo.layout.prefix.as_slice()).unwrap_or_default();
            cmd.env("GIT_PREFIX", if prefix.is_empty() { OsStr::new(".") } else { OsStr::from_bytes(prefix) });
        }
        ctx.out.flush().map_err(output_error)?;
        if let Some(pair) = &ctx.pair {
            for (name, before) in [local, remote].into_iter().zip(pair) {
                check_file(&ctx.cwd.join(name), before)?;
            }
        }
        let code = match fori_core::child::status(&mut cmd, "difftool") {
            Ok(status) => u8::try_from(child::exit_code(status)).unwrap_or(128),
            Err(e) if e.kind() == io::ErrorKind::NotFound => 127,
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => 126,
            Err(e) => return Err(Error::io("run diff tool", cmd.get_program(), e)),
        };
        Ok(code)
    }

    pub(super) fn failed(&self, code: u8, path: &OsStr) -> bool {
        if self.reported(code) == ExitStatus::Success {
            return false;
        }
        eprintln!("fatal: external diff died, stopping at {}", path.to_string_lossy());
        true
    }

    // Trust controls reporting, not whether a directory draft is safe to publish.
    pub(super) fn reported(&self, code: u8) -> ExitStatus {
        if code >= 126 || code != 0 && self.trust { ExitStatus::Code(code) } else { ExitStatus::Success }
    }
}

pub(super) fn no_index(ctx: &mut crate::Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut options = Options::new(&ctx.config)?;
    if let Some(result) = options.parse(ctx.out, args) {
        return result;
    }
    if !options.no_index {
        return Err(Error::invalid("difftool requires worktree or --no-index"));
    }
    options.validate()?;
    files(Session { config: &ctx.config, repo: None, cwd: &ctx.cwd, direct: true, pair: None, out: ctx.out }, &options)
}

pub(super) fn repository_files(ctx: &mut Context<'_>, options: &Options<'_>) -> Result<ExitStatus> {
    files(Session { direct: true, ..Session::from(ctx) }, options)
}

fn check_file(path: &std::path::Path, before: &std::fs::Metadata) -> Result<()> {
    let now = path.symlink_metadata().map_err(|e| Error::io("stat", path, e))?;
    let image = |m: &std::fs::Metadata| {
        (m.dev(), m.ino(), m.mode(), m.len(), m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec())
    };
    if !now.is_file() || image(&now) != image(before) {
        return Err(Error::invalid("difftool input changed before launch"));
    }
    Ok(())
}

fn files(mut ctx: Session<'_>, options: &Options<'_>) -> Result<ExitStatus> {
    use rustix::fs::{Mode, OFlags, open};
    if options.directory || options.tool_help {
        return Err(Error::refused("difftool --no-index needs file mode"));
    }
    let mut reverse = false;
    let mut literal = false;
    let mut paths = Vec::new();
    for &arg in &options.diff {
        match arg.as_bytes() {
            b"--" | b"--end-of-options" if !literal => literal = true,
            b"-R" if !literal => reverse = true,
            v if !literal && v.starts_with(b"-") => return Err(Error::refused_option("difftool", v)),
            _ => paths.push(arg),
        }
    }
    let &[left, right] = paths.as_slice() else {
        return Err(Error::refused("difftool --no-index needs exactly two files"));
    };
    let (left, right) = if reverse { (right, left) } else { (left, right) };
    if left == "-" || right == "-" {
        return Err(Error::refused("difftool outside a repository needs --no-index and two files, not stdin"));
    }
    let open = |name: &OsStr| {
        let path = ctx.cwd.join(name);
        let meta = path.symlink_metadata().map_err(|e| Error::io("stat", &path, e))?;
        if !meta.is_file() {
            return Err(Error::refused("difftool --no-index: nonregular file"));
        }
        let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
        let file =
            std::fs::File::from(open(&path, flags, Mode::empty()).map_err(|e| Error::io("open", &path, e.into()))?);
        let opened = file.metadata().map_err(|e| Error::io("stat", &path, e))?;
        if !opened.is_file() || (meta.dev(), meta.ino()) != (opened.dev(), opened.ino()) {
            return Err(Error::invalid("difftool input changed during open"));
        }
        Ok((file, opened))
    };
    let (mut a, a_meta) = open(left)?;
    let (mut b, b_meta) = open(right)?;
    if a_meta.len() == b_meta.len() && (a_meta.mode() ^ b_meta.mode()) & 0o100 == 0 {
        let mut remaining = a_meta.len();
        let mut first = [0; 8192];
        let mut second = [0; 8192];
        while remaining != 0 {
            let n = remaining.min(8192) as usize;
            a.read_exact(&mut first[..n]).map_err(|e| Error::io("read", left, e))?;
            b.read_exact(&mut second[..n]).map_err(|e| Error::io("read", right, e))?;
            if first[..n] != second[..n] {
                break;
            }
            remaining -= n as u64;
        }
        if remaining == 0 {
            check_file(&ctx.cwd.join(left), &a_meta)?;
            check_file(&ctx.cwd.join(right), &b_meta)?;
            return Ok(ExitStatus::Success);
        }
    }
    ctx.pair = Some([a_meta, b_meta]);
    let tool = options.prepare(ctx.config)?.ok_or_else(Tool::unconfigured)?;
    let one = OsStr::new("1");
    let code = tool.invoke(&mut ctx, Some(left), left, right, one, one)?;
    Ok(if tool.failed(code, left) { ExitStatus::Fatal } else { ExitStatus::Failure })
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    dispatch(&mut Session::from(ctx), args)
}
pub(crate) fn standalone(ctx: &mut crate::Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    dispatch(
        &mut Session { config: &ctx.config, repo: None, cwd: &ctx.cwd, direct: false, pair: None, out: ctx.out },
        args,
    )
}
fn dispatch(ctx: &mut Session<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let dir = variable("GIT_DIFFTOOL_DIRDIFF").is_some();
    if !dir && args.len() < 7 {
        return Ok(ExitStatus::Success);
    }
    let trust = variable("GIT_DIFFTOOL_TRUST_EXIT_CODE").is_some_and(|s| s == "true");
    let tool = Tool::prepare(ctx.config, None, None, None, None, trust)?.ok_or_else(Tool::unconfigured)?;
    let i = variable("GIT_DIFF_PATH_COUNTER").unwrap_or_default();
    let total = variable("GIT_DIFF_PATH_TOTAL").unwrap_or_default();
    if dir {
        let [local, remote] = args else { return Ok(ExitStatus::Usage) };
        return Ok(tool.reported(tool.invoke(ctx, None, local, remote, &i, &total)?));
    }
    let (batches, _) = args.as_chunks::<7>();
    for [name, local, _, _, remote, _, _] in batches {
        let result = tool.reported(tool.invoke(ctx, Some(name), local, remote, &i, &total)?);
        if result != ExitStatus::Success {
            return Ok(result);
        }
    }
    Ok(ExitStatus::Success)
}
