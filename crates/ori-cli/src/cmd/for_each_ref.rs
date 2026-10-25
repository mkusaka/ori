use ori_core::ObjectId;
use ori_core::object::ObjectKind;
use ori_core::repo::Repository;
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
    Opt::boolean(
        None,
        "include-root-refs",
        true,
        "also include HEAD ref and pseudorefs",
    ),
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
    points_at: Option<ObjectId>,
    quote: Quote,
    ignore_case: bool,
    omit_empty: bool,
    include_root: bool,
    start_after: Option<String>,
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
        points_at: None,
        quote: Quote::None,
        ignore_case: false,
        omit_empty: false,
        include_root: false,
        start_after: None,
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
        .value("points-at")
        .map(|value| resolve(&repo, &value.to_string_lossy()))
        .transpose()?;
    options.start_after = parsed
        .value("start-after")
        .map(|value| value.to_string_lossy().into_owned());
    options.ignore_case = parsed.is_set("ignore-case");
    options.omit_empty = parsed.is_set("omit-empty");
    options.include_root = parsed.is_set("include-root-refs");
    for item in &parsed.options {
        match item.name.as_str() {
            "shell" if !item.negated => options.quote = Quote::Shell,
            "shell" => options.quote = Quote::None,
            "perl" if !item.negated => options.quote = Quote::Perl,
            "perl" => options.quote = Quote::None,
            "python" if !item.negated => options.quote = Quote::Python,
            "python" => options.quote = Quote::None,
            "tcl" if !item.negated => options.quote = Quote::Tcl,
            "tcl" => options.quote = Quote::None,
            "merged" | "no-merged" | "contains" | "no-contains" => {
                return Err(Error::fatal(
                    "revision reachability filters are not supported by this build",
                ));
            }
            _ => {}
        }
    }
    options.patterns = parsed
        .arguments
        .iter()
        .map(|value| value.to_string_lossy().into_owned())
        .collect();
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
            && options.points_at.is_none_or(|wanted| wanted == *oid)
    });
    if let Some(marker) = &options.start_after {
        rows.retain(|(name, _)| name > marker);
    }
    sort_ref_rows(&repo, &mut rows, &options.sorts);
    if let Some(count) = options.count {
        rows.truncate(count);
    }
    for (name, oid) in rows {
        let rendered = render_template(&options.format, &repo, &name, oid, options.quote)?;
        if !rendered.is_empty() || !options.omit_empty {
            println!("{rendered}");
        }
    }
    Ok(())
}

fn resolve(repo: &Repository, value: &str) -> Result<ObjectId> {
    super::plumbing::resolve_object_name(repo, value)
}
fn usage(message: impl Into<String>) -> Error {
    Error::Usage(format!(
        "error: {}\nusage: git for-each-ref [<options>] [<pattern>...]",
        message.into()
    ))
}

fn pattern_matches(name: &str, pattern: &str, ignore_case: bool) -> bool {
    let flags = if ignore_case { WM_CASEFOLD } else { 0 };
    wildmatch_str(pattern, name, flags)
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

pub(crate) fn sort_ref_rows(repo: &Repository, rows: &mut [(String, ObjectId)], sorts: &[String]) {
    if sorts.is_empty() {
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        return;
    }
    rows.sort_by(|a, b| {
        for spec in sorts.iter().rev() {
            let descending = spec.starts_with('-');
            let key = spec.trim_start_matches('-');
            let version = key.starts_with("version:") || key.starts_with("v:");
            let atom_key = key
                .strip_prefix("version:")
                .or_else(|| key.strip_prefix("v:"))
                .unwrap_or(key);
            let av = atom(repo, &a.0, a.1, atom_key);
            let bv = atom(repo, &b.0, b.1, atom_key);
            let ord = if version {
                version_cmp(&av, &bv)
            } else if is_numeric_atom(atom_key) {
                av.parse::<i128>()
                    .unwrap_or(0)
                    .cmp(&bv.parse::<i128>().unwrap_or(0))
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

fn version_cmp(left: &str, right: &str) -> Ordering {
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

fn is_numeric_atom(key: &str) -> bool {
    matches!(
        key.trim_start_matches('*'),
        "objectsize" | "authordate" | "committerdate" | "creatordate" | "taggerdate"
    )
}

fn render_template(
    format: &str,
    repo: &Repository,
    name: &str,
    oid: ObjectId,
    quote: Quote,
) -> Result<String> {
    render_range(format, 0, format.len(), repo, name, oid, quote)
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
            | "raw"
            | "raw:size"
    );
    if !known {
        return Err(Error::fatal(format!("unknown field name: {bare}")));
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
            "short",
            "local",
            "iso8601",
            "iso8601-strict",
            "rfc2822",
            "raw",
            "unix",
        ];
        if date_formats.contains(&modifiers) || modifiers.starts_with("format:") {
            return Ok(());
        }
        return Err(invalid(modifiers));
    }
    if matches!(key, "refname" | "symref" | "upstream" | "push") {
        let mut saw_track = false;
        for (index, modifier) in modifiers.split(':').enumerate() {
            if matches!(modifier, "short" | "track" | "trackshort" | "nobracket") {
                if matches!(modifier, "track" | "trackshort") {
                    if !matches!(key, "upstream" | "push") || index != 0 {
                        return Err(invalid(modifier));
                    }
                    saw_track = true;
                } else if modifier == "nobracket" && !saw_track {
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

fn render_range(
    format: &str,
    mut pos: usize,
    end: usize,
    repo: &Repository,
    name: &str,
    oid: ObjectId,
    quote: Quote,
) -> Result<String> {
    let mut out = String::new();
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
            let test = render_range(format, close + 1, then, repo, name, oid, Quote::None)?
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
                )?);
            }
            pos = finish + "%(end)".len();
            continue;
        }
        if let Some(align) = directive.strip_prefix("align:") {
            let finish = find_end(format, close + 1, end)?;
            let content = render_range(format, close + 1, finish, repo, name, oid, Quote::None)?;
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
        let value = atom(repo, name, oid, directive);
        out.push_str(&quote_literal(&value, quote));
        pos = close + 1;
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
        Quote::Perl | Quote::Python => format!(
            "\"{}\"",
            value.escape_default().to_string().replace('"', "\\\"")
        ),
        Quote::Tcl => format!("{{{}}}", value.replace('}', "\\}")),
    }
}

fn atom(repo: &Repository, name: &str, oid: ObjectId, spec: &str) -> String {
    let star = spec.starts_with('*');
    let (key, modifiers) = atom_spec(spec);
    let object = repo.read_object(&oid).ok();
    let mut value = match key {
        "refname" => name.to_owned(),
        "objectname" => oid.to_string(),
        "objecttype" => object
            .as_ref()
            .map(|o| o.kind.as_str().to_owned())
            .unwrap_or_default(),
        "objectsize" | "raw:size" => object
            .as_ref()
            .map(|o| o.data.len().to_string())
            .unwrap_or_default(),
        "raw" => object
            .as_ref()
            .map(|o| String::from_utf8_lossy(&o.data).into_owned())
            .unwrap_or_default(),
        "HEAD" => match repo.read_ref_value("HEAD") {
            Ok(Some(ori_core::refs::RefValue::Symbolic(target))) if target == name => "*".into(),
            _ => " ".into(),
        },
        "symref" => match repo.read_ref_value(name) {
            Ok(Some(ori_core::refs::RefValue::Symbolic(target))) => target,
            _ => String::new(),
        },
        "deltabase" => "0".repeat(repo.hash.size() * 2),
        "upstream" => upstream(repo, name),
        "push" => push_ref(repo, name),
        _ => {
            let mut object = object;
            if star
                && object.as_ref().is_some_and(|o| o.kind == ObjectKind::Tag)
                && let Some(target) = object
                    .as_ref()
                    .and_then(|o| header_value(&o.data, "object"))
                    .and_then(|v| std::str::from_utf8(v).ok())
                    .and_then(|v| ObjectId::from_hex(repo.hash, v).ok())
            {
                object = repo.read_object(&target).ok();
            }
            object
                .as_ref()
                .map(|o| object_field(o.kind, &o.data, key))
                .unwrap_or_default()
        }
    };
    if key == "refname" || key == "symref" || key == "upstream" || key == "push" {
        value = modify_refname(value, modifiers);
    } else if key == "objectname" || key == "tree" || key == "parent" || key == "object" {
        value = modify_oid(value, modifiers);
    } else if (key.ends_with("date")
        || matches!(
            key,
            "authordate" | "committerdate" | "taggerdate" | "creatordate"
        ))
        && modifiers == "unix"
    {
        value = date_epoch(&value).to_string();
    }
    value
}

fn object_field(kind: ObjectKind, data: &[u8], key: &str) -> String {
    if key == "raw" {
        return String::from_utf8_lossy(data).into_owned();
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
                if part == "name" || (role == "creator" && part.is_empty()) {
                    return text.split(" <").next().unwrap_or("").to_owned();
                }
                if part == "email" {
                    return text
                        .split('<')
                        .nth(1)
                        .and_then(|s| s.split('>').next())
                        .unwrap_or("")
                        .to_owned();
                }
                if part == "date" {
                    return text
                        .rsplit_once(' ')
                        .map(|(prefix, _)| prefix)
                        .unwrap_or("")
                        .to_owned();
                }
            }
        }
    }
    if key == "subject" || key == "contents:subject" {
        return String::from_utf8_lossy(body)
            .trim_start_matches(['\n', '\r'])
            .split("\n\n")
            .next()
            .unwrap_or("")
            .lines()
            .next()
            .unwrap_or("")
            .to_owned();
    }
    if key == "body" || key == "contents:body" {
        let text = String::from_utf8_lossy(body);
        let after_subject = text.find('\n').map(|n| &text[n + 1..]).unwrap_or("");
        return after_subject.trim_start_matches('\n').to_owned();
    }
    if key == "contents" {
        return String::from_utf8_lossy(body).into_owned();
    }
    if key == "contents:size" {
        return body.len().to_string();
    }
    if key == "contents:lines" {
        return String::from_utf8_lossy(body).into_owned();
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
                String::from_utf8_lossy(v)
                    .split_whitespace()
                    .find(|s| s.parse::<i64>().is_ok())
                    .unwrap_or("")
                    .to_owned()
            })
            .unwrap_or_default();
    }
    String::new()
}

fn header_value<'a>(data: &'a [u8], wanted: &str) -> Option<&'a [u8]> {
    data.split(|b| *b == b'\n').find_map(|line| {
        line.strip_prefix(wanted.as_bytes())
            .and_then(|v| v.strip_prefix(b" "))
    })
}
fn modify_refname(mut value: String, modifiers: &str) -> String {
    for modifier in modifiers.split(':').filter(|m| !m.is_empty()) {
        if modifier == "short" {
            value = value
                .strip_prefix("refs/heads/")
                .or_else(|| value.strip_prefix("refs/tags/"))
                .or_else(|| value.strip_prefix("refs/remotes/"))
                .unwrap_or(&value)
                .to_owned();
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
fn modify_oid(value: String, modifiers: &str) -> String {
    for modifier in modifiers.split(':') {
        if modifier == "short" || modifier.starts_with("short=") {
            let n = modifier
                .strip_prefix("short=")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(7);
            return value.chars().take(n.max(4)).collect();
        }
    }
    value
}
fn date_epoch(value: &str) -> i64 {
    value
        .split_whitespace()
        .rev()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}
fn push_ref(repo: &Repository, name: &str) -> String {
    let Some(branch) = name.strip_prefix("refs/heads/") else {
        return String::new();
    };
    let Ok(config) = ori_core::config::Config::read_all(Some(repo)) else {
        return String::new();
    };
    let upstream_remote = config.value(&format!("branch.{branch}.remote"));
    let merge = config.value(&format!("branch.{branch}.merge"));
    let push_remote = config
        .value(&format!("branch.{branch}.pushRemote"))
        .or_else(|| config.value("remote.pushDefault"))
        .or(upstream_remote);
    let default = config.value("push.default").unwrap_or("simple");
    if default == "simple"
        && let Some(upstream_remote) = upstream_remote
        && let Some(push_remote) = push_remote
        && push_remote != upstream_remote
    {
        return String::new();
    }
    if default == "simple"
        && let Some(merge) = merge
        && merge
            .strip_prefix("refs/heads/")
            .is_some_and(|upstream| upstream != branch)
    {
        return String::new();
    }
    upstream(repo, name)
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
