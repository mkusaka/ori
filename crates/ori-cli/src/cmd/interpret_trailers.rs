use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::Command;

use ori_core::config::{Config, write_lockfile};
use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};

pub(super) const USAGE: &str = "usage: git interpret-trailers [<options>] [<file>...]";
const HELP: &str = "usage: git interpret-trailers [--in-place] [--trim-empty]\n                              [(--trailer (<key>|<key-alias>)[(=|:)<value>])...]\n                              [--parse] [<file>...]\n\n    --[no-]in-place       edit files in place\n    --[no-]trim-empty     trim empty trailers\n    --[no-]where <placement>\n                          where to place the new trailer\n    --[no-]if-exists <action>\n                          action if trailer already exists\n    --[no-]if-missing <action>\n                          action if trailer is missing\n    --[no-]only-trailers  output only the trailers\n    --[no-]only-input     do not apply trailer.<key-alias> configuration variables\n    --[no-]unfold         reformat multiline trailer values as single-line values\n    --parse               alias for --only-trailers --only-input --unfold\n    --no-divider          do not treat \"---\" as the end of input\n    --divider             opposite of --no-divider\n    --[no-]trailer <trailer>\n                          trailer(s) to add\n\n";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(None, "in-place", true, "edit files in place"),
    Opt::boolean(None, "trim-empty", true, "trim empty trailers"),
    Opt::string_list(
        None,
        "trailer",
        "<token>[(=|:)<value>]",
        true,
        "add or modify a trailer",
    ),
    Opt::string(None, "where", "placement", true, "where to add trailers"),
    Opt::string(
        None,
        "if-exists",
        "action",
        true,
        "action when a trailer exists",
    ),
    Opt::string(
        None,
        "if-missing",
        "action",
        true,
        "action when a trailer is missing",
    ),
    Opt::boolean(None, "only-trailers", true, "output only trailers"),
    Opt::boolean(None, "only-input", true, "do not add trailers"),
    Opt::boolean(None, "unfold", true, "unfold trailer values"),
    Opt::boolean(None, "parse", false, "parse trailers from input"),
    Opt::boolean(None, "divider", true, "treat --- as end of message"),
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
];

#[derive(Clone, Debug)]
struct Trailer {
    key: Vec<u8>,
    separator: u8,
    value: Vec<u8>,
    separator_space: bool,
    raw: bool,
    comment: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Where {
    Start,
    End,
    Before,
    After,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IfExists {
    AddIfDifferentNeighbor,
    AddIfDifferent,
    Add,
    Replace,
    DoNothing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IfMissing {
    Add,
    DoNothing,
}

#[derive(Clone)]
struct Addition {
    trailer: Trailer,
    where_: Option<Where>,
    if_exists: Option<IfExists>,
    if_missing: Option<IfMissing>,
}

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(HELP.to_owned()));
    }
    let config = Config::read_all(ori_core::repo::Repository::discover().ok().as_ref())?;
    let in_place = parsed.boolean("in-place").unwrap_or(false);
    let trim_empty = parsed.boolean("trim-empty").unwrap_or(false);
    let only_input = parsed.is_set("only-input");
    let only_trailers = parsed.is_set("only-trailers") || parsed.is_set("parse");
    let unfold = parsed.is_set("unfold") || parsed.is_set("parse");
    let parse_only = parsed.is_set("parse");
    let divider = parsed.boolean("divider").unwrap_or(true);
    let additions = if parse_only || only_input {
        Vec::new()
    } else {
        requested_additions(&parsed, &config)?
    };
    let paths = parsed.arguments;
    if in_place && paths.is_empty() {
        return Err(usage("--in-place requires a file"));
    }
    if !in_place && paths.is_empty() {
        let mut input = Vec::new();
        io::stdin().read_to_end(&mut input)?;
        let output = interpret(
            &input,
            &additions,
            &config,
            divider,
            trim_empty,
            only_trailers,
            unfold,
            parse_only,
        )?;
        io::stdout().lock().write_all(&output)?;
        return Ok(());
    }
    for path in paths {
        let path = PathBuf::from(path);
        let input = fs::read(&path).map_err(|error| Error::fatal(error.to_string()))?;
        let output = interpret(
            &input,
            &additions,
            &config,
            divider,
            trim_empty,
            only_trailers,
            unfold,
            parse_only,
        )?;
        if in_place {
            write_lockfile(&path, &output)?;
        } else {
            io::stdout().lock().write_all(&output)?;
        }
    }
    Ok(())
}

fn usage(message: impl Into<String>) -> Error {
    Error::Usage(format!("error: {}\n{USAGE}", message.into()))
}

fn requested_additions(parsed: &ParsedArgs, config: &Config) -> Result<Vec<Addition>> {
    let aliases = config_aliases(config);
    let mut where_override = None;
    let mut exists_override = None;
    let mut missing_override = None;
    let mut additions = Vec::new();
    for option in &parsed.options {
        match option.name.as_str() {
            "trailer" if option.negated => additions.clear(),
            "trailer" => {
                let Some(raw) = option.value.as_deref().and_then(OsStr::to_str) else {
                    return Err(usage("--trailer requires a UTF-8 value"));
                };
                let addition = parse_addition(raw, &aliases, config)?;
                if addition.trailer.key.is_empty() {
                    return Err(usage("empty trailer token"));
                }
                additions.push(Addition {
                    trailer: addition.trailer,
                    where_: where_override.or(addition.where_),
                    if_exists: exists_override.or(addition.if_exists),
                    if_missing: missing_override.or(addition.if_missing),
                });
            }
            "where" => where_override = option.value.as_deref().map(parse_where).transpose()?,
            "if-exists" => {
                exists_override = option.value.as_deref().map(parse_if_exists).transpose()?;
            }
            "if-missing" => {
                missing_override = option.value.as_deref().map(parse_if_missing).transpose()?;
            }
            _ => (),
        }
    }
    // Configured command/key aliases without command-line requests are inserted first.
    // Aliases requested explicitly are handled above and are not duplicated here.
    let requested = additions
        .iter()
        .map(|addition| normalize_key(&addition.trailer.key))
        .collect::<Vec<_>>();
    for (alias, entry) in aliases {
        if requested
            .iter()
            .any(|key| key.eq_ignore_ascii_case(&normalize_key(&entry.key)))
        {
            continue;
        }
        if entry.command.is_some() || entry.old_command.is_some() {
            let value = if let Some(command) = entry.command.as_deref() {
                run_trailer_command(command, None)?
            } else {
                run_legacy_trailer_command(entry.old_command.as_deref().unwrap(), b"")?
            };
            if !value.is_empty() {
                additions.insert(
                    0,
                    Addition {
                        trailer: Trailer {
                            key: entry.key.clone(),
                            separator: entry.separator,
                            value,
                            separator_space: entry.separator_space,
                            raw: false,
                            comment: false,
                        },
                        where_: entry.where_.or(configured_where(config)),
                        if_exists: entry.if_exists.or(configured_if_exists(config)),
                        if_missing: entry.if_missing.or(configured_if_missing(config)),
                    },
                );
            }
        }
        let _ = alias;
    }
    Ok(additions)
}

#[derive(Clone)]
struct Alias {
    key: Vec<u8>,
    separator: u8,
    separator_space: bool,
    where_: Option<Where>,
    if_exists: Option<IfExists>,
    if_missing: Option<IfMissing>,
    command: Option<String>,
    old_command: Option<String>,
}

fn config_aliases(config: &Config) -> Vec<(String, Alias)> {
    let mut aliases = Vec::<(String, Alias)>::new();
    for entry in &config.entries {
        if !entry.section.eq_ignore_ascii_case("trailer") {
            continue;
        }
        let Some(name) = entry.subsection.as_deref() else {
            continue;
        };
        let position = aliases
            .iter()
            .position(|(alias, _)| alias.eq_ignore_ascii_case(name));
        let index = position.unwrap_or_else(|| {
            aliases.push((
                name.to_owned(),
                Alias {
                    key: Vec::new(),
                    separator: b':',
                    separator_space: true,
                    where_: None,
                    if_exists: None,
                    if_missing: None,
                    command: None,
                    old_command: None,
                },
            ));
            aliases.len() - 1
        });
        let alias = &mut aliases[index].1;
        let value = entry.value_or_true();
        match entry.key.to_ascii_lowercase().as_str() {
            "key" => {
                let (key, separator, separator_space) = parse_configured_key(value);
                alias.key = key;
                alias.separator = separator;
                alias.separator_space = separator_space;
            }
            "where" => alias.where_ = parse_where_str(value).ok(),
            "ifexists" => alias.if_exists = parse_if_exists_str(value).ok(),
            "ifmissing" => alias.if_missing = parse_if_missing_str(value).ok(),
            "cmd" => alias.command = Some(value.to_owned()),
            "command" => alias.old_command = Some(value.to_owned()),
            _ => (),
        }
    }
    for (name, alias) in &mut aliases {
        if alias.key.is_empty()
            && (alias.where_.is_some()
                || alias.if_exists.is_some()
                || alias.if_missing.is_some()
                || alias.command.is_some()
                || alias.old_command.is_some())
        {
            alias.key = name.as_bytes().to_vec();
            alias.separator = b':';
            alias.separator_space = true;
        }
    }
    aliases.retain(|(_, alias)| {
        !alias.key.is_empty() || alias.command.is_some() || alias.old_command.is_some()
    });
    aliases
}

fn parse_addition(raw: &str, aliases: &[(String, Alias)], config: &Config) -> Result<Addition> {
    let separators = config.value("trailer.separators").unwrap_or(":");
    let split = raw
        .char_indices()
        .find(|(_, c)| *c == '=' || (c.is_ascii() && separators.as_bytes().contains(&(*c as u8))));
    let (token, value, _explicit_separator) = match split {
        Some((at, separator)) => (
            &raw[..at],
            Some(&raw[at + separator.len_utf8()..]),
            Some(separator as u8),
        ),
        None => (raw, None, None),
    };
    let token = token.trim();
    let value = value.unwrap_or("").trim();
    let alias = aliases.iter().find(|(name, alias)| {
        name.eq_ignore_ascii_case(token)
            || normalize_key(&alias.key).eq_ignore_ascii_case(&normalize_key(token.as_bytes()))
    });
    let (key, separator, separator_space, alias_config) = if let Some((_, alias)) = alias {
        let mut key = alias.key.clone();
        let mut sep = alias.separator;
        if key.is_empty() {
            key = token.as_bytes().to_vec();
            sep = separators.as_bytes().first().copied().unwrap_or(b':');
        }
        (key, sep, alias.separator_space, Some(alias))
    } else {
        let mut sep = separators.as_bytes().first().copied().unwrap_or(b':');
        let mut key = token.as_bytes().to_vec();
        if let Some((configured_key, configured_sep)) =
            parse_key_separator(&key, separators.as_bytes())
        {
            key = configured_key;
            sep = configured_sep;
        }
        let separator_space = true;
        (key, sep, separator_space, None)
    };
    let mut value = value.as_bytes().to_vec();
    if let Some(alias) = alias_config {
        if let Some(command) = alias.command.as_deref() {
            value = run_trailer_command(command, Some(&value))?;
        } else if let Some(command) = alias.old_command.as_deref() {
            value = run_legacy_trailer_command(command, &value)?;
        }
    }
    Ok(Addition {
        trailer: Trailer {
            key,
            separator,
            value,
            separator_space,
            raw: false,
            comment: false,
        },
        where_: alias_config
            .and_then(|alias| alias.where_)
            .or(configured_where(config)),
        if_exists: alias_config
            .and_then(|alias| alias.if_exists)
            .or(configured_if_exists(config)),
        if_missing: alias_config
            .and_then(|alias| alias.if_missing)
            .or(configured_if_missing(config)),
    })
}

fn parse_configured_key(raw: &str) -> (Vec<u8>, u8, bool) {
    let separators = b":=#%$";
    let (key, separator, separator_space) = raw
        .as_bytes()
        .iter()
        .position(|b| separators.contains(b))
        .map(|at| {
            (
                raw.as_bytes()[..at].to_vec(),
                raw.as_bytes()[at],
                raw.as_bytes()
                    .get(at + 1)
                    .is_some_and(u8::is_ascii_whitespace),
            )
        })
        .unwrap_or((raw.trim().as_bytes().to_vec(), b':', true));
    (key, separator, separator_space)
}

fn parse_key_separator(key: &[u8], separators: &[u8]) -> Option<(Vec<u8>, u8)> {
    let at = key.iter().position(|b| separators.contains(b))?;
    Some((key[..at].to_vec(), key[at]))
}

fn configured_where(config: &Config) -> Option<Where> {
    config
        .value("trailer.where")
        .and_then(|value| parse_where_str(value).ok())
}
fn configured_if_exists(config: &Config) -> Option<IfExists> {
    config
        .value("trailer.ifexists")
        .and_then(|value| parse_if_exists_str(value).ok())
}
fn configured_if_missing(config: &Config) -> Option<IfMissing> {
    config
        .value("trailer.ifmissing")
        .and_then(|value| parse_if_missing_str(value).ok())
}
fn parse_where(value: &OsStr) -> Result<Where> {
    parse_where_str(
        value
            .to_str()
            .ok_or_else(|| usage("invalid --where value"))?,
    )
}
fn parse_where_str(value: &str) -> Result<Where> {
    match value.to_ascii_lowercase().as_str() {
        "start" => Ok(Where::Start),
        "end" => Ok(Where::End),
        "before" => Ok(Where::Before),
        "after" => Ok(Where::After),
        _ => Err(usage(format!("unknown value for --where: {value}"))),
    }
}
fn parse_if_exists(value: &OsStr) -> Result<IfExists> {
    parse_if_exists_str(
        value
            .to_str()
            .ok_or_else(|| usage("invalid --if-exists value"))?,
    )
}
fn parse_if_exists_str(value: &str) -> Result<IfExists> {
    match value.to_ascii_lowercase().as_str() {
        "add" => Ok(IfExists::Add),
        "addifdifferent" => Ok(IfExists::AddIfDifferent),
        "addifdifferentneighbor" => Ok(IfExists::AddIfDifferentNeighbor),
        "replace" => Ok(IfExists::Replace),
        "donothing" => Ok(IfExists::DoNothing),
        _ => Err(usage(format!("unknown value for --if-exists: {value}"))),
    }
}
fn parse_if_missing(value: &OsStr) -> Result<IfMissing> {
    parse_if_missing_str(
        value
            .to_str()
            .ok_or_else(|| usage("invalid --if-missing value"))?,
    )
}
fn parse_if_missing_str(value: &str) -> Result<IfMissing> {
    match value.to_ascii_lowercase().as_str() {
        "add" => Ok(IfMissing::Add),
        "donothing" => Ok(IfMissing::DoNothing),
        _ => Err(usage(format!("unknown value for --if-missing: {value}"))),
    }
}

#[allow(clippy::too_many_arguments)]
fn interpret(
    input: &[u8],
    additions: &[Addition],
    config: &Config,
    divider: bool,
    trim_empty: bool,
    only_trailers: bool,
    unfold: bool,
    parse_only: bool,
) -> Result<Vec<u8>> {
    let (message, suffix) = split_divider(input, divider);
    let (mut prefix, mut trailers, had_block) = extract_trailers(message, config);
    if parse_only {
        if trim_empty {
            trailers.retain(|trailer| !trailer.value.iter().all(u8::is_ascii_whitespace));
        }
        if only_trailers {
            trailers.retain(|trailer| !trailer.raw);
            return Ok(render_trailers(&trailers, unfold));
        }
    } else {
        for addition in additions {
            let trailer = addition.trailer.clone();
            if trim_empty && trailer.value.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            apply_addition(&mut trailers, trailer, addition);
        }
    }
    if trim_empty {
        trailers.retain(|trailer| !trailer.value.iter().all(u8::is_ascii_whitespace));
    }
    if only_trailers {
        trailers.retain(|trailer| !trailer.raw);
        return Ok(render_trailers(&trailers, unfold));
    }
    let rendered = render_trailers(&trailers, unfold);
    if rendered.is_empty() {
        if !suffix.is_empty() && !suffix.starts_with(b"\n") && !prefix.ends_with(b"\n\n") {
            prefix.push(b'\n');
        }
        prefix.extend_from_slice(suffix);
        if !had_block && additions.is_empty() && suffix.is_empty() && !parse_only && !only_trailers
        {
            prefix.push(b'\n');
        }
        return Ok(prefix);
    }
    if !had_block {
        while prefix.ends_with(b"\n") {
            prefix.pop();
        }
        if prefix.is_empty() {
            prefix.push(b'\n');
        } else {
            prefix.extend_from_slice(b"\n\n");
        }
        prefix.extend_from_slice(&rendered);
    } else {
        prefix.extend_from_slice(&rendered);
    }
    if !suffix.is_empty() && !suffix.starts_with(b"\n") && !prefix.ends_with(b"\n\n") {
        prefix.push(b'\n');
    }
    prefix.extend_from_slice(suffix);
    if !had_block && additions.is_empty() && suffix.is_empty() && !parse_only && !only_trailers {
        prefix.push(b'\n');
    }
    Ok(prefix)
}

fn split_divider(input: &[u8], enabled: bool) -> (&[u8], &[u8]) {
    let mut start = 0;
    for line in input.split_inclusive(|byte| *byte == b'\n') {
        let raw = line.strip_suffix(b"\n").unwrap_or(line);
        if raw.starts_with(b"# ------------------------ >8")
            || (enabled && (raw == b"---" || raw.starts_with(b"--- ")))
        {
            let split = if enabled && start > 0 && input[..start].ends_with(b"\n\n") {
                start - 1
            } else {
                start
            };
            return (&input[..split], &input[split..]);
        }
        start += line.len();
    }
    (input, &[])
}

fn extract_trailers(message: &[u8], config: &Config) -> (Vec<u8>, Vec<Trailer>, bool) {
    let lines = message.split(|byte| *byte == b'\n').collect::<Vec<_>>();
    let mut end = lines.len();
    while end > 0 && lines[end - 1].iter().all(u8::is_ascii_whitespace) {
        end -= 1;
    }
    let mut start = end;
    while start > 0 && !lines[start - 1].iter().all(u8::is_ascii_whitespace) {
        start -= 1;
    }
    if start == end || (start == 0 && !message.starts_with(b"\n")) {
        return (message.to_vec(), Vec::new(), false);
    }
    let mut parsed = Vec::<Trailer>::new();
    for line in &lines[start..end] {
        if line.first().is_some_and(u8::is_ascii_whitespace)
            && !parsed.is_empty()
            && let Some(previous) = parsed.last_mut()
        {
            previous.value.push(b'\n');
            previous.value.extend_from_slice(line);
            continue;
        }
        parsed.push(parse_trailer_line(line, config).unwrap_or_else(|| Trailer {
            key: Vec::new(),
            separator: b':',
            value: line.to_vec(),
            separator_space: false,
            raw: true,
            comment: line.first().is_some_and(|byte| {
                *byte
                    == config
                        .value("core.commentchar")
                        .unwrap_or("#")
                        .as_bytes()
                        .first()
                        .copied()
                        .unwrap_or(b'#')
            }),
        }));
    }
    let count = parsed
        .iter()
        .filter(|trailer| !trailer.raw || is_known_raw_trailer(&trailer.value))
        .count();
    let has_configured = parsed.iter().any(|trailer| {
        (!trailer.raw && is_configured_key(&trailer.key, config))
            || (trailer.raw && is_known_raw_trailer(&trailer.value))
    });
    let valid =
        count > 0 && (count == parsed.len() || (has_configured && count * 4 >= parsed.len()));
    if !valid {
        return (message.to_vec(), Vec::new(), false);
    }
    let last_trailer = parsed.iter().rposition(|trailer| !trailer.raw);
    let trailers = parsed
        .into_iter()
        .enumerate()
        .filter_map(|(index, trailer)| {
            (last_trailer.is_none_or(|last| !trailer.comment || index >= last)).then_some(trailer)
        })
        .collect::<Vec<_>>();
    let block_start = line_offset(&lines, start);
    let prefix = message[..block_start].to_vec();
    (prefix, trailers, true)
}

fn line_offset(lines: &[&[u8]], count: usize) -> usize {
    lines
        .iter()
        .take(count)
        .map(|line| line.len() + 1)
        .sum::<usize>()
        .min(lines.iter().map(|l| l.len() + 1).sum())
}

fn parse_trailer_line(line: &[u8], config: &Config) -> Option<Trailer> {
    if line.first().is_some_and(u8::is_ascii_whitespace) || line.starts_with(b"//") {
        return None;
    }
    let separators = config.value("trailer.separators").unwrap_or(":").as_bytes();
    let (at, separator) = line
        .iter()
        .enumerate()
        .find(|(_, byte)| separators.contains(byte))?;
    let key = &line[..at];
    if key.is_empty() || key.iter().all(u8::is_ascii_whitespace) {
        return None;
    }
    if matches!(*separator, b':' | b'=')
        && line
            .get(at + 1)
            .is_some_and(|byte| !byte.is_ascii_whitespace())
    {
        return None;
    }
    let mut value_at = at + 1;
    while line.get(value_at).is_some_and(u8::is_ascii_whitespace) {
        value_at += 1;
    }
    let alias = config_aliases(config)
        .into_iter()
        .find(|(_, alias)| normalize_key(&alias.key).eq_ignore_ascii_case(&normalize_key(key)));
    let (key, separator) = alias
        .map(|(_, alias)| (alias.key, alias.separator))
        .unwrap_or_else(|| (key.to_vec(), *separator));
    Some(Trailer {
        key,
        separator,
        value: line[value_at..].to_vec(),
        separator_space: line.get(at + 1).is_some_and(u8::is_ascii_whitespace),
        raw: false,
        comment: false,
    })
}

fn is_known_raw_trailer(line: &[u8]) -> bool {
    line.starts_with(b"(cherry picked from commit ")
}

fn is_configured_key(key: &[u8], config: &Config) -> bool {
    const KNOWN: &[&[u8]] = &[
        b"Signed-off-by",
        b"Acked-by",
        b"Reviewed-by",
        b"Tested-by",
        b"Reported-by",
        b"Co-authored-by",
        b"Suggested-by",
        b"Mentored-by",
        b"Helped-by",
        b"Cc",
        b"Fixes",
    ];
    KNOWN
        .iter()
        .any(|known| normalize_key(known).eq_ignore_ascii_case(&normalize_key(key)))
        || config_aliases(config).iter().any(|(_, alias)| {
            !alias.key.is_empty()
                && normalize_key(&alias.key).eq_ignore_ascii_case(&normalize_key(key))
        })
}
fn normalize_key(key: &[u8]) -> Vec<u8> {
    key.iter()
        .copied()
        .filter(|byte| !byte.is_ascii_whitespace() && !b":=#%$".contains(byte))
        .map(|byte| byte.to_ascii_lowercase())
        .collect()
}

fn apply_addition(trailers: &mut Vec<Trailer>, addition: Trailer, policy: &Addition) {
    let matching = trailers
        .iter()
        .enumerate()
        .filter(|(_, old)| {
            !old.raw && normalize_key(&old.key).eq_ignore_ascii_case(&normalize_key(&addition.key))
        })
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    let where_ = policy.where_.unwrap_or(Where::End);
    let exists = !matching.is_empty();
    let exists_policy = policy.if_exists.unwrap_or(IfExists::AddIfDifferentNeighbor);
    let missing_policy = policy.if_missing.unwrap_or(IfMissing::Add);
    if !exists && missing_policy == IfMissing::DoNothing {
        return;
    }
    if exists {
        match exists_policy {
            IfExists::DoNothing => return,
            IfExists::AddIfDifferent
                if trailers
                    .iter()
                    .any(|old| !old.raw && same_trailer(old, &addition)) =>
            {
                return;
            }
            IfExists::AddIfDifferentNeighbor => {
                let index = insertion_index(trailers, &addition, where_);
                if index
                    .checked_sub(1)
                    .and_then(|i| trailers.get(i))
                    .is_some_and(|old| same_trailer(old, &addition))
                    || trailers
                        .get(index)
                        .is_some_and(|old| same_trailer(old, &addition))
                {
                    return;
                }
            }
            IfExists::Replace => {
                let nearest = match where_ {
                    Where::Start | Where::Before => matching[0],
                    Where::End | Where::After => *matching.last().unwrap(),
                };
                trailers.remove(nearest);
            }
            _ => (),
        }
    }
    let index = insertion_index(trailers, &addition, where_);
    trailers.insert(index, addition);
}

fn insertion_index(trailers: &[Trailer], new: &Trailer, where_: Where) -> usize {
    match where_ {
        Where::Start => 0,
        Where::End => {
            let mut end = trailers.len();
            while end > 0 && trailers[end - 1].raw && trailers[end - 1].comment {
                end -= 1;
            }
            end
        }
        Where::Before => trailers
            .iter()
            .position(|old| {
                !old.raw && normalize_key(&old.key).eq_ignore_ascii_case(&normalize_key(&new.key))
            })
            .unwrap_or(0),
        Where::After => trailers
            .iter()
            .rposition(|old| {
                !old.raw && normalize_key(&old.key).eq_ignore_ascii_case(&normalize_key(&new.key))
            })
            .map_or(trailers.len(), |index| index + 1),
    }
}
fn same_trailer(left: &Trailer, right: &Trailer) -> bool {
    normalize_key(&left.key).eq_ignore_ascii_case(&normalize_key(&right.key))
        && trim(&left.value) == trim(&right.value)
}
fn trim(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|byte| !byte.is_ascii_whitespace())
        .map_or(start, |index| index + 1);
    &bytes[start..end]
}
fn render_trailers(trailers: &[Trailer], unfold: bool) -> Vec<u8> {
    let mut output = Vec::new();
    for trailer in trailers {
        if trailer.raw {
            output.extend_from_slice(&trailer.value);
            output.push(b'\n');
            continue;
        }
        output.extend_from_slice(&trailer.key);
        output.push(trailer.separator);
        if trailer.separator_space {
            output.push(b' ');
        }
        if unfold {
            for (index, line) in trailer.value.split(|byte| *byte == b'\n').enumerate() {
                if index > 0 && !output.ends_with(b" ") {
                    output.push(b' ');
                }
                output.extend_from_slice(trim(line));
            }
        } else {
            output.extend_from_slice(&trailer.value);
        }
        output.push(b'\n');
    }
    output
}

fn run_trailer_command(command: &str, value: Option<&[u8]>) -> Result<Vec<u8>> {
    let mut command = command.to_owned();
    if let Some(value) = value {
        command.push(' ');
        command.push_str(&shell_quote(value));
    }
    let mut child = Command::new("sh");
    child.arg("-c").arg(command).arg("trailer");
    if let Some(value) = value {
        child.arg(String::from_utf8_lossy(value).as_ref());
    }
    let output = child.output()?;
    if !output.status.success() {
        return Ok(Vec::new());
    }
    Ok(trim(&output.stdout).to_vec())
}
fn run_legacy_trailer_command(command: &str, value: &[u8]) -> Result<Vec<u8>> {
    let command = command.replacen("$ARG", &shell_quote(value), 1);
    run_trailer_command(&command, None)
}

fn shell_quote(value: &[u8]) -> String {
    format!(
        "'{}'",
        String::from_utf8_lossy(value).replace('\'', "'\\''")
    )
}
