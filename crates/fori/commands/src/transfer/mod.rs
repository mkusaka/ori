pub(crate) mod config;
pub(crate) mod diagnostics;
mod helper;
pub(crate) use helper::{Controls, archive as archive_helper};
mod connect;
pub(crate) mod http;
pub(crate) mod local;
pub(crate) mod map;
pub(crate) mod negotiate;
pub(crate) mod promisor;
pub(crate) mod receive;
pub(crate) mod refspec;
pub(crate) mod send;
pub(crate) mod server;
pub(crate) mod shallow;
pub(crate) mod source;
use source::Peer;
pub(crate) mod updates;

use fori_core::{Error, Result};
use fori_net::{
    endpoint::Endpoint,
    process::{Family, Ssh, Version},
    session::Negotiated,
};
use fori_repo::Config;
use std::{env, ffi::OsStr, io, os::unix::ffi::OsStrExt, path::Path};

/// Git transport.c:transport_anonymize_url. Keep userinfo in the
/// configured URL, but not in reflog messages, FETCH_HEAD or reports.
pub(crate) fn anonymize(url: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    use std::borrow::Cow;
    let Some(colon) = url.iter().position(|&b| b == b':') else { return Cow::Borrowed(url) };
    let Some((scheme, tail)) = url.split_at_checked(colon) else { return Cow::Borrowed(url) };
    if scheme.contains(&b'/') {
        return Cow::Borrowed(url);
    }
    if let Some(authority) = tail.strip_prefix(b"://") {
        let host = authority.split(|&b| b == b'/').next().unwrap_or_default();
        if let Some(i) = host.iter().rposition(|&b| b == b'@')
            && let Some(rest) = authority.get(i + 1..)
        {
            return Cow::Owned([scheme, b"://", rest].concat());
        }
    } else if let Some(i) = scheme.iter().rposition(|&b| b == b'@')
        && let Some(rest) = url.get(i + 1..)
    {
        return Cow::Borrowed(rest);
    }
    Cow::Borrowed(url)
}

pub(crate) fn transport_error(e: io::Error) -> Error {
    match e.kind() {
        io::ErrorKind::Unsupported => match e.downcast::<Error>() {
            Ok(error) => error,
            Err(other) => Error::unsupported(other.to_string()),
        },
        _ => e.downcast::<Error>().unwrap_or_else(|e| Error::io("communicate with", "remote", e)),
    }
}

fn user_transport() -> bool {
    env::var_os("GIT_PROTOCOL_FROM_USER").is_none_or(|value| {
        let value = value.as_bytes();
        value == b"1"
            || value.eq_ignore_ascii_case(b"yes")
            || value.eq_ignore_ascii_case(b"true")
            || value.eq_ignore_ascii_case(b"on")
    })
}

pub(super) fn allowed(config: &Config, protocol: &str, from_user: bool) -> Result<bool> {
    if let Some(list) = env::var_os("GIT_ALLOW_PROTOCOL") {
        return Ok(list.as_bytes().split(|&c| c == b':').any(|p| p == protocol.as_bytes()));
    }
    let key = format!("protocol.{protocol}.allow");
    let policy = config.raw(&key).or_else(|| config.raw("protocol.allow"));
    let user = match policy {
        None if protocol == "ext" => return Ok(false),
        None => matches!(protocol, "file" | "fd"),
        Some(Some(value)) if value.eq_ignore_ascii_case(b"always") => false,
        Some(Some(value)) if value.eq_ignore_ascii_case(b"never") => return Ok(false),
        Some(Some(value)) if value.eq_ignore_ascii_case(b"user") => true,
        _ => return Err(Error::invalid("invalid protocol policy")),
    };
    Ok(!user || from_user && user_transport())
}

fn git_proxy(config: &Config, host: &[u8]) -> Result<std::ffi::OsString> {
    if let Some(command) = env::var_os("GIT_PROXY_COMMAND") {
        return Ok(command);
    }
    // Git connect.c:git_proxy_command_options uses the first matching suffix.
    for (_, key, value) in config.entries() {
        if key != b"core.gitproxy" {
            continue;
        }
        let raw = value.ok_or_else(|| Error::invalid("core.gitProxy requires a value"))?;
        let command = if let Some(at) = raw.windows(5).position(|w| w == b" for ") {
            let (program, rest) = raw.split_at(at);
            let suffix = rest.strip_prefix(b" for ").unwrap_or_default();
            if !host.strip_suffix(suffix).is_some_and(|prefix| prefix.is_empty() || prefix.ends_with(b".")) {
                continue;
            }
            program
        } else {
            raw
        };
        if command == b"none" {
            break;
        }
        return Ok(OsStr::from_bytes(command).to_owned());
    }
    Ok(std::ffi::OsString::new())
}

pub(crate) fn authorized_endpoint(config: &Config, url: &[u8]) -> Result<Endpoint> {
    let endpoint = Endpoint::parse_user(url)?;
    if let Endpoint::Helper { name, .. } = &endpoint {
        helper::authorize(config, name)?;
    }
    if !allowed(config, endpoint.protocol(), true)? {
        return Err(Error::invalid(format!("transport '{}' not allowed", endpoint.protocol())));
    }
    Ok(endpoint)
}

pub(crate) fn connection(config: &Config, url: &[u8]) -> Result<(Endpoint, Ssh)> {
    checked_connection(config, None, url)
}

pub(crate) fn check_remote_url(config: &Config, name: &[u8], url: &[u8]) -> Result<Endpoint> {
    checked_connection(config, Some(name), url).map(|(endpoint, _)| endpoint)
}

fn checked_connection(config: &Config, remote: Option<&[u8]>, url: &[u8]) -> Result<(Endpoint, Ssh)> {
    let connection = prepare_connection(config, url)?;
    if matches!(connection.0, Endpoint::Http | Endpoint::Https) {
        http::settings(config, url, remote)?;
    }
    Ok(connection)
}

// HTTP sessions validate their effective proxy in http::open, not a shadowed default here.
pub(crate) fn prepare_connection(config: &Config, url: &[u8]) -> Result<(Endpoint, Ssh)> {
    let mut endpoint = authorized_endpoint(config, url)?;
    match &mut endpoint {
        Endpoint::Git(git) => {
            let proxy = git_proxy(config, git.authority())?;
            let parameters = if proxy.is_empty() { None } else { crate::remote_ext::parameters(config) };
            git.set_proxy(proxy, parameters);
        }
        Endpoint::External { parameters, .. } => *parameters = crate::remote_ext::parameters(config),
        _ => (),
    }
    let setting = |key| config.get(key).map(|bytes| OsStr::from_bytes(bytes).to_owned());
    let ssh = Ssh { command: setting("core.sshCommand"), variant: setting("ssh.variant"), family: None };
    Ok((endpoint, ssh))
}

pub(crate) fn check_url(config: &Config, url: &[u8]) -> Result<()> {
    connection(config, url).map(|_| ())
}

pub(crate) fn version(config: &Config) -> Result<Version> {
    let default = env::var_os("GIT_TEST_PROTOCOL_VERSION").filter(|v| !v.is_empty());
    match config.raw("protocol.version").or_else(|| default.as_deref().map(|v| Some(v.as_bytes()))) {
        Some(Some(b"0")) => Ok(Version::V0),
        Some(Some(b"1")) => Ok(Version::V1),
        Some(Some(b"2")) | None => Ok(Version::V2),
        _ => Err(Error::invalid("invalid protocol version")),
    }
}

pub(crate) fn open_push(
    config: &Config,
    cwd: &Path,
    (alias, url): (Option<&[u8]>, &[u8]),
    receive: Option<&OsStr>,
    (family, thin): (Option<Family>, bool),
    controls: Controls<'_>,
    objects: &Path,
) -> Result<Peer> {
    // send-pack uses git_connect directly, never a configured or URL-selected helper.
    let vcs = match alias {
        Some(name) => config::vcs_url(config, name, url)?,
        None => None,
    };
    let (endpoint, mut ssh) = prepare_connection(config, vcs.as_deref().unwrap_or(url))?;
    ssh.family = family;
    if alias.is_none() && matches!(endpoint, Endpoint::Http | Endpoint::Https | Endpoint::External { .. }) {
        return Err(Error::unsupported("send-pack requires a direct connection"));
    }
    // receive-pack has no v2 service. Only an explicit v1 asks for a greeting.
    let version = if matches!(version(config)?, Version::V1) { Version::V1 } else { Version::V0 };
    if matches!(endpoint, Endpoint::Http | Endpoint::Https) {
        if receive.is_some() {
            return Err(Error::unsupported("custom HTTP receive service"));
        }
        return http::open(config, cwd, (alias, url), version, Some(controls.verbose), family).map(Peer::Wire);
    }
    if let Endpoint::Helper { name, address } = endpoint {
        if receive.is_some() {
            return Err(Error::unsupported("custom service with remote helper"));
        }
        let alias = alias.ok_or_else(|| Error::unsupported("send-pack via helper"))?;
        let quote_high = config.boolean("core.quotepath", true)?;
        let helper = helper::start(cwd, &name, &address, alias, Some(objects), version)?;
        return helper.open(helper::Operation::Push { thin, quote_high }, controls, family, None);
    }
    endpoint.open_push_version(cwd, &ssh, version, receive).map(Peer::Wire).map_err(|error| {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            Error::invalid(INITIAL_CONTACT)
        } else {
            transport_error(error)
        }
    })
}

// RUN_SETUP changes directory only inside the discovered worktree. Keep the
// original cwd for bare repositories and explicit out-of-tree invocations.
pub(crate) fn setup_dir<'a>(layout: &'a fori_repo::Layout, cwd: &'a Path) -> &'a Path {
    layout.worktree.as_deref().filter(|root| cwd.starts_with(root)).unwrap_or(cwd)
}

pub(crate) fn open_remote(config: &Config, cwd: &Path, remote: &config::Remote<'_>) -> Result<Peer> {
    let upload = remote.service(config, b".uploadpack")?;
    open_named(config, cwd, remote, upload, None, None)
}

pub(crate) fn open_named(
    config: &Config,
    cwd: &Path,
    remote: &config::Remote<'_>,
    upload: Option<&OsStr>,
    family: Option<Family>,
    depth: Option<u8>,
) -> Result<Peer> {
    contact(config, cwd, (remote.name, &remote.url), upload, family, depth, Controls::default())?
        .ok_or_else(|| Error::invalid(INITIAL_CONTACT))
}

pub(super) const INITIAL_CONTACT: &str = "Could not read from remote repository.\n\nPlease make sure you have the correct access rights\nand the repository exists.";

pub(crate) fn open_upload(
    config: &Config,
    cwd: &Path,
    url: &[u8],
    upload: Option<&OsStr>,
    family: Option<Family>,
) -> Result<Peer> {
    contact(config, cwd, (url, url), upload, family, None, Controls::default())?
        .ok_or_else(|| Error::invalid(INITIAL_CONTACT))
}

// Git remote.c:guess_remote_head prefers the configured default, then master, then list order.
pub(super) fn guess_head<'a>(config: &Config, matching: impl Iterator<Item = &'a [u8]>) -> Option<&'a [u8]> {
    let default = crate::init::default_branch(config);
    matching
        .filter_map(|name| name.strip_prefix(b"refs/heads/").map(|short| (name, short)))
        .min_by_key(|(_, short)| (*short != default, *short != b"master"))
        .map(|(name, _)| name)
}

pub(super) enum Snapshot<'a> {
    Revision { source: &'a [u8], bare: bool },
    All { bare: bool, skip_tags: bool, config: &'a Config },
    Single { bare: bool, name: Option<&'a [u8]>, no_tags: bool, config: &'a Config },
}

pub(super) enum Request<'a> {
    List,
    Clone { controls: Controls<'a>, snapshot: Option<Snapshot<'a>> },
    Fetch(Controls<'a>, bool),
}

impl<'a> From<Controls<'a>> for Request<'a> {
    fn from(controls: Controls<'a>) -> Self {
        Self::Fetch(controls, false)
    }
}

// None means a child that closed before advertising anything. Unlike a
// preflight error, this counts as an attempted fetch for FETCH_HEAD.
pub(super) fn contact<'a>(
    config: &Config,
    cwd: &Path,
    (alias, url): (&[u8], &[u8]),
    upload: Option<&OsStr>,
    family: Option<Family>,
    depth: Option<u8>,
    request: impl Into<Request<'a>>,
) -> Result<Option<Peer>> {
    let (operation, controls, snapshot) = match request.into() {
        Request::List => (helper::Operation::List, Controls::default(), None),
        Request::Clone { controls, snapshot } => (helper::Operation::Clone, controls, snapshot),
        Request::Fetch(controls, follow_tags) => (helper::Operation::Fetch { follow_tags }, controls, None),
    };
    let vcs = config::vcs_url(config, alias, url)?;
    let (mut endpoint, mut ssh) = prepare_connection(config, vcs.as_deref().unwrap_or(url))?;
    if let Endpoint::Git(git) = &mut endpoint {
        git.verbose = controls.verbose != 0;
    }
    ssh.family = family;
    if let Endpoint::Local(path) = &endpoint {
        let source = cwd.join(path);
        if source::is_bundle(&source) {
            return crate::bundle::Source::open(&source).map(Peer::Bundle).map(Some);
        }
    }
    let version = version(config)?;
    let progress = controls.show_progress();
    let quiet = controls.quiet;
    let wire = |mut peer: Negotiated| {
        peer.set_progress(progress, quiet);
        peer.set_diagnostics(diagnostics::fetch_style(config, url));
        promisor::negotiate(config, &mut peer, None)?;
        Ok(Some(Peer::Wire(peer)))
    };
    if matches!(endpoint, Endpoint::Http | Endpoint::Https) {
        if upload.is_some() {
            return Err(Error::unsupported("custom HTTP upload service"));
        }
        return http::open(config, cwd, (Some(alias), url), version, None, family).and_then(wire);
    }
    if let Endpoint::Helper { name, address } = endpoint {
        if upload.is_some() || depth.is_some() {
            return Err(Error::unsupported("custom service or lazy fetch with remote helper"));
        }
        let helper = helper::start(cwd, &name, &address, alias, None, version)?;
        return match helper.open(operation, controls, family, snapshot)? {
            Peer::Wire(peer) => wire(peer),
            peer => Ok(Some(peer)),
        };
    }
    let result = match (upload, depth) {
        (_, Some(depth)) => endpoint.open_lazy(cwd, &ssh, version, upload, depth),
        (Some(program), None) => endpoint.open_upload(cwd, &ssh, version, program),
        (None, None) => endpoint.open(cwd, &ssh, version),
    };
    match result {
        Ok(peer) => wire(peer),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(None),
        Err(error) => Err(transport_error(error)),
    }
}
