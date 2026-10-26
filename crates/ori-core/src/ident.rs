//! Commit/tag identity parsing and environment/config-based identity creation.

use std::time::{SystemTime, UNIX_EPOCH};

use crate::date::{Date, parse_with_tz, timezone_offset};
use crate::{Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdentityRole {
    Author,
    Committer,
}

impl IdentityRole {
    fn label(self) -> &'static str {
        match self {
            Self::Author => "AUTHOR",
            Self::Committer => "COMMITTER",
        }
    }
    fn title(self) -> &'static str {
        match self {
            Self::Author => "Author",
            Self::Committer => "Committer",
        }
    }
    fn config_prefix(self) -> &'static str {
        match self {
            Self::Author => "author",
            Self::Committer => "committer",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    /// Identity name bytes as stored in an object.
    pub name: Vec<u8>,
    /// Email bytes as stored in an object, without surrounding angle brackets.
    pub email: Vec<u8>,
    pub date: Date,
}

impl Identity {
    pub fn new(name: impl Into<Vec<u8>>, email: impl Into<Vec<u8>>, date: Date) -> Self {
        Self {
            name: name.into(),
            email: email.into(),
            date,
        }
    }

    /// Encode `Name <email> <epoch> <±HHMM>` exactly as a Git identity line.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut result = Vec::with_capacity(self.name.len() + self.email.len() + 32);
        result.extend_from_slice(&self.name);
        result.extend_from_slice(b" <");
        result.extend_from_slice(&self.email);
        result.extend_from_slice(b"> ");
        result.extend_from_slice(self.date.timestamp.to_string().as_bytes());
        result.push(b' ');
        result.extend_from_slice(format_offset(self.date.offset_minutes).as_bytes());
        result
    }

    pub fn to_string_lossy(&self) -> String {
        String::from_utf8_lossy(&self.to_bytes()).into_owned()
    }
}

/// Parse a Git identity header from arbitrary bytes. The parser deliberately
/// uses the final two space-delimited fields for timestamp/zone and tolerates
/// surrounding identity "crud" (`<>` and whitespace), as Git does.
pub fn parse_identity(input: &[u8]) -> Result<Identity> {
    let line = trim_ascii(input);
    let (prefix, zone) = split_last_field(line).ok_or_else(|| Error::fatal("invalid identity"))?;
    let (prefix, epoch) =
        split_last_field(prefix).ok_or_else(|| Error::fatal("invalid identity"))?;
    let timestamp = std::str::from_utf8(epoch)
        .ok()
        .and_then(|value| value.parse::<i64>().ok())
        .ok_or_else(|| Error::fatal("invalid identity"))?;
    let offset = parse_offset(zone).ok_or_else(|| Error::fatal("invalid identity"))?;

    let open = prefix
        .iter()
        .position(|byte| *byte == b'<')
        .ok_or_else(|| Error::fatal("invalid identity"))?;
    let close = prefix
        .iter()
        .rposition(|byte| *byte == b'>')
        .filter(|close| *close > open)
        .ok_or_else(|| Error::fatal("invalid identity"))?;
    let name = strip_crud(&prefix[..open]).to_vec();
    let email = strip_crud(&prefix[open + 1..close]).to_vec();
    Ok(Identity {
        name,
        email,
        date: Date::new(timestamp, offset),
    })
}

/// Resolve a Git author or committer using injected lookups. The environment
/// closure is queried by variable name and the config closure by Git key, so
/// this module does not depend on a concrete config implementation.
pub fn build_identity<E, C, H>(
    role: IdentityRole,
    environment: E,
    config: C,
    hostname: H,
) -> Result<Identity>
where
    E: Fn(&str) -> Option<String>,
    C: Fn(&str) -> Option<String>,
    H: Fn() -> Option<String>,
{
    build_identity_with_config_only(role, environment, config, hostname, true)
}

pub fn build_reflog_identity<E, C, H>(
    role: IdentityRole,
    environment: E,
    config: C,
    hostname: H,
) -> Result<Identity>
where
    E: Fn(&str) -> Option<String>,
    C: Fn(&str) -> Option<String>,
    H: Fn() -> Option<String>,
{
    build_identity_with_config_only(role, environment, config, hostname, false)
}

fn build_identity_with_config_only<E, C, H>(
    role: IdentityRole,
    environment: E,
    config: C,
    hostname: H,
    honor_config_only: bool,
) -> Result<Identity>
where
    E: Fn(&str) -> Option<String>,
    C: Fn(&str) -> Option<String>,
    H: Fn() -> Option<String>,
{
    let label = role.label();
    let prefix = role.config_prefix();
    let env_value = |suffix: &str| environment(&format!("GIT_{label}_{suffix}"));
    let config_value = |key: &str| config(key).filter(|value| !value.is_empty());

    let name = env_value("NAME")
        .or_else(|| config_value(&format!("{prefix}.name")))
        .or_else(|| config_value("user.name"))
        .or_else(|| environment("USER"))
        .or_else(|| environment("USERNAME"))
        .map(|value| sanitize(&value));

    let environment_email = env_value("EMAIL");
    let explicit_email = environment_email.is_some();
    let use_config_only = honor_config_only
        && config("user.useConfigOnly").is_some_and(|value| value.eq_ignore_ascii_case("true"));
    let mut email = environment_email
        .or_else(|| config_value(&format!("{prefix}.email")))
        .or_else(|| config_value("user.email"))
        .or_else(|| (!use_config_only).then(|| environment("EMAIL")).flatten())
        .map(|value| sanitize(&value));
    if email.as_ref().is_none_or(Vec::is_empty) && !explicit_email && !use_config_only {
        let login = environment("USER")
            .or_else(|| environment("USERNAME"))
            .or_else(|| {
                name.as_ref()
                    .map(|name| String::from_utf8_lossy(name).into_owned())
            });
        if let (Some(login), Some(host)) = (login, hostname()) {
            let local_name = login.split_whitespace().next().unwrap_or_default();
            let host = host.trim().trim_matches(['<', '>']);
            if !local_name.is_empty() && !host.is_empty() {
                email = Some(format!("{local_name}@{host}").into_bytes());
            }
        }
    }

    let Some(name) = name.filter(|value| !value.is_empty()) else {
        let Some(email) = email.as_deref() else {
            return Err(identity_unknown(role));
        };
        return Err(Error::fatal(format!(
            "empty ident name (for <{}>) not allowed",
            String::from_utf8_lossy(email)
        )));
    };
    let Some(email) = email else {
        return Err(identity_unknown(role));
    };

    let date_text = env_value("DATE");
    let date = if let Some(date) = date_text {
        parse_with_tz(
            &date,
            &std::env::var("TZ").unwrap_or_else(|_| "UTC".to_owned()),
        )
        .map_err(|_| Error::fatal(format!("invalid date format: {date}")))?
    } else {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| i64::try_from(duration.as_secs()).unwrap_or(i64::MAX))
            .unwrap_or(0);
        let tz = std::env::var("TZ").unwrap_or_else(|_| "UTC".to_owned());
        Date::new(timestamp, timezone_offset(&tz, timestamp))
    };
    Ok(Identity { name, email, date })
}

fn identity_unknown(role: IdentityRole) -> Error {
    Error::Exit(
        128,
        format!(
            "{} identity unknown\n\n*** Please tell me who you are.\n\nRun\n\n  git config --global user.email \"you@example.com\"\n  git config --global user.name \"Your Name\"\n\nto set your account's default identity.\nOmit --global to set the identity only in this repository.\n\nfatal: no email was given and auto-detection is disabled",
            role.title()
        ),
    )
}

fn sanitize(value: &str) -> Vec<u8> {
    strip_crud(value.as_bytes()).to_vec()
}

fn strip_crud(value: &[u8]) -> &[u8] {
    let mut start = 0;
    let mut end = value.len();
    while start < end && is_crud(value[start]) {
        start += 1;
    }
    while end > start && is_crud(value[end - 1]) {
        end -= 1;
    }
    &value[start..end]
}

fn is_crud(byte: u8) -> bool {
    byte.is_ascii_whitespace() || matches!(byte, b'<' | b'>')
}

fn trim_ascii(mut value: &[u8]) -> &[u8] {
    while value.first().is_some_and(u8::is_ascii_whitespace) {
        value = &value[1..];
    }
    while value.last().is_some_and(u8::is_ascii_whitespace) {
        value = &value[..value.len() - 1];
    }
    value
}

fn split_last_field(value: &[u8]) -> Option<(&[u8], &[u8])> {
    let end = value.iter().rposition(|byte| !byte.is_ascii_whitespace())? + 1;
    let trimmed = &value[..end];
    let space = trimmed.iter().rposition(u8::is_ascii_whitespace)?;
    Some((&trimmed[..space], &trimmed[space + 1..]))
}

fn parse_offset(value: &[u8]) -> Option<i32> {
    let text = std::str::from_utf8(value).ok()?;
    if text.len() < 3 || !matches!(text.as_bytes()[0], b'+' | b'-') {
        return None;
    }
    let sign = if text.starts_with('-') { -1 } else { 1 };
    let body = &text[1..];
    let (hours, minutes) = if let Some((hours, minutes)) = body.split_once(':') {
        (hours.parse::<i32>().ok()?, minutes.parse::<i32>().ok()?)
    } else if body.len() == 2 {
        (body.parse::<i32>().ok()?, 0)
    } else if body.len() == 4 {
        (
            body[..2].parse::<i32>().ok()?,
            body[2..].parse::<i32>().ok()?,
        )
    } else {
        return None;
    };
    if hours > 24 || minutes > 59 || (hours == 24 && minutes != 0) {
        return None;
    }
    Some(sign * (hours * 60 + minutes))
}

fn format_offset(offset: i32) -> String {
    let sign = if offset < 0 { '-' } else { '+' };
    let value = offset.unsigned_abs();
    format!("{sign}{:02}{:02}", value / 60, value % 60)
}

#[cfg(test)]
mod tests {
    use super::{IdentityRole, build_identity, build_reflog_identity};

    #[test]
    fn config_only_commits_ignore_the_generic_email_environment_variable() {
        let environment = |key: &str| match key {
            "EMAIL" | "USER" => Some("fallback@example.com".to_owned()),
            _ => None,
        };
        let config = |key: &str| match key {
            "user.name" => Some("Test User".to_owned()),
            "user.useConfigOnly" => Some("true".to_owned()),
            _ => None,
        };

        assert!(
            build_identity(IdentityRole::Committer, environment, config, || Some(
                "localhost".to_owned()
            ),)
            .is_err()
        );
    }

    #[test]
    fn reflog_identity_can_use_hostname_fallback_with_config_only_enabled() {
        let environment = |_: &str| None;
        let config = |key: &str| match key {
            "user.name" => Some("Test User".to_owned()),
            "user.useConfigOnly" => Some("true".to_owned()),
            _ => None,
        };

        let identity = build_reflog_identity(IdentityRole::Committer, environment, config, || {
            Some("localhost".to_owned())
        })
        .unwrap();
        assert_eq!(identity.email, b"Test@localhost");
    }
}
