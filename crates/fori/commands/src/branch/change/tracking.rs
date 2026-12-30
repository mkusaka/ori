use crate::{Context, ExitStatus, config, for_each_ref::tracking::FetchMap, revision};
use fori_core::{Error, HashKind, Result};
use fori_refs::{RefName, RefStore};
use fori_repo::Config;

#[derive(Default, Copy, Clone, PartialEq)]
pub(crate) enum Mode {
    #[default]
    Auto,
    None,
    Direct,
    Inherit,
    Always,
    Remote,
    Simple,
}

impl Mode {
    fn configured(self, config: &Config) -> Result<Self> {
        if self != Self::Auto {
            return Ok(self);
        }
        let key = "branch.autosetupmerge";
        Ok(match config.get(key) {
            Some(b"always") => Self::Always,
            Some(b"inherit") => Self::Inherit,
            Some(b"simple") => Self::Simple,
            _ if config.boolean(key, true)? => Self::Remote,
            _ => Self::None,
        })
    }
}

pub(crate) enum Tracking {
    Direct { origin: Option<Vec<u8>>, merge: Vec<u8> },
    Inherit(Vec<u8>),
}

fn field<'a>(config: &'a Config, name: &[u8], suffix: &[u8]) -> Option<&'a [u8]> {
    config.branch_values(name, suffix).next_back()?
}

fn mappings<'a>(config: &'a Config, name: &[u8], first_only: bool) -> Result<Option<(&'a [u8], Vec<u8>)>> {
    let mut found: Option<(&[u8], Vec<u8>)> = None;
    let mut ambiguous = Vec::new();
    let mut owners = Vec::new();
    let mut groups = std::collections::BTreeMap::new();
    for (owner, value) in config.remote_fields(b".fetch") {
        groups
            .entry(owner)
            .or_insert_with(|| {
                owners.push(owner);
                FetchMap::new(true)
            })
            .add(value)?;
    }
    for owner in owners {
        let Some(specs) = groups.get(owner) else { continue };
        let Some(expanded) = specs.lookup(name) else { continue };
        RefName::new(&expanded)?;
        // Inheritance only asks whether this is a remote-tracking ref, not who owns it.
        if first_only {
            return Ok(Some((owner, expanded)));
        }
        if let Some((previous, _)) = &found
            && *previous != owner
        {
            if ambiguous.is_empty() {
                ambiguous.push(*previous);
            }
            ambiguous.push(owner);
        }
        found = Some((owner, expanded));
    }
    if !ambiguous.is_empty() {
        let name = String::from_utf8_lossy(name);
        let mut msg = format!("not tracking: ambiguous information for ref '{name}'");
        if config.boolean("advice.ambiguousfetchrefspec", true)? {
            msg.push_str(&format!("\nhint: There are multiple remotes whose fetch refspecs map to the remote\nhint: tracking ref '{name}':"));
            for owner in ambiguous {
                msg.push_str("\nhint:   ");
                msg.push_str(&String::from_utf8_lossy(owner));
            }
            msg.push_str(concat!(
                "\nhint:\nhint: This is typically a configuration error.\nhint:\n",
                "hint: To support setting up tracking branches, ensure that\n",
                "hint: different remotes' fetch refspecs map into different\n",
                "hint: tracking namespaces."
            ));
        }
        return Err(Error::invalid(msg));
    }
    Ok(found)
}

pub(crate) fn plan<H: HashKind>(
    ctx: &Context<'_>,
    name: &[u8],
    start: &[u8],
    requested: Mode,
) -> Result<Option<Tracking>> {
    let config = &ctx.repo.config;
    let mode = requested.configured(config)?;
    if mode == Mode::None {
        return Ok(None);
    }
    let full = revision::resolve::<H>(ctx, start)?.name;
    resolved(config, name, start, requested, full.as_deref())
}

pub(super) fn resolved(
    config: &Config,
    name: &[u8],
    start: &[u8],
    requested: Mode,
    full: Option<&[u8]>,
) -> Result<Option<Tracking>> {
    let mode = requested.configured(config)?;
    if mode == Mode::None {
        return Ok(None);
    }
    let invalid = || {
        Error::invalid(format!(
            "cannot set up tracking information; starting point '{}' is not a branch",
            String::from_utf8_lossy(start)
        ))
    };
    let Some(full) = full else {
        return if requested == Mode::Direct { Err(invalid()) } else { Ok(None) };
    };
    let local = full.strip_prefix(b"refs/heads/");
    if mode == Mode::Inherit {
        if local.is_none() && mappings(config, full, true)?.is_none() {
            return Ok(None);
        }
        return Ok(Some(Tracking::Inherit(local.unwrap_or(full).to_vec())));
    }
    let (origin, merge) = if let Some((remote, merge)) = mappings(config, full, false)? {
        if mode == Mode::Simple && merge.strip_prefix(b"refs/heads/") != Some(name) {
            return Ok(None);
        }
        (Some(remote.to_vec()), merge)
    } else if local.is_some() && matches!(mode, Mode::Direct | Mode::Always) {
        (None, full.to_vec())
    } else if mode == Mode::Direct {
        return Err(invalid());
    } else {
        return Ok(None);
    };
    if origin.is_none() && merge.strip_prefix(b"refs/heads/") == Some(name) {
        eprintln!("warning: not setting branch '{}' as its own upstream", String::from_utf8_lossy(name));
        return Ok(None);
    }
    Ok(Some(Tracking::Direct { origin, merge }))
}

fn locked(ctx: &Context<'_>) {
    let path = ctx.repo.layout.common_dir.join("config");
    eprintln!(
        "error: could not lock config file {}: File exists",
        path.strip_prefix(&ctx.cwd).unwrap_or(&path).display()
    );
}

impl Tracking {
    pub(super) fn warning(&self, config: &Config) -> Option<String> {
        let Self::Inherit(branch) = self else { return None };
        let missing = if config.branch_values(branch, b".remote").next().is_none() {
            "remote"
        } else if config.branch_values(branch, b".merge").next().is_none() {
            "merge configuration"
        } else {
            return None;
        };
        Some(format!(
            "warning: asked to inherit tracking from '{}', but no {missing} is set",
            String::from_utf8_lossy(branch)
        ))
    }

    pub(super) fn check_source(&self, ctx: &Context<'_>, name: &[u8], child: bool) -> Result<()> {
        let Self::Inherit(source) = self else { return Ok(()) };
        let layout = &ctx.repo.layout;
        let fresh = if child {
            fori_repo::Repository::discover_child(&ctx.cwd, &ctx.overrides)?
        } else {
            let options = fori_repo::DiscoverOptions {
                git_dir: Some(&layout.git_dir),
                worktree: layout.worktree.as_deref(),
                overrides: &ctx.overrides,
            };
            fori_repo::Repository::discover_with_ref_dirs(&ctx.cwd, &options)?
        };
        let original = &ctx.repo.config;
        let current = &fresh.config;
        let changed = |branch: &[u8], suffix: &[u8]| {
            !original.branch_values(branch, suffix).eq(current.branch_values(branch, suffix))
        };
        if fresh.layout.ref_dirs() != layout.ref_dirs()
            || fresh.layout.ref_storage != layout.ref_storage
            || fresh.layout.format != layout.format
            || original.raw("branch.autosetupmerge") != current.raw("branch.autosetupmerge")
            || original.raw("branch.autosetuprebase") != current.raw("branch.autosetuprebase")
            || changed(source, b".remote")
            || changed(source, b".merge")
            || changed(name, b".remote")
            || changed(name, b".merge")
            || changed(name, b".rebase")
        {
            return Err(Error::invalid("branch configuration changed during inheritance"));
        }
        Ok(())
    }

    pub(crate) fn install_branch(self, ctx: &mut Context<'_>, name: &[u8], quiet: bool) -> Result<ExitStatus> {
        let config = &ctx.repo.config;
        // Git sets up tracking after publishing the ref. An inherited '.' is an
        // explicit origin, unlike a direct local start with no origin.
        let (origin, merges) = match &self {
            Self::Direct { origin, merge } => (origin.as_deref(), vec![merge.as_slice()]),
            Self::Inherit(branch) => {
                crate::transfer::config::check_services(config, Some(&ctx.repo.layout))?;
                if let Some(warning) = self.warning(config) {
                    eprintln!("{warning}");
                    return Ok(ExitStatus::Success);
                }
                let remote =
                    field(config, branch, b".remote").ok_or_else(|| Error::invalid("missing branch remote"))?;
                (Some(remote), config.branch_values(branch, b".merge").flatten().collect())
            }
        };
        let rebase = match config.get("branch.autosetuprebase") {
            None | Some(b"never") => false,
            Some(b"always") => true,
            Some(b"local") => origin.is_none(),
            Some(b"remote") => origin.is_some(),
            _ => return Err(Error::invalid("invalid branch.autosetuprebase value")),
        };
        if rebase && merges.len() > 1 {
            return Err(Error::invalid(
                "cannot inherit upstream tracking configuration of multiple refs when rebasing is requested",
            ));
        }
        let key = |branch: &[u8], suffix: &[u8]| [b"branch.".as_slice(), branch, suffix].concat();
        let remote = key(name, b".remote");
        let merge = key(name, b".merge");
        let rebase_key = key(name, b".rebase");
        use config::LocalPair::{Append, Check, Single};
        let mut changes = vec![Check(b"branch.autosetuprebase"), Check(b"branch.autosetupmerge")];
        let (source_remote, source_merge);
        if let Self::Inherit(source) = &self {
            source_remote = key(source, b".remote");
            source_merge = key(source, b".merge");
            changes.extend([Check(&source_remote), Check(&source_merge)]);
        }
        let owner = origin.unwrap_or(b".");
        // Keep Git's single unset (including its warning for multiple old values).
        changes.extend([Single(&remote, Some(owner)), Single(&merge, None)]);
        changes.extend(merges.iter().map(|value| Append(&merge, value)));
        if rebase {
            changes.push(Single(&rebase_key, Some(b"true")));
        }
        let friendly = |value: &[u8]| {
            let short = value.strip_prefix(b"refs/heads/").unwrap_or(value);
            match origin {
                Some(remote) => [remote, b"/", short].concat(),
                None => short.to_vec(),
            }
        };
        if let Err(error) = config::set_local_checked(ctx, &changes) {
            if !matches!(error.reason(), fori_core::Reason::Locked(_)) {
                return Err(error);
            }
            locked(ctx);
            eprintln!("error: unable to write upstream branch configuration");
            eprintln!(
                "hint:\nhint: After fixing the error cause you may try to fix up\nhint: the remote tracking information by invoking:"
            );
            if let [value] = merges.as_slice() {
                eprintln!("hint:   git branch --set-upstream-to={}", String::from_utf8_lossy(&friendly(value)));
            } else {
                let local = String::from_utf8_lossy(name);
                eprintln!("hint:   git config --add branch.\"{local}\".remote {}", String::from_utf8_lossy(owner));
                for value in merges {
                    eprintln!("hint:   git config --add branch.\"{local}\".merge {}", String::from_utf8_lossy(value));
                }
            }
            return Ok(ExitStatus::Failure);
        }
        if !quiet {
            let mut msg = [b"branch '".as_slice(), name, b"' set up to track"].concat();
            if let [value] = merges.as_slice() {
                msg.extend_from_slice(b" '");
                msg.extend(friendly(value));
                msg.extend_from_slice(if rebase { b"' by rebasing." } else { b"'." });
            } else {
                msg.push(b':');
                for value in merges {
                    msg.extend_from_slice(b"\n  ");
                    msg.extend(friendly(value));
                }
            }
            ctx.line(&msg)?;
        }
        Ok(ExitStatus::Success)
    }
}

pub(super) fn update<H: HashKind>(
    ctx: &mut Context<'_>,
    store: &dyn RefStore<H>,
    opts: &super::Options<'_>,
) -> Result<ExitStatus> {
    if opts.names.len() > 1 {
        return Err(Error::invalid(if opts.unset {
            "too many arguments to unset upstream"
        } else {
            "too many arguments to set new upstream"
        }));
    }
    let full = match opts.names.first() {
        Some(short) => super::local_name(ctx, store, short)?,
        None => store.resolve(RefName::new(b"HEAD")?)?.name,
    };
    let short = full.strip_prefix(b"refs/heads/").ok_or_else(|| {
        let operation = opts.upstream.map_or_else(
            || "unset upstream of HEAD".to_owned(),
            |target| format!("set upstream of HEAD to {}", String::from_utf8_lossy(target)),
        );
        Error::invalid(format!("could not {operation} when it does not point to any branch"))
    })?;
    if let Some(target) = opts.upstream {
        let advice = ctx.repo.config.boolean("advice.setupstreamfailure", true)?;
        if store.read(RefName::new(&full)?)?.is_none() {
            if opts.names.is_empty() || super::in_use(ctx, store, &full)?.is_some() {
                return Err(Error::invalid(format!("no commit on branch '{}' yet", String::from_utf8_lossy(short))));
            }
            let remote = [b"refs/remotes/".as_slice(), target, b"/", short].concat();
            if let Ok(remote) = RefName::new(&remote)
                && store.read(remote)?.is_some()
            {
                let mut message = "--set-upstream-to takes a single <remote>/<branch> argument".to_owned();
                if advice {
                    message.push_str(&format!("\nhint: Did you mean to use: git branch --set-upstream-to={}/{}?\nhint: Disable this message with \"git config set --global advice.setUpstreamFailure false\"", String::from_utf8_lossy(target), String::from_utf8_lossy(short)));
                }
                return Err(Error::invalid(message));
            }
            return Err(Error::invalid(format!("branch '{}' does not exist", String::from_utf8_lossy(short))));
        }
        let planned = plan::<H>(ctx, short, target, Mode::Direct).map_err(|e| {
            if !matches!(e.reason(), fori_core::Reason::Invalid(msg) if msg == "Needed a single revision") { return e; }
            let mut message = format!("the requested upstream branch '{}' does not exist", String::from_utf8_lossy(target));
            if advice {
                message.push_str(concat!("\nhint:\nhint: If you are planning on basing your work on an upstream\n",
                    "hint: branch that already exists at the remote, you may need to\nhint: run \"git fetch\" to retrieve it.\nhint:\n",
                    "hint: If you are planning to push out a new local branch that\nhint: will track its remote counterpart, you may want to use\n",
                    "hint: \"git push -u\" to set the upstream config as you push.\nhint: Disable this message with \"git config set --global advice.setUpstreamFailure false\""));
            }
            Error::invalid(message)
        })?;
        if let Some(plan) = planned {
            return plan.install_branch(ctx, short, opts.quiet);
        }
    } else {
        if field(&ctx.repo.config, short, b".merge").is_none() {
            return Err(Error::invalid(format!(
                "branch '{}' has no upstream information",
                String::from_utf8_lossy(short)
            )));
        }
        let remote = [b"branch.".as_slice(), short, b".remote"].concat();
        let merge = [b"branch.".as_slice(), short, b".merge"].concat();
        use config::LocalPair::ReplaceAll;
        config::set_local_checked(ctx, &[ReplaceAll(&remote, None), ReplaceAll(&merge, None)]).map_err(|e| {
            if matches!(e.reason(), fori_core::Reason::Locked(_)) {
                locked(ctx);
                Error::invalid(format!("could not unset '{}'", String::from_utf8_lossy(&remote)))
            } else {
                e
            }
        })?;
    }
    Ok(ExitStatus::Success)
}
