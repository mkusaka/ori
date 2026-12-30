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
use std::{ffi::OsString, io::Write, os::unix::ffi::OsStrExt};

mod comparison;
mod cover;
mod headers;
mod mime;
mod text;
use mime::{Disposition, Multipart};
struct Mail<'a> {
    comparison: comparison::Comparison<'a>,
    grep: Vec<&'a [u8]>,
    headers: headers::Headers,
    encode: bool,
    ignore_upstream: bool,
    right_only: bool,
    cherry_pick: bool,
    topo: bool,
    encoding: &'a [u8],
    paths: &'a [OsString],
    multipart: Option<Multipart<'a>>,
    numbered_files: bool,
    suffix: &'a [u8],
    filename_max: usize,
    stdout: bool,
    output: Option<&'a [u8]>,
    quiet: bool,
    root: bool,
    number: Option<bool>,
    start: usize,
    prefix: &'a [u8],
    base: Option<&'a [u8]>,
    optional_base: bool,
    signature: &'a [u8],
    signoff: bool,
    limit: Option<usize>,
    stat: bool,
    summary: bool,
    graph: bool,
    no_binary: bool,
    per_parent: bool,
    widths: Vec<OsString>,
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

fn integer_option(name: &str, value: Option<&[u8]>) -> Option<i32> {
    let Some(value) = value else {
        eprintln!("error: option `{name}' requires a value");
        return None;
    };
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
    let mut signature_file = if ctx.repo.config.get("format.signature").is_none() {
        ctx.repo.config.get("format.signaturefile").map(<[u8]>::to_vec)
    } else {
        None
    };
    let mut explicit_signature = false;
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
        grep: Vec::new(),
        headers: Default::default(),
        encode: ctx.repo.config.boolean("format.encodeemailheaders", true)?,
        ignore_upstream: false,
        right_only: false,
        cherry_pick: false,
        topo: false,
        encoding: &encoding,
        paths: &[],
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
        root: false,
        number: None,
        start: 1,
        prefix: &prefix,
        base: (optional_base || ctx.repo.config.boolean("format.useautobase", false)?).then_some(b"auto"),
        optional_base,
        signature: &signature,
        signoff: ctx.repo.config.boolean("format.signoff", false)?,
        limit: None,
        stat: true,
        summary: true,
        graph: false,
        no_binary: false,
        per_parent: false,
        widths: vec!["--stat-width=72".into(), "--stat-name-width=0".into(), "--stat-graph-width=0".into()],
        keep: false,
        zero: false,
        dir: None,
        diff: vec!["-p".into(), "--no-color".into(), "--no-textconv".into()],
        revs: Vec::new(),
    };
    opts.comparison.configure(ctx, &mut opts.headers)?;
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
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_bytes() {
            b"--stdout" | b"--no-stdout" => opts.stdout = arg == "--stdout",
            b"--output" => {
                opts.output = Some(iter.next().ok_or_else(|| Error::invalid("missing output path"))?.as_bytes())
            }
            v if let Some(path) = v.strip_prefix(b"--output=") => opts.output = Some(path),
            b"--creation-factor" => {
                opts.comparison.factor = Some(revision::number(
                    iter.next().ok_or_else(|| Error::invalid("missing creation factor"))?.as_bytes(),
                )?)
            }
            v if let Some(n) = v.strip_prefix(b"--creation-factor=") => {
                opts.comparison.factor = Some(revision::number(n)?)
            }
            b"--name-only" | b"--name-status" | b"--check" => {
                return Err(Error::invalid(format!("{} does not make sense", arg.to_string_lossy())));
            }
            b"--numstat" => {
                opts.stat = false;
                opts.diff.push(arg.clone());
            }
            b"--in-reply-to" => {
                let value = iter.next().ok_or_else(|| Error::invalid("missing in-reply-to"))?;
                opts.comparison.reply = Some(headers::reply_id(value.as_bytes())?);
            }
            b"--commit-list-format" => {
                let value = iter.next().ok_or_else(|| Error::invalid("missing commit list format"))?;
                opts.comparison.list = Some(value.as_bytes().to_vec());
            }
            b"--right-only" => opts.right_only = true,
            b"--cherry-pick" => opts.cherry_pick = true,
            b"--topo-order" => opts.topo = true,
            b"--no-base" => opts.base = None,
            v if let Some(base) = v.strip_prefix(b"--base=") => {
                opts.base = Some(base);
                opts.optional_base = false;
            }
            b"--rfc" => rfc = b"RFC",
            b"--no-rfc" => rfc = b"",
            v if let Some(value) = v.strip_prefix(b"--rfc=") => rfc = value,
            v if let Some(label) = v.strip_prefix(b"--encoding=") => opts.encoding = label,
            [b'-', b'U', n @ ..] if !n.is_empty() => opts.diff.push(arg.clone()),
            b"--signature-file" => {
                signature_file =
                    Some(iter.next().ok_or_else(|| Error::invalid("missing signature file"))?.as_bytes().to_vec())
            }
            v if let Some(file) = v.strip_prefix(b"--signature-file=") => signature_file = Some(file.to_vec()),
            v if let Some(pattern) = v.strip_prefix(b"--grep=") => opts.grep.push(pattern),
            b"--from" => opts.comparison.sender = headers::Sender::Committer,
            b"--no-from" => opts.comparison.sender = headers::Sender::Author,
            v if let Some(from) = v.strip_prefix(b"--from=") => {
                opts.comparison.sender = headers::Sender::explicit(from)?
            }
            b"--force-in-body-from" | b"--no-force-in-body-from" => {
                opts.comparison.force_from = arg == "--force-in-body-from"
            }
            b"--always" => (),
            b"--no-always" => return Err(Error::invalid("unrecognized argument: --no-always")),
            b"--encode-email-headers" | b"--no-encode-email-headers" => opts.encode = arg == "--encode-email-headers",
            b"--ignore-if-in-upstream" | b"--no-ignore-if-in-upstream" => {
                opts.ignore_upstream = arg == "--ignore-if-in-upstream"
            }
            key @ (b"--no-to" | b"--no-cc" | b"--no-add-header") => opts.headers.reset(key),
            key @ (b"--to" | b"--cc" | b"--add-header") => {
                let value = iter.next().ok_or_else(|| Error::invalid("missing header value"))?;
                opts.headers.add(key, value.as_bytes())?;
            }
            v if v.starts_with(b"--to=") || v.starts_with(b"--cc=") || v.starts_with(b"--add-header=") => {
                let mut parts = v.splitn(2, |&c| c == b'=');
                opts.headers.add(parts.next().unwrap_or_default(), parts.next().unwrap_or_default())?;
            }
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
            b"--no-attach" | b"--no-inline" => opts.multipart = None,
            b"--numbered-files" | b"--no-numbered-files" => opts.numbered_files = arg == "--numbered-files",
            b"--no-reroll-count" => opts.comparison.version = None,
            b"--no-suffix" => opts.suffix = &suffix,
            b"-v" | b"--reroll-count" => {
                opts.comparison.reroll(iter.next().ok_or_else(|| Error::invalid("missing reroll count"))?.as_bytes())?
            }
            b"--no-filename-max-length" => opts.filename_max = 0,
            v if v == b"--filename-max-length" || v.starts_with(b"--filename-max-length=") => {
                let value = v.strip_prefix(b"--filename-max-length=").or_else(|| iter.next().map(|v| v.as_bytes()));
                let Some(n) = integer_option("filename-max-length", value) else { return Ok(ExitStatus::Usage) };
                opts.filename_max = n.max(0) as usize;
            }
            b"--suffix" => opts.suffix = iter.next().ok_or_else(|| Error::invalid("missing suffix"))?.as_bytes(),
            v if let Some(suffix) = v.strip_prefix(b"--suffix=") => opts.suffix = suffix,
            b"--range-diff-notes" => {
                let Some(value) = iter.next() else {
                    eprintln!("error: option `range-diff-notes' requires a value");
                    return Ok(ExitStatus::Usage);
                };
                opts.comparison.range_notes.get_or_insert_with(Default::default).add(value.as_bytes());
            }
            b"--interdiff" => {
                opts.comparison.interdiff =
                    Some(iter.next().ok_or_else(|| Error::invalid("missing interdiff value"))?.as_bytes())
            }
            b"--range-diff" => {
                opts.comparison.previous =
                    Some(iter.next().ok_or_else(|| Error::invalid("missing range-diff value"))?.as_bytes())
            }
            b"--cover-from-description" => {
                opts.comparison.description =
                    cover::Mode::parse(iter.next().ok_or_else(|| Error::invalid("missing cover mode"))?.as_bytes())?
            }
            b"--description-file" => {
                opts.comparison.description_file =
                    Some(iter.next().ok_or_else(|| Error::invalid("missing description file"))?.as_bytes())
            }
            v if opts.comparison.option(v)? => (),
            b"-q" | b"--quiet" | b"--no-quiet" => opts.quiet = arg != "--no-quiet",
            b"--root" => opts.root = true,
            b"--zero-commit" | b"--no-zero-commit" => opts.zero = arg == "--zero-commit",
            b"--numbered" | b"-n" => opts.number = Some(true),
            b"--no-start-number" => opts.start = 0,
            v if v == b"--start-number" || v.starts_with(b"--start-number=") => {
                let value = v.strip_prefix(b"--start-number=").or_else(|| iter.next().map(|v| v.as_bytes()));
                let Some(n) = integer_option("start-number", value) else { return Ok(ExitStatus::Usage) };
                opts.start = usize::try_from(n).unwrap_or(1);
            }
            b"--no-numbered" | b"-N" => opts.number = Some(false),
            b"-k" | b"--keep-subject" => opts.keep = true,
            b"--no-signature" => {
                explicit_signature = true;
                opts.signature = b"";
            }
            b"--signature" => {
                explicit_signature = true;
                opts.signature = iter.next().ok_or_else(|| Error::invalid("missing signature"))?.as_bytes()
            }
            b"--signoff" | b"-s" => opts.signoff = true,
            b"--no-signoff" => opts.signoff = false,
            b"--no-binary" | b"--binary" => opts.no_binary = arg == "--no-binary",
            b"-m" => opts.per_parent = true,
            b"--no-stat" | b"-p" | b"--patch" => opts.stat = false,
            b"--stat" => {
                opts.stat = true;
                opts.summary = false;
            }
            b"--graph" | b"--no-graph" => opts.graph = arg == "--graph",
            v if v.starts_with(b"--stat=") || v.starts_with(b"--stat-") => {
                opts.widths.push(arg.clone());
                opts.stat = true;
            }
            b"--no-renames" | b"--full-index" | b"-M" | b"-C" | b"--no-color" | b"--no-prefix"
            | b"--default-prefix" => opts.diff.push(arg.clone()),
            [b'-', b'O', path @ ..] => {
                opts.diff.push(arg.clone());
                if path.is_empty() {
                    opts.diff.push(iter.next().ok_or_else(|| Error::invalid("missing orderfile"))?.clone());
                }
            }
            v if v.starts_with(b"-o") || v == b"--output-directory" || v.starts_with(b"--output-directory=") => {
                let name = match v {
                    b"-o" | b"--output-directory" => {
                        let Some(value) = iter.next() else {
                            let label = if v == b"-o" { "switch `o'" } else { "option `output-directory'" };
                            eprintln!("error: {label} requires a value");
                            return Ok(ExitStatus::Usage);
                        };
                        value.as_bytes()
                    }
                    [b'-', b'o', name @ ..] => name,
                    _ => v.strip_prefix(b"--output-directory=").unwrap_or_default(),
                };
                if opts.dir.replace(name).is_some() {
                    return Err(Error::invalid("two output directories?"));
                }
            }
            v if let Some(prefix) = v.strip_prefix(b"--subject-prefix=") => {
                explicit_prefix = true;
                opts.prefix = prefix;
            }
            b"--subject-prefix" => {
                explicit_prefix = true;
                opts.prefix = iter.next().ok_or_else(|| Error::invalid("missing subject prefix"))?.as_bytes();
            }
            b"--pretty=mboxrd" => opts.comparison.mboxrd = true,
            b"--relative" | b"--no-relative" | b"--ignore-submodules" => opts.diff.push(arg.clone()),
            v if v.starts_with(b"--ignore-submodules=") => opts.diff.push(arg.clone()),
            v if v.starts_with(b"--relative=") => opts.diff.push(arg.clone()),
            v if let Some(sig) = v.strip_prefix(b"--signature=") => {
                explicit_signature = true;
                opts.signature = sig;
            }
            v if let Some(n) = v.strip_prefix(b"--max-count=") => opts.limit = Some(revision::number(n)?),
            [b'-', n @ ..] if !n.is_empty() && n.iter().all(u8::is_ascii_digit) => {
                opts.limit = Some(revision::number(n)?)
            }
            b"--" => {
                paths = iter.as_slice();
                break;
            }
            [b'-', ..] => return Err(Error::unsupported("format-patch option")),
            v => opts.revs.push(v),
        }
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
    if opts.stat {
        opts.diff.push("--stat".into());
        opts.diff.extend_from_slice(&opts.widths);
    }
    if explicit_signature {
        signature_file = None;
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
        Format::Sha1 => series::<Sha1>(ctx, &opts, capture, signature_file.as_deref()),
        Format::Sha256 => series::<Sha256>(ctx, &opts, capture, signature_file.as_deref()),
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

fn series<H: HashKind>(
    ctx: &mut Context<'_>,
    opts: &Mail<'_>,
    mut capture: Option<&mut Vec<u8>>,
    signature_file: Option<&[u8]>,
) -> Result<ExitStatus> {
    let output = opts.output.map(|name| Destination::prepare(Some(ctx), &ctx.cwd, name)).transpose()?;
    let directory = ctx.cwd.join(std::ffi::OsStr::from_bytes(opts.dir.unwrap_or_default()));
    let folder = (!opts.stdout).then(|| OutputDirectory::prepare(ctx, &directory)).transpose()?;
    let store = ctx.objects::<H>()?;
    let mut history = ranges::history(ctx, &store)?;
    let mut range = ranges::Range::default();
    for &rev in &opts.revs {
        range.add(ctx, &store, &mut history, rev)?;
    }
    if !range.left.is_empty() {
        let ([left], [_, right]) = (range.left.as_slice(), range.tips.as_slice()) else {
            return Err(Error::unsupported("multiple symmetric patch ranges"));
        };
        if !opts.right_only
            || opts.revs.len() != 1
            || opts.cherry_pick && (opts.limit.is_some() || !opts.paths.is_empty())
        {
            return Err(Error::unsupported("symmetric patch series selection"));
        }
        // Right-only reachability is right minus every ancestor of left.
        range.tips = vec![*right];
        range.negative = vec![*left];
    } else if opts.cherry_pick || opts.right_only {
        return Err(Error::unsupported("side selection without a symmetric patch range"));
    }
    if range.tips.is_empty() {
        range.tips.push(ranges::commit(ctx, &store, b"HEAD")?);
    }
    if !opts.root && opts.limit.is_none() && range.negative.is_empty() && range.tips.len() == 1 {
        range.negative.append(&mut range.tips);
        range.tips.push(ranges::commit(ctx, &store, b"HEAD")?);
    }
    let minimum = revision::minimum(&ctx.repo.config, &store)?;
    let diff = LogDiff::mail(ctx, &opts.diff, !opts.no_binary)?;
    let diff = if opts.stat && opts.summary { diff.with_merge_summary() } else { diff };
    let mut upstream = if opts.ignore_upstream || opts.cherry_pick {
        let ([head], [base]) = (range.tips.as_slice(), range.negative.as_slice()) else {
            return Err(Error::unsupported("ignore-if-in-upstream without a two-endpoint range"));
        };
        Some(crate::patch_id::Upstream::collect(&store, &mut history, *base, *head)?)
    } else {
        None
    };
    let filter = crate::log::MessageFilter::messages(ctx, &opts.grep)?;
    let mut remaining = opts.limit.unwrap_or(usize::MAX);
    let mut walk_opts = Options { max_count: opts.limit.filter(|_| filter.is_none()), ..Default::default() };
    if !opts.paths.is_empty() {
        let spec = ctx.repo.config.pathspec(&ctx.repo.layout.prefix, opts.paths)?;
        if let Some(paths) = spec.literal_prefixes() {
            walk_opts.paths = paths;
        } else {
            crate::rev_list::filter_paths(&mut history, &store, spec.into());
        }
    }
    if opts.topo {
        walk_opts.order = fori_history::Order::Topo;
    }
    let charset = if opts.encoding.eq_ignore_ascii_case(b"utf8") || opts.encoding.eq_ignore_ascii_case(b"utf-8") {
        b"UTF-8".as_slice()
    } else if (opts.encoding.eq_ignore_ascii_case(b"iso8859-1") || opts.encoding.eq_ignore_ascii_case(b"iso-8859-1"))
        && opts.multipart.is_none()
        && opts.stdout
        && !opts.signoff
        && opts.comparison.list.as_deref().is_none_or(|list| list == b"shortlog")
        && opts.comparison.previous.is_none()
        && opts.comparison.interdiff.is_none()
    {
        opts.encoding
    } else {
        return Err(Error::unsupported("patch output encoding"));
    };
    let encoding = crate::log::Encoding::parse(charset)?;
    let mut converted = Vec::new();
    if !opts.per_parent {
        walk_opts.parents.max = Some(1);
    }
    let mut walk = history.excluding(&range.tips, &range.negative, walk_opts)?;
    let mut page = Page::default();
    let mut scratch = Vec::new();
    // No numbered file can be published until the entire series is supported.
    const SERIES_BYTES: usize = 128 << 20;
    let mut budget = crate::bounded::Budget::new(SERIES_BYTES);
    let from = opts.comparison.sender.resolve(ctx)?;
    let mut series = Vec::new();
    let mut message_info = Vec::new();
    let mut splits = Vec::new();
    let mut ids = Vec::new();
    let mut base = None;
    let mut contiguous = true;
    let mut signed = Vec::new();
    let signoff = if opts.signoff {
        let actor = ctx.repo.config.committer()?;
        let person = Person::parse(&actor, b"");
        Some([b"Signed-off-by: ".as_slice(), person.name, b" <", person.email, b">\n"].concat())
    } else {
        None
    };
    let mut notes = opts.comparison.notes.resolve(ctx, &store)?;
    // Resolve every diff and encoding before exposing a numbered series.
    'pages: while remaining != 0 && walk.read_page(Need::Bodies, 128, &mut page)? {
        for (id, raw) in page.bodies() {
            let original = Commit::<H>::parse(raw)?;
            let source = original.encoding();
            let bytes = encoding.convert(source, raw, &mut converted)?;
            if std::ptr::eq(bytes, raw)
                && (charset != b"UTF-8"
                    || source.is_some_and(|s| !s.eq_ignore_ascii_case(b"UTF-8") && !s.eq_ignore_ascii_case(b"utf8")))
            {
                return Err(Error::unsupported("unconvertible patch encoding"));
            }
            let raw = bytes;
            let commit = Commit::<H>::parse(raw)?;
            if opts.per_parent && commit.parents().nth(1).is_some() {
                return Err(Error::unsupported("per-parent merge mail"));
            }
            if remaining == 0 {
                break 'pages;
            }
            if let Some(filter) = &filter
                && !filter.matches_message(commit.message())?
            {
                continue;
            }
            remaining = remaining.saturating_sub(1);
            let parent = commit.parents().next().map(|p| revision::tree(&store, p, &mut scratch)).transpose()?;
            if let Some(index) = &mut upstream
                && index.contains(&store, parent, commit.tree)?
            {
                continue;
            }
            let mut patch = Vec::new();
            diff.render(&store, minimum, parent, commit.tree, &mut patch)?;
            if series.len() >= 65_536 {
                return Err(Error::invalid("too many patches in series"));
            }
            budget.charge(patch.len())?;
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
            let author = start..header.len();
            header.extend_from_slice(b" <");
            header.extend_from_slice(person.email);
            header.push(b'>');
            let identity = start..header.len();
            header.extend_from_slice(b"\nDate: ");
            date_value(person.date, b"rfc", &mut header)?;
            let mut msg = commit.message().trim_ascii_start();
            if let Some(line) = &signoff {
                signed.clear();
                signed.extend_from_slice(msg);
                if !signed.ends_with(b"\n") {
                    signed.push(b'\n');
                }
                // format-patch deduplicates throughout the final trailer
                // paragraph, unlike commit -s which checks the last line.
                let last =
                    signed.windows(2).rposition(|s| s == b"\n\n").and_then(|i| signed.get(i.saturating_add(2)..));
                if !last.is_some_and(|block| block.split_inclusive(|&b| b == b'\n').any(|row| row == line)) {
                    crate::commit::trailer(&mut signed, line, &ctx.repo.config);
                }
                msg = &signed;
            }
            let (title, body) = if let Some(i) = msg.windows(2).position(|s| s == b"\n\n") {
                let (t, b) = msg.split_at(i);
                (t, b.strip_prefix(b"\n\n").unwrap_or_default())
            } else {
                (msg.trim_ascii_end(), b"".as_slice())
            };
            let mut subject = Vec::new();
            for (n, line) in title.split(|&c| c == b'\n').enumerate() {
                if n != 0 {
                    subject.push(if opts.keep { b'\n' } else { b' ' });
                }
                let line = line.trim_ascii_end();
                if subject.len().saturating_add(line.len()) > 65_536 {
                    return Err(Error::unsupported("oversized mail subject"));
                }
                subject.extend_from_slice(line);
            }
            let first_line = title.split(|&c| c == b'\n').next().map_or(0, |line| line.trim_ascii_end().len());
            let title = subject;
            if title.contains(&b'\r') || title.contains(&0) {
                return Err(Error::unsupported("control in mail subject"));
            }
            let original = &header[identity];
            let in_body = from.as_deref().is_some_and(|sender| opts.comparison.force_from || sender != original);
            message_info.push((first_line, !msg.is_ascii() || in_body && !person.name.is_ascii(), author));
            budget.charge(header.len())?;
            budget.charge(title.len())?;
            budget.charge(body.len())?;
            let mut content = Vec::new();
            if opts.multipart.is_some() && (in_body || !body.is_empty() || !opts.stat) {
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
            crate::pretty::mail::body(body, opts.comparison.mboxrd, 0, &mut content);
            if !content.is_empty() && !content.ends_with(b"\n") {
                content.push(b'\n');
            }
            if opts.stat && !patch.is_empty() {
                content.extend_from_slice(b"---\n");
            } else if !patch.is_empty() && (in_body || !body.is_empty() || opts.multipart.is_none()) {
                content.push(b'\n');
            }
            let before_notes = content.len();
            for source in &mut notes {
                source.append(&store, id, false, &mut scratch, &mut content)?;
            }
            if content.len() != before_notes {
                content.push(b'\n');
            }
            budget.charge(content.len().saturating_sub(body.len()))?;
            content.try_reserve_exact(patch.len()).map_err(|_| Error::invalid("patch allocation"))?;
            if opts.multipart.is_some() {
                // Search only the rendered diff, never the user's message or notes.
                let offset = if patch.starts_with(b"diff --git ") {
                    0
                } else {
                    patch
                        .windows(12)
                        .position(|p| p == b"\ndiff --git ")
                        .map(|i| i + 1)
                        .ok_or_else(|| Error::unsupported("multipart patch without a file header"))?
                };
                splits.push(content.len().saturating_add(offset));
            }
            content.extend_from_slice(&patch);
            contiguous &= ids.is_empty() || base == Some(id);
            base = commit.parents().next();
            ids.push(id);
            series.try_reserve(1).map_err(|_| Error::invalid("patch series allocation"))?;
            series.push((header, title, content));
        }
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
    // A pruned series with several boundaries has no single cover diffstat.
    let cover_base = base.filter(|_| opts.paths.is_empty() || contiguous);
    let cover = comparison::prepare(ctx, opts, &mut series, &ids, cover_base, minimum)?;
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
                    Some((len, _, _)) => title.get(..*len).unwrap_or(title),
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
        let actor = ctx.repo.config.committer()?;
        let email = headers::reply_id(Person::parse(&actor, b"").email)?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| Error::invalid("invalid clock"))?
            .as_secs();
        Some([format!(".{now}.git.").as_bytes(), email].concat())
    };
    for (index, (header, title, content)) in series.iter_mut().enumerate().rev() {
        if let Some(from) = &from {
            headers::sender(header, from)?;
        } else if let Some((_, _, span)) = message_info.get(index) {
            let tail = header.split_off(span.end);
            let name = header.split_off(span.start);
            text::field(header, &name, true, opts.encode, charset)?;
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
        if Commit::<H>::parse(&scratch)?.parents().next().is_some() { b"| " } else { b"  " }
    } else {
        b"  "
    };
    let numbered = last > 0 && opts.number.unwrap_or(count > 1 || cover) && !opts.keep;
    let mut files = Vec::new();
    let mut rendered = crate::bounded::Budget::new(SERIES_BYTES);
    let mut stream = Vec::new();
    for (index, (mut header, title, content)) in series.into_iter().rev().enumerate() {
        let is_cover = cover && index == 0;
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
        let eight_bit = if is_cover {
            !title.is_ascii() || !content.is_ascii()
        } else {
            message_info.pop().ok_or_else(|| Error::invalid("missing mail metadata"))?.1
        };
        text::field(&mut header, &title, false, opts.encode, charset)?;
        header.push(b'\n');
        crate::pretty::mail::fold(&mut header, 0);
        opts.headers.append(&mut header);
        let mime = opts.multipart.as_ref().filter(|_| !is_cover);
        if eight_bit && mime.is_none() {
            header.extend_from_slice(b"MIME-Version: 1.0\nContent-Type: text/plain; charset=");
            header.extend_from_slice(charset);
            header.extend_from_slice(b"\nContent-Transfer-Encoding: 8bit\n");
        }
        if mime.is_none() {
            header.push(b'\n');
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
            let out: &mut dyn Write = if opts.output.is_some() { &mut stream } else { ctx.out };
            if opts.stdout && index != 0 && !(cover && index == 1) {
                out.write_all(b"\n").map_err(output_error)?;
            }
            if opts.stdout && mime.is_none() {
                out.write_all(&header).and_then(|_| out.write_all(&content)).map_err(output_error)?;
                continue;
            }
            if let Some(mime) = mime {
                let name = names.get(index).ok_or_else(|| Error::invalid("missing patch filename"))?;
                let (text, patch) = splits
                    .pop()
                    .and_then(|offset| content.split_at_checked(offset))
                    .ok_or_else(|| Error::invalid("missing MIME part"))?;
                mime.write(&mut header, if opts.stat { name } else { &[] }, text, patch)?;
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
    }
    Ok(ExitStatus::Success)
}
