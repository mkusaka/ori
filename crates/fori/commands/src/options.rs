use crate::{COMMANDS, Context, ExitStatus, Needs, Standalone, help::global_error};
use fori_core::{Error, Result};
use fori_repo::{DiscoverOptions, Repository};
use std::{
    env,
    ffi::{OsStr, OsString},
    io::{IsTerminal, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
};

pub(super) enum Argument<'a> {
    Flag(&'a [u8]),
    Operand(&'a OsString),
}

/// Only for commands accepting clustered short options interspersed with paths.
pub(super) struct Flags<'a> {
    args: std::slice::Iter<'a, OsString>,
    cluster: &'a [u8],
    literal: bool,
    keep_dash: bool,
}

impl<'a> Flags<'a> {
    pub(super) fn new(args: &'a [OsString]) -> Self {
        Self { args: args.iter(), cluster: &[], literal: false, keep_dash: false }
    }

    pub(super) fn with_dash_operand(args: &'a [OsString]) -> Self {
        Self { keep_dash: true, ..Self::new(args) }
    }

    pub(super) fn value(&mut self) -> Option<&'a [u8]> {
        if self.cluster.is_empty() {
            Some(self.args.next()?.as_bytes())
        } else {
            Some(std::mem::take(&mut self.cluster))
        }
    }

    // Inspect the whole word once, never a cluster tail, value or literal operand.
    pub(super) fn path_typo(&self, names: &[&[u8]]) -> bool {
        !self.literal
            && self.cluster.is_empty()
            && self.args.as_slice().first().is_some_and(|word| short_typo(word.as_bytes(), names))
    }

    pub(super) fn next_with_end_of_options(&mut self) -> Option<Argument<'a>> {
        match self.next()? {
            Argument::Flag(b"--end-of-options") => {
                self.literal = true;
                self.next()
            }
            arg => Some(arg),
        }
    }

    pub(super) fn next(&mut self) -> Option<Argument<'a>> {
        loop {
            if let Some((flag, tail)) = self.cluster.split_at_checked(1) {
                self.cluster = tail;
                return Some(Argument::Flag(flag));
            }
            let arg = self.args.next()?;
            match arg.as_bytes() {
                b"--" if !self.literal => self.literal = true,
                b"-" if self.keep_dash => return Some(Argument::Operand(arg)),
                long @ [b'-', b'-', ..] if !self.literal => return Some(Argument::Flag(long)),
                [b'-', short @ ..] if !self.literal => self.cluster = short,
                _ => return Some(Argument::Operand(arg)),
            }
        }
    }
}

pub(super) const NO_REPOSITORY: &str = "not a git repository (or any of the parent directories): .git";

pub(super) fn short_typo(word: &[u8], names: &[&[u8]]) -> bool {
    let [b'-', arg @ ..] = word else { return false };
    if arg.len() < 3 || !(arg.starts_with(b"no-") || names.iter().any(|name| name.starts_with(arg))) {
        return false;
    }
    let name = arg.split(|&b| b == b'=' || b.is_ascii_control()).next().unwrap_or_default();
    eprintln!("error: did you mean `--{}` (with two dashes)?", String::from_utf8_lossy(name));
    true
}

pub(super) fn no_value(name: &[u8], positive: bool) -> Result<ExitStatus> {
    let prefix = if positive { "" } else { "no-" };
    eprintln!("error: option `{prefix}{}' takes no value", String::from_utf8_lossy(name));
    Ok(ExitStatus::Usage)
}

// Names are in option-table order and all accept --no- negation.
pub(super) fn long_option(arg: &[u8], names: &[&'static [u8]]) -> Result<Option<(&'static [u8], bool)>> {
    let name = arg.split(|&b| b == b'=').next().unwrap_or_default();
    let negative = name.starts_with(b"no-") || matches!(arg, b"n" | b"no");
    let prefix = if negative { name.strip_prefix(b"no-").unwrap_or_default() } else { name };
    let mut candidates = names.iter().copied().rev().filter(|n| n.starts_with(prefix));
    let Some(found) = candidates.next() else {
        eprintln!("error: unknown option `{}'", String::from_utf8_lossy(arg));
        return Ok(None);
    };
    if found != prefix {
        if let Some(flag) = std::env::var_os("GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS")
            && fori_repo::config_boolean(Some(flag.as_bytes()))?
        {
            return Err(Error::invalid(format!(
                "disallowed abbreviated or ambiguous option '{}'",
                String::from_utf8_lossy(name)
            )));
        }
        if let Some(other) = candidates.next() {
            let other = if arg == b"no-" { found } else { other };
            let neg = if negative { "no-" } else { "" };
            eprintln!(
                "error: ambiguous option: {} (could be --{neg}{} or --{neg}{})",
                String::from_utf8_lossy(arg),
                String::from_utf8_lossy(other),
                String::from_utf8_lossy(found)
            );
            return Ok(None);
        }
    }
    Ok(Some((found, !negative)))
}

/// Expand an unambiguous long spelling without consuming its value. Parsers
/// call this only while reading flags, never on a detached value or path.
pub(super) fn long_spelling<'a>(word: &'a [u8], names: &[&'static [u8]]) -> Result<(&'a [u8], Option<&'a [u8]>)> {
    if !word.starts_with(b"--") || word == b"--" || word == b"--end-of-options" {
        return Ok((word, None));
    }
    let mut pieces = word.splitn(2, |&b| b == b'=');
    let name = pieces.next().unwrap_or(word);
    let value = pieces.next();
    if names.contains(&name) {
        return Ok((name, value));
    }
    let mut matching = names.iter().copied().filter(|key| key.starts_with(name));
    let corrected = match (matching.next(), matching.next()) {
        (Some(key), None) => {
            if let Some(flag) = std::env::var_os("GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS")
                && fori_repo::config_boolean(Some(flag.as_bytes()))?
            {
                return Err(Error::invalid(format!(
                    "disallowed abbreviated or ambiguous option '{}'",
                    String::from_utf8_lossy(name.strip_prefix(b"--").unwrap_or(name))
                )));
            }
            key
        }
        _ => name,
    };
    Ok((corrected, value))
}

pub(super) fn documentation_dir(kind: &[u8]) -> Result<std::path::PathBuf> {
    let exe = env::current_exe().map_err(|e| Error::io("locate executable", "fori", e))?;
    let dir = exe.parent().ok_or_else(|| Error::invalid("missing executable directory"))?;
    let prefix = if dir.ends_with("bin") { dir.parent().unwrap_or(dir) } else { dir };
    Ok(prefix.join(match kind {
        b"--man-path" => "share/man",
        b"--info-path" => "share/info",
        _ => "share/doc/git-doc",
    }))
}

pub(super) fn executable_dir(override_path: Option<OsString>) -> Result<OsString> {
    if let Some(path) = override_path.or_else(|| env::var_os("GIT_EXEC_PATH").filter(|p| !p.is_empty())) {
        return Ok(path);
    }
    let exe = env::current_exe().map_err(|e| Error::io("locate executable", "fori", e))?;
    let dir = exe.parent().ok_or_else(|| Error::invalid("missing executable directory"))?;
    // Installed binaries use <prefix>/bin; unpacked builds keep helpers alongside fori.
    Ok(if dir.ends_with("bin") {
        dir.parent().unwrap_or(dir).join("libexec/git-core").into_os_string()
    } else {
        dir.as_os_str().to_owned()
    })
}

// Git exports the original spelling but anchors the search path before repository setup.
pub(super) fn helper_search(cmd: &mut std::process::Command, cwd: &Path, explicit: Option<&OsStr>) -> Result<()> {
    let inherited = env::var_os("GIT_EXEC_PATH");
    let Some(dir) = explicit.or_else(|| inherited.as_deref().filter(|p| !p.is_empty())) else { return Ok(()) };
    let mut search = OsString::new();
    if !dir.is_empty() {
        search = cwd.join(dir).into_os_string();
        if search.as_bytes().contains(&b':') {
            return Err(Error::refused("path separator in executable directory"));
        }
        search.push(":");
    }
    search.push(env::var_os("PATH").unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin".into()));
    cmd.env("GIT_EXEC_PATH", dir).env("PATH", search);
    Ok(())
}

pub(super) fn directory_error(path: &OsStr, error: &std::io::Error) -> Result<ExitStatus> {
    let reason = error.to_string();
    let reason = reason.split(" (os error ").next().unwrap_or(&reason);
    let mut err = std::io::stderr().lock();
    err.write_all(b"fatal: cannot change to '")
        .and_then(|_| err.write_all(path.as_bytes()))
        .and_then(|_| writeln!(err, "': {reason}"))
        .map_err(crate::output_error)?;
    Ok(ExitStatus::Fatal)
}

fn config_env(pair: &[u8], current: impl FnOnce(&[u8]) -> Result<Option<OsString>>) -> Result<OsString> {
    let mut parts = pair.rsplitn(2, |&b| b == b'=');
    let variable = parts.next().unwrap_or_default();
    let key = parts
        .next()
        .ok_or_else(|| Error::invalid(format!("invalid config format: {}", String::from_utf8_lossy(pair))))?;
    if variable.is_empty() {
        return Err(Error::invalid(format!(
            "missing environment variable name for configuration '{}'",
            String::from_utf8_lossy(key)
        )));
    }
    let value = current(variable)?.or_else(|| env::var_os(OsStr::from_bytes(variable))).ok_or_else(|| {
        Error::invalid(format!(
            "missing environment variable '{}' for configuration '{}'",
            String::from_utf8_lossy(variable),
            String::from_utf8_lossy(key)
        ))
    })?;
    let mut setting = OsStr::from_bytes(key).to_owned();
    // Keep the key boundary unambiguous for repo::parameters and shell aliases.
    setting.push(if key.contains(&b'=') { "\0" } else { "=" });
    setting.push(value);
    Ok(setting)
}

// Include object/checkout policies, tracking and sort-dependent fields,
// not just the keys consumed directly by the top-level listing command.
fn ref_config(key: &[u8]) -> bool {
    if matches!(key, b"push.default" | b"submodule.recurse" | b"submodule.propagatebranches") {
        return true;
    }
    matches!(
        key.split(|b| *b == b'.').next(),
        Some(
            b"core"
                | b"reftable"
                | b"pack"
                | b"filter"
                | b"branch"
                | b"remote"
                | b"tag"
                | b"column"
                | b"color"
                | b"versionsort"
                | b"i18n"
                | b"mailmap"
                | b"log"
                | b"advice"
        )
    )
}

fn command_args<'a>(
    name: &[u8],
    config: &fori_repo::Config,
    words: &'a [OsString],
) -> Result<std::borrow::Cow<'a, [OsString]>> {
    // These builtins parse revisions and refnames directly, outside Git's parse_options().
    if matches!(name, b"rev-parse" | b"check-ref-format") {
        return Ok(std::borrow::Cow::Borrowed(words));
    }
    fori_repo::precompose_args(config, words)
}

#[cfg(test)]
pub(super) fn dispatch(args: &[OsString], out: &mut dyn Write) -> Result<ExitStatus> {
    dispatch_with(args, out, false)
}

pub(super) fn dispatch_with(args: &[OsString], out: &mut dyn Write, cli: bool) -> Result<ExitStatus> {
    if let Some(value) = env::var_os("GIT_TRACE_FSMONITOR")
        && !matches!(value.as_bytes().to_ascii_lowercase().as_slice(), b"" | b"0" | b"false" | b"off" | b"no")
    {
        return Err(Error::unsupported("Git tracing"));
    }
    // A plain version query reads early config files, not command parameters
    // or repository settings. It also works after unlinking the current dir.
    let plain_version = matches!(args, [arg] if matches!(arg.as_bytes(), b"version" | b"-v" | b"--version"));
    let mut cwd = match env::current_dir() {
        Ok(cwd) => cwd,
        Err(_) if plain_version => ".".into(),
        Err(e) => return Err(Error::io("get working directory", ".", e)),
    };
    if plain_version {
        crate::trace::early(&cwd, DiscoverOptions::default(), "version")?;
        fori_core::trace::builtin("version", &[]);
        return crate::version::print(out);
    }
    let mut expanded;
    let mut seen = Vec::new();
    let original = args;
    let mut args = args.iter();
    let mut config_args = Vec::new();
    let mut read_advice = false;
    let mut read_lazy = false;
    let mut no_optional_locks = false;
    let mut overrides = Vec::new();
    let mut git_dir = env::var_os("GIT_DIR");
    let mut worktree = None;
    let mut optional_locks = env::var_os("GIT_OPTIONAL_LOCKS").map_or(Ok(true), |v| {
        fori_repo::config_boolean(Some(v.as_bytes())).map_err(|_| {
            Error::invalid(format!("bad boolean environment value '{}' for 'GIT_OPTIONAL_LOCKS'", v.to_string_lossy()))
        })
    });
    let mut pagination = None;
    let mut bare = false;
    let mut exec_path = None;
    let mut no_replace_objects = false;
    let mut shallow_file = None;
    let mut attr_source = None;
    let mut attached_source = None;
    let mut pathspec = fori_repo::PathspecDefaults::default();
    let (name, driver) = loop {
        let Some(arg) = args.next() else {
            crate::help::overview(out)?;
            return Ok(ExitStatus::Failure);
        };
        let name = match arg.as_bytes() {
            b"-v" | b"--version" => b"version".as_slice(),
            b"--help" | b"-h" => b"help",
            other => other,
        };
        let options = DiscoverOptions {
            git_dir: git_dir.as_deref().map(Path::new),
            worktree: worktree.as_deref(),
            overrides: &overrides,
        };
        if matches!(name, b"pack-redundant" | b"whatchanged") && attr_source.is_none() {
            match crate::alias::configured(
                arg,
                args.as_slice(),
                &cwd,
                &options,
                &mut seen,
                crate::alias::Helpers { exec: exec_path.as_deref(), no_replace_objects, no_optional_locks },
            )? {
                Some(crate::alias::Resolution::Done(status)) => return Ok(status),
                Some(crate::alias::Resolution::Expand(words)) => {
                    expanded = words;
                    args = expanded.iter();
                    continue;
                }
                None => (),
            }
        }
        // Early display commands must not look for a parent repository under --bare.
        let display_options = || DiscoverOptions {
            git_dir: options.git_dir.or_else(|| (bare && env::var_os("GIT_DIR").is_none()).then_some(cwd.as_path())),
            ..options
        };
        // Resolve help before an unknown command can run a dashed helper or shell alias.
        if !name.starts_with(b"-") && args.as_slice().first().is_some_and(|arg| arg == "--help") {
            let mut help =
                vec![OsString::from("help"), OsString::from("--exclude-guides"), OsStr::from_bytes(name).to_owned()];
            help.extend(args.skip(1).cloned());
            expanded = help;
            args = expanded.iter();
            continue;
        }
        match name {
            value if value.starts_with(b"--list-cmds=") => {
                let spec = value.strip_prefix(b"--list-cmds=").unwrap_or_default();
                return crate::help::listing::run(out, spec, &cwd, &display_options(), exec_path);
            }
            value if value.starts_with(b"--exec-path=") => {
                exec_path = value.strip_prefix(b"--exec-path=").map(|v| OsStr::from_bytes(v).to_owned());
            }
            b"--shallow-file" if args.as_slice().is_empty() => {
                return global_error("no file given for '--shallow-file' option");
            }
            b"--namespace" if args.as_slice().is_empty() => return global_error("no namespace given for --namespace"),
            b"--namespace" => return Err(Error::unsupported("global option")),
            b"--man-path" | b"--info-path" | b"--html-path" => {
                crate::trace::early(&cwd, options, "_query_")?;
                out.write_all(documentation_dir(name)?.as_os_str().as_bytes())
                    .and_then(|_| out.write_all(b"\n"))
                    .map_err(crate::output_error)?;
                return Ok(ExitStatus::Success);
            }
            b"--exec-path" => {
                crate::trace::early(&cwd, options, "_query_")?;
                let path = executable_dir(exec_path)?;
                out.write_all(path.as_bytes()).and_then(|_| out.write_all(b"\n")).map_err(crate::output_error)?;
                return Ok(ExitStatus::Success);
            }
            value if value == b"--config-env" || value.starts_with(b"--config-env=") => {
                let separate = value == b"--config-env";
                let Some(pair) = value.strip_prefix(b"--config-env=").or_else(|| args.next().map(|a| a.as_bytes()))
                else {
                    return global_error("no config key given for --config-env");
                };
                read_advice |= pair.ends_with(b"=GIT_ADVICE");
                read_lazy |= pair.ends_with(b"=GIT_NO_LAZY_FETCH");
                let setting = config_env(pair, |variable| {
                    // git.c sets these as it consumes options. Use the parsed state, not
                    // process-wide environment mutation, and keep path spellings intact.
                    Ok(match variable {
                        b"GIT_OPTIONAL_LOCKS" if no_optional_locks => Some("0".into()),
                        b"GIT_NO_REPLACE_OBJECTS" if no_replace_objects => Some("1".into()),
                        b"GIT_LITERAL_PATHSPECS" => pathspec.literal.map(|on| if on { "1" } else { "0" }.into()),
                        b"GIT_GLOB_PATHSPECS" if pathspec.glob => Some("1".into()),
                        b"GIT_NOGLOB_PATHSPECS" if pathspec.noglob => Some("1".into()),
                        b"GIT_ICASE_PATHSPECS" if pathspec.icase => Some("1".into()),
                        b"GIT_DIR" => git_dir.clone(),
                        b"GIT_WORK_TREE" => worktree.as_deref().map(|p: &Path| p.as_os_str().to_owned()),
                        b"GIT_EXEC_PATH" => exec_path.clone(),
                        b"GIT_ATTR_SOURCE" => attr_source.clone(),
                        b"GIT_CONFIG_PARAMETERS" if !overrides.is_empty() => {
                            // Reading the quoted list into itself can grow exponentially.
                            if overrides.iter().map(|arg| arg.len()).sum::<usize>() > 1 << 20 {
                                return Err(Error::unsupported("oversized command parameter expansion"));
                            }
                            fori_repo::child_parameters(&overrides)
                        }
                        _ => None,
                    })
                })?;
                if seen.is_empty() {
                    let end = original.len() - args.len();
                    config_args.push(end - 1 - usize::from(separate)..end);
                }
                overrides.push(setting);
            }
            b"-C" => {
                let Some(dir) = args.next() else { return global_error("no directory given for '-C' option") };
                if !dir.is_empty() {
                    cwd = match cwd.join(dir).canonicalize() {
                        Ok(path) if path.is_dir() => path,
                        Ok(_) => return directory_error(dir, &rustix::io::Errno::NOTDIR.into()),
                        Err(e) => return directory_error(dir, &e),
                    };
                }
            }
            b"-c" => {
                let Some(v) = args.next() else { return global_error("-c expects a configuration string") };
                if seen.is_empty() {
                    let end = original.len() - args.len();
                    config_args.push(end - 2..end);
                }
                overrides.push(v.clone());
            }
            b"--shallow-file" => {
                let [file, command, ..] = args.as_slice() else { return Ok(ExitStatus::Usage) };
                match command.as_bytes() {
                    b"unpack-objects" | b"index-pack" if !file.is_empty() => (),
                    b"pack-objects" if file.is_empty() => (),
                    b"rev-list" => (),
                    _ => return Err(Error::unsupported("alternate shallow file")),
                }
                shallow_file = args.next().cloned();
            }
            b"--git-dir" | b"--work-tree" => {
                let Some(value) = args.next() else {
                    return global_error(&format!("no directory given for '{}' option", arg.to_string_lossy()));
                };
                if arg == "--git-dir" {
                    git_dir = Some(value.clone())
                } else {
                    worktree = Some(Path::new(value).to_owned())
                }
            }
            bytes if bytes.starts_with(b"--git-dir=") => {
                git_dir = bytes.strip_prefix(b"--git-dir=").map(|v| OsStr::from_bytes(v).to_owned())
            }
            bytes if bytes.starts_with(b"--work-tree=") => {
                worktree = bytes.strip_prefix(b"--work-tree=").map(|v| Path::new(OsStr::from_bytes(v)).to_owned())
            }
            value if value == b"--attr-source" || value.starts_with(b"--attr-source=") => {
                let Some(tree) = value.strip_prefix(b"--attr-source=").or_else(|| args.next().map(|a| a.as_bytes()))
                else {
                    return global_error("no attribute source given for --attr-source");
                };
                attr_source = Some(OsStr::from_bytes(tree).to_owned());
                // git.c also sets attr.c's explicit tree only for the attached form.
                if value != b"--attr-source" {
                    attached_source.clone_from(&attr_source);
                }
            }
            b"--glob-pathspecs" => pathspec.glob = true,
            b"--noglob-pathspecs" => pathspec.noglob = true,
            b"--icase-pathspecs" => pathspec.icase = true,
            b"--literal-pathspecs" | b"--no-literal-pathspecs" => {
                pathspec.literal = Some(name == b"--literal-pathspecs")
            }
            b"--bare" => bare = true,
            b"--no-advice" | b"--no-lazy-fetch" if cli && seen.is_empty() => {
                use std::os::unix::process::CommandExt;
                let (key, value) =
                    if name == b"--no-advice" { ("GIT_ADVICE", "0") } else { ("GIT_NO_LAZY_FETCH", "1") };
                // Re-enter only the CLI so all native readers and children inherit the override
                // without changing the environment of a multithreaded process.
                if env::var_os(key).as_deref() != Some(OsStr::new(value)) {
                    let exe = env::current_exe().map_err(|e| Error::io("locate executable", "fori", e))?;
                    let mut restart = std::process::Command::new(&exe);
                    let mut start = 0;
                    if (name == b"--no-advice" && read_advice) || (name == b"--no-lazy-fetch" && read_lazy) {
                        // Freeze the whole consumed config prefix in order. Never put
                        // resolved --config-env values on argv, even temporarily.
                        let params = fori_repo::child_parameters(&overrides)
                            .ok_or_else(|| Error::invalid("missing command parameters"))?;
                        restart.env("GIT_CONFIG_PARAMETERS", params);
                        for span in config_args {
                            restart.args(&original[start..span.start]);
                            start = span.end;
                        }
                    }
                    let error = restart.args(&original[start..]).env(key, value).exec();
                    return Err(Error::io("restart", exe, error));
                }
            }
            b"--no-optional-locks" => {
                no_optional_locks = true;
                optional_locks = Ok(false);
            }
            b"--no-replace-objects" => no_replace_objects = true,
            b"--no-pager" | b"-P" => pagination = Some(false),
            b"--paginate" | b"-p" => pagination = Some(true),
            bytes if bytes.starts_with(b"-") => {
                // Do not echo attached values on unknown or unsupported switches.
                if bytes.contains(&b'=') || bytes.starts_with(b"-c") || bytes.starts_with(b"-C") {
                    return Err(Error::unsupported("global option"));
                }
                return global_error(&format!("unknown option: {}", arg.to_string_lossy()));
            }
            b"branch" if matches!(args.as_slice(), [arg] if arg == "-h") => return crate::branch::usage(out),
            name @ (b"update-ref" | b"symbolic-ref") if matches!(args.as_slice(), [arg] if arg == "-h" || arg == "--help-all") =>
            {
                return crate::update_ref::usage(out, name == b"symbolic-ref");
            }
            b"pack-refs" if matches!(args.as_slice(), [arg] if arg == "-h" || arg == "--help-all") => {
                return crate::refs::pack_usage(out, "pack-refs");
            }
            b"tag" if matches!(args.as_slice(), [arg] if arg == "-h" || arg == "--help-all") => {
                return crate::tag::usage(out, args.as_slice().first().is_some_and(|arg| arg == "--help-all"));
            }
            b"show-ref" if matches!(args.as_slice(), [arg] if arg == "-h" || arg == "--help-all") => {
                return crate::show_ref::usage(out, args.as_slice().first().is_some_and(|arg| arg == "--help-all"));
            }
            name @ (b"blame" | b"annotate") if matches!(args.as_slice(), [arg] if arg == "-h" || arg == "--help-all") =>
            {
                return crate::blame::usage::help(
                    out,
                    name,
                    args.as_slice().first().is_some_and(|arg| arg == "--help-all"),
                );
            }
            b"web--browse" if args.as_slice().first().is_some_and(|arg| arg == "-h") => {
                return crate::help::usage(out, name);
            }
            b"web--browse" if matches!(args.as_slice(), [arg] if arg == "--help-all") => {
                return crate::web_browse::usage();
            }
            b"help" if matches!(args.as_slice(), [arg] if arg == "--help-all") => {
                return crate::help::help_usage(out, true);
            }
            b"difftool" if matches!(args.as_slice(), [arg] if arg == "-h" || arg == "--help-all") => {
                return crate::difftool::usage(out, args.as_slice()[0] == "--help-all");
            }
            name if !matches!(name, b"diff" | b"config")
                && matches!(args.as_slice(),[arg] if arg=="-h" || arg=="--help-all")
                && (matches!(name, b"instaweb" | b"quiltimport" | b"request-pull")
                    || crate::help::reserved_usage(name).is_some()
                    || COMMANDS.iter().any(|(key, _)| *key == name)) =>
            {
                // A lone help flag makes repository setup gentle, not optional config validation.
                if crate::help::subcommands::options(name).is_some() {
                    let (config, base) = crate::help::listing::setup(&cwd, &display_options())?;
                    let pager = crate::pager::select(&config, name, args.as_slice(), pagination, &base)?;
                    return crate::pager::run(pager, out, |out| crate::help::usage(out, name));
                }
                return crate::help::usage(out, name);
            }
            name => match COMMANDS.iter().find(|(key, _)| *key == name) {
                Some((_, driver)) => break (name, *driver),
                None if attr_source.is_some() => {
                    return Err(Error::unsupported("attribute source for external command"));
                }
                None => {
                    match crate::alias::resolve(
                        arg,
                        args.as_slice(),
                        &cwd,
                        &options,
                        &mut seen,
                        crate::alias::Helpers { exec: exec_path.as_deref(), no_replace_objects, no_optional_locks },
                    )? {
                        crate::alias::Resolution::Done(status) => return Ok(status),
                        crate::alias::Resolution::Expand(words) => {
                            expanded = words;
                            args = expanded.iter();
                        }
                    }
                }
            },
        }
    };
    if cli
        && !seen.is_empty()
        && !bare
        && git_dir.is_none()
        && worktree.is_none()
        && exec_path.is_none()
        && pagination.is_none()
        && shallow_file.is_none()
        && attr_source.is_none()
        && !no_replace_objects
        && matches!(optional_locks, Ok(true))
        && crate::alias::query(name, args.as_slice())
    {
        return crate::alias::run_query(name, args.as_slice(), &cwd, &overrides);
    }
    let bare_transfer = bare
        && matches!(name, b"fetch" | b"update-server-info")
        && git_dir.is_none()
        && worktree.is_none()
        && env::var_os("GIT_WORK_TREE").is_none();
    if bare_transfer {
        git_dir = Some(cwd.clone().into_os_string());
    }
    let options = DiscoverOptions {
        git_dir: git_dir.as_deref().map(Path::new),
        worktree: worktree.as_deref(),
        overrides: &overrides,
    };
    let trace = |config: &fori_repo::Config, layout: Option<&fori_repo::Layout>, words: &[OsString]| {
        if let Ok(command) = std::str::from_utf8(name) {
            let setup = layout.map(|layout| crate::trace::Setup { layout, cwd: &cwd, explicit: git_dir.as_deref() });
            let lookup = (layout.is_none()
                || matches!(
                    name,
                    b"config" | b"rev-parse" | b"symbolic-ref" | b"branch" | b"tag" | b"show-ref" | b"for-each-ref"
                ))
            .then_some((cwd.as_path(), options));
            crate::trace::begin(config, setup, command, lookup);
            fori_core::trace::builtin(command, words);
        }
    };
    if attr_source.is_some() && !matches!(name, b"check-attr" | b"grep" | b"diff" | b"merge-tree") {
        return Err(Error::refused("--attr-source outside check-attr, diff or merge-tree"));
    }
    if name == b"rev-parse" {
        if let [flag, rest @ ..] = args.as_slice()
            && flag == "--parseopt"
        {
            return crate::rev_parse::parseopt::run(rest, out);
        }
        if crate::rev_parse::early(&cwd, &mut args, out)? {
            return Ok(ExitStatus::Success);
        }
    }
    if exec_path.is_some() && name != b"help" {
        return Err(Error::unsupported("exec-path override for builtin children"));
    }
    let init = matches!(name, b"init" | b"init-db");
    if bare && !init && !bare_transfer {
        return Err(Error::unsupported("global bare repository override"));
    }
    if name == b"config" && pagination.is_none() && std::io::stdout().is_terminal() {
        let Some(auto) = crate::config::auto_pager(args.as_slice())? else { return Ok(ExitStatus::Usage) };
        if !auto {
            pagination = Some(false);
        }
    }
    let select_pager = |config: &fori_repo::Config, args: &[OsString], base: &Path| {
        let mut pager = crate::pager::select(config, name, args, pagination, base)?;
        if name == b"help"
            && let Some(command) = &mut pager
        {
            helper_search(command, &cwd, exec_path.as_deref())?;
        }
        Ok::<_, Error>(pager)
    };
    let standalone = |run: crate::StandaloneDriver, out: &mut dyn Write| {
        let mut config = fori_repo::Config::standalone(&cwd, &overrides)?;
        config.pathspec_defaults = pathspec;
        trace(&config, None, args.as_slice());
        let mut init_args = Vec::new();
        let mut words = args.as_slice();
        let env_tree = env::var_os("GIT_WORK_TREE");
        let tree = worktree.as_deref().or_else(|| env_tree.as_deref().map(Path::new));
        if init && tree.is_some() && (bare || git_dir.is_none()) {
            return Err(crate::init::invalid_worktree());
        }
        if init && bare {
            init_args.push(OsString::from("--bare"));
            init_args.extend_from_slice(words);
            words = &init_args;
        }
        let args = command_args(name, &config, words)?;
        let pager = select_pager(&config, &args, &cwd)?;
        crate::pager::run(pager, out, |out| {
            let mut ctx = Standalone { config, cwd: cwd.clone(), overrides: overrides.clone(), out };
            if init
                && !bare
                && let Some(dir) = git_dir.as_deref()
            {
                return crate::init::explicit(&mut ctx, &args, Some(Path::new(dir)), tree);
            }
            if name == b"help" && exec_path.is_some() {
                return crate::help::standalone_with(&mut ctx, &args, exec_path.as_deref());
            }
            if let Some(result) = crate::help::subcommands::display(ctx.out, name, &args) {
                return result;
            }
            run(&mut ctx, &args)
        })
    };
    // Only exact, read-only forms can use a projection. All options, writes,
    // aliases that expand to a different shape, and non-ASCII keys subject
    // to worktree precomposition keep full configuration.
    Repository::observe_implicit_bare(crate::trace::implicit_bare);
    let discover = || {
        let pager = |k: &[u8]| k == b"core.pager" || k.starts_with(b"pager.") || k.starts_with(b"trace2.");
        match (name, args.as_slice()) {
            (b"config", [op, key])
                if op == "--get" && key.as_bytes().is_ascii() && !key.as_bytes().starts_with(b"-") =>
            {
                let key = key.as_bytes();
                if key.iter().any(u8::is_ascii_uppercase) {
                    return Repository::discover_with(&cwd, &options);
                }
                Repository::discover_for_query(&cwd, &options, &|k| k == key || pager(k))
            }
            (b"rev-parse" | b"symbolic-ref", [arg]) if arg == "HEAD" => {
                Repository::discover_for_query(&cwd, &options, &|k| pager(k) || ref_config(k))
            }
            (b"symbolic-ref", [quiet, head]) if (quiet == "-q" || quiet == "--quiet") && head == "HEAD" => {
                Repository::discover_for_query(&cwd, &options, &|k| pager(k) || ref_config(k))
            }
            (b"rev-parse", [verify, quiet, end, head])
                if verify == "--verify" && quiet == "--quiet" && end == "--end-of-options" && head == "HEAD" =>
            {
                Repository::discover_for_query(&cwd, &options, &|k| pager(k) || ref_config(k))
            }
            (b"rev-parse", words)
                if !words.is_empty()
                    && words.iter().all(|word| {
                        matches!(
                            word.as_bytes(),
                            b"--show-toplevel" | b"--is-bare-repository" | b"--is-inside-work-tree" | b"--show-prefix"
                        )
                    }) =>
            {
                Repository::discover_for_query(&cwd, &options, &|k| {
                    pager(k)
                        || matches!(
                            k,
                            b"color.pager" | b"branch.autosetupmerge" | b"branch.autosetuprebase" | b"push.default"
                        )
                })
            }
            (b"branch" | b"tag" | b"show-ref" | b"for-each-ref", []) => {
                Repository::discover_for_query(&cwd, &options, &|k| pager(k) || ref_config(k))
            }
            _ => Repository::discover_with(&cwd, &options),
        }
    };
    // Mixed commands check write authority after parsing their operation.
    let ref_writer = matches!(name, b"update-ref" | b"commit")
        || (name == b"worktree" && args.as_slice().first().is_some_and(|arg| arg == "add"));
    let supports_ref_dirs = || match (name, args.as_slice()) {
        (b"for-each-ref" | b"show-ref" | b"rev-parse" | b"check-ref-format" | b"add" | b"stage", _) => true,
        (b"refs", [op, ..]) => op == "list" || op == "exists" || op == "verify",
        (b"worktree", [op, ..]) => op == "list",
        (b"symbolic-ref" | b"branch" | b"tag" | b"reflog" | b"config", _) => true,
        _ => false,
    };
    let discover = || match discover() {
        Err(e)
            if matches!(e.reason(), fori_core::Reason::Unsupported(what) if what == "reference storage URI or backend")
                && (ref_writer || supports_ref_dirs()) =>
        {
            let repo = Repository::discover_with_ref_dirs(&cwd, &options)?;
            if ref_writer {
                repo.layout.check_ref_writer()?;
                // Automatic collection must not scan the administrative placeholder instead of the real roots.
                if name == b"commit" && repo.config.boolean("maintenance.auto", true)? {
                    return Err(Error::unsupported("automatic maintenance with alternate reference storage"));
                }
            }
            Ok(repo)
        }
        result => result,
    };
    let diff_help = match (name, args.as_slice()) {
        (b"diff", [arg]) if arg == "-h" || arg == "--help-all" => Some(arg == "--help-all"),
        _ => None,
    };
    let (driver, mut repo) = match driver {
        Needs::Nothing(run) => {
            // A submodule helper can inherit GIT_DIR while giving clone both destination paths.
            let separate_clone = name == b"clone"
                && worktree.is_none()
                && env::var_os("GIT_WORK_TREE").is_none()
                && matches!(args.as_slice(), [no_checkout, separate, admin, end, _, dest]
                    if no_checkout == "--no-checkout" && separate == "--separate-git-dir" && end == "--"
                        && Path::new(admin).is_absolute() && Path::new(dest).is_absolute());
            if !init && !separate_clone && (git_dir.is_some() || worktree.is_some()) {
                return Err(Error::unsupported("explicit repository for standalone command"));
            }
            return standalone(run, out);
        }
        Needs::Repository(run) => match discover() {
            Err(e)
                if crate::cat_file::compat::ENABLED
                    && seen.is_empty()
                    && overrides.is_empty()
                    && matches!(e.reason(), fori_core::Reason::Unsupported(what) if what == "repository extension")
                    && let Some(operation) = crate::cat_file::compat::Operation::parse(name, args.as_slice()) =>
            {
                return operation.read(&cwd, &options, std::io::stdin().lock(), out);
            }
            Err(e) if matches!(e.reason(), fori_core::Reason::Invalid(msg) if msg == "not a git repository") => {
                return Err(Error::invalid(NO_REPOSITORY));
            }
            Err(e) if matches!(e.reason(), fori_core::Reason::Invalid(msg) if msg.starts_with("invalid value for 'extensions.refstorage':")) =>
            {
                eprintln!("error: {e}");
                return Ok(ExitStatus::Fatal);
            }
            result => (run, result?),
        },
        Needs::RepositoryIfThere(run, fallback) => match discover() {
            Ok(repo) => {
                if let Some(all) = diff_help {
                    return crate::help::repository_diff_usage(all);
                }
                (run, repo)
            }
            Err(error)
                if matches!(name, b"config" | b"shortlog" | b"ls-remote")
                    && worktree.is_none()
                    && matches!(error.reason(), fori_core::Reason::Invalid(message) if message == "invalid GIT_DIR") =>
            {
                return standalone(fallback, out);
            }
            Err(error)
                if git_dir.is_none()
                    && worktree.is_none()
                    // Let config set safe.directory using only trusted standalone
                    // sources. Never reuse the rejected repository or its config.
                    && matches!(error.reason(), fori_core::Reason::Invalid(message)
                        if message == "not a git repository" || (name == b"config"
                            && message.starts_with("detected dubious ownership in repository"))) =>
            {
                if let Some(all) = diff_help {
                    return crate::help::no_index_diff_usage(out, all);
                }
                if matches!(name, b"grep" | b"diff")
                    && (attr_source.is_some() || env::var_os("GIT_ATTR_SOURCE").is_some())
                {
                    return Err(Error::invalid("cannot use --attr-source or GIT_ATTR_SOURCE without repo"));
                }
                return standalone(fallback, out);
            }
            Err(error) => return Err(error),
        },
    };
    trace(&repo.config, Some(&repo.layout), args.as_slice());
    // Git git.c:run_builtin normalizes argv after discovery, using the local policy.
    let mut sourced;
    let mut attr_source = attached_source.or(attr_source);
    let diff_source = if name == b"diff" { attr_source.take() } else { None };
    let merge_source = if name == b"merge-tree" { attr_source.take() } else { None };
    let words = if let Some(source) = attr_source {
        if name != b"check-attr" {
            return Err(Error::refused("grep with --attr-source"));
        }
        let mut option = OsString::from("--source=");
        option.push(source);
        sourced = vec![option];
        sourced.extend_from_slice(args.as_slice());
        &sourced[..]
    } else {
        args.as_slice()
    };
    let args = command_args(name, &repo.config, words)?;
    // Git consults use_optional_locks() for status, not for unrelated commands.
    let optional_locks = if name == b"status" { optional_locks? } else { optional_locks.unwrap_or(true) };
    if matches!(name, b"add" | b"stage" | b"rm" | b"mv" | b"status") {
        // mv and rm use git_default_config, not git_color_config.
        crate::validate_advice(&repo.config, repo.layout.config_base(&cwd), !matches!(name, b"mv" | b"rm"))?;
    }
    repo.optional_locks = optional_locks;
    repo.no_replace_objects = no_replace_objects;
    repo.config.pathspec_defaults = pathspec;
    let root = repo.layout.worktree.as_deref().filter(|root| cwd.starts_with(root)).unwrap_or(&cwd);
    let pager = select_pager(&repo.config, &args, root)?;
    let paging = pager.is_some();
    crate::pager::run(pager, out, |out| {
        let mut ctx = Context {
            repo,
            out,
            cwd,
            overrides,
            optional_locks,
            git_dir,
            storage: Default::default(),
            author_env: None,
            paging,
        };
        if name == b"help" && exec_path.is_some() {
            return crate::help::run_with(&mut ctx, &args, exec_path.as_deref());
        }
        if let Some(source) = &merge_source {
            return crate::merge_tree::sourced(&mut ctx, &args, source.as_bytes());
        }
        if let Some(source) = &diff_source {
            return crate::diff_tree::sourced_diff(&mut ctx, &args, source.as_bytes());
        }
        if let Some(file) = shallow_file {
            let path = Some(std::path::Path::new(&file));
            return match name {
                b"unpack-objects" => crate::unpack_objects::run_with_boundary(&mut ctx, &args, path),
                b"index-pack" => crate::index_pack::run_with_boundary(&mut ctx, &args, path),
                b"pack-objects" => crate::pack_objects::run_with_boundary(&mut ctx, &args, true),
                b"rev-list" => crate::rev_list::run_with_boundary(&mut ctx, &args, path),
                _ => Err(Error::unsupported("alternate shallow file")),
            };
        }
        if let Some(result) = crate::help::subcommands::display(ctx.out, name, &args) {
            return result;
        }
        driver(&mut ctx, &args).map_err(|error| match error.reason() {
            fori_core::Reason::Invalid(msg) if msg == crate::effects::index::STALE_PLAN => {
                Error::invalid(format!("index changed during {} preflight", String::from_utf8_lossy(name)))
            }
            _ => error,
        })
    })
}
