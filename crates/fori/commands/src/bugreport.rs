use crate::{Context, ExitStatus, Standalone, diagnose};
use fori_core::{Error, Result};
use fori_repo::{Config, Hooks, Repository};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Write;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

// Template from Git builtin/bugreport.c.
const TEMPLATE: &str = "Thank you for filling out a Git bug report!
Please answer the following questions to help us understand your issue.

What did you do before the bug happened? (Steps to reproduce your issue)

What did you expect to happen? (Expected behavior)

What happened instead? (Actual behavior)

What's different between what you expected and what actually happened?

Anything else you want to add:

Please review the rest of the bug report below.
You can delete any lines you don't wish to share.


[System Info]
git version:
";

// Known hook events from Git hook-list.h.
const EVENTS: &str = "applypatch-msg commit-msg fsmonitor-watchman p4-changelist p4-post-changelist p4-pre-submit p4-prepare-changelist post-applypatch post-checkout post-commit post-index-change post-merge post-receive post-rewrite post-update pre-applypatch pre-auto-gc pre-commit pre-merge-commit pre-push pre-rebase pre-receive prepare-commit-msg proc-receive push-to-checkout receive-report reference-transaction sendemail-validate update";

fn report(repo: Option<&Repository>) -> Result<String> {
    let uname = rustix::system::uname();
    let shell = std::env::var_os("SHELL").unwrap_or_else(|| "<unset>".into());
    let mut text = format!(
        "{TEMPLATE}{}uname: {} {} {}\ncompiler info: Rust, zlib-rs\n$SHELL (typically, interactive shell): {}\n\n\n[Enabled Hooks]\n",
        crate::version::build_options(),
        uname.sysname().to_string_lossy(),
        uname.release().to_string_lossy(),
        uname.machine().to_string_lossy(),
        shell.to_string_lossy()
    );
    if let Some(repo) = repo {
        let hooks = Hooks::new(repo)?;
        for event in EVENTS.split_ascii_whitespace() {
            if hooks.find(event).is_some() || hooks.configured(event)?.next().is_some() {
                text.push_str(event);
                text.push('\n');
            }
        }
    } else {
        text.push_str("not run from a git repository - no hooks to show\n");
    }
    Ok(text)
}

#[derive(Clone, Copy)]
pub(super) enum Mode {
    Stats,
    All,
}

pub(super) struct Options {
    directory: PathBuf,
    suffix: String,
    pub mode: Option<Mode>,
}

impl Options {
    pub(super) fn path(&self, stem: &str, extension: &str) -> PathBuf {
        self.directory.join(format!("{stem}{}.{extension}", self.suffix))
    }

    pub(super) fn parse(args: &[OsString], bug: bool) -> Result<Option<Self>> {
        let mut mode = (!bug).then_some(Mode::Stats);
        let mut directory = PathBuf::new();
        let mut suffix = Some(b"%Y-%m-%d-%H%M".as_slice());
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let bytes = arg.as_bytes();
            let key = if bug { b"--diagnose".as_slice() } else { b"--mode" };
            let mode_value = bytes.strip_prefix(key).and_then(|rest| rest.strip_prefix(b"="));
            match bytes {
                b"-o" | b"--output-directory" => {
                    let Some(value) = args.next() else { return Ok(None) };
                    directory = value.into();
                }
                b"-s" | b"--suffix" => {
                    let Some(value) = args.next() else { return Ok(None) };
                    suffix = Some(value.as_bytes());
                }
                b"--no-suffix" if bug => suffix = None,
                b"--no-diagnose" if bug => mode = None,
                b"--" if args.len() == 0 => break,
                _ if bytes == key || mode_value.is_some() => {
                    mode = Some(match mode_value {
                        None | Some(b"stats") => Mode::Stats,
                        Some(b"all") => Mode::All,
                        _ => return Ok(None),
                    });
                }
                _ if bytes.starts_with(b"--suffix=") || bytes.starts_with(b"-s") => {
                    suffix = bytes.strip_prefix(b"--suffix=").or_else(|| bytes.strip_prefix(b"-s"));
                }
                _ if let Some(path) =
                    bytes.strip_prefix(b"--output-directory=").or_else(|| bytes.strip_prefix(b"-o")) =>
                {
                    directory = OsStr::from_bytes(path).into();
                }
                _ => {
                    eprintln!("error: unexpected argument '{}'.", arg.to_string_lossy());
                    return Ok(None);
                }
            }
        }
        let suffix = if let Some(pattern) = suffix {
            let now = jiff::Timestamp::now().to_zoned_datetime(jiff::tz::TimeZone::system());
            let value = jiff::fmt::strtime::format(pattern, &now)
                .map_err(|_| Error::refused("--suffix: unsupported date format"))?;
            if value.contains('/') {
                return Err(Error::refused("--suffix: directory component"));
            }
            format!("-{value}")
        } else {
            if mode.is_some() {
                return Err(Error::refused("--diagnose with --no-suffix"));
            }
            String::new()
        };
        Ok(Some(Self { directory, suffix, mode }))
    }
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let Some(opts) = Options::parse(args, true)? else { return Ok(usage()) };
    let text = report(Some(&ctx.repo))?;
    let editor = editor(&ctx.repo.config)?;
    if let Some(mode) = opts.mode {
        diagnose::create(ctx, &opts, mode)?;
    }
    publish(&ctx.cwd, Some(ctx), &opts, text, editor)
}

pub(crate) fn standalone(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let Some(opts) = Options::parse(args, true)? else { return Ok(usage()) };
    if opts.mode.is_some() {
        return Err(Error::refused("diagnose or --diagnose outside a repository"));
    }
    publish(&ctx.cwd, None, &opts, report(None)?, editor(&ctx.config)?)
}

fn usage() -> ExitStatus {
    eprintln!("usage: git bugreport [-o <path>] [-s <format>] [--diagnose[=<mode>]]");
    ExitStatus::Usage
}

fn editor(config: &Config) -> Result<OsString> {
    let explicit = ["GIT_EDITOR", "EDITOR", "VISUAL"].iter().any(|key| std::env::var_os(key).is_some())
        || config.get("core.editor").is_some();
    if !explicit {
        return Err(Error::refused("bugreport: set GIT_EDITOR or core.editor"));
    }
    crate::var::editor(config)
        .map(OsString::from_vec)
        .ok_or_else(|| Error::invalid("Terminal is dumb, but EDITOR unset"))
}

fn publish(
    cwd: &Path,
    ctx: Option<&Context<'_>>,
    opts: &Options,
    text: String,
    editor: OsString,
) -> Result<ExitStatus> {
    let relative = opts.path("git-bugreport", "txt");
    let path = cwd.join(&relative);
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| Error::io("create directory", dir, e))?;
    }
    let mut file = fs::File::create_new(&path).map_err(|e| Error::io("create", &path, e))?;
    file.write_all(text.as_bytes()).map_err(|e| Error::io("write", &path, e))?;
    fori_core::close(file).map_err(|e| Error::io("close", &path, e))?;
    eprintln!("Created new report at '{}'.", relative.display());
    let root = ctx.and_then(|c| c.repo.layout.worktree.as_deref()).unwrap_or(cwd);
    match crate::config::editor::launch(editor, root, &path, ctx) {
        Ok(()) => Ok(ExitStatus::Success),
        Err(e) => {
            eprintln!("error: {e}");
            Ok(ExitStatus::Failure)
        }
    }
}
