//! Select settings for the original repository URL before opening a connection.
use fori_core::{Error, Result};
use fori_net::http_settings::{IpFamily, Settings, Target};
use fori_net::process::Family;
use fori_repo::{Config, config_boolean, config_integer};
use std::{collections::HashMap, env, os::unix::ffi::OsStrExt};

// Git's set_long_from_env uses decimal strtol, not the scaled config grammar.
fn environment_number(name: &str) -> Option<i64> {
    let raw = env::var_os(name)?;
    let value = raw.to_str().and_then(|s| s.trim_ascii_start().parse().ok());
    if value.is_none() {
        eprintln!("warning: failed to parse {name}");
    }
    value
}

pub(crate) fn validate_proxy(proxy: &[u8]) -> Result<()> {
    if proxy.is_empty() || proxy.contains(&b'@') {
        return Ok(());
    }
    let raw = std::str::from_utf8(proxy).map_err(|_| Error::invalid("invalid HTTP proxy"))?;
    if raw.chars().any(char::is_control) || raw.contains(['?', '#']) {
        return Err(Error::invalid("invalid HTTP proxy"));
    }
    let (scheme, rest) = raw.split_once("://").unwrap_or(("http", raw));
    if !matches!(scheme, "http" | "socks4" | "socks4a" | "socks5" | "socks5h" | "https") {
        if !scheme.bytes().all(|b| b.is_ascii_alphabetic()) {
            return Err(Error::invalid("invalid HTTP proxy"));
        }
        return Err(Error::invalid(format!("unsupported proxy scheme '{scheme}'")));
    }
    if let Some((host, path)) = rest.split_once('/')
        && !path.is_empty()
    {
        let reason = if !scheme.starts_with("socks") {
            "only SOCKS proxies support paths"
        } else if host != "localhost" {
            "host must be localhost if a path is present"
        } else {
            return Ok(());
        };
        return Err(Error::invalid(format!("Invalid proxy URL '{raw}': {reason}")));
    }
    Ok(())
}

fn proxy_route(mut proxy: Vec<u8>) -> Result<Vec<u8>> {
    if proxy.is_empty() {
        return Ok(proxy);
    }
    validate_proxy(&proxy)?;
    if !proxy.windows(3).any(|w| w == b"://") {
        proxy = [b"http://".as_slice(), &proxy].concat();
    }
    if proxy.len() > 65536 || proxy.iter().any(u8::is_ascii_control) {
        return Err(Error::invalid("invalid HTTP proxy"));
    }
    if fori_net::http_settings::socks_socket(&proxy).map_err(super::transport_error)?.is_none() {
        let Some(p) = Target::parse(&proxy) else { return Err(Error::unsupported("HTTP proxy scheme")) };
        if p.secure {
            return Err(Error::unsupported("HTTP proxy scheme"));
        }
        if !p.path.is_empty() || proxy.contains(&b'?') || proxy.contains(&b'#') {
            return Err(Error::unsupported("HTTP proxy path"));
        }
    }
    Ok(proxy)
}

// Git interpolates configured paths, not the later GIT_SSL_* overrides.
fn configured_path(path: &[u8]) -> Result<std::borrow::Cow<'_, [u8]>> {
    if !path.starts_with(b"~/") {
        return Ok(path.into());
    }
    if path.len() > 65536 {
        return Err(Error::unsupported("HTTP path length"));
    }
    if !env::var_os("HOME").is_some_and(|home| home.as_bytes().starts_with(b"/")) {
        return Err(Error::invalid("HTTP home-relative path requires an absolute HOME"));
    }
    Ok(Config::expand_path(path)?.into_os_string().into_encoded_bytes().into())
}

pub(crate) fn settings(config: &Config, url: &[u8], remote: Option<&[u8]>) -> Result<Settings> {
    let target = Target::parse(url).ok_or_else(|| Error::invalid("invalid HTTP URL"))?;
    if let Some(user) = target.user
        && let Some((auth, rest)) = std::str::from_utf8(url)
            .ok()
            .and_then(|s| s.split_once("://").map(|(_, rest)| rest))
            .and_then(|s| s.split_once('@'))
        && auth.contains(':')
    {
        let scheme = if target.secure { "https" } else { "http" };
        let message = || format!("URL '{scheme}://{user}:<redacted>@{rest}' uses plaintext credentials");
        match config.get("transfer.credentialsInUrl") {
            Some(b"die") => return Err(Error::invalid(message())),
            Some(b"warn") => eprintln!("warning: {}", message()),
            _ => (),
        }
    }
    if url.len() > 65536 || url.contains(&b'#') || url.contains(&b'?') {
        return Err(Error::unsupported("HTTP URL length, query or fragment"));
    }
    let executable = env::current_exe().and_then(|p| p.canonicalize()).map_err(super::transport_error)?;
    if !executable.with_file_name("fori-http").is_file() {
        return Err(Error::unsupported("HTTP transport helper is not installed"));
    }
    if let Some(smart) = env::var_os("GIT_SMART_HTTP")
        && !config_boolean(Some(smart.as_bytes()))?
    {
        return Err(Error::unsupported("dumb HTTP"));
    }
    let mut prefs = Settings::default();
    let mut tls = fori_net::http_settings::Tls::default();
    let mut best = HashMap::new();
    let mut proxy = None;
    let remote_value = |suffix: &[u8]| -> Result<Option<&[u8]>> {
        let Some(remote) = remote else { return Ok(None) };
        let mut selected = None;
        for (name, value) in config.remote_fields(suffix) {
            if name == remote {
                selected = Some(value.ok_or_else(|| Error::invalid("remote proxy setting needs a value"))?);
            }
        }
        Ok(selected)
    };
    let remote_proxy = remote_value(b".proxy")?;
    let remote_method = remote_value(b".proxyauthmethod")?;
    let mut proxy_method = None;
    let mut wildcard = None;
    let mut agent = None;
    let mut retain_session = true;
    let mut cert_type = None;
    let mut key_type = None;
    let mut protected = false;
    for (_, key, value) in config.entries() {
        let Some(rest) = key.strip_prefix(b"http.") else { continue };
        let mut parts = rest.rsplitn(2, |&c| c == b'.');
        let Some(name) = parts.next() else { continue };
        let score = if let Some(scope) = parts.next() {
            let Some(score) = target.score(scope) else { continue };
            score
        } else {
            (0, 0, false)
        };
        if best.get(name).is_some_and(|&prev| prev > score) {
            continue;
        }
        best.insert(name, score);
        let required = || value.ok_or_else(|| Error::invalid("HTTP setting needs a value"));
        let number = || {
            fori_repo::checked_config_integer(value.unwrap_or_default())
                .and_then(|n| i32::try_from(n).map_err(|_| fori_repo::ConfigNumberError::OutOfRange))
                .map_err(|why| {
                    let name = String::from_utf8_lossy(name);
                    Error::invalid(format!("bad numeric config value for 'http.{name}': {}", why.reason()))
                })
        };
        match name {
            b"followredirects" => {
                prefs.follow = match value {
                    Some(v) if v.eq_ignore_ascii_case(b"initial") => 1,
                    _ if config_boolean(value)? => 2,
                    _ => 0,
                }
            }
            // One serial RPC slot meets every positive ceiling; Git defaults nonpositive ceilings.
            b"maxrequests" => {
                number()?;
            }
            b"minsessions" => retain_session = number()? > 0,
            b"maxretries" => prefs.retry.attempts = number()?.max(0) as u32,
            b"retryafter" => prefs.retry.after = number()?.max(0) as u32,
            b"maxretrytime" => prefs.retry.limit = number()?.max(0) as u32,
            b"retrystatuscodes" => prefs.retry.status_codes(required()?),
            b"postbuffer" => prefs.post_buffer = config_integer(required()?)?.max(65520) as u64,
            b"useragent" => agent = Some(required()?),
            b"extraheader" => {
                let line = required()?;
                if line.is_empty() {
                    prefs.headers.clear();
                    continue;
                }
                let key = line.split(|&b| b == b':').next().unwrap_or_default();
                if key.is_empty()
                    || key == line
                    || line.iter().any(|b| b.is_ascii_control() && *b != b'\t')
                    || line.len() > 65536
                    || prefs.headers.len() >= 128
                {
                    return Err(Error::invalid("invalid HTTP header"));
                }
                if [b"host".as_slice(), b"transfer-encoding", b"content-length", b"proxy-authorization"]
                    .iter()
                    .any(|name| key.eq_ignore_ascii_case(name))
                {
                    return Err(Error::unsupported("HTTP routing or framing header"));
                }
                prefs.headers.push(line.to_vec());
            }
            b"cookiefile" => {
                let value = configured_path(required()?)?;
                if value.as_ref() == b"-" || value.starts_with(b"~") || value.len() > 65536 {
                    return Err(Error::unsupported("HTTP cookie path"));
                }
                prefs.cookie_file = value.into_owned();
            }
            b"savecookies" => prefs.save_cookies = config_boolean(value)?,
            b"keepaliveidle" => prefs.keep_alive[0] = number()?.into(),
            b"keepaliveinterval" => prefs.keep_alive[1] = number()?.into(),
            b"keepalivecount" => prefs.keep_alive[2] = number()?.into(),
            b"lowspeedlimit" => prefs.speed = number()?.max(0) as u64,
            b"lowspeedtime" => prefs.seconds = number()?.max(0) as u64,
            b"proactiveauth" => {
                prefs.proactive = match required()? {
                    b"basic" => Some(true),
                    b"auto" => Some(false),
                    b"none" => None,
                    _ => return Err(Error::unsupported("HTTP proactive authentication scheme")),
                }
            }
            b"emptyauth" if value.is_some_and(|v| v.eq_ignore_ascii_case(b"auto")) => {
                return Err(Error::unsupported("automatic HTTP Negotiate authentication"));
            }
            b"emptyauth" if !config_boolean(value)? => (),
            b"curloptresolve" => resolve(&target, required()?, &mut prefs.resolve, &mut wildcard)?,
            b"proxy" => proxy = Some(required()?),
            b"proxyauthmethod" => proxy_method = Some(required()?),
            b"version" if value == Some(b"HTTP/1.1") => tls.http2 = false,
            b"version" if value == Some(b"HTTP/2") && target.secure => tls.http2 = true,
            b"receivepack" | b"uploadpack" | b"getanyfile" | b"maxrequestbuffer" => (),
            b"sslverify" => tls.verify = config_boolean(value)?,
            b"sslcerttype" => cert_type = Some(required()?),
            b"sslkeytype" => key_type = Some(required()?),
            b"sslcertpasswordprotected" => {
                protected =
                    config_boolean(value).map_err(|_| Error::invalid("invalid http.sslCertPasswordProtected"))?;
            }
            b"sslcainfo" | b"sslcapath" | b"sslcert" | b"sslkey" => {
                tls.set(name, Some(&configured_path(required()?)?))?;
            }
            n if n.starts_with(b"ssl") => tls.set(n, value)?,
            _ => return Err(Error::unsupported(format!("http.{}", String::from_utf8_lossy(name)))),
        }
    }
    if !retain_session {
        return Err(Error::unsupported("nonpositive http.minSessions"));
    }
    let override_agent = env::var_os("GIT_HTTP_USER_AGENT");
    if let Some(value) = override_agent.as_deref().map(OsStrExt::as_bytes).or(agent)
        && !value.is_empty()
        && !prefs.headers.iter().any(|h| h.get(..11).is_some_and(|k| k.eq_ignore_ascii_case(b"user-agent:")))
    {
        if value.iter().any(u8::is_ascii_control) || value.len() > 65536 - 12 || prefs.headers.len() >= 128 {
            return Err(Error::invalid("invalid HTTP user agent"));
        }
        prefs.headers.push([b"User-Agent: ", value].concat());
    }
    prefs.resolve = prefs.resolve.or(wildcard);
    prefs.original_only =
        prefs.follow != 0 && !super::allowed(config, if target.secure { "https" } else { "http" }, false)?;
    for (name, setting) in [
        ("GIT_HTTP_MAX_RETRIES", &mut prefs.retry.attempts),
        ("GIT_HTTP_RETRY_AFTER", &mut prefs.retry.after),
        ("GIT_HTTP_MAX_RETRY_TIME", &mut prefs.retry.limit),
    ] {
        if let Some(value) = environment_number(name) {
            *setting = u32::try_from(value.max(0)).map_err(|_| Error::invalid("invalid HTTP retry setting"))?;
        }
    }
    if let Some(value) = env::var_os("GIT_HTTP_RETRY_STATUS_CODES") {
        prefs.retry.status_codes(value.as_bytes());
    }
    for (name, setting) in
        [("GIT_HTTP_LOW_SPEED_LIMIT", &mut prefs.speed), ("GIT_HTTP_LOW_SPEED_TIME", &mut prefs.seconds)]
    {
        if let Some(value) = environment_number(name) {
            *setting = value.max(0) as u64;
        }
    }
    for (name, setting) in fori_net::http_settings::keepalive::KEYS.into_iter().zip(&mut prefs.keep_alive) {
        if let Some(value) = environment_number(name) {
            *setting = value;
        }
    }
    if prefs.seconds > u64::from(u32::MAX) {
        return Err(Error::invalid("invalid HTTP low speed time"));
    }
    if protected {
        return Err(Error::unsupported("http.sslCertPasswordProtected"));
    }
    // The TLS worker reads only unencrypted PEM. Environment overrides are checked below.
    for (setting, variable, value) in
        [("http.sslCertType", "GIT_SSL_CERT_TYPE", cert_type), ("http.sslKeyType", "GIT_SSL_KEY_TYPE", key_type)]
    {
        if value.is_some_and(|v| !v.eq_ignore_ascii_case(b"PEM")) && env::var_os(variable).is_none() {
            return Err(Error::unsupported(setting));
        }
    }
    tls.environment()?;
    if target.secure || prefs.follow != 0 && super::allowed(config, "https", false)? {
        let installed = executable.with_file_name("fori-tls").is_file();
        if target.secure && !installed {
            return Err(Error::unsupported("TLS transport helper is not installed"));
        }
        if installed {
            prefs.tls = Some(tls);
        }
    }
    // Git http_init applies the named remote after URL matching. Empty means direct.
    let configured = remote_proxy.or(proxy);
    let mut from_env = if configured.is_none() { target.proxy_env() } else { None };
    // Git fixes an explicitly selected route (even empty). Only an unset route can change on upgrade.
    if !target.secure && prefs.follow != 0 && configured.is_none() && from_env.is_none() {
        from_env = Target::proxy_env_for(true);
        prefs.upgrade_proxy = from_env.as_ref().is_some_and(|route| !route.is_empty());
    }
    let route = configured.or(from_env.as_deref());
    let method = env::var_os("GIT_HTTP_PROXY_AUTHMETHOD");
    if prefs.upgrade_proxy || target.bypass() {
        prefs.bypassed = route.is_some_and(|value| !value.is_empty());
        // An unused proxy must neither prompt nor break direct access. Keep only a safe fallback.
        if prefs.follow != 0
            && let Some(value) = route
            && value.len() <= 65536
            && !value.contains(&b'@')
            && method.as_deref().is_none_or(|v| v.as_bytes().eq_ignore_ascii_case(b"basic"))
            && let Ok(proxy) = proxy_route(value.to_vec())
            && proxy.starts_with(b"http://")
        {
            prefs.proxy = proxy;
        }
    } else {
        prefs.proxy = proxy_route(configured.map(<[u8]>::to_vec).or(from_env).unwrap_or_default())?;
    }
    // Validate only the winning method, before prompting for proxy credentials.
    let method = method.filter(|_| !prefs.proxy.is_empty());
    if method
        .as_deref()
        .map(OsStrExt::as_bytes)
        .or(remote_method)
        .or(proxy_method)
        .is_some_and(|v| !v.eq_ignore_ascii_case(b"basic"))
    {
        return Err(Error::unsupported("HTTP proxy authentication method"));
    }
    Ok(prefs)
}

fn resolve(
    target: &Target<'_>,
    value: &[u8],
    exact: &mut Option<std::net::IpAddr>,
    wildcard: &mut Option<std::net::IpAddr>,
) -> Result<()> {
    let bad = || Error::unsupported("HTTP resolve entry (expected host:port:address)");
    let line = std::str::from_utf8(value).map_err(|_| bad())?;
    if line.is_empty() {
        *exact = None;
        *wildcard = None;
        return Ok(());
    }
    let remove = line.starts_with('-');
    let line = line.strip_prefix(['-', '+']).unwrap_or(line);
    let (host, rest) = if line.starts_with('[') {
        let end = line.find("]:").ok_or_else(bad)?;
        (&line[..=end], &line[end + 2..])
    } else {
        line.split_once(':').ok_or_else(bad)?
    };
    let (port, address) = rest.split_once(':').map_or((rest, None), |(p, a)| (p, Some(a)));
    let port = port.parse::<u16>().map_err(|_| bad())?;
    if host.is_empty() || remove == address.is_some() {
        return Err(bad());
    }
    if port == target.port && (host == "*" || target.host.eq_ignore_ascii_case(host)) {
        let slot = if host == "*" { wildcard } else { exact };
        *slot = address
            .map(|s| s.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(s).parse().map_err(|_| bad()))
            .transpose()?;
    }
    Ok(())
}

pub(super) fn open(
    config: &Config,
    cwd: &std::path::Path,
    (remote, url): (Option<&[u8]>, &[u8]),
    version: fori_net::process::Version,
    push: Option<u8>,
    family: Option<Family>,
) -> Result<fori_net::session::Negotiated> {
    let mut options = with_credentials(config, cwd, url, settings(config, url, remote)?)?;
    options.family = match family {
        Some(Family::V4) => IpFamily::V4,
        Some(Family::V6) => IpFamily::V6,
        None => IpFamily::All,
    };
    options.report_post = push.is_some_and(|verbosity| verbosity >= 2);
    let mut peer = fori_net::session::Negotiated::http(cwd, &super::anonymize(url), version, push.is_some(), options)
        .map_err(super::transport_error)?;
    if push.is_none()
        && let Some(protocols) = config.get("fetch.uriprotocols")
        && let Some(root) = crate::clone::bundles::origin(url)
        && let Some(scheme) = root.split(|&b| b == b':').next()
        && protocols.split(|&b| b == b',').any(|s| s == scheme)
        && super::allowed(config, if scheme == b"https" { "https" } else { "http" }, false)?
    {
        peer.enable_packfile_uris(&[root, b"/"].concat());
    }
    Ok(peer)
}

pub(crate) fn authenticated(config: &Config, cwd: &std::path::Path, url: &[u8]) -> Result<Settings> {
    with_credentials(config, cwd, url, settings(config, url, None)?)
}

pub(crate) fn with_credentials(
    config: &Config,
    cwd: &std::path::Path,
    url: &[u8],
    mut options: Settings,
) -> Result<Settings> {
    options.credentials = Some(crate::credential::http_login(config, cwd, url)?);
    if options.proxy.contains(&b'@') {
        let mut proxy = crate::credential::http_login(config, cwd, &options.proxy)?;
        options.proxy_login = proxy.fill(b"Basic").map_err(super::transport_error)?;
        options.proxy = super::anonymize(&options.proxy).into_owned();
    }
    Ok(options)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn proxy_path_and_scheme() {
        assert!(validate_proxy(b"localhost/path").is_err());
        assert!(validate_proxy(b"socks4://127.0.0.1/path").is_err());
        assert!(validate_proxy(b"htpp://localhost").is_err());
        assert!(validate_proxy(b"socks4://localhost/path").is_ok());
    }
    #[test]
    fn resolve_matching_entries() -> Result<()> {
        let Some(url) = Target::parse(b"https://example.org/repo") else { panic!("URL") };
        let (mut exact, mut wildcard) = (None, None);
        for entry in ["+EXAMPLE.org:443:[::1]", "*:443:127.0.0.1", "example.org:80:127.0.0.2"] {
            resolve(&url, entry.as_bytes(), &mut exact, &mut wildcard)?;
        }
        assert_eq!(exact.or(wildcard), Some(std::net::Ipv6Addr::LOCALHOST.into()));
        resolve(&url, b"-example.org:443", &mut exact, &mut wildcard)?;
        assert_eq!(exact.or(wildcard), Some(std::net::Ipv4Addr::LOCALHOST.into()));
        resolve(&url, b"", &mut exact, &mut wildcard)?;
        assert_eq!(exact.or(wildcard), None);
        Ok(())
    }

    #[test]
    fn host_and_path_boundaries() {
        let Some(url) = Target::parse(b"http://git.example.org:80/foo/bar") else { panic!("URL") };
        assert!(url.score(b"http://*.example.org/foo").is_some());
        assert!(url.score(b"http://GIT.example.org/fo").is_none());
        assert!(url.score(b"http://*.org/foo").is_none());
        assert!(url.score(b"http://git.example.org:81/foo").is_none());
    }
}
