//! Resolve commands only after the builtin lookup misses. Never use a dashed
//! upstream helper as an implementation of a missing builtin.
mod correct;
use crate::ExitStatus;
use fori_core::{Error, Reason, Result, child};
use fori_repo::{Config, DiscoverOptions, Repository};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::Path,
    process::Command,
};

// Git command-list.txt and git.c: names not yet in COMMANDS, plus internal helpers.
const RESERVED: &str = "am annotate apply archimport archive backfill bisect bugreport bundle check-mailmap cherry citool clean column commit-tree credential credential-cache credential-store cvsexportcommit cvsimport cvsserver daemon diagnose diff-pairs difftool fast-export fast-import fetch-pack filter-branch fmt-merge-msg for-each-repo format-patch format-rev gc get-tar-commit-id gui help history hook http-backend http-fetch http-push imap-send instaweb interpret-trailers last-modified ls-tree mailinfo mailsplit maintenance merge-index merge-one-file mergetool mktag mv p4 pack-redundant patch-id pull quiltimport range-diff rebase receive-pack replace replay repo request-pull rm send-email send-pack sh-i18n sh-setup shell shortlog show-branch show-index sparse-checkout stage submodule svn unpack-file update-index update-server-info upload-archive upload-pack url-parse verify-commit verify-tag version whatchanged submodule--helper remote-http remote-https remote-ftp remote-ftps remote-ext remote-fd fsmonitor--daemon init-db merge-ours merge-recursive merge-octopus merge-resolve merge-subtree checkout--worker credential-cache--daemon fsck-objects merge-recursive-ours merge-recursive-theirs pickaxe upload-archive--writer difftool--helper mergetool--lib web--browse gui--askyesno gui--askpass sh-i18n--envsubst";

pub(super) enum Resolution {
    Expand(Vec<OsString>),
    Done(ExitStatus),
}

pub(super) fn visit<'a>(
    config: &'a Config,
    base: &Path,
    wanted: Option<&[u8]>,
    mut item: impl FnMut(&'a [u8], &'a [u8]),
) -> Result<()> {
    for (index, (source, key, value)) in config.entries().enumerate() {
        let Some(raw) = key.strip_prefix(b"alias.") else { continue };
        let (name, exact) = match raw.strip_suffix(b".command") {
            Some(sub) if !sub.is_empty() => (sub, true),
            _ => (raw.strip_prefix(b".").filter(|s| !s.contains(&b'.')).unwrap_or(raw), false),
        };
        if let Some(query) = wanted {
            let matches = if exact { name == query } else { name.eq_ignore_ascii_case(query) };
            if !matches {
                continue;
            }
        }
        let Some(value) = value else {
            eprintln!("error: missing value for '{}'", String::from_utf8_lossy(key));
            if let (Some(path), Some(line)) = (&source.file, config.entry_line(index)) {
                let file = path.strip_prefix(base).unwrap_or(path);
                return Err(Error::invalid(format!("bad config line {line} in file {}", file.display())));
            }
            return Err(Error::invalid("unable to parse command-line config"));
        };
        item(name, value);
    }
    Ok(())
}

pub(super) fn lookup<'a>(config: &'a Config, base: &Path, name: &[u8]) -> Result<Option<&'a [u8]>> {
    // Validate every matching definition even though the last one wins.
    let mut found = None;
    visit(config, base, Some(name), |_, value| found = Some(value))?;
    Ok(found)
}

pub(super) fn words(name: &OsStr, value: &[u8]) -> Result<Vec<OsString>> {
    split(value).map_err(|err| Error::invalid(format!("bad alias.{} string: {err}", name.to_string_lossy())))
}

pub(super) fn suggest_help(name: &OsStr, config: &Config, cwd: &Path) -> Result<Resolution> {
    correct::suggest(name, &[], config, cwd, None)
}

pub(super) fn split(value: &[u8]) -> Result<Vec<OsString>> {
    let mut quote = None;
    let mut args = Vec::new();
    let mut word = Vec::new();
    let mut bytes = value.iter().copied().peekable();
    while let Some(b) = bytes.next() {
        match b {
            b if Some(b) == quote => quote = None,
            b'\'' | b'"' if quote.is_none() => quote = Some(b),
            b'\\' if quote != Some(b'\'') => {
                word.push(bytes.next().ok_or_else(|| Error::invalid("cmdline ends with \\"))?)
            }
            b if b.is_ascii_whitespace() && quote.is_none() => {
                args.push(OsString::from_vec(std::mem::take(&mut word)));
                while bytes.next_if(u8::is_ascii_whitespace).is_some() {}
            }
            _ => word.push(b),
        }
    }
    if quote.is_some() {
        return Err(Error::invalid("unclosed quote"));
    }
    args.push(OsString::from_vec(word));
    Ok(args)
}

fn inherit_config(cmd: &mut Command, overrides: &[OsString]) {
    // Command parameters follow both the numbered environment entries and
    // inherited parameters. Moving them to GIT_CONFIG_COUNT reverses precedence.
    if let Some(parameters) = fori_repo::child_parameters(overrides) {
        cmd.env("GIT_CONFIG_PARAMETERS", parameters);
    }
}

/// Resolver traces precede child execution. Keep writers and commands
/// that can still refuse unsupported options in the original process.
pub(super) fn query(name: &[u8], args: &[OsString]) -> bool {
    name == b"version" || matches!((name, args), (b"check-ref-format", [arg]) if !arg.as_bytes().starts_with(b"-"))
}

pub(super) fn run_query(name: &[u8], args: &[OsString], cwd: &Path, overrides: &[OsString]) -> Result<ExitStatus> {
    let exe = std::env::current_exe().map_err(|e| Error::io("resolve executable", "fori", e))?;
    let mut cmd = Command::new(exe);
    cmd.current_dir(cwd).arg(OsStr::from_bytes(name)).args(args);
    inherit_config(&mut cmd, overrides);
    crate::trace::alias_query();
    let status = child::status(&mut cmd, "git_alias").map_err(|e| Error::io("run", cmd.get_program(), e))?;
    Ok(ExitStatus::Code(u8::try_from(child::exit_code(status)).unwrap_or(128)))
}

// The human GIT_TRACE stream quotes empty arguments and shell punctuation.
// Keep it separate from trace2's machine-readable event and perf streams.
pub(super) fn trace_line<'a>(label: &str, args: impl Iterator<Item = &'a OsStr>) -> Vec<u8> {
    let mut line = format!("trace: {label}:").into_bytes();
    for arg in args {
        let word = arg.as_bytes();
        line.push(b' ');
        if !word.is_empty() && word.iter().all(|c| c.is_ascii_alphanumeric() || b"+,-./:=@_^".contains(c)) {
            line.extend_from_slice(word);
        } else {
            line.push(b'\'');
            for &c in word {
                if matches!(c, b'\'' | b'!') {
                    line.extend_from_slice(&[b'\'', b'\\', c, b'\'']);
                } else {
                    line.push(c);
                }
            }
            line.push(b'\'');
        }
    }
    line.push(b'\n');
    line
}

fn run(cmd: &mut Command, class: &str) -> Result<Option<Resolution>> {
    match child::status(cmd, class) {
        Ok(status) => {
            Ok(Some(Resolution::Done(ExitStatus::Code(u8::try_from(child::exit_code(status)).unwrap_or(128)))))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        // execvp also reports EACCES for an inaccessible PATH directory.
        Err(e) if class == "dashed" && e.kind() == io::ErrorKind::PermissionDenied && !has_helper(cmd) => Ok(None),
        Err(e) => Err(Error::io("run", cmd.get_program(), e)),
    }
}

pub(super) fn dashed_commands(dir: &Path, mode: u32) -> impl Iterator<Item = OsString> + use<> {
    use std::os::unix::fs::PermissionsExt;
    dir.read_dir().into_iter().flatten().flatten().filter_map(move |entry| {
        let file = entry.file_name();
        let name = file.as_bytes().strip_prefix(b"git-")?;
        let metadata = entry.path().metadata().ok()?;
        (metadata.is_file() && metadata.permissions().mode() & mode != 0).then(|| OsStr::from_bytes(name).to_owned())
    })
}

fn has_helper(cmd: &Command) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let path = cmd.get_envs().find_map(|(k, v)| (k == "PATH").then_some(v).flatten());
    let inherited = std::env::var_os("PATH");
    let cwd = cmd.get_current_dir().unwrap_or(Path::new("."));
    std::env::split_paths(path.or(inherited.as_deref()).unwrap_or(OsStr::new("/usr/bin:/bin"))).any(|dir| {
        cwd.join(dir)
            .join(cmd.get_program())
            .metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
}

#[derive(Clone, Copy)]
pub(super) struct Helpers<'a> {
    pub exec: Option<&'a OsStr>,
    pub no_replace_objects: bool,
    pub no_optional_locks: bool,
}
fn helper_path(cmd: &mut Command, env: Helpers<'_>) {
    if env.no_optional_locks {
        cmd.env("GIT_OPTIONAL_LOCKS", "0");
    }
    if env.no_replace_objects {
        cmd.env("GIT_NO_REPLACE_OBJECTS", "1");
    }
    if let Some(dir) = env.exec {
        let mut search = dir.to_owned();
        search.push(":");
        search.push(std::env::var_os("PATH").unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin".into()));
        cmd.env("GIT_EXEC_PATH", dir).env("PATH", search);
    } else {
        child::prepare_path(cmd);
    }
}

pub(super) fn resolve(
    name: &OsStr,
    args: &[OsString],
    cwd: &Path,
    options: &DiscoverOptions<'_>,
    seen: &mut Vec<OsString>,
    exec: Helpers<'_>,
) -> Result<Resolution> {
    let key = name.as_bytes();
    if RESERVED.split_ascii_whitespace().any(|s| s.as_bytes() == key) {
        return Err(Error::refused(key.escape_ascii()));
    }
    if !key.contains(&b'/') && !key.is_empty() {
        // A dashed helper can run before repository discovery validates command config.
        fori_repo::command_config(options.overrides)?;
        let mut dashed = OsString::from("git-");
        dashed.push(name);
        let mut cmd = Command::new(dashed);
        helper_path(&mut cmd, exec);
        inherit_config(&mut cmd, options.overrides);
        if let Some(dir) = options.git_dir {
            cmd.env("GIT_DIR", dir);
        }
        if let Some(tree) = options.worktree {
            cmd.env("GIT_WORK_TREE", tree);
        }
        cmd.current_dir(cwd).args(args);
        crate::trace::early(cwd, *options, "_run_dashed_")?;
        if let Some(done) = run(&mut cmd, "dashed")? {
            return Ok(done);
        }
    }
    if let Some(alias) = resolve_config(name, args, cwd, options, seen, exec, true)? {
        return Ok(alias);
    }
    if let Some(first) = seen.first() {
        let _ = writeln!(
            io::stderr(),
            "expansion of alias '{}' failed; '{}' is not a git command",
            first.to_string_lossy(),
            name.to_string_lossy()
        );
    } else {
        let _ = writeln!(io::stderr(), "git: '{}' is not a git command. See 'git --help'.", name.to_string_lossy());
    }
    Ok(Resolution::Done(ExitStatus::Code(1)))
}

// Deprecated builtins are the sole exception to builtin-first dispatch. Do
// not run a dashed helper when looking up a possible shadowing alias.
pub(super) fn configured(
    name: &OsStr,
    args: &[OsString],
    cwd: &Path,
    options: &DiscoverOptions<'_>,
    seen: &mut Vec<OsString>,
    exec: Helpers<'_>,
) -> Result<Option<Resolution>> {
    resolve_config(name, args, cwd, options, seen, exec, false)
}

fn resolve_config(
    name: &OsStr,
    args: &[OsString],
    cwd: &Path,
    options: &DiscoverOptions<'_>,
    seen: &mut Vec<OsString>,
    exec: Helpers<'_>,
    suggest: bool,
) -> Result<Option<Resolution>> {
    let key = name.as_bytes();
    let repo = match Repository::discover_with(cwd, options) {
        Ok(repo) => Some(repo),
        Err(e) if matches!(e.reason(),Reason::Invalid(msg) if msg=="not a git repository") => None,
        Err(e) => return Err(e),
    };
    let standalone;
    let config = if let Some(repo) = &repo {
        &repo.config
    } else {
        standalone = Config::standalone(cwd, options.overrides)?;
        &standalone
    };
    let Some(value) = lookup(config, cwd, key)? else {
        if suggest && seen.is_empty() {
            seen.push(name.to_owned());
            return correct::suggest(name, args, config, cwd, exec.exec).map(Some);
        }
        return Ok(None);
    };
    if matches!(args,[arg] if arg=="-h") {
        let _ =
            writeln!(io::stderr(), "'{}' is aliased to '{}'", name.to_string_lossy(), String::from_utf8_lossy(value));
    }
    seen.push(name.to_owned());
    if let Some(script) = value.strip_prefix(b"!") {
        let mut cmd = Command::new("/bin/sh");
        let mut body = OsStr::from_bytes(script).to_owned();
        if !args.is_empty() {
            body.push(" \"$@\"");
        }
        cmd.arg("-c").arg(body).arg(OsStr::from_bytes(script)).args(args).current_dir(cwd);
        if let Some(repo) = repo.as_ref() {
            repo.child_env(&mut cmd);
            if let Some(root) = &repo.layout.worktree {
                cmd.current_dir(root);
            }
        }
        if repo.is_none() {
            inherit_config(&mut cmd, options.overrides);
        }
        helper_path(&mut cmd, exec);
        crate::trace::alias(name, cmd.get_args().skip(2), true);
        return run(&mut cmd, "shell_alias")?.map(Some).ok_or_else(|| Error::invalid("cannot run shell alias"));
    }
    let mut expanded = words(name, value)?;
    let mut words = expanded.iter();
    loop {
        match words.next().map(|arg| arg.as_bytes()) {
            Some(b"-p" | b"--paginate") => (),
            Some(b"-c" | b"--config-env") => {
                words.next();
            }
            Some(word) if word.starts_with(b"--config-env=") => (),
            None | Some(b"") => return Err(Error::invalid(format!("empty alias for {}", name.to_string_lossy()))),
            Some(word) if word.starts_with(b"-") => {
                return Err(Error::invalid(format!(
                    "alias '{}' changes environment variables.\nYou can use '!git' in the alias to do this",
                    name.to_string_lossy()
                )));
            }
            Some(word) => {
                if word == key {
                    return Err(Error::invalid(format!("recursive alias: {}", name.to_string_lossy())));
                }
                if let Some(start) = seen.iter().position(|a| a.as_bytes() == word) {
                    let first = seen.first().ok_or_else(|| Error::invalid("empty alias chain"))?;
                    let mut message =
                        format!("alias loop detected: expansion of '{}' does not terminate:", first.to_string_lossy());
                    for (i, a) in seen.iter().enumerate() {
                        message.push_str("\n  ");
                        message.push_str(&a.to_string_lossy());
                        if i == start {
                            message.push_str(" <==");
                        } else if i.saturating_add(1) == seen.len() {
                            message.push_str(" ==>");
                        }
                    }
                    return Err(Error::invalid(message));
                }
                break;
            }
        }
    }
    crate::trace::alias(name, expanded.iter().map(OsString::as_os_str), false);
    expanded.extend_from_slice(args);
    Ok(Some(Resolution::Expand(expanded)))
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_simple_queries_reenter_the_cli() {
        assert!(super::query(b"version", &[]));
        assert!(super::query(b"check-ref-format", &["refs/heads/main".into()]));
        assert!(!super::query(b"show-ref", &["--unknown".into()]));
        assert!(!super::query(b"add", &[".".into()]));
    }

    #[test]
    fn quoted_alias() -> fori_core::Result<()> {
        assert_eq!(super::split(br#"cmd 'one two' a\ b """#)?, ["cmd", "one two", "a b", ""]);
        assert!(super::split(b"cmd '").is_err());
        Ok(())
    }
}
