use ori_core::ObjectId;
use ori_core::object::ObjectKind;
use ori_core::repo::Repository;
use ori_core::revision::{self, reachable_commits};
use ori_core::wildmatch::{WM_CASEFOLD, wildmatch_str};
use ori_core::{Error, Result};
use std::cmp::Ordering;
use std::ffi::OsString;

use super::options::{
    DeclarativeOption as Opt, OptionKind, ParseFlags, ParsedArgs, parse_declarative,
};

pub(super) const USAGE: &str = "usage: git for-each-ref [<options>] [<pattern>...]";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::string(
        None,
        "format",
        "format",
        true,
        "format to use for the output",
    ),
    Opt::new(
        None,
        Some("count"),
        OptionKind::Integer {
            unit_suffixes: true,
        },
        true,
        Some("n"),
        "show only <n> matched refs",
    ),
    Opt::string_list(None, "sort", "key", true, "field name to sort on"),
    Opt::string(
        None,
        "points-at",
        "object",
        true,
        "print only refs which points at the given object",
    ),
    Opt::string_list(
        None,
        "exclude",
        "pattern",
        true,
        "exclude refs which match pattern",
    ),
    Opt::string(
        None,
        "start-after",
        "marker",
        true,
        "start iteration after the provided marker",
    ),
    Opt::boolean(
        Some('s'),
        "shell",
        true,
        "quote placeholders suitably for shells",
    ),
    Opt::boolean(
        Some('p'),
        "perl",
        true,
        "quote placeholders suitably for perl",
    ),
    Opt::boolean(
        None,
        "python",
        true,
        "quote placeholders suitably for python",
    ),
    Opt::boolean(None, "tcl", true, "quote placeholders suitably for Tcl"),
    Opt::boolean(
        None,
        "ignore-case",
        true,
        "sorting and filtering are case insensitive",
    ),
    Opt::boolean(
        None,
        "omit-empty",
        true,
        "do not output a newline after empty formatted refs",
    ),
    Opt::boolean(None, "stdin", true, "read patterns from standard input"),
    Opt::boolean(
        None,
        "include-root-refs",
        true,
        "also include HEAD ref and pseudorefs",
    ),
    Opt::optional(None, "color", "when", true, "respect color in the format"),
    Opt::optional(
        None,
        "merged",
        "commit",
        false,
        "print only refs that are merged",
    ),
    Opt::optional(
        None,
        "no-merged",
        "commit",
        false,
        "print only refs that are not merged",
    ),
    Opt::optional(
        None,
        "contains",
        "commit",
        false,
        "print only refs which contain the commit",
    ),
    Opt::optional(
        None,
        "no-contains",
        "commit",
        false,
        "print only refs which don't contain the commit",
    ),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Quote {
    None,
    Shell,
    Perl,
    Python,
    Tcl,
}

struct Options {
    format: String,
    patterns: Vec<String>,
    excludes: Vec<String>,
    sorts: Vec<String>,
    count: Option<usize>,
    points_at: Vec<ObjectId>,
    quote: Quote,
    ignore_case: bool,
    omit_empty: bool,
    include_root: bool,
    start_after: Option<String>,
    color: bool,
}

pub fn run_args(args: &[OsString]) -> Result<()> {
    run(parse_declarative(
        args,
        OPTIONS,
        USAGE,
        ParseFlags::empty(),
    )?)
}

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    let repo = Repository::discover()?;
    let mut options = Options {
        format: "%(objectname) %(objecttype)\t%(refname)".into(),
        patterns: Vec::new(),
        excludes: Vec::new(),
        sorts: Vec::new(),
        count: None,
        points_at: Vec::new(),
        quote: Quote::None,
        ignore_case: false,
        omit_empty: false,
        include_root: false,
        start_after: None,
        color: false,
    };
    if let Some(format) = parsed.value("format") {
        options.format = format.to_string_lossy().into_owned();
    }
    if parsed.boolean("count") == Some(true) {
        let count = parsed
            .integer("count")
            .ok_or_else(|| usage("invalid count"))?;
        options.count = Some(usize::try_from(count).map_err(|_| usage("invalid count"))?);
    }
    options.sorts = parsed
        .values("sort")
        .iter()
        .map(|value| value.to_string_lossy().into_owned())
        .collect();
    options.excludes = parsed
        .values("exclude")
        .iter()
        .map(|value| value.to_string_lossy().into_owned())
        .collect();
    options.points_at = parsed
        .options
        .iter()
        .filter(|option| option.name == "points-at")
        .map(|option| {
            option
                .value
                .as_deref()
                .map(|value| value.to_string_lossy().into_owned())
                .unwrap_or_else(|| "HEAD".to_owned())
        })
        .map(|value| resolve(&repo, &value))
        .collect::<Result<Vec<_>>>()?;
    options.start_after = parsed
        .value("start-after")
        .map(|value| value.to_string_lossy().into_owned());
    options.ignore_case = parsed.is_set("ignore-case");
    options.omit_empty = parsed.is_set("omit-empty");
    options.include_root = parsed.is_set("include-root-refs");
    options.color = match parsed.value("color").and_then(|value| value.to_str()) {
        Some("always") => true,
        Some("never") => false,
        Some("auto") => std::io::IsTerminal::is_terminal(&std::io::stdout()),
        Some(other) => return Err(usage(format!("invalid color value: {other}"))),
        None => parsed.boolean("color") == Some(true),
    };
    let mut quote_styles = 0usize;
    for item in &parsed.options {
        match item.name.as_str() {
            "shell" if !item.negated => {
                quote_styles += 1;
                options.quote = Quote::Shell;
            }
            "shell" => options.quote = Quote::None,
            "perl" if !item.negated => {
                quote_styles += 1;
                options.quote = Quote::Perl;
            }
            "perl" => options.quote = Quote::None,
            "python" if !item.negated => {
                quote_styles += 1;
                options.quote = Quote::Python;
            }
            "python" => options.quote = Quote::None,
            "tcl" if !item.negated => {
                quote_styles += 1;
                options.quote = Quote::Tcl;
            }
            "tcl" => options.quote = Quote::None,
            _ => {}
        }
    }
    if quote_styles > 1 {
        return Err(usage("more than one quoting style"));
    }
    options.patterns = parsed
        .arguments
        .iter()
        .map(|value| value.to_string_lossy().into_owned())
        .collect();
    if parsed.is_set("stdin") {
        if !options.patterns.is_empty() {
            return Err(usage("unknown arguments supplied with --stdin"));
        }
        let mut input = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut input).map_err(Error::from)?;
        options.patterns = input.lines().map(str::to_owned).collect();
    }
    if options.start_after.is_some() && (!options.sorts.is_empty() || !options.patterns.is_empty())
    {
        return Err(usage(
            "--start-after cannot be used with --sort or patterns",
        ));
    }
    validate_format(&options.format, options.quote)?;
    for sort in &options.sorts {
        validate_sort_spec(sort)?;
    }
    let mut rows = repo.enumerate_refs()?.into_iter().collect::<Vec<_>>();
    if options.include_root
        && let Ok(id) = repo.resolve_ref("HEAD")
    {
        rows.push(("HEAD".into(), id));
    }
    rows.retain(|(name, oid)| {
        (options.patterns.is_empty()
            || options
                .patterns
                .iter()
                .any(|p| pattern_matches(name, p, options.ignore_case)))
            && !options
                .excludes
                .iter()
                .any(|p| pattern_matches(name, p, options.ignore_case))
            && (options.points_at.is_empty()
                || options
                    .points_at
                    .iter()
                    .any(|wanted| ref_points_at(&repo, *oid, *wanted)))
    });
    filter_reachability(&repo, &mut rows, &parsed)?;
    if let Some(marker) = &options.start_after {
        rows.retain(|(name, _)| name > marker);
    }
    sort_ref_rows_with_case(&repo, &mut rows, &options.sorts, options.ignore_case);
    validate_peeled_refs(&repo, &rows, &options.format)?;
    if let Some(count) = options.count {
        rows.truncate(count);
    }
    for (name, oid) in rows {
        let rendered = render_template(
            &options.format,
            &repo,
            &name,
            oid,
            options.quote,
            options.color,
        )?;
        if !rendered.is_empty() || !options.omit_empty {
            print_line(&rendered)?;
        }
    }
    Ok(())
}

fn validate_peeled_refs(
    repo: &Repository,
    rows: &[(String, ObjectId)],
    format: &str,
) -> Result<()> {
    if !format.contains("%(*") {
        return Ok(());
    }
    for (name, oid) in rows {
        let mut current = *oid;
        for _ in 0..32 {
            let object = repo.read_object(&current)?;
            if object.kind != ObjectKind::Tag {
                break;
            }
            let target_text = header_value(&object.data, "object")
                .and_then(|value| std::str::from_utf8(value).ok())
                .ok_or_else(|| Error::fatal(format!("broken tag {name}")))?;
            let target = ObjectId::from_hex(repo.hash, target_text)
                .map_err(|_| Error::fatal(format!("broken tag {name}")))?;
            let expected = header_value(&object.data, "type")
                .and_then(|value| std::str::from_utf8(value).ok());
            let target_object = repo
                .read_object(&target)
                .map_err(|_| Error::fatal(format!("broken tag {name}")))?;
            if expected.is_some_and(|kind| kind != target_object.kind.as_str()) {
                return Err(Error::fatal(format!(
                    "broken tag {name}: object type mismatch"
                )));
            }
            current = target;
        }
    }
    Ok(())
}

fn resolve(repo: &Repository, value: &str) -> Result<ObjectId> {
    super::plumbing::resolve_object_name(repo, value)
}

fn revision_filters(parsed: &ParsedArgs, name: &str, repo: &Repository) -> Result<Vec<ObjectId>> {
    parsed
        .options
        .iter()
        .filter(|option| option.name == name && !option.negated)
        .map(|option| {
            let value = option
                .value
                .as_deref()
                .map(|value| value.to_string_lossy().into_owned())
                .unwrap_or_else(|| "HEAD".to_owned());
            revision::resolve_commit(repo, &value)
        })
        .collect()
}

pub(crate) fn filter_reachability(
    repo: &Repository,
    rows: &mut Vec<(String, ObjectId)>,
    parsed: &ParsedArgs,
) -> Result<()> {
    let contains = revision_filters(parsed, "contains", repo)?;
    let no_contains = revision_filters(parsed, "no-contains", repo)?;
    let merged = revision_filters(parsed, "merged", repo)?;
    let no_merged = revision_filters(parsed, "no-merged", repo)?;
    if contains.is_empty() && no_contains.is_empty() && merged.is_empty() && no_merged.is_empty() {
        return Ok(());
    }
    let merged_sets = merged
        .iter()
        .map(|oid| {
            reachable_commits(repo, &[*oid], false)
                .map(|set| set.into_keys().collect::<std::collections::HashSet<_>>())
        })
        .collect::<Result<Vec<_>>>()?;
    let no_merged_sets = no_merged
        .iter()
        .map(|oid| {
            reachable_commits(repo, &[*oid], false)
                .map(|set| set.into_keys().collect::<std::collections::HashSet<_>>())
        })
        .collect::<Result<Vec<_>>>()?;
    let mut filtered = Vec::new();
    for (name, oid) in rows.drain(..) {
        let Ok(commit) = revision::resolve_commit(repo, &oid.to_string()) else {
            continue;
        };
        let ancestors = if contains.is_empty() && no_contains.is_empty() {
            None
        } else {
            Some(
                reachable_commits(repo, &[commit], false)?
                    .into_keys()
                    .collect::<std::collections::HashSet<_>>(),
            )
        };
        let contains_match = contains.is_empty()
            || contains
                .iter()
                .any(|target| ancestors.as_ref().is_some_and(|set| set.contains(target)));
        let no_contains_match = no_contains
            .iter()
            .all(|target| ancestors.as_ref().is_some_and(|set| !set.contains(target)));
        let merged_match =
            merged_sets.is_empty() || merged_sets.iter().any(|set| set.contains(&commit));
        let no_merged_match = no_merged_sets.iter().all(|set| !set.contains(&commit));
        if contains_match && no_contains_match && merged_match && no_merged_match {
            filtered.push((name, oid));
        }
    }
    *rows = filtered;
    Ok(())
}

fn usage(message: impl Into<String>) -> Error {
    Error::Usage(format!(
        "error: {}\nusage: git for-each-ref [<options>] [<pattern>...]",
        message.into()
    ))
}

fn ref_points_at(repo: &Repository, mut oid: ObjectId, wanted: ObjectId) -> bool {
    for _ in 0..32 {
        if oid == wanted {
            return true;
        }
        let Ok(object) = repo.read_object(&oid) else {
            return false;
        };
        if object.kind != ObjectKind::Tag {
            return false;
        }
        let Some(target) = header_value(&object.data, "object")
            .and_then(|value| std::str::from_utf8(value).ok())
            .and_then(|value| ObjectId::from_hex(repo.hash, value).ok())
        else {
            return false;
        };
        oid = target;
    }
    false
}

fn pattern_matches(name: &str, pattern: &str, ignore_case: bool) -> bool {
    let flags = if ignore_case { WM_CASEFOLD } else { 0 };
    wildmatch_str(pattern, name, flags)
        || (pattern.ends_with('/') && name.starts_with(pattern))
        || (!pattern.contains('*')
            && !pattern.contains('?')
            && (name == pattern || name.starts_with(&format!("{pattern}/"))))
}

pub(crate) fn validate_sort_spec(spec: &str) -> Result<()> {
    let key = spec.trim_start_matches('-');
    let atom = key
        .strip_prefix("version:")
        .or_else(|| key.strip_prefix("v:"))
        .unwrap_or(key);
    validate_atom_spec(atom)
}

pub(crate) fn sort_ref_rows_with_case(
    repo: &Repository,
    rows: &mut [(String, ObjectId)],
    sorts: &[String],
    ignore_case: bool,
) {
    if sorts.is_empty() {
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        return;
    }
    let version_suffixes = if sorts.iter().any(|spec| {
        spec.trim_start_matches('-').starts_with("version:")
            || spec.trim_start_matches('-').starts_with("v:")
    }) {
        version_sort_suffixes(repo)
    } else {
        Vec::new()
    };
    rows.sort_by(|a, b| {
        for spec in sorts.iter().rev() {
            let descending = spec.starts_with('-');
            let key = spec.trim_start_matches('-');
            let version = key.starts_with("version:") || key.starts_with("v:");
            let atom_key = key
                .strip_prefix("version:")
                .or_else(|| key.strip_prefix("v:"))
                .unwrap_or(key);
            let sort_atom = if matches!(
                atom_key.trim_start_matches('*'),
                "authordate" | "committerdate" | "creatordate" | "taggerdate"
            ) {
                format!("{atom_key}:unix")
            } else {
                atom_key.to_owned()
            };
            let av = atom(repo, &a.0, a.1, &sort_atom);
            let bv = atom(repo, &b.0, b.1, &sort_atom);
            let raw_key = atom_key.trim_start_matches('*') == "raw";
            let ord = if raw_key {
                let raw = |oid: ObjectId| -> Vec<u8> {
                    repo.read_object(&oid)
                        .map(|object| object.data)
                        .unwrap_or_default()
                };
                raw(a.1).cmp(&raw(b.1))
            } else if version {
                version_cmp(&av, &bv, &version_suffixes)
            } else if is_numeric_atom(atom_key) {
                av.parse::<i128>()
                    .unwrap_or(0)
                    .cmp(&bv.parse::<i128>().unwrap_or(0))
            } else if ignore_case {
                av.to_lowercase().cmp(&bv.to_lowercase())
            } else {
                av.cmp(&bv)
            };
            let ord = if descending { ord.reverse() } else { ord };
            if ord != Ordering::Equal {
                return ord;
            }
        }
        a.0.cmp(&b.0)
    });
}

pub(super) fn render_columns(values: &[String], mode: &str, terminal_width: usize) -> Vec<String> {
    if values.is_empty() {
        return Vec::new();
    }
    let branch = mode.starts_with("branch-");
    let column_major = mode.split('-').any(|part| part == "column");
    let dense = branch || mode.split('-').any(|part| part == "dense");
    let spacing = if branch { 1 } else { 2 };
    let name_width = |value: &str| {
        let width = value.chars().count();
        if branch {
            width.saturating_sub(2)
        } else {
            width
        }
    };
    let cell_width = values
        .iter()
        .map(|value| name_width(value))
        .max()
        .unwrap_or(0)
        + if branch { 2 } else { 0 };
    let (columns, rows, widths) = if dense && !branch {
        let max_columns = ((terminal_width.saturating_add(spacing))
            / cell_width.saturating_add(spacing))
        .max(1)
        .min(values.len());
        let row_count = values.len().div_ceil(max_columns);
        let count = values.len().div_ceil(row_count);
        let mut widths = vec![0usize; count];
        for (index, value) in values.iter().enumerate() {
            let column = if column_major {
                index / row_count
            } else {
                index % count
            };
            widths[column] = widths[column].max(name_width(value));
        }
        (count, row_count, widths)
    } else if dense {
        let mut selected = 1usize;
        let mut selected_widths = vec![cell_width];
        for count in (1..=values.len()).rev() {
            let row_count = values.len().div_ceil(count);
            let mut candidate_widths = vec![0usize; count];
            for (index, value) in values.iter().enumerate() {
                let column = if column_major {
                    index / row_count
                } else {
                    index % count
                };
                candidate_widths[column] = candidate_widths[column].max(name_width(value));
            }
            let total = candidate_widths.iter().sum::<usize>()
                + if branch { count * 2 } else { 0 }
                + count.saturating_sub(1) * spacing;
            if total <= terminal_width || count == 1 {
                selected = count;
                selected_widths = candidate_widths;
                break;
            }
        }
        (selected, values.len().div_ceil(selected), selected_widths)
    } else {
        let available = if branch {
            terminal_width.saturating_sub(1)
        } else {
            terminal_width.saturating_add(spacing)
        };
        let count = (available / cell_width.saturating_add(spacing))
            .max(1)
            .min(values.len());
        (
            count,
            values.len().div_ceil(count),
            vec![cell_width.saturating_sub(if branch { 2 } else { 0 }); count],
        )
    };
    let mut lines = Vec::new();
    for row in 0..rows {
        let mut line = String::new();
        for (column, width) in widths.iter().enumerate().take(columns) {
            let index = if column_major {
                column * rows + row
            } else {
                row * columns + column
            };
            let Some(value) = values.get(index) else {
                continue;
            };
            if column > 0 {
                line.push_str(&" ".repeat(spacing));
            }
            line.push_str(value);
            if column + 1 < columns {
                line.push_str(&" ".repeat(width.saturating_sub(name_width(value))));
            }
        }
        lines.push(line.trim_end().to_owned());
    }
    lines
}

fn version_cmp(left: &str, right: &str, suffixes: &[String]) -> Ordering {
    let left = version_sort_key(left, suffixes);
    let right = version_sort_key(right, suffixes);
    let mut a = left.chars().peekable();
    let mut b = right.chars().peekable();
    loop {
        match (a.peek(), b.peek()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let mut an = String::new();
                let mut bn = String::new();
                while a.peek().is_some_and(char::is_ascii_digit) {
                    an.push(a.next().unwrap());
                }
                while b.peek().is_some_and(char::is_ascii_digit) {
                    bn.push(b.next().unwrap());
                }
                let ord = an
                    .trim_start_matches('0')
                    .len()
                    .cmp(&bn.trim_start_matches('0').len())
                    .then_with(|| an.trim_start_matches('0').cmp(bn.trim_start_matches('0')));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(x), Some(y)) => {
                let ord = x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase());
                a.next();
                b.next();
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

fn version_sort_key(value: &str, suffixes: &[String]) -> String {
    if suffixes.is_empty() {
        return value.to_owned();
    }
    let stable_rank = suffixes
        .iter()
        .position(String::is_empty)
        .unwrap_or(suffixes.len());
    let matched = suffixes
        .iter()
        .enumerate()
        .filter(|(_, suffix)| !suffix.is_empty())
        .filter_map(|(rank, suffix)| {
            value
                .find(suffix)
                .map(|position| (position, rank, suffix.len()))
        })
        .min_by_key(|(position, rank, _)| (*position, *rank));
    let (prefix, rank, suffix) = if let Some((position, rank, length)) = matched {
        (&value[..position], rank * 2, &value[position + length..])
    } else if let Some(position) = value.find('-') {
        (&value[..position], stable_rank * 2 + 1, &value[position..])
    } else {
        (value, stable_rank * 2, "")
    };
    let marker = char::from_u32(0xf0000 + rank as u32).unwrap_or('\u{10fffd}');
    format!("{prefix}\0{marker}{suffix}")
}

fn version_sort_suffixes(repo: &Repository) -> Vec<String> {
    let Ok(config) = ori_core::config::Config::read_all(Some(repo)) else {
        return Vec::new();
    };
    let suffixes = config.get_all("versionsort.suffix");
    let prerelease_suffixes = config.get_all("versionsort.prereleasesuffix");
    for (key, entries) in [
        ("versionsort.suffix", &suffixes),
        ("versionsort.prereleasesuffix", &prerelease_suffixes),
    ] {
        for entry in entries {
            if entry.value.is_none() {
                eprintln!("error: missing value for '{key}'");
            }
        }
    }
    let entries = if suffixes.is_empty() {
        prerelease_suffixes
    } else {
        suffixes
    };
    entries
        .into_iter()
        .filter_map(|entry| entry.value.clone())
        .collect()
}

fn is_numeric_atom(key: &str) -> bool {
    matches!(
        key.trim_start_matches('*'),
        "objectsize"
            | "raw:size"
            | "contents:size"
            | "authordate"
            | "committerdate"
            | "creatordate"
            | "taggerdate"
    )
}

fn render_template(
    format: &str,
    repo: &Repository,
    name: &str,
    oid: ObjectId,
    quote: Quote,
    color: bool,
) -> Result<String> {
    render_range(format, 0, format.len(), repo, name, oid, quote, color)
}

pub(super) fn print_line(rendered: &str) -> Result<()> {
    use std::io::Write;
    let mut output = Vec::new();
    for character in rendered.chars() {
        let code = character as u32;
        if (0xF0000..=0xF00FF).contains(&code) {
            output.push((code - 0xF0000) as u8);
        } else {
            let mut buffer = [0; 4];
            output.extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
        }
    }
    output.push(b'\n');
    std::io::stdout().write_all(&output).map_err(Error::from)
}

pub(crate) fn format_ref(
    repo: &Repository,
    name: &str,
    oid: ObjectId,
    format: &str,
) -> Result<String> {
    validate_format(format, Quote::None)?;
    render_template(format, repo, name, oid, Quote::None, false)
}

pub(crate) fn upstream_status(repo: &Repository, name: &str) -> Option<(String, String)> {
    let target = upstream(repo, name);
    if target.is_empty() {
        return None;
    }
    let status = ref_atom(repo, name, "upstream", "track");
    Some((target, status))
}

fn validate_format(format: &str, quote: Quote) -> Result<()> {
    let mut pos = 0;
    while let Some(relative) = format[pos..].find("%(") {
        let start = pos + relative;
        let Some(close) = format[start + 2..].find(')') else {
            return Err(usage("malformed format string"));
        };
        let end = start + 2 + close;
        let spec = &format[start + 2..end];
        if spec == "then" || spec == "else" || spec == "end" {
            pos = end + 1;
            continue;
        }
        if spec == "if" || spec.starts_with("if:") || spec.starts_with("align:") {
            pos = end + 1;
            continue;
        }
        if spec.starts_with("color:") {
            pos = end + 1;
            continue;
        }
        let (key, _) = atom_spec(spec);
        if matches!(quote, Quote::Shell | Quote::Python | Quote::Tcl) && key == "raw" {
            return Err(Error::fatal(
                "--format=raw cannot be used with --python, --shell, --tcl",
            ));
        }
        validate_atom_spec(spec)?;
        pos = end + 1;
    }
    Ok(())
}

fn atom_spec(spec: &str) -> (&str, &str) {
    let spec = spec.strip_prefix('*').unwrap_or(spec);
    for base in [
        "contents:subject",
        "contents:body",
        "contents:signature",
        "contents:lines",
        "contents:size",
        "contents:trailers",
        "trailers",
        "describe",
        "raw:size",
    ] {
        if spec == base {
            return (base, "");
        }
        if let Some(modifiers) = spec
            .strip_prefix(base)
            .and_then(|rest| rest.strip_prefix(':'))
        {
            return (base, modifiers);
        }
        if base == "contents:lines"
            && let Some(modifiers) = spec.strip_prefix("contents:lines=")
        {
            return (base, modifiers);
        }
    }
    spec.split_once(':').unwrap_or((spec, ""))
}

fn validate_atom_spec(spec: &str) -> Result<()> {
    let bare = spec.strip_prefix('*').unwrap_or(spec);
    let (key, modifiers) = atom_spec(spec);
    let known = matches!(
        key,
        "refname"
            | "symref"
            | "objectname"
            | "objecttype"
            | "objectsize"
            | "deltabase"
            | "upstream"
            | "push"
            | "HEAD"
            | "worktreepath"
            | "signature"
            | "ahead-behind"
            | "is-base"
            | "tree"
            | "parent"
            | "numparent"
            | "object"
            | "type"
            | "tag"
            | "author"
            | "authorname"
            | "authoremail"
            | "authordate"
            | "committer"
            | "committername"
            | "committeremail"
            | "committerdate"
            | "tagger"
            | "taggername"
            | "taggeremail"
            | "taggerdate"
            | "creator"
            | "creatorname"
            | "creatoremail"
            | "creatordate"
            | "subject"
            | "body"
            | "contents"
            | "contents:subject"
            | "contents:body"
            | "contents:signature"
            | "contents:lines"
            | "contents:size"
            | "contents:trailers"
            | "trailers"
            | "describe"
            | "raw"
            | "raw:size"
    );
    if !known {
        return Err(Error::fatal(format!("unknown field name: {bare}")));
    }
    if key == "HEAD" && !modifiers.is_empty() {
        return Err(Error::fatal("%(HEAD) does not take arguments"));
    }
    if matches!(key, "ahead-behind" | "is-base") && modifiers.is_empty() {
        return Err(Error::fatal(format!("unrecognized %({key}) argument: ")));
    }
    if modifiers.is_empty() {
        return Ok(());
    }
    let invalid =
        |argument: &str| Error::fatal(format!("unrecognized %({key}) argument: {argument}"));
    if matches!(
        key,
        "authorname" | "committername" | "taggername" | "creatorname"
    ) {
        return validate_modifier_list(key, modifiers, &["mailmap"]);
    }
    if matches!(
        key,
        "authoremail" | "committeremail" | "taggeremail" | "creatoremail"
    ) {
        return validate_modifier_list(key, modifiers, &["mailmap", "trim", "localpart"]);
    }
    if matches!(
        key,
        "authordate" | "committerdate" | "taggerdate" | "creatordate"
    ) {
        let date_formats = [
            "default",
            "default-local",
            "relative",
            "relative-local",
            "short",
            "short-local",
            "local",
            "iso8601",
            "iso8601-local",
            "iso8601-strict",
            "iso8601-strict-local",
            "rfc2822",
            "rfc2822-local",
            "raw",
            "raw-local",
            "unix",
        ];
        if date_formats.contains(&modifiers)
            || modifiers.starts_with("format:")
            || modifiers.starts_with("format-local:")
        {
            return Ok(());
        }
        return Err(invalid(modifiers));
    }
    if matches!(key, "refname" | "symref" | "upstream" | "push") {
        let mut saw_track = false;
        for modifier in modifiers.split([',', ':']) {
            if matches!(
                modifier,
                "short" | "track" | "trackshort" | "nobracket" | "remotename" | "remoteref"
            ) {
                if matches!(modifier, "track" | "trackshort") {
                    if !matches!(key, "upstream" | "push") {
                        return Err(invalid(modifier));
                    }
                    saw_track = true;
                } else if matches!(modifier, "remotename" | "remoteref")
                    && !matches!(key, "upstream" | "push")
                {
                    return Err(invalid(modifier));
                }
            } else if let Some(number) = modifier
                .strip_prefix("lstrip=")
                .or_else(|| modifier.strip_prefix("rstrip="))
                .or_else(|| modifier.strip_prefix("strip="))
            {
                if number.parse::<i32>().is_err() || saw_track {
                    return Err(invalid(modifier));
                }
            } else {
                return Err(invalid(modifier));
            }
        }
        if modifiers
            .split([',', ':'])
            .any(|modifier| modifier == "nobracket")
            && !saw_track
        {
            return Err(invalid("nobracket"));
        }
        return Ok(());
    }
    if matches!(key, "objectname" | "tree" | "parent" | "object") {
        if modifiers == "short" {
            return Ok(());
        }
        if let Some(length) = modifiers.strip_prefix("short=") {
            if length.parse::<usize>().is_ok_and(|n| n > 0) {
                return Ok(());
            }
            return Err(Error::fatal(format!(
                "positive value expected '{length}' in %({spec})"
            )));
        }
        return Err(invalid(modifiers));
    }
    if key == "objectsize" && modifiers == "disk" {
        return Ok(());
    }
    if key == "contents:lines" && modifiers.parse::<usize>().is_ok() {
        return Ok(());
    }
    if matches!(key, "ahead-behind" | "is-base") {
        return Ok(());
    }
    if matches!(key, "trailers" | "contents:trailers") {
        for option in modifiers.split(',') {
            if option == "key" {
                return Err(Error::fatal("expected %(trailers:key=<value>)"));
            }
            if !matches!(option, "only" | "unfold" | "keyonly" | "valueonly")
                && ![
                    "only=",
                    "unfold=",
                    "keyonly=",
                    "valueonly=",
                    "key=",
                    "separator=",
                    "key_value_separator=",
                ]
                .iter()
                .any(|prefix| option.starts_with(prefix))
            {
                return Err(Error::fatal(format!(
                    "unknown %(trailers) argument: {option}"
                )));
            }
        }
        return Ok(());
    }
    if key == "describe" {
        let mut rest = modifiers;
        while !rest.is_empty() {
            let (option, remainder) = rest.split_once(',').unwrap_or((rest, ""));
            if !matches!(option, "tags" | "tags=true" | "tags=false")
                && !option.starts_with("abbrev=")
                && !option.starts_with("match=")
                && !option.starts_with("exclude=")
            {
                return Err(Error::fatal(format!(
                    "unrecognized %(describe) argument: {rest}"
                )));
            }
            rest = remainder;
        }
        return Ok(());
    }
    if key == "signature"
        && matches!(
            modifiers,
            "grade" | "signer" | "key" | "fingerprint" | "primarykeyfingerprint" | "trustlevel"
        )
    {
        return Ok(());
    }
    if matches!(key, "subject" | "contents:subject") && modifiers == "sanitize" {
        return Ok(());
    }
    if key == "contents" && modifiers == "signature" {
        return Ok(());
    }
    Err(invalid(modifiers))
}

fn validate_modifier_list(key: &str, modifiers: &str, allowed: &[&str]) -> Result<()> {
    let mut rest = modifiers;
    while !rest.is_empty() || modifiers.ends_with(',') {
        let part = rest.split_once(',').map_or(rest, |(head, _)| head);
        let remainder = rest.split_once(',').map(|(_, tail)| tail).unwrap_or("");
        if allowed.contains(&part) {
            if remainder.is_empty() {
                if rest.ends_with(',') {
                    return Err(Error::fatal(format!("unrecognized %({key}) argument: ")));
                }
                return Ok(());
            }
            rest = remainder;
            continue;
        }
        let suffix = ["mailmap", "trim", "localpart"]
            .iter()
            .find_map(|known| part.strip_prefix(known))
            .unwrap_or(part);
        let argument = if remainder.is_empty() {
            suffix
        } else {
            &modifiers[modifiers.len() - rest.len()..]
        };
        return Err(Error::fatal(format!(
            "unrecognized %({key}) argument: {argument}"
        )));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn render_range(
    format: &str,
    mut pos: usize,
    end: usize,
    repo: &Repository,
    name: &str,
    oid: ObjectId,
    quote: Quote,
    color: bool,
) -> Result<String> {
    let mut out = String::new();
    let mut active_color = false;
    while pos < end {
        let Some(relative) = format[pos..end].find('%') else {
            out.push_str(&format[pos..end]);
            break;
        };
        let percent = pos + relative;
        out.push_str(&format[pos..percent]);
        if percent + 1 >= end {
            out.push('%');
            break;
        }
        let next = format.as_bytes()[percent + 1];
        if next == b'%' {
            out.push('%');
            pos = percent + 2;
            continue;
        }
        if next.is_ascii_hexdigit()
            && percent + 2 < end
            && format.as_bytes()[percent + 2].is_ascii_hexdigit()
        {
            let byte = u8::from_str_radix(&format[percent + 1..percent + 3], 16).unwrap_or(b'?');
            out.push(char::from(byte));
            pos = percent + 3;
            continue;
        }
        if next != b'(' {
            out.push('%');
            pos = percent + 1;
            continue;
        }
        let Some(close_rel) = format[percent + 2..end].find(')') else {
            return Err(usage("malformed format string"));
        };
        let close = percent + 2 + close_rel;
        let directive = &format[percent + 2..close];
        if directive == "then" || directive == "else" || directive == "end" {
            return Err(usage("unmatched format directive"));
        }
        if directive == "if" || directive.starts_with("if:") {
            let (then, otherwise, finish) = find_conditional(format, close + 1, end)?;
            let test = render_range(format, close + 1, then, repo, name, oid, Quote::None, color)?
                .trim()
                .to_owned();
            let condition = directive.strip_prefix("if:").unwrap_or("");
            let pass = if let Some(value) = condition.strip_prefix("equals=") {
                test == value
            } else if let Some(value) = condition.strip_prefix("notequals=") {
                test != value
            } else {
                !test.is_empty()
            };
            let branch_start = if pass {
                then + "%(then)".len()
            } else {
                otherwise.map(|x| x + "%(else)".len()).unwrap_or(finish)
            };
            let branch_end = if pass {
                otherwise.unwrap_or(finish)
            } else {
                finish
            };
            if branch_start <= branch_end {
                out.push_str(&render_range(
                    format,
                    branch_start,
                    branch_end,
                    repo,
                    name,
                    oid,
                    quote,
                    color,
                )?);
            }
            pos = finish + "%(end)".len();
            continue;
        }
        if let Some(align) = directive.strip_prefix("align:") {
            let finish = find_end(format, close + 1, end)?;
            let content = render_range(
                format,
                close + 1,
                finish,
                repo,
                name,
                oid,
                Quote::None,
                color,
            )?;
            let (width, side) = parse_align(align);
            let pad = width.saturating_sub(content.chars().count());
            let (left, right) = match side.as_str() {
                "right" => (pad, 0),
                "middle" => (pad / 2, pad - pad / 2),
                _ => (0, pad),
            };
            let aligned = format!("{}{}{}", " ".repeat(left), content, " ".repeat(right));
            out.push_str(&quote_literal(&aligned, quote));
            pos = finish + "%(end)".len();
            continue;
        }
        if let Some(color_spec) = directive.strip_prefix("color:") {
            if color {
                out.push_str(&ansi_color(color_spec));
                active_color = color_spec != "reset";
            }
        } else {
            let value = atom(repo, name, oid, directive);
            out.push_str(&quote_literal(&value, quote));
        }
        pos = close + 1;
    }
    if active_color {
        out.push_str(&ansi_color("reset"));
    }
    Ok(out)
}

fn find_conditional(
    format: &str,
    start: usize,
    end: usize,
) -> Result<(usize, Option<usize>, usize)> {
    let mut pos = start;
    let mut depth = 0usize;
    let mut then_at = None;
    let mut else_at = None;
    while pos < end {
        let Some(rel) = format[pos..end].find("%(") else {
            break;
        };
        pos += rel;
        let close = format[pos + 2..end]
            .find(')')
            .map(|n| pos + 2 + n)
            .ok_or_else(|| usage("malformed format string"))?;
        let d = &format[pos + 2..close];
        if d == "if" || d.starts_with("if:") || d.starts_with("align:") {
            depth += 1;
        } else if d == "end" {
            if depth == 0 {
                return Ok((
                    then_at.ok_or_else(|| usage("%(if) without %(then)"))?,
                    else_at,
                    pos,
                ));
            }
            depth -= 1;
        } else if depth == 0 && d == "then" && then_at.is_none() {
            then_at = Some(pos);
        } else if depth == 0 && d == "else" {
            else_at = Some(pos);
        }
        pos = close + 1;
    }
    Err(usage("unterminated format directive"))
}
fn find_end(format: &str, start: usize, end: usize) -> Result<usize> {
    let mut pos = start;
    let mut depth = 0usize;
    while pos < end {
        let Some(rel) = format[pos..end].find("%(") else {
            break;
        };
        pos += rel;
        let close = format[pos + 2..end]
            .find(')')
            .map(|n| pos + 2 + n)
            .ok_or_else(|| usage("malformed format string"))?;
        let d = &format[pos + 2..close];
        if d == "if" || d.starts_with("if:") || d.starts_with("align:") {
            depth += 1;
        } else if d == "end" {
            if depth == 0 {
                return Ok(pos);
            }
            depth -= 1;
        }
        pos = close + 1;
    }
    Err(usage("unterminated format directive"))
}
fn parse_align(value: &str) -> (usize, String) {
    let mut width = 0;
    let mut side = "left".to_owned();
    for item in value.split(',') {
        let (key, val) = item.split_once('=').unwrap_or(("", item));
        if key == "width" || key.is_empty() {
            width = val.parse().unwrap_or(0);
        }
        if key == "position" || matches!(val, "left" | "right" | "middle") {
            side = val.to_owned();
        }
    }
    (width, side)
}

fn quote_literal(value: &str, quote: Quote) -> String {
    match quote {
        Quote::None => value.to_owned(),
        Quote::Shell => format!("'{}'", value.replace('\'', "'\\''")),
        Quote::Perl => format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'")),
        Quote::Python => format!(
            "'{}'",
            value.escape_default().to_string().replace('\'', "\\'")
        ),
        Quote::Tcl => format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\"")),
    }
}

fn trim_message_newlines(mut message: &str) -> &str {
    while let Some(rest) = message
        .strip_prefix("\r\n")
        .or_else(|| message.strip_prefix('\n'))
    {
        message = rest;
    }
    message
}

fn message_parts(message: &str) -> Option<(&str, &str)> {
    let crlf = message.find("\r\n\r\n").map(|position| (position, 4));
    let lf = message.find("\n\n").map(|position| (position, 2));
    match (crlf, lf) {
        (Some((crlf_pos, _)), Some((lf_pos, lf_len))) if lf_pos < crlf_pos => {
            Some((&message[..lf_pos], &message[lf_pos + lf_len..]))
        }
        (Some((position, length)), _) => {
            Some((&message[..position], &message[position + length..]))
        }
        (None, Some((position, length))) => {
            Some((&message[..position], &message[position + length..]))
        }
        (None, None) => None,
    }
}

fn atom(repo: &Repository, name: &str, oid: ObjectId, spec: &str) -> String {
    let star = spec.starts_with('*');
    let (key, modifiers) = atom_spec(spec);
    let mut effective_oid = oid;
    let mut object = repo.read_object(&oid).ok();
    let mut peeled = false;
    if star {
        for _ in 0..32 {
            let Some(tag) = object
                .as_ref()
                .filter(|object| object.kind == ObjectKind::Tag)
            else {
                break;
            };
            peeled = true;
            let Some(target) = header_value(&tag.data, "object")
                .and_then(|value| std::str::from_utf8(value).ok())
                .and_then(|value| ObjectId::from_hex(repo.hash, value).ok())
            else {
                break;
            };
            effective_oid = target;
            object = repo.read_object(&target).ok();
        }
        if !peeled {
            object = None;
        }
    }
    let mut value = match key {
        "refname" => name.to_owned(),
        "objectname" => {
            if star && !peeled {
                String::new()
            } else {
                effective_oid.to_string()
            }
        }
        "objecttype" => object
            .as_ref()
            .map(|o| o.kind.as_str().to_owned())
            .unwrap_or_default(),
        "objectsize" | "raw:size" => {
            if key == "objectsize" && modifiers == "disk" {
                disk_object_size(repo, effective_oid)
            } else {
                object
                    .as_ref()
                    .map(|o| o.data.len().to_string())
                    .unwrap_or_default()
            }
        }
        "raw" => object
            .as_ref()
            .map(|o| encode_raw(&o.data))
            .unwrap_or_default(),
        "HEAD" => match repo.read_ref_value("HEAD") {
            Ok(Some(ori_core::refs::RefValue::Symbolic(target))) if target == name => "*".into(),
            _ => " ".into(),
        },
        "symref" => match repo.read_ref_value(name) {
            Ok(Some(ori_core::refs::RefValue::Symbolic(target))) => target,
            _ => String::new(),
        },
        "deltabase" => {
            if star && !peeled {
                String::new()
            } else {
                "0".repeat(repo.hash.size() * 2)
            }
        }
        "upstream" => ref_atom(repo, name, "upstream", modifiers),
        "push" => ref_atom(repo, name, "push", modifiers),
        "ahead-behind" => ahead_behind(repo, oid, modifiers),
        "is-base" => is_base(repo, name, oid, modifiers),
        "describe" => {
            if star && !peeled {
                String::new()
            } else {
                describe_ref(repo, effective_oid, modifiers)
            }
        }
        "signature" => signature_atom(object.as_ref(), modifiers),
        "worktreepath" => worktree_path(repo, name),
        _ => object
            .as_ref()
            .map(|o| object_field(repo, o.kind, &o.data, key, modifiers))
            .unwrap_or_default(),
    };
    if key == "refname" {
        value = modify_refname(repo, value, modifiers);
    } else if key == "symref" {
        value = modify_symrefname(value, modifiers);
    } else if key == "objectname" || key == "tree" || key == "parent" || key == "object" {
        value = modify_oid(repo, value, modifiers);
    } else if matches!(
        key,
        "authordate" | "committerdate" | "taggerdate" | "creatordate"
    ) {
        value = format_date_atom(
            &value,
            if modifiers.is_empty() {
                "default"
            } else {
                modifiers
            },
        );
    } else if matches!(
        key,
        "authoremail" | "committeremail" | "taggeremail" | "creatoremail"
    ) {
        value = modify_email(value, modifiers);
    }
    value
}

fn object_field(
    repo: &Repository,
    kind: ObjectKind,
    data: &[u8],
    key: &str,
    modifiers: &str,
) -> String {
    if key == "raw" {
        return encode_raw(data);
    }
    let headers = &data[..data
        .windows(2)
        .position(|w| w == b"\n\n")
        .unwrap_or(data.len())];
    let body = data
        .windows(2)
        .position(|w| w == b"\n\n")
        .map(|p| &data[p + 2..])
        .unwrap_or(&[]);
    let header = headers
        .split(|b| *b == b'\n')
        .filter_map(|line| {
            let split = line.iter().position(|b| *b == b' ')?;
            Some((&line[..split], &line[split + 1..]))
        })
        .collect::<Vec<_>>();
    if key == "numparent" {
        return if kind == ObjectKind::Commit {
            header
                .iter()
                .filter(|(header, _)| *header == b"parent")
                .count()
                .to_string()
        } else {
            String::new()
        };
    }
    if key == "tree" || key == "parent" || key == "object" || key == "type" || key == "tag" {
        return header
            .iter()
            .find(|(k, _)| *k == key.as_bytes())
            .map(|(_, v)| String::from_utf8_lossy(v).into_owned())
            .unwrap_or_default();
    }
    if matches!(key, "author" | "committer" | "tagger") {
        return header
            .iter()
            .find(|(k, _)| *k == key.as_bytes())
            .map(|(_, v)| String::from_utf8_lossy(v).into_owned())
            .unwrap_or_default();
    }
    for (role, header_name) in [
        ("author", "author"),
        ("committer", "committer"),
        ("tagger", "tagger"),
        (
            "creator",
            if kind == ObjectKind::Tag {
                "tagger"
            } else {
                "committer"
            },
        ),
    ] {
        if let Some(part) = key.strip_prefix(role) {
            let raw = header
                .iter()
                .find(|(k, _)| *k == header_name.as_bytes())
                .map(|(_, v)| *v);
            if let Some(raw) = raw {
                let text = String::from_utf8_lossy(raw);
                if role == "creator" && part.is_empty() {
                    return text.to_string();
                }
                let (mut name, mut email) = parse_identity(&text);
                if modifiers.split(',').any(|modifier| modifier == "mailmap") {
                    (name, email) = map_identity(repo, &name, &email);
                }
                if part == "name" {
                    return name;
                }
                if part == "email" {
                    return if email.is_empty() {
                        String::new()
                    } else {
                        format!("<{email}>")
                    };
                }
                if part == "date" {
                    let fields = text.split_whitespace().collect::<Vec<_>>();
                    return if fields.len() >= 2 {
                        format!("{} {}", fields[fields.len() - 2], fields[fields.len() - 1])
                    } else {
                        String::new()
                    };
                }
            }
        }
    }
    if key == "subject" || key == "contents:subject" {
        let message = String::from_utf8_lossy(body);
        let subject = if message.starts_with('\n') || message.starts_with("\r\n") {
            String::new()
        } else {
            message_parts(&message)
                .map(|(subject, _)| subject)
                .unwrap_or(&message)
                .lines()
                .map(str::trim_end)
                .collect::<Vec<_>>()
                .join(" ")
        };
        return if modifiers == "sanitize" {
            sanitize_subject(&subject)
        } else {
            subject
        };
    }
    if key == "body" || key == "contents:body" {
        let text = String::from_utf8_lossy(body);
        return message_parts(&text)
            .map(|(_, content)| trim_message_newlines(content).to_owned())
            .unwrap_or_default();
    }
    if key == "contents" {
        return String::from_utf8_lossy(body).into_owned();
    }
    if key == "contents:size" {
        return body.len().to_string();
    }
    if key == "contents:lines" {
        let limit = modifiers.parse::<usize>().unwrap_or(usize::MAX);
        let message = String::from_utf8_lossy(body);
        let lines = message.lines().take(limit).collect::<Vec<_>>();
        return lines.join("\n").replace('\n', "\n    ");
    }
    if key == "trailers" || key == "contents:trailers" {
        return format_trailers(body, modifiers);
    }
    if key == "contents:signature" {
        return tag_signature(body);
    }
    if key == "creatordate" {
        return header
            .iter()
            .find(|(k, _)| {
                *k == if kind == ObjectKind::Tag {
                    &b"tagger"[..]
                } else {
                    &b"committer"[..]
                }
            })
            .map(|(_, v)| {
                let fields = String::from_utf8_lossy(v)
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect::<Vec<_>>();
                if fields.len() >= 2 {
                    format!("{} {}", fields[fields.len() - 2], fields[fields.len() - 1])
                } else {
                    String::new()
                }
            })
            .unwrap_or_default();
    }
    String::new()
}

fn encode_raw(data: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(data) {
        return text.to_owned();
    }
    data.iter()
        .map(|byte| char::from_u32(0xF0000 + u32::from(*byte)).unwrap())
        .collect()
}

fn disk_object_size(repo: &Repository, oid: ObjectId) -> String {
    let hex = oid.to_string();
    for directory in repo.object_directories().unwrap_or_default() {
        let path = directory.join(&hex[..2]).join(&hex[2..]);
        if let Ok(metadata) = std::fs::metadata(path) {
            return metadata.len().to_string();
        }
    }
    repo.read_object(&oid)
        .map(|object| object.data.len().to_string())
        .unwrap_or_default()
}

fn parse_identity(text: &str) -> (String, String) {
    let name = text
        .split_once(" <")
        .map(|(name, _)| name)
        .unwrap_or("")
        .to_owned();
    let email = text
        .split_once('<')
        .and_then(|(_, rest)| rest.split_once('>').map(|(email, _)| email))
        .unwrap_or("")
        .to_owned();
    (name, email)
}

fn map_identity(repo: &Repository, name: &str, email: &str) -> (String, String) {
    let mut paths = Vec::new();
    if let Some(worktree) = &repo.worktree {
        paths.push(worktree.join(".mailmap"));
    }
    if let Ok(config) = ori_core::config::Config::read_all(Some(repo))
        && let Some(path) = config.value("mailmap.file")
    {
        let path = std::path::PathBuf::from(path);
        paths.push(if path.is_absolute() {
            path
        } else {
            repo.worktree
                .as_ref()
                .map_or(path.clone(), |root| root.join(path))
        });
    }
    for path in paths {
        let Ok(contents) = std::fs::read_to_string(path) else {
            continue;
        };
        for line in contents
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
        {
            let mut identities = Vec::new();
            let mut rest = line;
            while let Some(open) = rest.find('<') {
                let Some(close) = rest[open + 1..].find('>') else {
                    break;
                };
                let close = open + 1 + close;
                identities.push((
                    rest[..open].trim().to_owned(),
                    rest[open + 1..close].trim().to_owned(),
                ));
                rest = &rest[close + 1..];
            }
            let Some((canonical_name, canonical_email)) = identities.first() else {
                continue;
            };
            if identities.len() == 1 && email == canonical_email {
                return (
                    if canonical_name.is_empty() {
                        name.to_owned()
                    } else {
                        canonical_name.clone()
                    },
                    canonical_email.clone(),
                );
            }
            if let Some((alias_name, alias_email)) = identities.last()
                && email == alias_email
                && (alias_name.is_empty() || name == alias_name)
            {
                return (
                    if canonical_name.is_empty() {
                        name.to_owned()
                    } else {
                        canonical_name.clone()
                    },
                    canonical_email.clone(),
                );
            }
        }
    }
    (name.to_owned(), email.to_owned())
}

fn sanitize_subject(subject: &str) -> String {
    let mut result = String::new();
    let mut separator = false;
    for ch in subject.chars() {
        if ch.is_whitespace() {
            separator = !result.is_empty();
        } else if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            if separator {
                result.push('-');
            }
            separator = false;
            result.push(ch);
        } else {
            separator = !result.is_empty();
        }
    }
    result.trim_matches('-').to_owned()
}

fn format_trailers(body: &[u8], modifiers: &str) -> String {
    let lines = String::from_utf8_lossy(body)
        .lines()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let mut start = lines.len();
    while start > 0 && lines[start - 1].trim().is_empty() {
        start -= 1;
    }
    while start > 0 && !lines[start - 1].trim().is_empty() {
        start -= 1;
    }
    let mut records: Vec<(Option<(String, String)>, String)> = Vec::new();
    for line in &lines[start..] {
        if (line.starts_with(' ') || line.starts_with('\t'))
            && records.last().is_some_and(|(trailer, _)| trailer.is_some())
        {
            if let Some((Some((_, value)), raw)) = records.last_mut() {
                value.push('\n');
                value.push_str(line.trim_start());
                raw.push('\n');
                raw.push_str(line);
            }
        } else if let Some((key, value)) = line.split_once(':')
            && !key.is_empty()
            && key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            records.push((
                Some((key.trim().to_owned(), value.trim_start().to_owned())),
                line.clone(),
            ));
        } else {
            records.push((None, line.clone()));
        }
    }
    let mut keys = Vec::new();
    let mut separator = "\n".to_owned();
    let mut custom_separator = false;
    let mut key_value_separator = ": ".to_owned();
    let mut only = false;
    let mut only_specified = false;
    let mut unfold = false;
    let mut key_only = false;
    let mut value_only = false;
    for option in modifiers.split(',') {
        if let Some(key) = option.strip_prefix("key=") {
            keys.push(key.trim_end_matches(':').to_ascii_lowercase());
        }
        if let Some(value) = option.strip_prefix("separator=") {
            separator = decode_format_escapes(value);
            custom_separator = true;
        }
        if let Some(value) = option.strip_prefix("key_value_separator=") {
            key_value_separator = decode_format_escapes(value);
        }
        if let Some(value) = option.strip_prefix("only=") {
            only = !matches!(value, "no" | "false" | "0");
            only_specified = true;
        } else if option == "only" {
            only = true;
            only_specified = true;
        }
        if let Some(value) = option.strip_prefix("unfold=") {
            unfold = !matches!(value, "no" | "false" | "0");
        } else if option == "unfold" {
            unfold = true;
        }
        if let Some(value) = option.strip_prefix("keyonly=") {
            key_only = !matches!(value, "no" | "false" | "0");
        } else if option == "keyonly" {
            key_only = true;
        }
        if let Some(value) = option.strip_prefix("valueonly=") {
            value_only = !matches!(value, "no" | "false" | "0");
        } else if option == "valueonly" {
            value_only = true;
        }
    }
    let output = records
        .into_iter()
        .filter_map(|(trailer, raw)| match trailer {
            Some((key, value))
                if keys.is_empty()
                    || keys.iter().any(|wanted| wanted.eq_ignore_ascii_case(&key)) =>
            {
                if !unfold && !key_only && !value_only && key_value_separator == ": " {
                    return Some(raw);
                }
                let value = if unfold {
                    value.replace('\n', " ")
                } else {
                    value
                };
                Some(if key_only {
                    key
                } else if value_only {
                    value
                } else {
                    format!("{key}{key_value_separator}{value}")
                })
            }
            Some(_) => None,
            None if !only && (keys.is_empty() || only_specified) => Some(raw),
            None => None,
        })
        .collect::<Vec<_>>()
        .join(&separator);
    if output.is_empty() || custom_separator {
        output
    } else {
        output + "\n"
    }
}

fn decode_format_escapes(value: &str) -> String {
    let mut result = String::new();
    let mut rest = value;
    while let Some(i) = rest.find("%x") {
        result.push_str(&rest[..i]);
        if let Some(hex) = rest.get(i + 2..i + 4).filter(|hex| hex.len() == 2)
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            result.push(char::from(byte));
            rest = &rest[i + 4..];
        } else {
            result.push_str("%x");
            rest = &rest[i + 2..];
        }
    }
    result.push_str(rest);
    result
}

fn tag_signature(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    text.find("-----BEGIN PGP SIGNATURE-----")
        .map(|start| text[start..].trim_end_matches('\n').to_owned())
        .unwrap_or_default()
}

fn signature_atom(object: Option<&ori_core::object::GitObject>, modifier: &str) -> String {
    let Some(object) = object else {
        return String::new();
    };
    let signature = if object.kind == ObjectKind::Tag {
        let body = object
            .data
            .windows(2)
            .position(|w| w == b"\n\n")
            .map(|i| &object.data[i + 2..])
            .unwrap_or(&[]);
        tag_signature(body)
    } else {
        let mut lines = Vec::new();
        let mut active = false;
        for line in object.data.split(|b| *b == b'\n') {
            if let Some(value) = line.strip_prefix(b"gpgsig ") {
                active = true;
                lines.push(String::from_utf8_lossy(value).into_owned());
            } else if active && line.starts_with(b" ") {
                lines.push(String::from_utf8_lossy(&line[1..]).into_owned());
            } else if active {
                break;
            }
        }
        lines.join("\n")
    };
    match modifier {
        "" => signature,
        "grade" => {
            if signature.is_empty() {
                "N".into()
            } else {
                "E".into()
            }
        }
        _ => String::new(),
    }
}

fn ansi_color(spec: &str) -> String {
    let mut codes = Vec::new();
    for item in spec.split_whitespace() {
        let code = match item {
            "reset" => "0",
            "bold" => "1",
            "dim" => "2",
            "italic" => "3",
            "ul" => "4",
            "blink" => "5",
            "reverse" => "7",
            "black" => "30",
            "red" => "31",
            "green" => "32",
            "yellow" => "33",
            "blue" => "34",
            "magenta" => "35",
            "cyan" => "36",
            "white" => "37",
            "brightblack" => "90",
            "brightred" => "91",
            "brightgreen" => "92",
            "brightyellow" => "93",
            "brightblue" => "94",
            "brightmagenta" => "95",
            "brightcyan" => "96",
            "brightwhite" => "97",
            _ => continue,
        };
        codes.push(code);
    }
    if codes.is_empty() {
        String::new()
    } else {
        format!("\x1b[{}m", codes.join(";"))
    }
}

fn format_date_atom(value: &str, format: &str) -> String {
    let mut parts = value.split_whitespace();
    let Some(timestamp) = parts.next().and_then(|s| s.parse::<i64>().ok()) else {
        return String::new();
    };
    let tz = parts.next().unwrap_or("+0000");
    let sign = if tz.starts_with('-') { -1 } else { 1 };
    let digits = tz.trim_start_matches(['+', '-']);
    let offset = if digits.len() == 4 {
        (digits[..2].parse::<i32>().unwrap_or(0) * 60 + digits[2..].parse::<i32>().unwrap_or(0))
            * sign
    } else {
        0
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    ori_core::date::format_date(ori_core::date::Date::new(timestamp, offset), format, now)
        .unwrap_or_default()
}

fn modify_email(value: String, modifiers: &str) -> String {
    let mut email = value;
    if modifiers
        .split(',')
        .any(|part| part == "trim" || part == "localpart")
    {
        email = email
            .trim_start_matches('<')
            .trim_end_matches('>')
            .to_owned();
    }
    if modifiers.split(',').any(|part| part == "localpart") {
        email = email.split('@').next().unwrap_or(&email).to_owned();
    }
    email
}

fn ref_atom(repo: &Repository, name: &str, key: &str, modifiers: &str) -> String {
    let mods = modifiers.split([',', ':']).collect::<Vec<_>>();
    if mods.contains(&"remotename") || mods.contains(&"remoteref") {
        let Some(branch) = name.strip_prefix("refs/heads/") else {
            return String::new();
        };
        let Ok(config) = ori_core::config::Config::read_all(Some(repo)) else {
            return String::new();
        };
        if key == "push" {
            let remote = push_remote_name(&config, branch);
            return if mods.contains(&"remotename") {
                remote.unwrap_or_default()
            } else {
                push_remote_ref(repo, branch, &config)
                    .map(|(_, target)| target)
                    .unwrap_or_default()
            };
        }
        return if mods.contains(&"remotename") {
            config
                .value(&format!("branch.{branch}.remote"))
                .unwrap_or("")
                .to_owned()
        } else {
            config
                .value(&format!("branch.{branch}.merge"))
                .unwrap_or("")
                .to_owned()
        };
    }
    let target = if key == "push" {
        push_ref(repo, name)
    } else {
        upstream(repo, name)
    };
    if mods.contains(&"track") || mods.contains(&"trackshort") {
        if target.is_empty() {
            return String::new();
        }
        let Ok(target_oid) = repo.resolve_ref(&target) else {
            return if mods.contains(&"trackshort") {
                String::new()
            } else if mods.contains(&"nobracket") {
                "gone".into()
            } else {
                "[gone]".into()
            };
        };
        let Ok(source_oid) = repo.resolve_ref(name) else {
            return String::new();
        };
        let (Ok(source), Ok(upstream)) = (
            reachable_commits(
                repo,
                &[revision::resolve_commit(repo, &source_oid.to_string()).unwrap_or(source_oid)],
                false,
            ),
            reachable_commits(
                repo,
                &[revision::resolve_commit(repo, &target_oid.to_string()).unwrap_or(target_oid)],
                false,
            ),
        ) else {
            return String::new();
        };
        let ahead = source
            .keys()
            .filter(|id| !upstream.contains_key(id))
            .count();
        let behind = upstream
            .keys()
            .filter(|id| !source.contains_key(id))
            .count();
        if mods.contains(&"trackshort") {
            return match (ahead > 0, behind > 0) {
                (true, true) => "<>",
                (true, false) => ">",
                (false, true) => "<",
                (false, false) => "=",
            }
            .to_owned();
        }
        if ahead == 0 && behind == 0 {
            return String::new();
        }
        let mut parts = Vec::new();
        if ahead > 0 {
            parts.push(format!("ahead {ahead}"));
        }
        if behind > 0 {
            parts.push(format!("behind {behind}"));
        }
        let value = parts.join(", ");
        return if mods.contains(&"nobracket") {
            value
        } else {
            format!("[{value}]")
        };
    }
    let short = mods.contains(&"short");
    let mut target = if short {
        preferred_short_ref(&target)
    } else {
        target
    };
    let modifiers = mods
        .into_iter()
        .filter(|m| !matches!(*m, "short" | "nobracket" | "remotename" | "remoteref"))
        .collect::<Vec<_>>()
        .join(":");
    target = modify_refname(repo, target, &modifiers);
    target
}

fn ahead_behind(repo: &Repository, oid: ObjectId, target: &str) -> String {
    let source = match revision::resolve_commit(repo, &oid.to_string()) {
        Ok(source) => source,
        Err(_) => {
            if repo
                .read_object(&oid)
                .is_ok_and(|object| object.kind == ObjectKind::Blob)
            {
                eprintln!("error: object {oid} is a blob, not a commit");
            }
            return String::new();
        }
    };
    let Ok(target) = revision::resolve_commit(repo, target) else {
        return String::new();
    };
    let (Ok(source), Ok(target)) = (
        reachable_commits(repo, &[source], false),
        reachable_commits(repo, &[target], false),
    ) else {
        return String::new();
    };
    let ahead = source.keys().filter(|id| !target.contains_key(id)).count();
    let behind = target.keys().filter(|id| !source.contains_key(id)).count();
    format!("{ahead} {behind}")
}

fn is_base(repo: &Repository, name: &str, oid: ObjectId, target: &str) -> String {
    let target_name = target.to_owned();
    let (Ok(target), Ok(refs)) = (
        revision::resolve_commit(repo, target),
        repo.enumerate_refs(),
    ) else {
        return String::new();
    };
    let exact_name = refs
        .iter()
        .find(|(candidate_name, candidate_oid)| {
            candidate_name
                .strip_prefix("refs/heads/")
                .or_else(|| candidate_name.strip_prefix("refs/tags/"))
                == Some(target_name.as_str())
                && revision::resolve_commit(repo, &candidate_oid.to_string()).ok() == Some(target)
        })
        .map(|(candidate, _)| candidate.clone());
    let Ok(target_chain) = first_parent_chain(repo, target) else {
        return String::new();
    };
    let mut best: Option<(usize, String)> = None;
    for (candidate_name, candidate_oid) in refs {
        report_invalid_base_ref(repo, candidate_oid);
        let Ok(candidate) = revision::resolve_commit(repo, &candidate_oid.to_string()) else {
            continue;
        };
        let Ok(chain) = first_parent_chain(repo, candidate) else {
            continue;
        };
        if !target_chain.iter().any(|id| chain.contains(id)) {
            continue;
        }
        let distance = target_chain.iter().filter(|id| !chain.contains(id)).count();
        if best.as_ref().is_none_or(|(old, _)| distance < *old) {
            best = Some((distance, candidate_name));
        }
    }
    let _ = oid;
    if let Some(exact) = exact_name {
        return if exact == name {
            format!("({target_name})")
        } else {
            String::new()
        };
    }
    best.filter(|(_, candidate)| candidate == name)
        .map(|_| format!("({target_name})"))
        .unwrap_or_default()
}

fn report_invalid_base_ref(repo: &Repository, oid: ObjectId) {
    static REPORTED: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashSet<&'static str>>,
    > = std::sync::OnceLock::new();
    let Some(mut reported) = REPORTED.get_or_init(Default::default).lock().ok() else {
        return;
    };
    let Ok(object) = repo.read_object(&oid) else {
        return;
    };
    match object.kind {
        ObjectKind::Blob => {
            if reported.insert("blob") {
                eprintln!("error: object {oid} is a commit, not a blob");
            }
        }
        ObjectKind::Tag => {
            let target = header_value(&object.data, "object")
                .and_then(|value| std::str::from_utf8(value).ok())
                .and_then(|value| ObjectId::from_hex(repo.hash, value).ok());
            let expected = header_value(&object.data, "type")
                .and_then(|value| std::str::from_utf8(value).ok());
            if let Some(target) = target
                && let Ok(target_object) = repo.read_object(&target)
                && expected.is_some_and(|kind| kind != target_object.kind.as_str())
                && reported.insert("tag")
            {
                eprintln!("error: bad tag pointer to {target}");
            }
        }
        _ => {}
    }
}

fn first_parent_chain(repo: &Repository, start: ObjectId) -> Result<Vec<ObjectId>> {
    let mut chain = Vec::new();
    let mut current = Some(start);
    while let Some(oid) = current {
        if chain.contains(&oid) {
            break;
        }
        chain.push(oid);
        current = revision::read_commit(repo, oid)?.parents.first().copied();
    }
    Ok(chain)
}

fn describe_ref(repo: &Repository, oid: ObjectId, modifiers: &str) -> String {
    let Ok(target) = revision::resolve_commit(repo, &oid.to_string()) else {
        return String::new();
    };
    let mut tags = false;
    let mut abbrev = 7usize;
    let mut patterns = Vec::new();
    let mut excludes = Vec::new();
    for opt in modifiers.split(',') {
        if matches!(opt, "tags" | "tags=true") {
            tags = true;
        }
        if opt == "tags=false" {
            tags = false;
        }
        if let Some(value) = opt.strip_prefix("abbrev=") {
            abbrev = value.parse().unwrap_or(7);
        }
        if let Some(value) = opt.strip_prefix("match=") {
            patterns.push(value);
        }
        if let Some(value) = opt.strip_prefix("exclude=") {
            excludes.push(value);
        }
    }
    let (Ok(distances), Ok(refs)) = (ancestry_distances(repo, target), repo.enumerate_refs())
    else {
        return String::new();
    };
    let mut candidates = Vec::new();
    for (name, tag) in refs {
        let Some(short) = name.strip_prefix("refs/tags/") else {
            continue;
        };
        let Ok(object) = repo.read_object(&tag) else {
            continue;
        };
        if !tags && object.kind != ObjectKind::Tag {
            continue;
        }
        if (!patterns.is_empty() && !patterns.iter().any(|p| wildmatch_str(p, short, 0)))
            || excludes.iter().any(|p| wildmatch_str(p, short, 0))
        {
            continue;
        }
        let Ok(tag_commit) = revision::resolve_commit(repo, &tag.to_string()) else {
            continue;
        };
        if let Some(commit) = distances.get(&tag_commit) {
            let date_header = if object.kind == ObjectKind::Tag {
                "tagger"
            } else {
                "committer"
            };
            let tag_date = header_value(&object.data, date_header)
                .and_then(|value| std::str::from_utf8(value).ok())
                .and_then(|value| value.split_whitespace().rev().nth(1))
                .and_then(|value| value.parse::<i64>().ok())
                .unwrap_or(0);
            candidates.push((*commit, tag_date, short.to_owned(), tag_commit));
        }
    }
    candidates.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    if let Some((distance, _, tag, _)) = candidates.first() {
        if *distance == 0 {
            return tag.clone();
        }
        let hex = target.to_string();
        let size = (abbrev.max(4)..=hex.len())
            .find(|n| repo.resolve_object_prefix(&hex[..*n]).ok() == Some(target))
            .unwrap_or(hex.len());
        return format!("{tag}-{distance}-g{}", &hex[..size]);
    }
    String::new()
}

fn ancestry_distances(
    repo: &Repository,
    start: ObjectId,
) -> Result<std::collections::HashMap<ObjectId, usize>> {
    let mut distances = std::collections::HashMap::from([(start, 0usize)]);
    let mut queue = std::collections::VecDeque::from([start]);
    while let Some(oid) = queue.pop_front() {
        let distance = distances[&oid];
        for parent in revision::read_commit(repo, oid)?.parents {
            if let std::collections::hash_map::Entry::Vacant(entry) = distances.entry(parent) {
                entry.insert(distance + 1);
                queue.push_back(parent);
            }
        }
    }
    Ok(distances)
}

fn worktree_path(repo: &Repository, name: &str) -> String {
    if repo.read_ref_value("HEAD").ok().flatten()
        == Some(ori_core::refs::RefValue::Symbolic(name.to_owned()))
        && let Some(path) = &repo.worktree
    {
        return path.to_string_lossy().into_owned();
    }
    String::new()
}

fn header_value<'a>(data: &'a [u8], wanted: &str) -> Option<&'a [u8]> {
    data.split(|b| *b == b'\n').find_map(|line| {
        line.strip_prefix(wanted.as_bytes())
            .and_then(|v| v.strip_prefix(b" "))
    })
}
fn modify_refname(repo: &Repository, mut value: String, modifiers: &str) -> String {
    for modifier in modifiers.split([',', ':']).filter(|m| !m.is_empty()) {
        if modifier == "short" {
            value = short_refname(repo, &value);
        } else if let Some(raw) = modifier
            .strip_prefix("lstrip=")
            .or_else(|| modifier.strip_prefix("strip="))
        {
            value = strip_components(&value, raw.parse().unwrap_or(0), true);
        } else if let Some(raw) = modifier.strip_prefix("rstrip=") {
            value = strip_components(&value, raw.parse().unwrap_or(0), false);
        }
    }
    value
}
fn short_refname(repo: &Repository, name: &str) -> String {
    let Ok(config) = ori_core::config::Config::read_all(Some(repo)) else {
        return name.to_owned();
    };
    if config
        .value("core.warnAmbiguousRefs")
        .is_some_and(|value| !ori_core::config::is_true(value))
    {
        let preferred = preferred_short_ref(name);
        if name.starts_with("refs/heads/")
            && refs_contains_name(repo, &format!("refs/tags/{preferred}"))
        {
            return format!("heads/{preferred}");
        }
        return preferred;
    }
    let Ok(refs) = repo.enumerate_refs() else {
        return preferred_short_ref(name);
    };
    let preferred = preferred_short_ref(name);
    if refs
        .iter()
        .filter(|(reference, _)| preferred_short_ref(reference) == preferred)
        .count()
        == 1
    {
        return preferred;
    }
    name.strip_prefix("refs/").unwrap_or(name).to_owned()
}

fn refs_contains_name(repo: &Repository, name: &str) -> bool {
    repo.enumerate_refs()
        .is_ok_and(|refs| refs.iter().any(|(candidate, _)| candidate == name))
}

fn modify_symrefname(mut value: String, modifiers: &str) -> String {
    for modifier in modifiers
        .split([',', ':'])
        .filter(|modifier| !modifier.is_empty())
    {
        if modifier == "short" {
            value = value.strip_prefix("refs/").unwrap_or(&value).to_owned();
        } else if let Some(number) = modifier
            .strip_prefix("lstrip=")
            .or_else(|| modifier.strip_prefix("strip="))
        {
            value = strip_components(&value, number.parse().unwrap_or(0), true);
        } else if let Some(number) = modifier.strip_prefix("rstrip=") {
            value = strip_components(&value, number.parse().unwrap_or(0), false);
        }
    }
    value
}

fn preferred_short_ref(name: &str) -> String {
    name.strip_prefix("refs/heads/")
        .or_else(|| name.strip_prefix("refs/tags/"))
        .or_else(|| name.strip_prefix("refs/remotes/"))
        .or_else(|| name.strip_prefix("refs/"))
        .unwrap_or(name)
        .to_owned()
}

fn strip_components(value: &str, amount: i32, left: bool) -> String {
    let parts = value.split('/').collect::<Vec<_>>();
    if amount >= 0 {
        let n = amount as usize;
        if n >= parts.len() {
            return String::new();
        }
        return if left {
            parts[n..].join("/")
        } else {
            parts[..parts.len() - n].join("/")
        };
    }
    let keep = (-amount) as usize;
    if keep >= parts.len() {
        return value.to_owned();
    }
    if left {
        parts[parts.len() - keep..].join("/")
    } else {
        parts[..keep].join("/")
    }
}
fn modify_oid(repo: &Repository, value: String, modifiers: &str) -> String {
    for modifier in modifiers.split(':') {
        if modifier == "short" || modifier.starts_with("short=") {
            let minimum = modifier
                .strip_prefix("short=")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(7)
                .max(4);
            let Ok(oid) = ObjectId::from_hex(repo.hash, &value) else {
                return value;
            };
            let hex = oid.to_string();
            for len in minimum..=hex.len() {
                if repo.resolve_object_prefix(&hex[..len]).ok() == Some(oid) {
                    return hex[..len].to_owned();
                }
            }
            return hex;
        }
    }
    value
}
fn push_ref(repo: &Repository, name: &str) -> String {
    let Some(branch) = name.strip_prefix("refs/heads/") else {
        return String::new();
    };
    let Ok(config) = ori_core::config::Config::read_all(Some(repo)) else {
        return String::new();
    };
    let Some((remote, target)) = push_remote_ref(repo, branch, &config) else {
        return String::new();
    };
    if remote == "." {
        target
    } else {
        target
            .strip_prefix("refs/heads/")
            .map(|short| format!("refs/remotes/{remote}/{short}"))
            .unwrap_or_default()
    }
}

fn push_remote_name(config: &ori_core::config::Config, branch: &str) -> Option<String> {
    config
        .value(&format!("branch.{branch}.pushRemote"))
        .or_else(|| config.value("remote.pushDefault"))
        .or_else(|| config.value(&format!("branch.{branch}.remote")))
        .map(str::to_owned)
}

fn push_remote_ref(
    repo: &Repository,
    branch: &str,
    config: &ori_core::config::Config,
) -> Option<(String, String)> {
    let remote = push_remote_name(config, branch)?;
    let source = format!("refs/heads/{branch}");
    for entry in config.get_all(&format!("remote.{remote}.push")) {
        let spec = entry.value_or_true().trim_start_matches('+');
        if spec.starts_with('^') {
            continue;
        }
        let (from, to) = spec.split_once(':').unwrap_or((spec, spec));
        let destination = if from.contains('*') {
            let (prefix, suffix) = from.split_once('*').unwrap();
            if !source.starts_with(prefix) || !source.ends_with(suffix) {
                continue;
            }
            let middle = &source[prefix.len()..source.len().saturating_sub(suffix.len())];
            to.replace('*', middle)
        } else if from == source {
            to.to_owned()
        } else {
            continue;
        };
        return Some((remote, destination));
    }
    let upstream_remote = config.value(&format!("branch.{branch}.remote"));
    let merge = config.value(&format!("branch.{branch}.merge"));
    let destination = match config.value("push.default").unwrap_or("simple") {
        "nothing" => return None,
        "current" | "matching" => source,
        "upstream" => merge?.to_owned(),
        "simple" => {
            if upstream_remote != Some(remote.as_str())
                || merge?.strip_prefix("refs/heads/")? != branch
            {
                return None;
            }
            source
        }
        _ => return None,
    };
    let _ = repo;
    Some((remote, destination))
}

fn upstream(repo: &Repository, name: &str) -> String {
    let Some(branch) = name.strip_prefix("refs/heads/") else {
        return String::new();
    };
    let config = ori_core::config::Config::read_all(Some(repo)).ok();
    let Some(remote) = config
        .as_ref()
        .and_then(|c| c.value(&format!("branch.{branch}.remote")))
    else {
        return String::new();
    };
    let Some(merge) = config
        .as_ref()
        .and_then(|c| c.value(&format!("branch.{branch}.merge")))
    else {
        return String::new();
    };
    if remote == "." {
        merge.to_owned()
    } else {
        merge
            .strip_prefix("refs/heads/")
            .map(|rest| format!("refs/remotes/{remote}/{rest}"))
            .unwrap_or_default()
    }
}
