mod cmd;

mod env {
    pub use std::env::{args_os, current_dir, current_exe, set_current_dir, var, var_os};
    pub fn set_var<K: AsRef<std::ffi::OsStr>, V: AsRef<std::ffi::OsStr>>(key: K, value: V) {
        unsafe {
            std::env::set_var(key, value);
        }
    }
}
use std::ffi::{OsStr, OsString};
use std::io::{self, IsTerminal, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Stdio};

use ori_core::config::Config;
use ori_core::{Error, Result};

const TOP_USAGE: &str = "usage: git [-v | --version] [-h | --help] [-C <path>] [-c <name>=<value>]\n           [--exec-path[=<path>]] [-p | --paginate] [-P | --no-pager]\n           [--no-replace-objects] [--no-optional-locks] [--no-advice]\n           [--bare] [--git-dir=<path>] [--work-tree=<path>] [--namespace=<name>]\n           [--config-env=<name>=<envvar>] <command> [<args>]";

fn main() {
    let result = run();
    ori_core::worktree::shutdown_filter_processes();
    let diagnostics = ori_core::worktree::take_worktree_diagnostics();
    if !diagnostics.is_empty() {
        let _ = io::stderr().write_all(&diagnostics);
    }
    match result {
        Ok(()) => process::exit(0),
        Err(Error::UsageHelp(text)) => {
            print!("{text}");
            process::exit(129);
        }
        Err(Error::Output(code, text)) => {
            print!("{text}");
            process::exit(code);
        }
        Err(error) => {
            let message = error.to_string();
            if !message.is_empty() {
                eprintln!("{message}");
            }
            process::exit(error.exit_code());
        }
    }
}

fn run() -> Result<()> {
    run_with_depth(env::args_os().collect(), 0)
}

fn run_with_depth(mut args: Vec<OsString>, depth: usize) -> Result<()> {
    if depth > 16 {
        return Err(Error::fatal("alias expansion loop detected"));
    }
    if args.is_empty() {
        return Err(Error::Usage(format!("{TOP_USAGE}\n")));
    }
    let invocation = args.remove(0);
    let invocation_name = Path::new(&invocation)
        .file_name()
        .unwrap_or(OsStr::new("ori"))
        .to_string_lossy();
    let invoked_as_subcommand = invocation_name.strip_prefix("git-").map(str::to_owned);

    let command_override = invoked_as_subcommand;
    let invoked_as_subcommand = command_override.is_some();
    let mut i = 0;
    let mut explicit_version = false;
    let mut pager_mode = None;
    let mut exec_path_only = false;
    let mut pending_exec_path = None;
    while i < args.len() {
        if invoked_as_subcommand {
            break;
        }
        let arg = args[i].to_string_lossy().into_owned();
        if arg == "--version" || arg == "-v" {
            explicit_version = true;
            i += 1;
            break;
        } else if arg == "--exec-path" {
            exec_path_only = true;
            i += 1;
            break;
        } else if let Some(path) = arg.strip_prefix("--exec-path=") {
            pending_exec_path = Some(path.to_owned());
            i += 1;
        } else if arg == "-C" {
            i += 1;
            let path = args
                .get(i)
                .ok_or_else(|| Error::Usage("error: option '-C' requires a value".into()))?;
            if !path.is_empty() {
                env::set_current_dir(Path::new(path))?;
            }
            i += 1;
        } else if let Some(path) = arg.strip_prefix("-C") {
            if path.is_empty() {
                break;
            }
            env::set_current_dir(path)?;
            i += 1;
        } else if arg == "-c" || arg == "--config-env" {
            let config_env = arg == "--config-env";
            i += 1;
            let value = args
                .get(i)
                .ok_or_else(|| {
                    Error::Usage(
                        if config_env {
                            "error: no config key given for --config-env"
                        } else {
                            "error: option '-c' requires a value"
                        }
                        .into(),
                    )
                })?
                .to_string_lossy()
                .into_owned();
            if config_env {
                add_config_env(&value)?;
            } else {
                add_cli_config(&value)?;
            }
            i += 1;
        } else if let Some(value) = arg.strip_prefix("-c") {
            if value.is_empty() {
                break;
            }
            add_cli_config(value)?;
            i += 1;
        } else if let Some(value) = arg.strip_prefix("--config-env=") {
            add_config_env(value)?;
            i += 1;
        } else if arg == "--bare" {
            if env::var_os("GIT_DIR").is_none() {
                env::set_var("GIT_DIR", env::current_dir()?.as_os_str());
            }
            env::set_var("GIT_IMPLICIT_WORK_TREE", "0");
            i += 1;
        } else if let Some(value) = arg.strip_prefix("--git-dir=") {
            let path = absolute_from_cwd(value)?;
            env::set_var("GIT_DIR", path);
            i += 1;
        } else if arg == "--git-dir" {
            i += 1;
            let value = args
                .get(i)
                .ok_or_else(|| Error::Usage("error: option '--git-dir' requires a value".into()))?;
            env::set_var(
                "GIT_DIR",
                absolute_from_cwd(value.to_string_lossy().as_ref())?,
            );
            i += 1;
        } else if let Some(value) = arg.strip_prefix("--work-tree=") {
            env::set_var("GIT_WORK_TREE", absolute_from_cwd(value)?);
            i += 1;
        } else if arg == "--work-tree" {
            i += 1;
            let value = args.get(i).ok_or_else(|| {
                Error::Usage("error: option '--work-tree' requires a value".into())
            })?;
            env::set_var(
                "GIT_WORK_TREE",
                absolute_from_cwd(value.to_string_lossy().as_ref())?,
            );
            i += 1;
        } else if let Some(value) = arg.strip_prefix("--namespace=") {
            env::set_var("GIT_NAMESPACE", value);
            i += 1;
        } else if arg == "--namespace" {
            i += 1;
            let value = args.get(i).ok_or_else(|| {
                Error::Usage("error: option '--namespace' requires a value".into())
            })?;
            env::set_var("GIT_NAMESPACE", value);
            i += 1;
        } else if matches!(arg.as_str(), "-p" | "--paginate") {
            pager_mode = Some(true);
            i += 1;
        } else if matches!(arg.as_str(), "-P" | "--no-pager") {
            pager_mode = Some(false);
            i += 1;
        } else if arg == "--no-replace-objects" {
            env::set_var("GIT_NO_REPLACE_OBJECTS", "1");
            i += 1;
        } else if arg == "--literal-pathspecs" {
            env::set_var("GIT_LITERAL_PATHSPECS", "1");
            i += 1;
        } else if arg == "--glob-pathspecs" {
            env::set_var("GIT_GLOB_PATHSPECS", "1");
            i += 1;
        } else if arg == "--noglob-pathspecs" {
            env::set_var("GIT_NOGLOB_PATHSPECS", "1");
            i += 1;
        } else if arg == "--icase-pathspecs" {
            env::set_var("GIT_ICASE_PATHSPECS", "1");
            i += 1;
        } else if arg == "--no-optional-locks" {
            env::set_var("GIT_OPTIONAL_LOCKS", "0");
            i += 1;
        } else if arg == "--no-advice" {
            env::set_var("GIT_ADVICE", "0");
            i += 1;
        } else if arg == "--" {
            i += 1;
            break;
        } else if arg.starts_with('-') && command_override.is_none() {
            // Unknown leading switches are interpreted as command names by Git only after
            // command-level parsing. Preserve them for a useful top-level diagnostic.
            break;
        } else {
            break;
        }
    }
    if let Some(path) = pending_exec_path {
        env::set_var("GIT_EXEC_PATH", path);
    }
    if explicit_version || args.get(i).is_some_and(|a| a == "version") {
        if !explicit_version && args.get(i + 1).is_some_and(|a| a == "--build-options") {
            println!(
                "git version 2.56.0.ori.{}\ndefault-ref-format: files\ndefault-hash: sha1",
                env!("CARGO_PKG_VERSION")
            );
        } else {
            println!("git version 2.56.0.ori.{}", env!("CARGO_PKG_VERSION"));
        }
        return Ok(());
    }
    if exec_path_only {
        let path = env::var_os("GIT_EXEC_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(executable_dir);
        println!("{}", path.display());
        return Ok(());
    }
    let command = if let Some(name) = &command_override {
        name.clone()
    } else {
        args.get(i)
            .and_then(|arg| arg.to_str())
            .ok_or_else(|| Error::Usage(format!("{TOP_USAGE}\n")))?
            .to_owned()
    };
    let command_args = if invoked_as_subcommand {
        args[i..].to_vec()
    } else {
        args[i + 1..].to_vec()
    };
    if command != "config" {
        let repo = ori_core::repo::Repository::discover().ok();
        Config::read_all(repo.as_ref())?;
    }
    if command == "rev-parse" {
        let repo = ori_core::repo::Repository::discover().ok();
        for entry in Config::read_all(repo.as_ref())?.entries {
            if entry.section.eq_ignore_ascii_case("core")
                && entry.key.eq_ignore_ascii_case("bare")
                && let Some(value) = &entry.value
            {
                ori_core::config::canonical_bool(value).map_err(|_| {
                    Error::fatal(format!(
                        "bad boolean config value '{value}' for 'core.bare'"
                    ))
                })?;
            }
        }
    }
    if is_builtin(&command) {
        if let Some(pager) = selected_pager(&command, &command_args, pager_mode)? {
            return run_with_pager(&pager, || cmd::dispatch(&command, &command_args));
        }
        return cmd::dispatch(&command, &command_args);
    }
    if let Some(alias) = find_alias(&command) {
        if let Some(shell) = alias.strip_prefix('!') {
            if let Ok(repo) = ori_core::repo::Repository::discover()
                && let Some(worktree) = repo.worktree.as_ref()
                && let Ok(cwd) = env::current_dir()
                && let Ok(prefix) = cwd.strip_prefix(worktree)
            {
                let prefix = prefix.to_string_lossy();
                if !prefix.is_empty() {
                    env::set_var("GIT_PREFIX", format!("{}/", prefix.trim_end_matches('/')));
                }
                env::set_current_dir(worktree)?;
            }
            let status = Command::new("sh")
                .arg("-c")
                .arg(shell)
                .arg(&command)
                .args(command_args)
                .status()?;
            return Err(Error::Exit(status.code().unwrap_or(1), String::new()));
        }
        let mut expanded = ori_core::config::split_cmdline(&alias)
            .map_err(|error| {
                let message = error.to_string();
                let message = message.strip_prefix("fatal: ").unwrap_or(&message);
                Error::fatal(format!("bad alias.{command} string: {message}"))
            })?
            .into_iter()
            .map(OsString::from)
            .collect::<Vec<_>>();
        expanded.extend(command_args);
        let mut argv = vec![OsString::from("ori")];
        argv.extend(expanded);
        return run_with_depth(argv, depth + 1);
    }
    let exec_path = env::var_os("GIT_EXEC_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(executable_dir);
    let external = exec_path.join(format!("git-{command}"));
    if !invoked_as_subcommand && external.is_file() {
        let status = Command::new(external).args(command_args).status()?;
        return Err(Error::Exit(status.code().unwrap_or(1), String::new()));
    }
    Err(Error::Exit(
        1,
        format!("git: '{command}' is not a git command. See 'git --help'."),
    ))
}

fn is_builtin(name: &str) -> bool {
    name == "version" || cmd::is_builtin(name)
}
fn executable_dir() -> PathBuf {
    env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_default()
}

fn selected_pager(
    command: &str,
    args: &[OsString],
    forced: Option<bool>,
) -> Result<Option<String>> {
    if !io::stdout().is_terminal() || forced == Some(false) {
        return Ok(None);
    }
    let repo = ori_core::repo::Repository::discover().ok();
    let config = Config::read_all(repo.as_ref())?;
    let command_setting = config.value(&format!("pager.{command}"));
    let mut command_pager = None;
    let command_enabled = if let Some(setting) = command_setting {
        if let Ok(boolean) = ori_core::config::canonical_bool(setting) {
            boolean == "true"
        } else {
            command_pager = Some(setting.to_owned());
            true
        }
    } else {
        false
    };
    let enabled = if forced == Some(true) {
        true
    } else if command_setting.is_some() {
        command_enabled
    } else {
        default_pager_command(command, args)
            || config
                .value("pager.default")
                .is_some_and(ori_core::config::is_true)
    };
    if !enabled {
        return Ok(None);
    }
    let from_environment = std::env::var("GIT_PAGER").ok();
    if from_environment.as_deref() == Some("") {
        return Ok(None);
    }
    let configured = command_pager
        .or_else(|| config.value("core.pager").map(str::to_owned))
        .or_else(|| std::env::var("PAGER").ok());
    let pager = from_environment
        .or(configured)
        .unwrap_or_else(|| "less".to_owned());
    if pager.is_empty()
        || ori_core::config::canonical_bool(&pager).is_ok_and(|value| value == "false")
    {
        return Ok(None);
    }
    Ok(Some(pager))
}

fn default_pager_command(command: &str, args: &[OsString]) -> bool {
    let args = args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    match command {
        "log" | "show" | "diff" | "grep" | "blame" | "shortlog" | "notes" => true,
        "rev-list" | "status" | "commit" | "mv" | "add" | "rm" => false,
        "tag" => {
            !args
                .iter()
                .any(|arg| matches!(arg.as_str(), "-a" | "-s" | "-u" | "--annotate" | "--sign"))
                && (args.is_empty()
                    || args.iter().any(|arg| {
                        matches!(
                            arg.as_str(),
                            "-l" | "--list"
                                | "--contains"
                                | "--no-contains"
                                | "--merged"
                                | "--no-merged"
                        )
                    }))
        }
        "branch" => !args.iter().any(|arg| {
            matches!(
                arg.as_str(),
                "--edit-description" | "--set-upstream-to" | "-u" | "-d" | "-D" | "-m" | "-M"
            )
        }),
        "config" => {
            !args.iter().any(|arg| {
                matches!(
                    arg.as_str(),
                    "--edit" | "-e" | "--get" | "--get-regexp" | "--get-all"
                )
            }) || args
                .iter()
                .any(|arg| matches!(arg.as_str(), "--get-urlmatch" | "--list" | "-l"))
        }
        _ => false,
    }
}

fn run_with_pager(pager: &str, run: impl FnOnce() -> Result<()>) -> Result<()> {
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(pager)
        .stdin(Stdio::piped())
        .env("GIT_PAGER_IN_USE", "true")
        .env(
            "LESS",
            std::env::var_os("LESS").unwrap_or_else(|| "FRX".into()),
        )
        .env("LV", std::env::var_os("LV").unwrap_or_else(|| "-c".into()))
        .spawn()?;
    let pipe = child.stdin.as_ref().expect("piped pager stdin").as_raw_fd();
    let saved_stdout = unsafe { libc::dup(libc::STDOUT_FILENO) };
    if saved_stdout < 0 {
        return Err(io::Error::last_os_error().into());
    }
    if unsafe { libc::dup2(pipe, libc::STDOUT_FILENO) } < 0 {
        let error = io::Error::last_os_error();
        unsafe {
            libc::close(saved_stdout);
        }
        return Err(error.into());
    }
    let result = run();
    let _ = io::stdout().flush();
    let restore_result = unsafe { libc::dup2(saved_stdout, libc::STDOUT_FILENO) };
    unsafe {
        libc::close(saved_stdout);
    }
    drop(child.stdin.take());
    let pager_status = child.wait()?;
    if restore_result < 0 {
        return Err(io::Error::last_os_error().into());
    }
    result?;
    if pager_status.success() {
        Ok(())
    } else {
        Err(Error::Exit(pager_status.code().unwrap_or(1), String::new()))
    }
}
fn absolute_from_cwd(value: &str) -> Result<PathBuf> {
    let path = PathBuf::from(value);
    if path.is_absolute() {
        Ok(path)
    } else {
        Ok(env::current_dir()?.join(path))
    }
}

fn add_cli_config(spec: &str) -> Result<()> {
    let (key, value) = spec
        .split_once('=')
        .map_or((spec, None), |(k, v)| (k, Some(v)));
    ori_core::config::split_name(key).map_err(|_| Error::fatal(format!("invalid key: {key}")))?;
    let count = env::var("ORI_CONFIG_CMD_COUNT")
        .unwrap_or_default()
        .parse::<usize>()
        .unwrap_or(0);
    env::set_var(format!("ORI_CONFIG_CMD_KEY_{count}"), key);
    env::set_var(
        format!("ORI_CONFIG_CMD_VALUE_{count}"),
        value.unwrap_or("true"),
    );
    env::set_var("ORI_CONFIG_CMD_COUNT", (count + 1).to_string());
    Ok(())
}
fn add_config_env(spec: &str) -> Result<()> {
    let Some((key, variable)) = spec.rsplit_once('=') else {
        let key = spec.split('=').next().unwrap_or(spec);
        return Err(Error::Usage(format!("error: invalid config format: {key}")));
    };
    ori_core::config::split_name(key).map_err(|_| Error::fatal(format!("invalid key: {key}")))?;
    if variable.is_empty() {
        return Err(Error::Usage(format!(
            "error: missing environment variable name for configuration '{key}'"
        )));
    }
    let value = env::var(variable).map_err(|_| {
        Error::Usage(format!(
            "error: missing environment variable '{variable}' for configuration '{key}'"
        ))
    })?;
    let count = env::var("ORI_CONFIG_CMD_COUNT")
        .unwrap_or_default()
        .parse::<usize>()
        .unwrap_or(0);
    env::set_var(format!("ORI_CONFIG_CMD_KEY_{count}"), key);
    env::set_var(format!("ORI_CONFIG_CMD_VALUE_{count}"), value);
    env::set_var("ORI_CONFIG_CMD_COUNT", (count + 1).to_string());
    Ok(())
}
fn find_alias(command: &str) -> Option<String> {
    let repo = ori_core::repo::Repository::discover().ok();
    let config = Config::read_all(repo.as_ref()).ok()?;
    config
        .entries
        .iter()
        .rev()
        .find(|e| {
            e.section.eq_ignore_ascii_case("alias")
                && (e.key.eq_ignore_ascii_case(command) || e.subsection.as_deref() == Some(command))
        })
        .and_then(|e| e.value.clone())
}
