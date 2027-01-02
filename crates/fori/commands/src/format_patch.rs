use crate::{
    Context, ExitStatus,
    diff_tree::{Destination, LogDiff, OutputDirectory},
    for_each_ref::object::date_value,
    output_error,
    pretty::Person,
    ranges, revision,
};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_history::{Commit, Need, Options, Page};
use std::{
    borrow::Cow,
    ffi::OsString,
    io::Write,
    os::unix::ffi::{OsStrExt, OsStringExt},
};

mod comparison;
mod cover;
mod headers;
mod merges;
mod mime;
mod options;
mod progress;
mod search;
mod text;
pub(crate) use merges::Mode;
use mime::{Disposition, Multipart};
pub(crate) use text::stream_mail;
struct Mail<'a> {
    comparison: comparison::Comparison<'a>,
    filter: Option<crate::log::MessageFilter>,
    headers: headers::Headers,
    encode: bool,
    ignore_upstream: bool,
    right_only: bool,
    cherry_pick: bool,
    walk: Options,
    oldest: bool,
    no_walk: Option<usize>,
    unsorted: bool,
    encoding: &'a [u8],
    paths: &'a [OsString],
    explicit_paths: bool,
    multipart: Option<Multipart<'a>>,
    numbered_files: bool,
    suffix: &'a [u8],
    filename_max: usize,
    stdout: bool,
    output: Option<&'a [u8]>,
    quiet: bool,
    progress: bool,
    root: bool,
    number: Option<bool>,
    start: usize,
    prefix: &'a [u8],
    base: Option<&'a [u8]>,
    optional_base: bool,
    signature: &'a [u8],
    signoff: bool,
    stat: bool,
    summary: bool,
    graph: bool,
    no_binary: bool,
    merges: Mode,
    keep: bool,
    zero: bool,
    dir: Option<&'a [u8]>,
    diff: Vec<OsString>,
    revs: Vec<&'a [u8]>,
}
pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    render(ctx, args, None)
}

/// Stage the complete mbox before rebase detaches HEAD. Keep the same
/// header, diff and signature generation as an ordinary stdout series.
pub(crate) fn rebase_mail<H: HashKind>(ctx: &mut Context<'_>, id: fori_core::Id<H>) -> Result<Vec<u8>> {
    let args = [
        "-k",
        "--stdout",
        "--full-index",
        "--default-prefix",
        "--no-renames",
        "--no-cover-letter",
        "-1",
        id.hex().as_str(),
    ]
    .map(OsString::from);
    let mut mail = Vec::new();
    render(ctx, &args, Some(&mut mail))?;
    if mail.is_empty() {
        return Err(Error::unsupported("empty rebase mail"));
    }
    Ok(mail)
}

fn integer_option(name: &str, value: &[u8]) -> Option<i32> {
    match fori_repo::config_integer(value) {
        Ok(n) => match i32::try_from(n) {
            Ok(n) => return Some(n),
            Err(_) => eprintln!(
                "error: value {} for option `{name}' not in range [-2147483648,2147483647]",
                String::from_utf8_lossy(value)
            ),
        },
        Err(_) if value.is_empty() => eprintln!("error: option `{name}' expects a numerical value"),
        Err(_) => eprintln!("error: option `{name}' expects an integer value with an optional k/m/g suffix"),
    }
    None
}

fn render(ctx: &mut Context<'_>, args: &[OsString], capture: Option<&mut Vec<u8>>) -> Result<ExitStatus> {
    let prefix = ctx.repo.config.get("format.subjectprefix").unwrap_or(b"PATCH").to_vec();
    let signature = ctx.repo.config.get("format.signature").unwrap_or(b"2.98.0").to_vec();
    let suffix = ctx.repo.config.get("format.suffix").unwrap_or(b".patch").to_vec();
    let mut explicit_prefix = false;
    let mut rfc = b"".as_slice();
    let attach = ctx.repo.config.raw("format.attach").map(|value| value.unwrap_or(b"2.98.0").to_vec());
    let configured_dir = ctx.repo.config.get("format.outputdirectory").map(<[u8]>::to_vec);
    let optional_base =
        ctx.repo.config.get("format.useautobase").is_some_and(|value| value.eq_ignore_ascii_case(b"whenAble"));
    let configured_signature_file = if ctx.repo.config.get("format.signature").is_none() {
        ctx.repo.config.get("format.signaturefile").map(<[u8]>::to_vec)
    } else {
        None
    };
    let mut signature_file = None;
    let mut explicit_signature = false;
    let mut description = None;
    let mut interdiff = None;
    let encoding = ctx
        .repo
        .config
        .get("i18n.logoutputencoding")
        .or_else(|| ctx.repo.config.get("i18n.commitencoding"))
        .unwrap_or(b"UTF-8")
        .to_vec();
    let mut paths = &[][..];
    let mut opts = Mail {
        comparison: Default::default(),
        filter: None,
        headers: Default::default(),
        encode: ctx.repo.config.boolean("format.encodeemailheaders", true)?,
        ignore_upstream: false,
        right_only: false,
        cherry_pick: false,
        walk: Options { parents: fori_history::Parents { min: 0, max: Some(1) }, ..Default::default() },
        oldest: false,
        no_walk: None,
        unsorted: false,
        encoding: &encoding,
        paths: &[],
        explicit_paths: false,
        multipart: attach
            .as_deref()
            .filter(|b| !b.is_empty())
            .map(|boundary| Multipart { disposition: Disposition::Attachment, boundary }),
        numbered_files: false,
        suffix: &suffix,
        filename_max: i32::try_from(ctx.repo.config.integer("format.filenamemaxlength", 64)?)
            .map_err(|_| Error::invalid("format.filenameMaxLength out of range"))?
            .max(0) as usize,
        stdout: false,
        output: None,
        quiet: false,
        progress: false,
        root: false,
        number: None,
        start: 1,
        prefix: &prefix,
        base: (optional_base || ctx.repo.config.boolean("format.useautobase", false)?).then_some(b"auto"),
        optional_base,
        signature: &signature,
        signoff: ctx.repo.config.boolean("format.signoff", false)?,
        stat: true,
        summary: true,
        graph: false,
        no_binary: false,
        merges: Mode::Off,
        keep: false,
        zero: false,
        dir: None,
        diff: vec![
            "-p".into(),
            "--no-color".into(),
            "--no-textconv".into(),
            "--stat-width=0".into(),
            "--stat-name-width=0".into(),
            "--stat-graph-width=0".into(),
        ],
        revs: Vec::new(),
    };
    let mut sender = opts.comparison.configure(ctx, &mut opts.headers)?;
    let configured_cover = opts.comparison.cover.take();
    let configured_list = opts.comparison.list.take();
    let prefix_mode = match ctx.repo.config.boolean("format.noprefix", false) {
        Ok(true) => "--no-prefix",
        Ok(false) => "--default-prefix",
        Err(_) => {
            let value = ctx.repo.config.get("format.noprefix").unwrap_or_default();
            return Err(Error::invalid(format!(
                "bad boolean config value '{}' for 'format.noprefix'\nhint: 'format.noprefix' used to accept any value and treat that as 'true'.\nhint: Now it only accepts boolean values, like what 'diff.noprefix' does.",
                String::from_utf8_lossy(value)
            )));
        }
    };
    opts.diff.push(prefix_mode.into());
    // Mail options come out before revision and diff options bind operands.
    // In particular, `--output --no-signature` must not write a file named --no-signature.
    let mut remaining: Vec<Cow<'_, OsString>> = Vec::new();
    let mut iter = args.iter();
    'mail: while let Some(arg) = iter.next() {
        let raw = arg.as_bytes();
        let (key, attached) = match raw {
            [b'-', first, ..] if *first != b'-' => {
                let mut short = &raw[1..];
                if options::typo(short) {
                    eprintln!("error: did you mean `--{}` (with two dashes)?", String::from_utf8_lossy(short));
                    return Ok(ExitStatus::Usage);
                }
                loop {
                    let Some((&flag, tail)) = short.split_first() else { continue 'mail };
                    match flag {
                        b'n' | b'N' => opts.number = Some(flag == b'n'),
                        b'k' => opts.keep = true,
                        b's' => opts.signoff = true,
                        b'q' => opts.quiet = true,
                        b'p' => opts.stat = false,
                        b'o' | b'v' => {
                            let key = if flag == b'o' { b"-o" } else { b"-v" };
                            break (key.as_slice(), (!tail.is_empty()).then_some(tail));
                        }
                        // Forward the entire unparsed suffix as one revision or diff switch.
                        _ => {
                            remaining.push(if short.len() == raw.len() - 1 {
                                Cow::Borrowed(arg)
                            } else {
                                Cow::Owned(OsString::from_vec([b"-".as_slice(), short].concat()))
                            });
                            continue 'mail;
                        }
                    }
                    short = tail;
                }
            }
            [b'-', b'-', ..] if let Some(i) = raw.iter().position(|&b| b == b'=') => (&raw[..i], Some(&raw[i + 1..])),
            _ => (raw, None),
        };
        if attached.is_some()
            && let Some(name) = options::flag_with_value(key)
        {
            eprintln!("error: option `{}' takes no value", String::from_utf8_lossy(name));
            return Ok(ExitStatus::Usage);
        }
        macro_rules! required {
            () => {{
                let Some(value) = attached.or_else(|| iter.next().map(|v| v.as_bytes())) else {
                    if let Some(name) = key.strip_prefix(b"--") {
                        eprintln!("error: option `{}' requires a value", String::from_utf8_lossy(name));
                    } else {
                        eprintln!("error: switch `{}' requires a value", char::from(key[1]));
                    }
                    return Ok(ExitStatus::Usage);
                };
                value
            }};
        }
        match key {
            b"--creation-factor" | b"--start-number" | b"--filename-max-length" => {
                let Some(n) = integer_option(&String::from_utf8_lossy(&key[2..]), required!()) else {
                    return Ok(ExitStatus::Usage);
                };
                match key {
                    b"--creation-factor" => opts.comparison.factor = usize::try_from(n).ok(),
                    b"--start-number" => opts.start = usize::try_from(n).unwrap_or(1),
                    _ => opts.filename_max = n.max(0) as usize,
                }
            }
            b"--in-reply-to" => opts.comparison.reply = Some(headers::reply_id(required!())?),
            b"--commit-list-format" => opts.comparison.list = Some(required!().to_vec()),
            b"--base" => {
                opts.base = Some(required!());
                opts.optional_base = false;
            }
            b"--signature-file" | b"--description-file" => {
                let value = required!();
                let file = if let Some(file) = value.strip_prefix(b":(optional)") {
                    let path = ctx.cwd.join(std::ffi::OsStr::from_bytes(file));
                    if !path.try_exists().map_err(|e| Error::io("stat optional file", path, e))? {
                        continue;
                    }
                    file
                } else {
                    value
                };
                if key == b"--signature-file" {
                    signature_file = Some(file);
                } else {
                    opts.comparison.description_file = Some(file);
                }
            }
            b"--to" | b"--cc" | b"--add-header" => opts.headers.add(key, required!())?,
            b"-v" | b"--reroll-count" => opts.comparison.reroll(required!())?,
            b"--suffix" => opts.suffix = required!(),
            b"--range-diff-notes" => opts.comparison.range_notes.get_or_insert_with(Default::default).add(required!()),
            b"--interdiff" => {
                // Unlike --range-diff, each object name is resolved even if later cleared.
                let value = required!();
                let id = match ctx.repo.layout.format {
                    Format::Sha1 => revision::resolve::<Sha1>(ctx, value).map(|rev| rev.id.hex()),
                    Format::Sha256 => revision::resolve::<Sha256>(ctx, value).map(|rev| rev.id.hex()),
                };
                match id {
                    Ok(id) => interdiff = Some(id),
                    Err(e) if matches!(e.reason(), fori_core::Reason::Invalid(_)) => {
                        eprintln!("error: malformed object name '{}'", String::from_utf8_lossy(value));
                        return Ok(ExitStatus::Usage);
                    }
                    Err(e) => return Err(e),
                }
            }
            b"--range-diff" => opts.comparison.previous = Some(required!()),
            b"--cover-from-description" => description = Some(required!()),
            b"--signature" => {
                explicit_signature = true;
                opts.signature = required!();
            }
            b"--subject-prefix" => {
                explicit_prefix = true;
                opts.prefix = required!();
            }
            b"-o" | b"--output-directory" => {
                if opts.dir.replace(required!()).is_some() {
                    return Err(Error::invalid("two output directories?"));
                }
            }
            _ => match raw {
                b"--" => {
                    paths = iter.as_slice();
                    opts.explicit_paths = true;
                    break;
                }
                b"--git-completion-helper" | b"--git-completion-helper-all" if args.len() == 1 => {
                    return options::complete(ctx.out);
                }
                b"--end-of-options" => {
                    remaining.push(Cow::Borrowed(arg));
                    while let Some(word) = iter.next() {
                        if word == "--" {
                            paths = iter.as_slice();
                            opts.explicit_paths = true;
                            break;
                        }
                        remaining.push(Cow::Borrowed(word));
                    }
                    break;
                }
                b"--stdout" | b"--no-stdout" => opts.stdout = arg == "--stdout",
                b"--progress" | b"--no-progress" => opts.progress = arg == "--progress",
                b"--no-base" => opts.base = None,
                b"--no-creation-factor" => opts.comparison.factor = Some(0),
                b"--no-in-reply-to" => opts.comparison.reply = None,
                b"--no-signature-file" if signature_file.is_none() && configured_signature_file.is_none() => (),
                b"--no-description-file" if opts.comparison.description_file.is_none() => (),
                b"--no-signature-file" | b"--no-description-file" => {
                    return Err(Error::unsupported("negating a selected mail input file"));
                }
                b"--no-cover-from-description" => description = None,
                b"--no-range-diff" => opts.comparison.previous = None,
                b"--no-interdiff" => interdiff = None,
                b"--no-stat" => opts.stat = false,
                b"--rfc" => rfc = b"RFC",
                b"--no-rfc" => rfc = b"",
                v if let Some(value) = v.strip_prefix(b"--rfc=") => rfc = value,
                b"--from" => sender = headers::Sender::Committer,
                b"--no-from" => sender = headers::Sender::Author,
                v if let Some(from) = v.strip_prefix(b"--from=") => sender = headers::Sender::Explicit(from.to_vec()),
                b"--force-in-body-from" | b"--no-force-in-body-from" => {
                    opts.comparison.force_from = arg == "--force-in-body-from"
                }
                b"--ignore-if-in-upstream" | b"--no-ignore-if-in-upstream" => {
                    opts.ignore_upstream = arg == "--ignore-if-in-upstream"
                }
                key @ (b"--no-to" | b"--no-cc" | b"--no-add-header") => opts.headers.reset(key),
                b"--attach" | b"--inline" => {
                    let disposition = if arg == "--attach" { Disposition::Attachment } else { Disposition::Inline };
                    opts.multipart = Some(Multipart { disposition, boundary: b"2.98.0" });
                }
                v if let Some(boundary) = v.strip_prefix(b"--attach=") => {
                    opts.multipart = Some(Multipart { disposition: Disposition::Attachment, boundary });
                }
                v if let Some(boundary) = v.strip_prefix(b"--inline=") => {
                    opts.multipart = Some(Multipart { disposition: Disposition::Inline, boundary });
                }
                b"--no-attach" => opts.multipart = None,
                b"--numbered-files" | b"--no-numbered-files" => opts.numbered_files = arg == "--numbered-files",
                b"--no-reroll-count" => opts.comparison.version = None,
                b"--no-suffix" => opts.suffix = &suffix,
                b"--no-filename-max-length" => opts.filename_max = 0,
                v if opts.comparison.option(v)? => (),
                b"--quiet" | b"--no-quiet" => opts.quiet = arg != "--no-quiet",
                b"--zero-commit" | b"--no-zero-commit" => opts.zero = arg == "--zero-commit",
                b"--numbered" => opts.number = Some(true),
                b"--no-start-number" => opts.start = 0,
                b"--no-numbered" => opts.number = Some(false),
                b"--keep-subject" => opts.keep = true,
                b"--no-signature" => {
                    explicit_signature = true;
                    opts.signature = b"";
                }
                b"--signoff" => opts.signoff = true,
                b"--no-signoff" => opts.signoff = false,
                b"--no-binary" | b"--binary" | b"--no-no-binary" => opts.no_binary = arg == "--no-binary",
                _ => remaining.push(Cow::Borrowed(arg)),
            },
        }
    }
    opts.comparison.interdiff = interdiff.as_ref().map(|id| id.as_bytes());
    if let Some(mode) = description {
        opts.comparison.description = cover::Mode::parse(mode)?;
    }
    let default_merge = Mode::configured(ctx)?;
    let mut search = Vec::new();
    let mut standard_notes = opts.comparison.notes.defaults.then_some(true);
    let mut notes_by_default = false;
    let mut literal = false;
    let mut inferred = Vec::new();
    let mut iter = remaining.iter().map(Cow::as_ref);
    while let Some(arg) = iter.next() {
        match arg.as_bytes() {
            b"--end-of-options" if !literal => literal = true,
            raw if !opts.explicit_paths && crate::rev_parse::implicit_path(ctx, raw)? => {
                crate::rev_parse::verify_paths(ctx, iter.clone().map(|p| p.as_bytes()))?;
                inferred.push(arg.clone());
                inferred.extend(iter.cloned());
                paths = &inferred;
                break;
            }
            raw if literal => {
                if raw.starts_with(b"-") {
                    crate::rev_parse::verify_paths(ctx, std::iter::once(raw))?;
                }
                opts.revs.push(raw);
            }
            b"--output" => {
                let Some(path) = iter.next() else {
                    eprintln!("error: option `output' requires a value");
                    return Ok(ExitStatus::Usage);
                };
                if path.as_bytes().starts_with(b"-") && path != "-" {
                    return Err(Error::unsupported("ambiguous format-patch output operand"));
                }
                opts.output = Some(path.as_bytes());
            }
            v if let Some(path) = v.strip_prefix(b"--output=") => opts.output = Some(path),
            b"--name-only" | b"--name-status" | b"--check" => {
                return Err(Error::invalid(format!("{} does not make sense", arg.to_string_lossy())));
            }
            b"--compact-summary" => {
                opts.stat = true;
                opts.summary = false;
                opts.diff.push(arg.clone());
            }
            v if matches!(
                v,
                b"--numstat"
                    | b"--shortstat"
                    | b"--summary"
                    | b"--raw"
                    | b"--patch-with-raw"
                    | b"--dirstat"
                    | b"--dirstat-by-file"
                    | b"--cumulative"
            ) || v.starts_with(b"--dirstat=")
                || v.starts_with(b"--dirstat-by-file=") =>
            {
                // An explicit format suppresses the implicit stat, not an explicit one.
                if opts.summary {
                    opts.stat = false;
                }
                opts.diff.push(arg.clone());
            }
            b"--right-only" => opts.right_only = true,
            b"--cherry-pick" => opts.cherry_pick = true,
            b"--topo-order" => opts.walk.order = fori_history::Order::Topo,
            b"--date-order" => opts.walk.order = fori_history::Order::Date,
            b"--author-date-order" => opts.walk.order = fori_history::Order::AuthorDate,
            b"--first-parent" => opts.walk.first_parent = true,
            b"--exclude-first-parent-only" => opts.walk.exclude_first_parent = true,
            b"--reverse" => opts.walk.reverse = !opts.walk.reverse,
            b"--no-walk" => opts.no_walk = Some(opts.revs.len()),
            b"--no-walk=sorted" | b"--no-walk=unsorted" => {
                opts.no_walk = Some(opts.revs.len());
                opts.unsorted = arg == "--no-walk=unsorted";
            }
            v if v.starts_with(b"--no-walk=") => {
                eprintln!("error: invalid argument to --no-walk");
                return Err(Error::invalid(format!("unrecognized argument: {}", arg.to_string_lossy())));
            }
            b"--do-walk" => opts.no_walk = None,
            b"--encoding" | b"--diff-merges" | b"--grep" | b"--author" | b"--committer" | b"--grep-reflog" => {
                let value = iter
                    .next()
                    .ok_or_else(|| Error::invalid(format!("Option '{}' requires a value", arg.to_string_lossy())))?
                    .as_bytes();
                if arg == "--encoding" {
                    opts.encoding = value;
                } else if arg == "--diff-merges" {
                    opts.merges = Mode::parse(value, default_merge)?;
                } else {
                    search.push(Cow::Owned([arg.as_bytes(), b"=", value].concat()));
                }
            }
            v if let Some(label) = v.strip_prefix(b"--encoding=") => opts.encoding = label,
            v if v.starts_with(b"--grep=")
                || v.starts_with(b"--grep-reflog=")
                || v.starts_with(b"--author=")
                || v.starts_with(b"--committer=") =>
            {
                search.push(Cow::Borrowed(v));
            }
            b"-i" | b"--regexp-ignore-case" => {
                search.push(Cow::Borrowed(arg.as_bytes()));
                opts.diff.push(arg.clone());
            }
            b"--invert-grep" | b"--all-match" | b"--basic-regexp" | b"-E" | b"--extended-regexp" | b"-F"
            | b"--fixed-strings" | b"-P" | b"--perl-regexp" => {
                search.push(Cow::Borrowed(arg.as_bytes()));
            }
            b"--no-all-match" | b"--no-pickaxe-all" | b"--no-pickaxe-regex" => {
                return Err(Error::invalid(format!("unrecognized argument: {}", arg.to_string_lossy())));
            }
            b"--unified" => opts.diff.push("-U".into()),
            [b'-', b'U', ..] | [b'-', b'I' | b'O' | b'S' | b'G', _, ..] => opts.diff.push(arg.clone()),
            v if v.starts_with(b"--unified=") => opts.diff.push(arg.clone()),
            b"-W"
            | b"--pickaxe-all"
            | b"--pickaxe-regex"
            | b"--function-context"
            | b"--no-function-context"
            | b"-a"
            | b"--text"
            | b"-w"
            | b"--ignore-all-space"
            | b"-b"
            | b"--ignore-space-change"
            | b"--ignore-space-at-eol"
            | b"--ignore-cr-at-eol"
            | b"--ignore-blank-lines"
            | b"--minimal"
            | b"--patience"
            | b"--histogram"
            | b"--indent-heuristic"
            | b"--no-indent-heuristic" => opts.diff.push(arg.clone()),
            // These flags neither alter the selected commits nor affect mail's exit status.
            b"--always"
            | b"--exit-code"
            | b"--no-exit-code"
            | b"--ita-invisible-in-index"
            | b"--ita-visible-in-index" => (),
            b"-R" | b"-z" => opts.diff.push(arg.clone()),
            b"--encode-email-headers" | b"--no-encode-email-headers" => opts.encode = arg == "--encode-email-headers",
            b"--root" => opts.root = true,
            b"--notes" | b"--show-notes" => {
                opts.comparison.notes.enabled = Some(true);
                standard_notes = Some(true);
            }
            b"--show-notes-by-default" => notes_by_default = true,
            b"--standard-notes" => {
                opts.comparison.notes.enabled.get_or_insert(false);
                standard_notes = Some(true);
            }
            b"--no-standard-notes" => standard_notes = Some(false),
            b"--no-notes" => {
                opts.comparison.notes = Default::default();
                opts.comparison.notes.enabled = Some(false);
                standard_notes = None;
            }
            v if let Some(name) = v.strip_prefix(b"--show-notes=") => {
                standard_notes.get_or_insert(true);
                opts.comparison.notes.add(name);
            }
            v if let Some(name) = v.strip_prefix(b"--notes=") => opts.comparison.notes.add(name),
            b"-m" => opts.merges = default_merge,
            b"--dd" => opts.merges = Mode::First,
            b"-c" => opts.merges = Mode::Combined { dense: false, all_paths: false },
            b"--combined-all-paths" => {
                let Mode::Combined { all_paths, .. } = &mut opts.merges else {
                    return Err(Error::invalid("--combined-all-paths makes no sense without -c or --cc"));
                };
                *all_paths = true;
            }
            b"--no-diff-merges" => opts.merges = Mode::Off,
            b"--remerge-diff" => opts.merges = Mode::Remerge,
            v if let Some(value) = v.strip_prefix(b"--diff-merges=") => {
                opts.merges = Mode::parse(value, default_merge)?
            }
            b"--no-always" => return Err(Error::invalid("unrecognized argument: --no-always")),
            word if options::invalid_negation(word) => {
                return Err(Error::invalid(format!("unrecognized argument: {}", arg.to_string_lossy())));
            }
            // The diff switch does not suppress format-patch's default stat like -p does.
            b"--patch" => (),
            b"--graph" | b"--no-graph" => opts.graph = arg == "--graph",
            v if v == b"--stat" || v.starts_with(b"--stat=") || options::diff_value(v) => {
                if v.starts_with(b"--stat") {
                    opts.stat = true;
                    opts.summary = false;
                }
                opts.diff.push(arg.clone());
                // Reserve the operand here; the shared diff parser binds it and diagnoses missing values.
                if v != b"--stat"
                    && !v.contains(&b'=')
                    && let Some(value) = iter.next()
                {
                    opts.diff.push(value.clone());
                }
            }
            b"--patch-with-stat" => {
                opts.stat = true;
                opts.summary = false;
            }
            v if opts.comparison.interdiff.is_some() && (v == b"--color-words" || v.starts_with(b"--color-words=")) => {
                return Err(Error::unsupported("format-patch word colour in interdiff"));
            }
            [b'-', b'M' | b'C' | b'B' | b'l' | b'I', ..]
            | b"-D"
            | b"--irreversible-delete"
            | b"--no-renames"
            | b"--find-copies-harder"
            | b"--no-find-copies-harder"
            | b"--rename-empty"
            | b"--no-rename-empty"
            | b"--full-index"
            | b"--no-full-index"
            | b"--no-abbrev"
            | b"--word-diff"
            | b"--color-moved"
            | b"--no-color-moved"
            | b"--color"
            | b"--color-words"
            | b"--no-color"
            | b"--no-prefix"
            | b"--default-prefix"
            | b"--submodule"
            | b"--submodule=log"
            | b"--submodule=short"
            | b"--submodule=diff" => opts.diff.push(arg.clone()),
            v if matches!(
                v.split(|&c| c == b'=').next(),
                Some(
                    b"--find-renames"
                        | b"--find-copies"
                        | b"--break-rewrites"
                        | b"--abbrev"
                        | b"--word-diff"
                        | b"--color"
                        | b"--color-words"
                        | b"--color-moved"
                        | b"--color-moved-ws"
                )
            ) =>
            {
                opts.diff.push(arg.clone())
            }
            b"--pretty=mboxrd" => opts.comparison.mboxrd = true,
            b"--relative" | b"--no-relative" | b"--ignore-submodules" => opts.diff.push(arg.clone()),
            v if v.starts_with(b"--ignore-submodules=") => opts.diff.push(arg.clone()),
            v if v.starts_with(b"--relative=") => opts.diff.push(arg.clone()),
            b"--min-parents" | b"--max-parents" | b"--no-word-diff" => {
                return Err(Error::invalid(format!("unrecognized argument: {}", arg.to_string_lossy())));
            }
            v if options::walk_limit(&mut opts, v, &mut iter)? => (),
            [b'-', ..] => return Err(Error::unsupported("format-patch option")),
            v => opts.revs.push(v),
        }
    }
    opts.comparison.sender = sender.resolve(ctx)?;
    opts.filter = search::compile(ctx, &search)?;
    let notes = &mut opts.comparison.notes;
    if notes_by_default && notes.enabled.is_none() {
        notes.enabled = Some(true);
        standard_notes = Some(true);
    }
    notes.defaults = standard_notes.unwrap_or(false);
    if opts.merges == Mode::Remerge {
        return Err(Error::invalid("--remerge-diff does not make sense"));
    }
    if standard_notes == Some(false) && notes.extra.is_empty() {
        notes.enabled = Some(false);
    }
    // Only a surviving command-line list implies a cover, not a configured list.
    if opts.comparison.list.is_some() {
        opts.comparison.cover.get_or_insert(true);
    } else {
        opts.comparison.list = configured_list;
    }
    opts.comparison.cover = opts.comparison.cover.or(configured_cover);
    if opts.comparison.factor.is_some() && opts.comparison.previous.is_none() {
        return Err(Error::invalid("the option '--creation-factor' requires '--range-diff'"));
    }
    if opts.output.is_some() {
        if opts.stdout {
            return Err(Error::invalid("options '--stdout' and '--output' cannot be used together"));
        }
        if opts.dir.is_some() {
            return Err(Error::invalid("options '--output' and '--output-directory' cannot be used together"));
        }
        opts.stdout = true;
    }
    if opts.stdout && opts.dir.is_some() {
        return Err(Error::invalid("options '--stdout' and '--output-directory' cannot be used together"));
    }
    if opts.keep && opts.number == Some(true) {
        return Err(Error::invalid("options '-n' and '-k' cannot be used together"));
    }
    if !opts.stdout && capture.is_none() {
        opts.dir = opts.dir.or(configured_dir.as_deref());
    }
    let decorated;
    if !rfc.is_empty() {
        explicit_prefix = true;
        decorated = if let Some(tail) = rfc.strip_prefix(b"-") {
            [opts.prefix, b" ", tail].concat()
        } else {
            [rfc, b" ", opts.prefix].concat()
        };
        opts.prefix = &decorated;
    }
    if opts.keep && explicit_prefix {
        return Err(Error::invalid("options '--subject-prefix/--rfc' and '-k' cannot be used together"));
    }
    opts.number = opts.number.or(opts.comparison.numbered);
    if opts.suffix.len() > 64 || !opts.suffix.iter().all(|c| c.is_ascii_alphanumeric() || b"._-".contains(c)) {
        return Err(Error::unsupported("patch suffix"));
    }
    if let Some(mime) = &opts.multipart {
        mime.validate()?;
        if opts.graph {
            return Err(Error::unsupported("multipart graph"));
        }
    }
    // Reserve the terminating NUL and keep at least the four-digit serial.
    opts.filename_max = opts.filename_max.saturating_sub(opts.suffix.len().saturating_add(1)).max(4);
    if explicit_signature {
        signature_file = None;
    } else {
        signature_file = signature_file.or(configured_signature_file.as_deref());
    }
    if !paths.is_empty() {
        opts.paths = paths;
        opts.diff.push("--".into());
        opts.diff.extend_from_slice(paths);
    }
    if capture.is_some() {
        opts.base = None;
        opts.encoding = b"UTF-8";
        // am's mailsplit --mboxrd undoes format-patch's From escaping
        // before storing the numbered mail. Avoid the round trip here.
        opts.comparison.mboxrd = false;
    }
    match ctx.repo.layout.format {
        Format::Sha1 => series::<Sha1>(ctx, &opts, capture, signature_file),
        Format::Sha256 => series::<Sha256>(ctx, &opts, capture, signature_file),
    }
}

#[test]
fn patch_replacement_keeps_old_descriptor_intact() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let mut file = fori_core::TempFile::new(&std::env::temp_dir(), fori_core::FileMode::Private)?;
    file.write_all(b"saved edit")?;
    let mut original = std::fs::File::open(file.path())?;
    Destination::prepare(None, &std::env::temp_dir(), file.path().as_os_str().as_bytes())?.publish(b"replacement")?;
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut original, &mut bytes)?;
    assert_eq!(bytes, b"saved edit");
    assert_eq!(std::fs::read(file.path())?, b"replacement");
    Ok(())
}

fn decoded<'a, H: HashKind>(
    raw: &'a [u8],
    encoding: &crate::log::Encoding,
    converted: &'a mut Vec<u8>,
) -> Result<&'a [u8]> {
    let source = Commit::<H>::parse(raw)?.encoding();
    encoding.convert(source, raw, converted)
}

const MAX_PATCHES: usize = 65_536;
const SERIES_BYTES: usize = 128 << 20;

// Keep just the tail of the matching walk. Discarded commits need no diff or mail buffers.
fn oldest<H: HashKind>(
    mut walk: fori_history::Walk<'_, '_, H>,
    count: usize,
    search: &mut search::Search<'_, H>,
    encoding: &crate::log::Encoding,
) -> Result<Vec<fori_core::Id<H>>> {
    if count == 0 {
        return Ok(Vec::new());
    }
    let mut tail = std::collections::VecDeque::new();
    let mut keep = |id| {
        if tail.len() == count {
            tail.pop_front();
        }
        if tail.len() >= MAX_PATCHES {
            return Err(Error::invalid("too many patches in series"));
        }
        tail.push_back(id);
        Ok(())
    };
    if search.filter.is_some() {
        let mut page = Page::default();
        let mut converted = Vec::new();
        while walk.read_page(Need::Bodies, 128, &mut page)? {
            for (id, raw) in page.bodies() {
                let bytes = decoded::<H>(raw, encoding, &mut converted)?;
                if search.matches(id, bytes, Commit::<H>::parse(bytes)?.message())? {
                    keep(id)?;
                }
            }
        }
    } else {
        for id in walk {
            keep(id?)?;
        }
    }
    Ok(tail.into())
}

fn series<H: HashKind>(
    ctx: &mut Context<'_>,
    opts: &Mail<'_>,
    mut capture: Option<&mut Vec<u8>>,
    signature_file: Option<&[u8]>,
) -> Result<ExitStatus> {
    let output = opts.output.map(|name| Destination::prepare(Some(ctx), &ctx.cwd, name)).transpose()?;
    let directory = ctx.cwd.join(std::ffi::OsStr::from_bytes(opts.dir.unwrap_or_default()));
    let folder = (!opts.stdout).then(|| OutputDirectory::prepare(ctx, &directory)).transpose()?;
    let display = opts.stdout && output.is_none() && capture.is_none();
    let mut store = if display { ctx.display_objects::<H>()? } else { ctx.objects::<H>()? };
    if display {
        store.reuse_display_bodies();
    }
    let paths = ctx.repo.config.pathspec(&ctx.repo.layout.prefix, opts.paths)?;
    let attribute_index = if paths.needs_attributes() {
        if ctx.repo.layout.worktree.is_none()
            || paths.has_object_mode()
            || opts.comparison.previous.is_some()
            || opts.comparison.interdiff.is_some()
            || matches!(opts.merges, Mode::Combined { .. })
        {
            return Err(Error::unsupported("attributes with this patch series"));
        }
        Some(crate::ls_files::snapshot::<H>(&ctx.repo)?)
    } else {
        None
    };
    let mut history = ranges::history(ctx, &store)?;
    let mut range = ranges::Range::quiet();
    let mut no_walk = opts.no_walk.is_some();
    for (index, &rev) in opts.revs.iter().enumerate() {
        let excluded = range.negative.len();
        if let Err(err) = range.add(ctx, &store, &mut history, rev) {
            if !revision::unresolved_operand(&err) {
                return Err(err);
            }
            if opts.explicit_paths || rev.starts_with(b"^") {
                return Err(Error::invalid(format!("bad revision '{}'", String::from_utf8_lossy(rev))));
            }
            if ranges::object_path(rev)
                && let (name, Some(path)) = revision::split_path(rev)
            {
                crate::rev_parse::diagnose::<H>(ctx, name, path, None)?;
            }
            return Err(revision::unknown_argument(rev));
        }
        // An explicit exclusion clears an earlier --no-walk, not a later one.
        if opts.no_walk.is_some_and(|at| index >= at) && range.negative.len() != excluded {
            no_walk = false;
        }
    }
    if no_walk && opts.graph {
        return Err(Error::invalid("options '--no-walk' and '--graph' cannot be used together"));
    }
    if opts.cherry_pick || opts.right_only {
        if range.left.is_empty() {
            return Err(Error::unsupported("side selection without a symmetric patch range"));
        }
        let ([left], [_, right]) = (range.left.as_slice(), range.tips.as_slice()) else {
            return Err(Error::unsupported("multiple symmetric patch ranges"));
        };
        if !opts.right_only
            || opts.revs.len() != 1
            || opts.cherry_pick && (opts.walk.max_count.is_some() || opts.walk.skip != 0 || !opts.paths.is_empty())
        {
            return Err(Error::unsupported("symmetric patch series selection"));
        }
        // Right-only reachability is right minus every ancestor of left.
        range.tips = vec![*right];
        range.negative = vec![*left];
    }
    let head = || {
        let head = revision::head::<H>(&ctx.repo.layout)?;
        if head.id.is_none()
            && let Some(branch) = head.name.strip_prefix(b"refs/heads/")
        {
            return Err(Error::invalid(format!(
                "your current branch '{}' does not have any commits yet",
                String::from_utf8_lossy(branch)
            )));
        }
        ranges::commit(ctx, &store, b"HEAD")
    };
    // A root's explicit parent set and a lone noncommit object are valid
    // selections, not an instruction to start a default HEAD series.
    let noncommit = range.tips.is_empty()
        && range.negative.is_empty()
        && matches!(opts.revs.as_slice(), [rev] if ranges::object_path(rev));
    if noncommit {
        // Without --root, a single pending object is an upstream, even if
        // it is not a commit. Such an upstream excludes no commits.
        if !opts.root && opts.walk.max_count.is_none() {
            range.tips.extend(revision::head::<H>(&ctx.repo.layout)?.id);
        }
    } else {
        if range.tips.is_empty() && !opts.revs.iter().any(|rev| rev.ends_with(b"^@")) {
            range.tips.push(head()?);
        }
        if !opts.root
            && opts.walk.max_count.is_none()
            && range.left.is_empty()
            && range.negative.is_empty()
            && range.tips.len() == 1
        {
            range.negative.append(&mut range.tips);
            range.tips.push(head()?);
        }
    }
    let minimum = revision::minimum(&ctx.repo.config, &store)?;
    let diff_args =
        if attribute_index.is_some() { &opts.diff[..opts.diff.len() - opts.paths.len() - 1] } else { &opts.diff };
    let mut diff = match LogDiff::mail(ctx, diff_args, !opts.no_binary, opts.stat) {
        Ok(diff) => diff,
        Err(error) => return crate::diff_tree::option_error(error),
    };
    if attribute_index.is_some() {
        diff.set_paths(ctx.repo.config.pathspec(&ctx.repo.layout.prefix, opts.paths)?);
    }
    let diff = diff.non_dense(matches!(opts.merges, Mode::Combined { dense: false, .. }));
    let mut diff = if opts.stat && opts.summary { diff.with_merge_summary() } else { diff };
    let mut upstream = if opts.ignore_upstream || opts.cherry_pick {
        let ([head], [base]) = (range.tips.as_slice(), range.negative.as_slice()) else {
            return Err(Error::unsupported("ignore-if-in-upstream without a two-endpoint range"));
        };
        Some(crate::patch_id::Upstream::collect(&store, &mut history, *base, *head)?)
    } else {
        None
    };
    let mut walk_opts = opts.walk.clone();
    if no_walk {
        walk_opts.order = fori_history::Order::Default;
    }
    let tail_count = if opts.oldest { walk_opts.max_count.take() } else { None };
    // Select matches before reversing. The mail buffers already hold the selected series.
    let reverse = std::mem::take(&mut walk_opts.reverse);
    let (mut skip, mut remaining) = if opts.filter.is_some() {
        (std::mem::take(&mut walk_opts.skip), walk_opts.max_count.take().unwrap_or(usize::MAX))
    } else {
        (0, usize::MAX)
    };
    if let Some(index) = &attribute_index {
        crate::rev_list::filter_attributes(&mut history, &store, paths.into(), &ctx.repo, index)?;
    } else if !opts.paths.is_empty() {
        if !paths.has_wildcards()
            && !paths.has_exclusions()
            && let Some(paths) = paths.literal_prefixes()
        {
            walk_opts.paths = paths;
        } else {
            crate::rev_list::filter_paths(&mut history, &store, paths.into());
        }
    }
    let charset = opts.encoding;
    let recode = !text::utf8(charset);
    let latin1 = [b"iso8859-1".as_slice(), b"iso-8859-1", b"latin1"].iter().any(|s| charset.eq_ignore_ascii_case(s));
    // Preserve existing Latin-1 fallback behavior; new encodings require representable generated text.
    let strict = recode && !latin1;
    if recode
        && (strict && !text::single_byte(charset)
            || opts.comparison.list.as_deref().is_some_and(|list| list != b"shortlog")
            || opts.comparison.previous.is_some()
            || opts.comparison.interdiff.is_some())
    {
        return Err(Error::unsupported("patch output encoding"));
    }
    let encoding = crate::log::Encoding::parse(charset)?;
    let mut search = search::Search::new(ctx, opts, &store, recode.then_some(&encoding))?;
    let mut converted = Vec::new();
    let mut walk = if no_walk {
        // A limited walk has already followed the parents.
        let mut walk = history.excluding_full(&range.tips, &range.negative, walk_opts)?;
        walk.tips_only(!opts.unsorted)?;
        walk
    } else {
        history.excluding(&range.tips, &range.negative, walk_opts)?
    };
    if let Some(count) = tail_count {
        let ids = oldest(walk, count, &mut search, &encoding)?;
        search.filter = None;
        walk = history.tip_walk(&ids, Options::default(), false)?;
    }
    let mut page = Page::default();
    let mut scratch = Vec::new();
    // No numbered file can be published until the entire series is supported.
    let mut budget = crate::bounded::Budget::new(SERIES_BYTES);
    let from = opts.comparison.sender.as_deref().map(|raw| Person::parse(raw, b""));
    if strict && from.as_ref().is_some_and(|sender| !sender.name.is_ascii() || !sender.email.is_ascii()) {
        return Err(Error::unsupported("non-ASCII patch sender with legacy output"));
    }
    let mut series = Vec::new();
    let mut message_info = Vec::new();
    let mut cover_eight_bit = false;
    let mut splits = Vec::new();
    let mut ids = Vec::new();
    let mut base = None;
    let mut parents = Vec::new();
    let mut resolved = Vec::new();
    let signoff = if opts.signoff {
        let actor = ctx.repo.config.committer_without_date()?;
        let person = Person::parse(&actor, b"");
        if recode && (!person.name.is_ascii() || !person.email.is_ascii()) {
            return Err(Error::unsupported(if latin1 {
                "non-ASCII patch signoff with Latin-1 output"
            } else {
                "non-ASCII patch signoff with legacy output"
            }));
        }
        let line = [b"Signed-off-by: ".as_slice(), person.name, b" <", person.email, b">\n"].concat();
        Some((crate::mail::Signoff::new(&ctx.repo.config, line)?, !actor.is_ascii()))
    } else {
        None
    };
    // Resolve every diff and encoding before exposing a numbered series.
    'pages: while remaining != 0 && walk.read_page(Need::Bodies, 128, &mut page)? {
        for (id, raw) in page.bodies() {
            if remaining == 0 {
                break 'pages;
            }
            let original_commit = raw;
            let raw = decoded::<H>(raw, &encoding, &mut converted)?;
            let commit = Commit::<H>::parse(raw)?;
            if !search.matches(id, raw, commit.message())? {
                continue;
            }
            if skip != 0 {
                skip -= 1;
                continue;
            }
            // The walk filters on effective parents, but the mail still uses the original message.
            let rewritten = walk.graft_parents(id);
            let effective = || crate::pretty::display_parents(&commit, rewritten);
            let merge = effective().nth(1).is_some();
            let mode = if merge { opts.merges } else { Mode::First };
            if merge {
                let count = effective().count();
                if count > MAX_PATCHES || mode.combined() && count >= u64::BITS as usize {
                    return Err(Error::unsupported("too many merge patch parents"));
                }
                budget.charge(count.saturating_mul(std::mem::size_of::<fori_core::Id<H>>()))?;
            }
            if merge && (upstream.is_some() || opts.graph || opts.multipart.is_some() && mode == Mode::Separate) {
                return Err(Error::unsupported("merge mail with patch IDs, graph or multipart parent diffs"));
            }
            remaining = remaining.saturating_sub(1);
            let parent = if matches!(mode, Mode::First | Mode::Separate) {
                crate::patch_id::parent_tree(&store, walk.overrides(), id, &commit, &mut scratch)?
            } else {
                None
            };
            if let Some(index) = &mut upstream
                && index.contains(&store, parent, commit.tree)?
            {
                continue;
            }
            // Search uses Git's original-byte fallback. Only letters actually sent must be representable.
            if std::ptr::eq(raw, original_commit) && (recode || commit.encoding().is_some_and(|s| !text::utf8(s))) {
                return Err(Error::unsupported("unconvertible patch encoding"));
            }
            let mut patch = Vec::new();
            let mut earlier = Vec::new();
            let (mut selected, mut patch_start) = (false, None);
            if let Mode::Combined { all_paths, .. } = mode {
                let sources = crate::log::diff_parents(&commit, rewritten, Some(walk.overrides()), &mut resolved)?;
                diff.mail_combined(
                    all_paths,
                    &store,
                    minimum,
                    commit.tree,
                    || crate::pretty::display_parents(&commit, sources),
                    &mut patch,
                )?;
            } else if mode != Mode::Off {
                let attributes = attribute_index.as_ref().map(|_| &*ctx);
                (selected, patch_start) =
                    diff.render_mail(attributes, &store, minimum, parent, commit.tree, &mut patch)?;
                if mode == Mode::Separate {
                    for id in effective().skip(1) {
                        let tree = revision::tree(&store, walk.overrides().resolve(id)?, &mut scratch)?;
                        let mut next = Vec::new();
                        if attributes.is_some() {
                            diff.render_mail(attributes, &store, minimum, Some(tree), commit.tree, &mut next)?;
                        } else {
                            diff.render(&store, minimum, Some(tree), commit.tree, &mut next)?;
                        }
                        if !next.is_empty() {
                            if !patch.is_empty() {
                                budget.charge(patch.len())?;
                                earlier.push(patch);
                            }
                            patch = next;
                        }
                    }
                }
            }
            if series.len() >= MAX_PATCHES {
                return Err(Error::invalid("too many patches in series"));
            }
            budget.charge(patch.len())?;
            cover_eight_bit = cover_eight_bit || !original_commit.is_ascii();
            let person = Person::parse(raw, b"author ");
            let mut header = Vec::new();
            header.extend_from_slice(b"From ");
            if opts.zero {
                header.extend(std::iter::repeat_n(b'0', H::LEN * 2));
            } else {
                header.extend_from_slice(id.hex().as_bytes());
            }
            header.extend_from_slice(b" Mon Sep 17 00:00:00 2001\nFrom: ");
            // The shortlog and in-body From need the unencoded identity.
            let start = header.len();
            text::field(&mut header, person.name, false, false, charset)?;
            let name_end = header.len();
            header.extend_from_slice(b" <");
            header.extend_from_slice(person.email);
            header.push(b'>');
            let identity = start..header.len();
            // After building the shortlog, replace the whole identity or encode just the name.
            let author = start..if from.is_some() { identity.end } else { name_end };
            header.extend_from_slice(b"\nDate: ");
            date_value(person.date, b"rfc", &mut header)?;
            let msg = text::skip_blank(commit.message());
            let (title, first_line, body) = text::subject(msg, opts.keep, 65_536)?;
            let body = body.trim_ascii_end();
            if title.contains(&b'\r') || title.contains(&0) {
                return Err(Error::unsupported("control in mail subject"));
            }
            let original = &header[identity];
            let in_body = from.as_ref().is_some_and(|sender| {
                opts.comparison.force_from || sender.name != person.name || sender.email != person.email
            });
            let eight_bit = !msg.is_ascii()
                || in_body && !person.name.is_ascii()
                || signoff.as_ref().is_some_and(|(_, high)| *high);
            budget.charge(header.len())?;
            budget.charge(title.len())?;
            budget.charge(body.len())?;
            let mut content = Vec::new();
            let notes = search.display(id, strict)?;
            // A selected tree opens the diff section even without a printable file patch.
            let section = selected || !patch.is_empty();
            // Only the original body opens the text part; a generated signoff comes later.
            if opts.multipart.is_some()
                && (in_body
                    || !body.is_empty()
                    || signoff.is_none() && !opts.stat && !mode.combined() && notes.is_empty() && section)
            {
                content.push(b'\n');
            }
            if in_body {
                content
                    .try_reserve(original.len().saturating_add(8))
                    .map_err(|_| Error::invalid("patch allocation"))?;
                content.extend_from_slice(b"From: ");
                content.extend_from_slice(original);
                content.extend_from_slice(b"\n\n");
            }
            let body_start = content.len();
            crate::pretty::mail::body(body, opts.comparison.mboxrd, 0, &mut content);
            if !content.is_empty() && !content.ends_with(b"\n") {
                content.push(b'\n');
            }
            if let Some((signoff, _)) = &signoff {
                signoff.append(&mut content, body_start)?;
            }
            if !notes.is_empty() || opts.stat && !mode.combined() && section {
                content.extend_from_slice(b"---\n");
                content.extend_from_slice(notes);
            } else if mode.combined()
                || section && (in_body || !body.is_empty() || signoff.is_some() || opts.multipart.is_none())
            {
                content.push(b'\n');
            }
            if !notes.is_empty() && (mode.combined() || section) {
                content.push(b'\n');
            }
            budget.charge(content.len().saturating_sub(body.len()))?;
            content.try_reserve_exact(patch.len()).map_err(|_| Error::invalid("patch allocation"))?;
            if opts.multipart.is_some() {
                let text =
                    patch.get(..patch_start.unwrap_or(0)).ok_or_else(|| Error::corrupt("invalid mail separator"))?;
                // Multipart text declares UTF-8 regardless of the requested header encoding.
                if recode && (!content.is_ascii() || !text.is_ascii() || mode.combined() && !patch.is_ascii()) {
                    return Err(Error::unsupported("non-ASCII multipart text with legacy output"));
                }
                splits.push((content.len().saturating_add(text.len()), patch_start.is_some()));
            }
            message_info.push(merges::Letter { first_line, eight_bit, author, prefix: content.len(), earlier });
            content.extend_from_slice(&patch);
            base = effective().next();
            parents.extend(effective());
            ids.push(id);
            series.try_reserve(1).map_err(|_| Error::invalid("patch series allocation"))?;
            series.push((header, title, content));
        }
    }
    let base_has_parents = base.and_then(|id| walk.graft_parents(id)).map(|ids| !ids.is_empty());
    if opts.graph {
        base = base.map(|id| walk.overrides().resolve(id)).transpose()?;
    }
    let count = series.len();
    let last = opts
        .start
        .checked_add(count)
        .map(|end| end.saturating_sub(1))
        .filter(|&n| n <= i32::MAX as usize)
        .ok_or_else(|| Error::invalid("patch number overflow"))?;
    let digits = last.to_string().len();
    let mut reroll = Vec::new();
    if let Some(v) = opts.comparison.version {
        crate::pretty::filename(&[b"v".as_slice(), v].concat(), &mut reroll);
        reroll.push(b'-');
    }
    if !opts.numbered_files
        && (!opts.stdout || opts.multipart.is_some())
        && opts.filename_max < reroll.len().saturating_add(digits.max(4))
    {
        return Err(Error::unsupported("patch filename length or truncated serial number"));
    }
    if reverse {
        series.reverse();
        ids.reverse();
        message_info.reverse();
        splits.reverse();
    }
    let term = diff.terminator();
    let cover = comparison::prepare(ctx, opts, &mut series, (&ids, parents), walk.overrides(), minimum, diff)?;
    drop(walk);
    if strict
        && cover
        && series.last().is_some_and(|(head, title, body)| !head.is_ascii() || !title.is_ascii() || !body.is_ascii())
    {
        return Err(Error::unsupported("non-ASCII cover with legacy output"));
    }
    if let Some(name) = opts.base
        && let Some((_, _, content)) = series.last_mut()
    {
        // Prerequisites include changes outside the selected pathspec.
        if !opts.paths.is_empty() {
            history = ranges::history(ctx, &store)?;
        }
        let info = comparison::base_info(ctx, &store, &mut history, &ids, name, opts.optional_base)?;
        content.extend_from_slice(&info);
    }
    drop(history);
    // Bind every generated name before a signature file can block. The same
    // names are used in MIME headers and for publication.
    // The cover always has serial zero, independent of the first patch.
    let serial = |index: usize| match index.checked_sub(usize::from(cover)) {
        None => 0,
        Some(patch) => opts.start + patch,
    };
    let mut names: Vec<Vec<u8>> = Vec::new();
    let mut destinations = Vec::new();
    if !opts.stdout || opts.multipart.is_some() {
        for (index, (_, title, _)) in series.iter().enumerate().rev() {
            let n = serial(names.len());
            let name = if opts.numbered_files {
                n.to_string().into_bytes()
            } else {
                let mut name = reroll.clone();
                write!(name, "{n:04}-").map_err(output_error)?;
                let subject = match message_info.get(index) {
                    Some(letter) => title.get(..letter.first_line).unwrap_or(title),
                    None => b"cover-letter".as_slice(),
                };
                crate::pretty::filename(subject, &mut name);
                name.truncate(opts.filename_max);
                name.extend_from_slice(opts.suffix);
                name
            };
            if name.len() > 255 {
                return Err(Error::unsupported("patch filename length"));
            }
            if let Some(folder) = &folder {
                // A zero start can give the first patch the cover's filename.
                if n == 0 && names.first().is_some_and(|cover| cover.eq_ignore_ascii_case(&name)) {
                    return Err(Error::unsupported("duplicate patch filename"));
                }
                budget.charge(directory.as_os_str().len().saturating_add(name.len()))?;
                if !folder.initially_missing() {
                    destinations.push(Destination::prepare(Some(ctx), &directory, &name)?);
                }
            }
            names.push(name);
        }
    }
    let file_bytes;
    let signature_bytes = if let Some(path) = signature_file {
        file_bytes = crate::bounded::Budget::new(1 << 20).file(&ctx.cwd.join(std::ffi::OsStr::from_bytes(path)))?;
        &file_bytes[..]
    } else {
        opts.signature
    };
    if strict && !signature_bytes.is_ascii() && (opts.multipart.is_none() || cover) {
        return Err(Error::unsupported("non-ASCII patch signature with legacy output"));
    }
    budget.charge(signature_bytes.len().saturating_mul(count))?;
    // The cover and commentary can add bytes to an already complete series.
    let mut final_size = crate::bounded::Budget::new(SERIES_BYTES);
    // Finish the mail after commentary and base information. A signature can itself contain "-- ".
    let mut signature = Vec::new();
    if !signature_bytes.is_empty() && (opts.multipart.is_none() || cover) {
        signature.extend_from_slice(b"-- \n");
        signature.extend_from_slice(signature_bytes);
        if !signature.ends_with(b"\n") {
            signature.push(b'\n');
        }
        signature.push(b'\n');
    }
    let threading = opts.comparison.thread;
    let mut refs: Vec<Vec<u8>> = opts.comparison.reply.into_iter().map(<[u8]>::to_vec).collect();
    let suffix = if threading == headers::Thread::Off {
        None
    } else {
        let actor = ctx.repo.config.committer_without_date()?;
        let email = headers::reply_id(Person::parse(&actor, b"").email)?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| Error::invalid("invalid clock"))?
            .as_secs();
        Some([format!(".{now}.git.").as_bytes(), email].concat())
    };
    for (index, (header, title, content)) in series.iter_mut().enumerate().rev() {
        if let Some(letter) = message_info.get(index) {
            let span = &letter.author;
            let tail = header.split_off(span.end);
            if let Some(from) = &from {
                header.truncate(span.start);
                headers::sender(header, from, opts.encode, charset)?;
            } else {
                let name = header.split_off(span.start);
                text::field(header, &name, true, opts.encode, charset)?;
            }
            header.extend_from_slice(&tail);
        }
        if suffix.is_some() || !refs.is_empty() {
            let id = suffix.as_deref().map(|tail| match ids.get(index) {
                Some(id) => [id.hex().as_bytes(), tail].concat(),
                None => [b"cover".as_slice(), tail].concat(),
            });
            let remember = threading == headers::Thread::Deep || refs.is_empty() || cover && index == count;
            headers::thread(header, id, &mut refs, remember)?;
        }
        final_size.charge(header.len())?;
        final_size.charge(title.len())?;
        final_size.charge(content.len())?;
        if opts.multipart.is_none() || cover && index == count {
            final_size.charge(signature.len())?;
            content.extend_from_slice(&signature);
        }
    }
    if opts.graph && (count > 1 || cover || !opts.stdout || opts.output.is_some() || base.is_none()) {
        return Err(Error::unsupported("graph for multi-message or root format-patch"));
    }
    // A single graph mail is decorated by its boundary commit. At an
    // actual root there is no continuing lane after the initial mark.
    let graph_pad = if opts.graph
        && let Some(parent) = base
    {
        store.read(&parent, &mut scratch)?;
        let commit = Commit::<H>::parse(&scratch)?;
        if base_has_parents.unwrap_or_else(|| commit.parents().next().is_some()) { b"| " } else { b"  " }
    } else {
        b"  "
    };
    let numbered = last > 0 && opts.number.unwrap_or(count > 1 || cover) && !opts.keep;
    let mut files = Vec::new();
    let mut rendered = crate::bounded::Budget::new(SERIES_BYTES);
    // Repeated parent headers can exceed the final size limit. Check the whole stream before writing it.
    let stage = opts.output.is_some() || opts.stdout && message_info.iter().any(|letter| !letter.earlier.is_empty());
    let mut stream = Vec::new();
    let mut progress = opts.progress.then(|| progress::Progress::new(series.len()));
    for (index, (mut header, title, content)) in series.into_iter().rev().enumerate() {
        let is_cover = cover && index == 0;
        if !is_cover && let Some(progress) = &mut progress {
            progress.update(index + 1)?;
        }
        let n = serial(index);
        header.extend_from_slice(b"\nSubject: ");
        if !opts.keep && (numbered || !opts.prefix.is_empty() || opts.comparison.version.is_some()) {
            header.push(b'[');
            header.extend_from_slice(opts.prefix);
            if let Some(v) = opts.comparison.version {
                header.extend_from_slice(b" v");
                header.extend_from_slice(v);
            }
            if numbered {
                if !opts.prefix.is_empty() || opts.comparison.version.is_some() {
                    header.push(b' ');
                }
                write!(header, "{n:0digits$}/{last}").map_err(output_error)?;
            }
            header.extend_from_slice(b"] ");
        }
        let letter = if is_cover {
            None
        } else {
            Some(message_info.pop().ok_or_else(|| Error::invalid("missing mail metadata"))?)
        };
        let eight_bit = letter.as_ref().map_or(cover_eight_bit, |letter| letter.eight_bit);
        // The pretty printer trims an empty Subject only when it ends the original message.
        if title.is_empty()
            && !is_cover
            && opts.multipart.is_none()
            && !eight_bit
            && opts.headers.is_empty()
            && !content.starts_with(b"From: ")
        {
            header.truncate(header.trim_ascii_end().len());
        }
        crate::pretty::mail::fold_from(&mut header, 0, opts.encode)?;
        crate::pretty::mail::subject(&mut header, &title, opts.encode, charset)?;
        header.push(b'\n');
        let mime = opts.multipart.as_ref().filter(|_| !is_cover);
        if eight_bit && mime.is_none() {
            header.extend_from_slice(b"MIME-Version: 1.0\nContent-Type: text/plain; charset=");
            header.extend_from_slice(if is_cover && text::utf8(charset) { b"UTF-8" } else { charset });
            header.extend_from_slice(b"\nContent-Transfer-Encoding: 8bit\n");
        }
        opts.headers.append(&mut header);
        if mime.is_none() {
            header.push(b'\n');
        }
        if let Some(letter) = letter {
            letter.repeat(&mut header, &content, &mut final_size)?;
        }
        if let Some(mail) = capture.as_deref_mut() {
            if count != 1 || cover || mime.is_some() {
                return Err(Error::unsupported("non-single rebase mail"));
            }
            mail.extend_from_slice(&header);
            mail.extend_from_slice(&content);
        } else if opts.graph {
            let (body, signature) = content.split_at(content.len() - signature.len());
            ctx.line(b"...")?;
            for (i, line) in
                header.split_inclusive(|&b| b == b'\n').chain(body.split_inclusive(|&b| b == b'\n')).enumerate()
            {
                ctx.out
                    .write_all(if i == 0 { b"o " } else { graph_pad })
                    .and_then(|()| ctx.out.write_all(line))
                    .map_err(output_error)?;
            }
            ctx.out.write_all(signature).map_err(output_error)?;
        } else {
            let out: &mut dyn Write = if stage { &mut stream } else { ctx.out };
            if opts.stdout && index != 0 && !(cover && index == 1) {
                out.write_all(&[term]).map_err(output_error)?;
            }
            if opts.stdout && mime.is_none() {
                out.write_all(&header).and_then(|_| out.write_all(&content)).map_err(output_error)?;
                continue;
            }
            if let Some(mime) = mime {
                let name = names.get(index).ok_or_else(|| Error::invalid("missing patch filename"))?;
                let (offset, separate) = splits.pop().ok_or_else(|| Error::invalid("missing MIME part"))?;
                let (text, patch) =
                    content.split_at_checked(offset).ok_or_else(|| Error::invalid("invalid MIME offset"))?;
                mime.write(&mut header, if separate { name } else { &[] }, text, patch)?;
            } else {
                header.extend_from_slice(&content);
            }
            if opts.stdout {
                out.write_all(&header).map_err(output_error)?;
                continue;
            }
            rendered.charge(header.len())?;
            files.push(header);
        }
    }
    if let Some(mut folder) = folder {
        if names.len() != files.len() {
            return Err(Error::invalid("incomplete patch series"));
        }
        folder.create()?;
        if folder.initially_missing() {
            for name in &names {
                destinations.push(Destination::prepare(Some(ctx), &directory, name)?);
            }
        }
        // Catch changes to later letters before publishing the first one.
        for dest in &destinations {
            folder.check(dest)?;
        }
        for ((name, dest), bytes) in names.iter().zip(destinations).zip(files) {
            dest.publish(&bytes)?;
            if !opts.quiet {
                if let Some(dir) = opts.dir {
                    ctx.out.write_all(dir).map_err(output_error)?;
                    if !dir.ends_with(b"/") {
                        ctx.out.write_all(b"/").map_err(output_error)?;
                    }
                }
                ctx.line(name)?;
            }
        }
    }
    if let Some(dest) = output {
        dest.publish(&stream)?;
    } else if stage {
        ctx.out.write_all(&stream).map_err(output_error)?;
    }
    if let Some(progress) = progress {
        progress.finish()?;
    }
    Ok(ExitStatus::Success)
}
