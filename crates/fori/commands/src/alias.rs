//! Resolve commands only after the builtin lookup misses. Never use a dashed
//! upstream helper as an implementation of a missing builtin.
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

fn lookup<'a>(config: &'a Config, name: &[u8]) -> Result<Option<&'a [u8]>> {
    for (_, key, value) in config.entries().rev() {
        let Some(alias) = key.strip_prefix(b"alias.") else { continue };
        let matches = match alias.strip_suffix(b".command") {
            Some(sub) if !sub.is_empty() => sub == name,
            _ => alias.strip_prefix(b".").unwrap_or(alias).eq_ignore_ascii_case(name),
        };
        if matches {
            return value
                .map(Some)
                .ok_or_else(|| Error::invalid(format!("missing value for '{}'", String::from_utf8_lossy(key))));
        }
    }
    Ok(None)
}

fn split(value: &[u8]) -> Result<Vec<OsString>> {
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

fn inherit_config(cmd: &mut Command, overrides: &[OsString]) -> Result<()> {
    if overrides.is_empty() {
        return Ok(());
    }
    let mut n = std::env::var("GIT_CONFIG_COUNT")
        .unwrap_or_else(|_| "0".into())
        .parse::<usize>()
        .map_err(|_| Error::invalid("invalid GIT_CONFIG_COUNT"))?;
    for arg in overrides {
        let mut split = arg.as_bytes().splitn(2, |&b| b == b'=');
        let key = split.next().unwrap_or_default();
        let value = split.next().unwrap_or(b"true");
        cmd.env(format!("GIT_CONFIG_KEY_{n}"), OsStr::from_bytes(key));
        cmd.env(format!("GIT_CONFIG_VALUE_{n}"), OsStr::from_bytes(value));
        n = n.checked_add(1).ok_or_else(|| Error::invalid("too many config parameters"))?;
    }
    cmd.env("GIT_CONFIG_COUNT", n.to_string());
    Ok(())
}

fn run(cmd: &mut Command) -> Result<Option<Resolution>> {
    match cmd.status() {
        Ok(status) => {
            Ok(Some(Resolution::Done(ExitStatus::Code(u8::try_from(child::exit_code(status)).unwrap_or(128)))))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io("run", cmd.get_program(), e)),
    }
}

fn helper_path(cmd: &mut Command, exec: Option<&OsStr>) {
    if let Some(dir) = exec {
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
    exec: Option<&OsStr>,
) -> Result<Resolution> {
    let key = name.as_bytes();
    if RESERVED.split_ascii_whitespace().any(|s| s.as_bytes() == key) {
        return Err(Error::unsupported("command"));
    }
    if !key.contains(&b'/') && !key.is_empty() {
        let mut dashed = OsString::from("git-");
        dashed.push(name);
        let mut cmd = Command::new(dashed);
        helper_path(&mut cmd, exec);
        inherit_config(&mut cmd, options.overrides)?;
        if let Some(dir) = options.git_dir {
            cmd.env("GIT_DIR", dir);
        }
        if let Some(tree) = options.worktree {
            cmd.env("GIT_WORK_TREE", tree);
        }
        if let Some(done) = run(cmd.current_dir(cwd).args(args))? {
            return Ok(done);
        }
    }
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
    let Some(value) = lookup(config, key)? else {
        let _ = writeln!(io::stderr(), "git: '{}' is not a git command. See 'git --help'.", name.to_string_lossy());
        return Ok(Resolution::Done(ExitStatus::Code(1)));
    };
    if matches!(args,[arg] if arg=="-h") {
        let _ =
            writeln!(io::stderr(), "'{}' is aliased to '{}'", name.to_string_lossy(), String::from_utf8_lossy(value));
    }
    if seen.iter().any(|alias| alias == name) {
        return Err(Error::invalid(format!(
            "alias loop detected: expansion of '{}' does not terminate",
            name.to_string_lossy()
        )));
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
            inherit_config(&mut cmd, options.overrides)?;
        }
        helper_path(&mut cmd, exec);
        return run(&mut cmd)?.ok_or_else(|| Error::invalid("cannot run shell alias"));
    }
    let mut expanded = split(value)?;
    let mut words = expanded.iter();
    loop {
        match words.next().map(|arg| arg.as_bytes()) {
            Some(b"-p" | b"-P" | b"--paginate" | b"--no-pager") => (),
            Some(b"-c") => {
                words.next();
            }
            None | Some(b"") => return Err(Error::invalid("empty alias")),
            Some(word) if word.starts_with(b"-") => return Err(Error::invalid("alias changes environment variables")),
            _ => break,
        }
    }
    expanded.extend_from_slice(args);
    Ok(Resolution::Expand(expanded))
}

#[cfg(test)]
mod tests {
    #[test]
    fn quoted_alias() -> fori_core::Result<()> {
        assert_eq!(super::split(br#"cmd 'one two' a\ b """#)?, ["cmd", "one two", "a b", ""]);
        assert!(super::split(b"cmd '").is_err());
        Ok(())
    }
}
