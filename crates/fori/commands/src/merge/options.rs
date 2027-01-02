use crate::Context;
use fori_core::{Error, Result};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

#[derive(PartialEq, Eq)]
pub(super) enum FastForward {
    Allow,
    Only,
    Never,
}

pub(super) struct Options<'a> {
    pub name: &'a [u8],
    pub other: Vec<&'a [u8]>,
    pub action: Option<&'a [u8]>,
    pub fetched: Option<Vec<u8>>,
    pub ff: FastForward,
    pub commit: bool,
    pub squash: bool,
    pub autostash: bool,
    pub preserve_ignored: bool,
    pub edit: bool,
    pub verify: bool,
    pub verify_signatures: bool,
    pub signoff: bool,
    pub signing: Option<Vec<u8>>,
    pub cleanup: crate::commit::Cleanup,
    pub rerere_auto: Option<bool>,
    pub quiet: bool,
    pub upkeep: Option<crate::commit::Auto>,
    pub stat: bool,
    pub compact: bool,
    pub log: usize,
    pub methods: Vec<&'a [u8]>,
    pub ours: bool,
    pub recursive: bool,
    pub unrelated: bool,
    pub into: Option<&'a [u8]>,
    pub message: Option<Vec<u8>>,
    pub strategy: fori_diff::merge::Options<'a>,
}

const LONG: &[&[u8]] = &[
    b"--abort",
    b"--allow-unrelated-histories",
    b"--autostash",
    b"--cleanup",
    b"--commit",
    b"--compact-summary",
    b"--continue",
    b"--edit",
    b"--ff",
    b"--ff-only",
    b"--file",
    b"--gpg-sign",
    b"--into-name",
    b"--log",
    b"--message",
    b"--overwrite-ignore",
    b"--progress",
    b"--quiet",
    b"--quit",
    b"--rerere-autoupdate",
    b"--signoff",
    b"--squash",
    b"--stat",
    b"--strategy",
    b"--strategy-option",
    b"--summary",
    b"--verbose",
    b"--verify",
    b"--verify-signatures",
];

pub(super) fn branch(ctx: &Context<'_>, head: &[u8]) -> Result<Vec<OsString>> {
    let Some(name) = head.strip_prefix(b"refs/heads/") else { return Ok(Vec::new()) };
    let key = [b"branch.".as_slice(), name, b".mergeoptions"].concat();
    let Some((_, _, raw)) = ctx.repo.config.entries().rev().find(|(_, k, _)| *k == key) else {
        return Ok(Vec::new());
    };
    let key = String::from_utf8_lossy(&key);
    let raw = raw.ok_or_else(|| Error::invalid(format!("missing value for '{key}'")))?;
    let defaults = crate::alias::split(raw).map_err(|e| Error::invalid(format!("Bad {key} string: {e}")))?;
    // The two option lists have separate argument boundaries. Never let a
    // setting consume a positional argument from the command line.
    let mut words = defaults.iter();
    while let Some(arg) = words.next() {
        let (name, value) = crate::options::long_spelling(arg.as_bytes(), LONG)?;
        match name {
            b"-m" | b"--message" | b"-F" | b"--file" | b"--into-name" | b"-s" | b"--strategy" | b"-X"
            | b"--strategy-option" | b"--cleanup"
                if value.is_none() =>
            {
                words.next().ok_or_else(|| Error::invalid("missing branch merge option value"))?;
            }
            b"--" | b"--end-of-options" => return Err(Error::unsupported("branch merge option delimiter")),
            s if !s.starts_with(b"-") => return Err(Error::unsupported("branch merge operand")),
            _ => (),
        }
    }
    Ok(defaults)
}

// Unlike @{upstream}, merge uses every configured source, in order. Map
// them to local names before the ordinary merge path resolves any objects.
pub(super) fn upstream<H: fori_core::HashKind>(
    config: &fori_repo::Config,
    store: &dyn fori_refs::RefStore<H>,
    head: &[u8],
) -> Result<Vec<Vec<u8>>> {
    use crate::for_each_ref::tracking::{FetchMap, local_target};

    let branch = head.strip_prefix(b"refs/heads/").ok_or_else(|| Error::invalid("No current branch."))?;
    let remote = config
        .branch_values(branch, b".remote")
        .next_back()
        .flatten()
        .ok_or_else(|| Error::invalid("No remote for the current branch."))?;
    let mut fetch = FetchMap::default();
    for (name, value) in config.remote_fields(b".fetch") {
        if name == remote {
            fetch.add(value)?;
        }
    }
    let mut targets = Vec::new();
    for source in config.branch_values(branch, b".merge") {
        if targets.len() == 64 {
            return Err(Error::unsupported("more than 64 octopus heads"));
        }
        let source = source.ok_or_else(|| Error::invalid("missing branch merge value"))?;
        let target = match fetch.lookup(source) {
            Some(target) => target,
            None if remote == b"." => local_target(config, store, source)?,
            None => {
                return Err(Error::invalid(format!(
                    "No remote-tracking branch for {} from {}",
                    String::from_utf8_lossy(source),
                    String::from_utf8_lossy(remote)
                )));
            }
        };
        targets.push(target);
    }
    Ok(targets)
}

pub(super) fn parse<'a>(
    ctx: &Context<'_>,
    defaults: &'a [OsString],
    args: &'a [OsString],
    implicit: impl FnOnce() -> Result<&'a [Vec<u8>]>,
) -> Result<Options<'a>> {
    let config = &ctx.repo.config;
    let mut default_to_upstream = true;
    for value in config.all("merge.defaulttoupstream") {
        default_to_upstream = crate::transfer::config::boolean(b"merge.defaulttoupstream", value)?;
    }
    if config.all("merge.suppressdest").any(|value| value.is_none()) {
        return Err(Error::invalid("missing value for 'merge.suppressdest'"));
    }
    // The last spelling wins. Git treats future style names as diffstat,
    // and parses only textual booleans here, not arbitrary integers.
    let setting = config.entries().rev().find(|(_, k, _)| matches!(*k, b"merge.stat" | b"merge.diffstat"));
    let mut compact = matches!(setting, Some((_, _, Some(b"compact"))));
    let mut stat = match setting {
        Some((_, _, Some(value))) => {
            ![b"".as_slice(), b"off", b"false", b"no"].iter().any(|word| value.eq_ignore_ascii_case(word))
        }
        _ => true,
    };
    let mut quiet = false;
    let mut methods = Vec::new();
    let mut ours = false;
    let mut recursive = false;
    let mut log = match config.get("merge.log") {
        None => 0,
        Some(raw) if raw.iter().all(u8::is_ascii_digit) => crate::revision::number(raw)?,
        _ if config.boolean("merge.log", false)? => 20,
        _ => 0,
    };
    // A future fast-forward mode leaves the preceding setting intact.
    let mut ff = FastForward::Allow;
    for value in config.all("merge.ff") {
        match value {
            Some(b"only") => ff = FastForward::Only,
            _ => {
                if let Ok(enabled) = fori_repo::config_boolean(value) {
                    ff = if enabled { FastForward::Allow } else { FastForward::Never };
                }
            }
        }
    }
    let mut autostash = config.boolean("merge.autostash", false)?;
    let mut preserve_ignored = false;
    if let Some(method) = config.get("pull.twohead")
        && !(method == b"ort" && config.boolean("core.sparsecheckout", false)?)
    {
        return Err(Error::unsupported("merge configuration"));
    }
    let mut strategy = super::settings(config)?;
    let mut name = None;
    let mut other = Vec::new();
    let mut commit = None;
    let mut squash = false;
    let mut edit = None;
    let mut verify = true;
    let mut signoff = false;
    let mut signing = config.boolean("commit.gpgsign", false)?.then(Vec::new);
    let mut cleanup = config.get("commit.cleanup").unwrap_or(b"default");
    let mut verify_signatures = config.boolean("merge.verifysignatures", false)?;
    let mut rerere_auto = None;
    let mut unrelated = false;
    let mut into = None;
    let mut message: Option<Vec<u8>> = None;
    let mut options = true;
    let mut args = defaults.iter().chain(args).map(|arg| arg.as_bytes());
    while let Some(arg) = args.next() {
        if !options || arg == b"-" || !arg.starts_with(b"-") {
            if name.is_none() {
                name = Some(arg);
            } else {
                other.push(arg);
            }
            continue;
        }
        let (arg, value) = crate::options::long_spelling(arg, LONG)?;
        if value.is_some()
            && !matches!(
                arg,
                b"--cleanup"
                    | b"--file"
                    | b"--gpg-sign"
                    | b"--into-name"
                    | b"--log"
                    | b"--message"
                    | b"--strategy"
                    | b"--strategy-option"
            )
        {
            return Err(Error::unsupported("merge option value"));
        }
        let mut next = || value.or_else(|| args.next()).ok_or_else(|| Error::invalid("missing option value"));
        match arg {
            b"--" | b"--end-of-options" => options = false,
            b"--ff-only" => ff = FastForward::Only,
            b"--ff" => ff = FastForward::Allow,
            b"--no-ff" => ff = FastForward::Never,
            b"-q" | b"--quiet" => quiet = true,
            b"--no-quiet" => quiet = false,
            b"-n" | b"--no-stat" | b"--no-summary" | b"--no-compact-summary" => stat = false,
            b"--stat" | b"--summary" | b"--compact-summary" => {
                stat = true;
                compact = arg == b"--compact-summary";
            }
            b"--log" => log = value.map(crate::revision::number).transpose()?.unwrap_or(20),
            b"--no-log" => log = 0,
            b"--allow-unrelated-histories" | b"--no-allow-unrelated-histories" => {
                unrelated = arg == b"--allow-unrelated-histories";
            }
            b"--no-commit" => commit = Some(false),
            b"--commit" => commit = Some(true),
            b"--squash" => squash = true,
            b"--no-squash" => squash = false,
            b"--autostash" => autostash = true,
            b"--overwrite-ignore" => preserve_ignored = false,
            b"--no-overwrite-ignore" => preserve_ignored = true,
            b"--no-autostash" => autostash = false,
            b"--no-edit" => edit = Some(false),
            b"--edit" | b"-e" => edit = Some(true),
            b"--signoff" | b"--no-signoff" => signoff = arg == b"--signoff",
            b"--gpg-sign" => signing = Some(value.unwrap_or_default().to_vec()),
            _ if let Some(value) = crate::sequence::signing_option(arg) => signing = value,
            b"--cleanup" => cleanup = next()?,
            b"--no-cleanup" => cleanup = b"default",
            b"--no-verify" => verify = false,
            b"--verify" => verify = true,
            b"--verify-signatures" => verify_signatures = true,
            b"--rerere-autoupdate" => rerere_auto = Some(true),
            b"--no-rerere-autoupdate" => rerere_auto = Some(false),
            b"--no-verify-signatures" => verify_signatures = false,
            b"-v" | b"--verbose" | b"--no-verbose" => quiet = false,
            b"--progress" | b"--no-progress" => (),
            b"--into-name" => into = Some(next()?),
            b"--no-into-name" => into = None,
            b"--no-message" => message = None,
            b"-m" | b"--message" | [b'-', b'm', ..] => {
                let value = match arg.strip_prefix(b"-m") {
                    Some(tail) if !tail.is_empty() => tail,
                    _ => next()?,
                };
                let text = message.get_or_insert_with(Vec::new);
                if !text.is_empty() {
                    text.extend_from_slice(b"\n\n");
                }
                text.extend_from_slice(value);
            }
            b"--file" | [b'-', b'F', ..] => {
                if message.is_some() {
                    return Err(Error::unsupported("combined merge message sources"));
                }
                let value = match arg.strip_prefix(b"-F") {
                    Some(tail) if !tail.is_empty() => tail,
                    _ => next()?,
                };
                let path = ctx.cwd.join(std::ffi::OsStr::from_bytes(value));
                message = Some(std::fs::read(&path).map_err(|e| Error::io("read", path, e))?);
            }
            b"--strategy" | b"-s" => methods.push(next()?),
            b"--no-strategy" => methods.clear(),
            [b'-', b's', tail @ ..] => methods.push(tail),
            b"--strategy-option" | [b'-', b'X', ..] => {
                let value = match arg.strip_prefix(b"-X") {
                    Some(b"") | None => next()?,
                    Some(v) => v,
                };
                match value {
                    b"ours" => strategy.favor = fori_diff::text::merge::Favor::Ours,
                    b"theirs" => strategy.favor = fori_diff::text::merge::Favor::Theirs,
                    b"no-renames" => strategy.renames = None,
                    b"subtree" => strategy.subtree = Some(b""),
                    _ if value.starts_with(b"subtree=") => strategy.subtree = value.strip_prefix(b"subtree="),
                    _ => return Err(Error::unsupported("merge strategy option")),
                }
            }
            _ => return Err(Error::unsupported("merge option")),
        }
    }
    for &method in &methods {
        match method {
            b"ort" => recursive = false,
            b"recursive" => recursive = true,
            b"ours" => ours = true,
            b"subtree" => {
                ff = FastForward::Never;
                strategy.subtree.get_or_insert(b"");
            }
            b"resolve" | b"octopus" => (),
            _ => return Err(Error::unsupported("merge strategy")),
        }
    }
    let name = match name {
        Some(b"-") if other.is_empty() => b"@{-1}".as_slice(),
        Some(name) => name,
        None if !default_to_upstream => {
            return Err(Error::invalid("No commit specified and merge.defaultToUpstream not set."));
        }
        None => {
            let (first, rest) = implicit()?
                .split_first()
                .ok_or_else(|| Error::invalid("No default upstream defined for the current branch."))?;
            other.extend(rest.iter().map(Vec::as_slice));
            first.as_slice()
        }
    };
    let edit = match edit {
        Some(value) => value,
        None if message.is_some() => false,
        None => match std::env::var_os("GIT_MERGE_AUTOEDIT").as_deref().map(OsStrExt::as_bytes) {
            Some(b"true" | b"on" | b"yes" | b"1") => true,
            None | Some(b"false" | b"off" | b"no" | b"0") => false,
            _ => return Err(Error::invalid("bad GIT_MERGE_AUTOEDIT value")),
        },
    };
    if squash && ff == FastForward::Never {
        return Err(Error::invalid("options '--squash' and '--no-ff.' cannot be used together"));
    }
    if squash && commit == Some(true) {
        return Err(Error::invalid("options '--squash' and '--commit.' cannot be used together"));
    }
    if ours {
        if squash {
            return Err(Error::unsupported("squash with ours strategy"));
        }
        ff = FastForward::Never;
    }
    if autostash {
        crate::pull::autostash::check(ctx)?;
    }
    let commit = commit.unwrap_or(!squash);
    Ok(Options {
        upkeep: crate::commit::Auto::settings(ctx)?,
        name,
        other,
        action: None,
        fetched: None,
        ff,
        commit,
        squash,
        autostash,
        preserve_ignored,
        edit,
        verify,
        verify_signatures,
        signoff,
        signing,
        // A conflict needs the requested separator even when a clean merge would not edit.
        cleanup: crate::commit::Cleanup::parse(cleanup, edit || cleanup == b"scissors")?,
        rerere_auto,
        quiet,
        stat,
        compact,
        log,
        methods,
        ours,
        recursive,
        unrelated,
        into,
        message,
        strategy,
    })
}
