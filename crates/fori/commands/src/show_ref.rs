use crate::{Context, ExitStatus, output_error, revision};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use fori_odb::ObjectStore;
use fori_refs::{Peel, RefName, RefStore, Resolved};
use std::{
    ffi::OsString,
    io::{self, BufRead, Read, Write},
    os::unix::ffi::OsStrExt,
};

#[derive(Default)]
pub(super) enum Abbrev {
    #[default]
    Full,
    Configured,
    Digits(usize),
}

impl Abbrev {
    pub(super) fn parse(raw: &[u8]) -> Option<Self> {
        // parse_opt_abbrev_cb reads a decimal long into an int before clamping.
        let decimal = std::str::from_utf8(raw.trim_ascii_start()).ok()?;
        if !decimal.strip_prefix(['+', '-']).unwrap_or(decimal).bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let n = match decimal.parse::<i64>() {
            Ok(n) => n,
            Err(e) => match e.kind() {
                std::num::IntErrorKind::PosOverflow => i64::MAX,
                std::num::IntErrorKind::NegOverflow => i64::MIN,
                _ => return None,
            },
        } as i32;
        Some(if n == 0 { Self::Full } else { Self::Digits(n.max(4) as usize) })
    }

    pub(super) fn minimum(&self) -> Option<usize> {
        match self {
            Self::Full => Some(usize::MAX),
            Self::Configured => None,
            Self::Digits(n) => Some(*n),
        }
    }
}

#[derive(Default)]
struct Options<'a> {
    branches: bool,
    tags: bool,
    head: bool,
    verify: bool,
    exists: bool,
    quiet: bool,
    hash: bool,
    dereference: bool,
    abbrev: Abbrev,
    exclude: Option<&'a [u8]>,
    patterns: Vec<&'a [u8]>,
}

pub(crate) fn exists(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    const USAGE: &[u8] = b"usage: git refs exists <ref>\n\n";
    let mut literal = false;
    let mut names = Vec::new();
    for arg in args {
        let word = arg.as_bytes();
        if literal || word == b"-" || !word.starts_with(b"-") {
            names.push(word);
        } else if matches!(word, b"--" | b"--end-of-options") {
            literal = true;
        } else if word.starts_with(b"-h") || matches!(word, b"--help" | b"--help-all") {
            ctx.out.write_all(USAGE).map_err(output_error)?;
            return Ok(ExitStatus::Success);
        } else {
            if let Some(long) = word.strip_prefix(b"--") {
                eprintln!("error: unknown option `{}'", String::from_utf8_lossy(long));
            } else if crate::options::short_typo(word, &[]) {
                return Ok(ExitStatus::Usage);
            } else if let [_, flag, ..] = word
                && flag.is_ascii()
            {
                eprintln!("error: unknown switch `{}'", char::from(*flag));
            } else {
                eprintln!("error: unknown non-ascii option in string: `{}'", String::from_utf8_lossy(word));
            }
            io::stderr().lock().write_all(USAGE).map_err(output_error)?;
            return Ok(ExitStatus::Usage);
        }
    }
    let [name] = names.as_slice() else { return Err(Error::invalid("'git refs exists' requires a reference")) };
    match ctx.repo.layout.format {
        Format::Sha1 => check_exists::<Sha1>(ctx, name),
        Format::Sha256 => check_exists::<Sha256>(ctx, name),
    }
}

fn check_exists<H: HashKind>(ctx: &Context<'_>, name: &[u8]) -> Result<ExitStatus> {
    if name.starts_with(b"/") || name.split(|&byte| byte == b'/').any(|part| part == b"..") {
        // Do not open a path outside the ref namespace, even to check existence.
        eprintln!("error: failed to look up reference: Invalid argument");
        return Ok(ExitStatus::Failure);
    }
    let layout = &ctx.repo.layout;
    let raw = if layout.ref_storage == fori_repo::RefStorage::Files || matches!(name, b"FETCH_HEAD" | b"MERGE_HEAD") {
        let (git, common) = layout.ref_dirs();
        fori_refs::Files::<H>::new(git, common).raw_exists(name)
    } else if name.starts_with(b"refs/") && (name.ends_with(b"/") || name.windows(2).any(|w| w == b"//")) {
        // Table keys compare literally; no valid key has empty components.
        Ok(false)
    } else {
        match RefName::for_deletion(name) {
            Ok(name) => revision::refs::<H>(layout)?.read(name).map(|value| value.is_some()),
            Err(_) => Ok(false),
        }
    };
    // A non-ref symlink can disappear or point to a directory at open time.
    let raw = raw.or_else(|e| match e.reason() {
        fori_core::Reason::Invalid(reason) if reason == "invalid lookup reference name" => Ok(false),
        fori_core::Reason::Io { action: "read loose reference", source, .. }
            if matches!(source.kind(), io::ErrorKind::NotFound | io::ErrorKind::IsADirectory) =>
        {
            Ok(false)
        }
        _ => Err(e),
    });
    Ok(match raw {
        Ok(true) => ExitStatus::Success,
        Ok(false) => {
            eprintln!("error: reference does not exist");
            ExitStatus::NoMatch
        }
        Err(e) => {
            let message = match e.reason() {
                fori_core::Reason::Io { source, .. } => source.to_string(),
                fori_core::Reason::Corrupt(reason) if reason == "broken loose reference" => {
                    "Invalid argument".to_owned()
                }
                _ => e.to_string(),
            };
            let reason = message.split_once(" (os error ").map_or(message.as_str(), |(s, _)| s);
            eprintln!("error: failed to look up reference: {reason}");
            ExitStatus::Failure
        }
    })
}

// Option order and text from Git's builtin/show-ref.c.
const NAMES: &[&[u8]] = &[
    b"tags",
    b"branches",
    b"heads",
    b"exists",
    b"verify",
    b"head",
    b"dereference",
    b"hash",
    b"abbrev",
    b"quiet",
    b"exclude-existing",
];

pub(super) fn usage(out: &mut dyn Write, all: bool) -> Result<ExitStatus> {
    let synopsis = crate::help::reserved_usage(b"show-ref").ok_or_else(|| Error::invalid("missing show-ref usage"))?;
    let heads = if all { "    --[no-]heads          deprecated synonym for --branches\n" } else { "" };
    let short =
        if all { "    -h                    show the HEAD reference, even if it would be filtered out\n" } else { "" };
    writeln!(
        out,
        "{synopsis}\n
    --[no-]tags           only show tags (can be combined with --branches)
    --[no-]branches       only show branches (can be combined with --tags)
{heads}    --[no-]exists         check for reference existence without resolving
    --[no-]verify         stricter reference checking, requires exact ref path
{short}    --[no-]head           show the HEAD reference, even if it would be filtered out
    -d, --[no-]dereference
                          dereference tags into object IDs
    -s, --[no-]hash[=<n>] only show SHA1 hash using <n> digits
    --[no-]abbrev[=<n>]   use <n> digits to display object names
    -q, --[no-]quiet      do not print results to stdout (useful with --verify)
    --exclude-existing[=<pattern>]
                          show refs from stdin that aren't in local repository
"
    )
    .map_err(output_error)?;
    Ok(ExitStatus::Success)
}

fn usage_error() -> Result<ExitStatus> {
    usage(&mut io::stderr().lock(), false)?;
    Ok(ExitStatus::Usage)
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    crate::refs::default_config(ctx)?;
    let mut opts = Options::default();
    let mut literal = false;
    for arg in args {
        let arg = arg.as_bytes();
        if literal || !arg.starts_with(b"-") || arg == b"-" {
            opts.patterns.push(arg);
            continue;
        }
        if matches!(arg, b"--" | b"--end-of-options") {
            literal = true;
            continue;
        }
        if matches!(arg, b"--help" | b"--help-all") {
            return usage(ctx.out, arg == b"--help-all");
        }
        let (key, enabled, value) = if let Some(long) = arg.strip_prefix(b"--") {
            // Only --exclude-existing lacks a negated form.
            let names = if long.starts_with(b"no-") || matches!(long, b"n" | b"no") {
                NAMES.split_last().map_or(NAMES, |(_, rest)| rest)
            } else {
                NAMES
            };
            let Some((key, enabled)) = crate::options::long_option(long, names)? else {
                return usage_error();
            };
            let value = long.splitn(2, |&b| b == b'=').nth(1);
            if value.is_some() && (!enabled || !matches!(key, b"hash" | b"abbrev" | b"exclude-existing")) {
                let neg = if enabled { "" } else { "no-" };
                eprintln!("error: option `{neg}{}' takes no value", String::from_utf8_lossy(key));
                return Ok(ExitStatus::Usage);
            }
            (key, enabled, value)
        } else {
            // -s takes an optional attached width, never the next argument.
            let mut parts = arg.strip_prefix(b"-").unwrap_or_default().splitn(2, |&b| b == b's');
            for &flag in parts.next().unwrap_or_default() {
                match flag {
                    b'h' => opts.head = true,
                    b'q' => opts.quiet = true,
                    b'd' => opts.dereference = true,
                    _ => {
                        eprintln!("error: unknown switch `{}'", char::from(flag));
                        return usage_error();
                    }
                }
            }
            let Some(width) = parts.next() else { continue };
            (b"hash".as_slice(), true, (!width.is_empty()).then_some(width))
        };
        match key {
            b"head" => opts.head = enabled,
            b"heads" | b"branches" => opts.branches = enabled,
            b"tags" => opts.tags = enabled,
            b"verify" => opts.verify = enabled,
            b"exists" => opts.exists = enabled,
            b"quiet" => opts.quiet = enabled,
            b"dereference" => opts.dereference = enabled,
            b"exclude-existing" => opts.exclude = Some(value.unwrap_or_default()),
            b"hash" | b"abbrev" => {
                // The hash callback selects hash-only even without a width.
                opts.hash |= key == b"hash";
                if let Some(raw) = value {
                    let Some(width) = Abbrev::parse(raw) else {
                        eprintln!("error: option `{}' expects a numerical value", String::from_utf8_lossy(key));
                        return Ok(ExitStatus::Usage);
                    };
                    opts.abbrev = width;
                } else if key == b"abbrev" {
                    opts.abbrev = if enabled { Abbrev::Configured } else { Abbrev::Full };
                }
            }
            _ => return Err(Error::unsupported("show-ref option")),
        }
    }
    match ctx.repo.layout.format {
        Format::Sha1 => list::<Sha1>(ctx, &opts),
        Format::Sha256 => list::<Sha256>(ctx, &opts),
    }
}

fn list<H: HashKind>(ctx: &mut Context<'_>, opts: &Options<'_>) -> Result<ExitStatus> {
    let modes = [(opts.exclude.is_some(), "--exclude-existing"), (opts.verify, "--verify"), (opts.exists, "--exists")];
    let mut active = modes.into_iter().filter_map(|(set, name)| set.then_some(name));
    if let (Some(a), Some(b)) = (active.next(), active.next()) {
        if let Some(c) = active.next() {
            return Err(Error::invalid(format!("options '{a}', '{b}', and '{c}' cannot be used together")));
        }
        return Err(Error::invalid(format!("options '{a}' and '{b}' cannot be used together")));
    }
    if opts.exists {
        if opts.patterns.is_empty() {
            return Err(Error::invalid("--exists requires a reference"));
        }
        let [name] = opts.patterns.as_slice() else {
            return Err(Error::invalid("--exists requires exactly one reference"));
        };
        return check_exists::<H>(ctx, name);
    }
    // Share the validated packed image across pages and ordered verification operands.
    // A single lookup needs no index. Tables retain strict stack-open diagnostics.
    let repeated = !opts.verify || opts.patterns.len() > 1;
    let refs: Box<dyn RefStore<H>> = if repeated && ctx.repo.layout.ref_storage == fori_repo::RefStorage::Files {
        let (git, common) = ctx.repo.layout.ref_dirs();
        Box::new(fori_refs::Files::new(git, common).for_display())
    } else {
        revision::refs::<H>(&ctx.repo.layout)?
    };
    if let Some(prefix) = opts.exclude {
        return exclude(ctx, &*refs, prefix);
    }
    let objects = ctx.objects::<H>()?;
    let width = match opts.abbrev.minimum() {
        Some(width) => width,
        None => revision::minimum(&ctx.repo.config, &objects)?,
    };
    let mut printer = Printer { objects, out: ctx.out, opts, width, scratch: Vec::new(), found: false };
    if opts.verify {
        if opts.patterns.is_empty() {
            return Err(Error::invalid("--verify requires a reference"));
        }
        for &name in &opts.patterns {
            if let Some((id, peel)) = lookup(&*refs, name)? {
                printer.show(name, id, peel)?;
            } else if opts.quiet {
                return Ok(ExitStatus::Failure);
            } else {
                return Err(Error::invalid(format!("'{}' - not a valid ref", String::from_utf8_lossy(name))));
            }
        }
        return Ok(ExitStatus::Success);
    }
    if opts.head
        && let Some((id, peel)) = lookup(&*refs, b"HEAD")?
    {
        printer.show(b"HEAD", id, peel)?;
    }
    let prefixes: &[&[u8]] = match (opts.branches, opts.tags) {
        (true, true) => &[b"refs/heads/", b"refs/tags/"],
        (true, false) => &[b"refs/heads/"],
        (false, true) => &[b"refs/tags/"],
        (false, false) => &[b"refs/"],
    };
    let mut ids = Vec::new();
    let mut present = Vec::new();
    let matches = suffix_matcher(&opts.patterns);
    for prefix in prefixes {
        refs.display_pages(prefix, &mut |page| {
            // Prefix pages report both lists in name order. Ignore unresolved links,
            // not genuinely broken direct refs, even when both occur on one page.
            let mut dangling = page.dangling().peekable();
            let broken = page.broken().find(|name| {
                while dangling.next_if(|key| key < name).is_some() {}
                dangling.peek() != Some(name) && matches(name)
            });
            // Probe all packed tips against one catalog snapshot per page.
            // Recheck misses individually (including the implicit empty tree)
            // and report errors in output order, not in probe order.
            present.clear();
            if opts.patterns.is_empty() && !opts.dereference && page.rows().nth(1).is_some() {
                ids.clear();
                ids.extend(page.rows().take_while(|row| broken.is_none_or(|key| row.name < key)).map(|row| row.id));
                printer.objects.probe(&ids, &mut present)?;
            }
            let mut hits = present.iter();
            for row in page.rows() {
                if broken.is_some_and(|key| key <= row.name) {
                    break;
                }
                if hits.next() == Some(&true) {
                    printer.found = true;
                    if !opts.quiet {
                        printer.line(row.name, row.id, false)?;
                    }
                } else if matches(row.name) {
                    printer.show(row.name, row.id, row.peel)?;
                }
            }
            if let Some(name) = broken {
                return Err(bad_ref(name, Id::<H>::null()));
            }
            Ok(())
        })?;
    }
    Ok(if printer.found { ExitStatus::Success } else { ExitStatus::Failure })
}

fn lookup<H: HashKind>(refs: &dyn RefStore<H>, name: &[u8]) -> Result<Option<(Id<H>, Peel<H>)>> {
    // Outside refs/, Git accepts only uppercase letters and underscores. Keep
    // the repository's reserved-name checks even on case-folding filesystems.
    if !name.starts_with(b"refs/") && !name.iter().all(|b| b.is_ascii_uppercase() || *b == b'_') {
        return Ok(None);
    }
    let Some(reference) = revision::ref_candidate(name) else { return Ok(None) };
    match refs.resolve(reference) {
        Ok(Resolved { id, peel, .. }) => Ok(id.map(|id| (id, peel))),
        Err(error) if crate::refs::unresolved(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

fn suffix_matcher<'a>(patterns: &'a [&'a [u8]]) -> impl Fn(&[u8]) -> bool + 'a {
    // Reversing turns component suffixes into prefixes. The final slash also
    // handles a full-name match. Discard covered prefixes before binary search.
    let mut prefixes = Vec::<Vec<u8>>::new();
    if patterns.len() > 8 {
        prefixes.extend(patterns.iter().map(|p| p.iter().rev().copied().chain(*b"/").collect::<Vec<_>>()));
        prefixes.sort_unstable();
        prefixes.dedup_by(|next, previous| next.starts_with(previous));
    }
    move |name| {
        if prefixes.is_empty() {
            return patterns.is_empty()
                || patterns.iter().any(|&p| name.strip_suffix(p).is_some_and(|s| s.is_empty() || s.ends_with(b"/")));
        }
        let key = name.iter().rev().copied().chain(*b"/");
        prefixes.binary_search_by(|p| p.iter().copied().cmp(key.clone().take(p.len()))).is_ok()
    }
}

#[test]
fn indexed_suffixes_match_literal_component_boundaries() {
    let patterns: &[&[u8]] =
        &[b"x", b"x", b"b/x", b"a/b/x", b"refs/tags/x", b"a/y", b"/y", b"ay", b"", b"\xff", b"refs/heads/z"];
    for count in 0..=patterns.len() {
        let Some(args) = patterns.get(..count) else { continue };
        let matches = suffix_matcher(args);
        for name in [
            b"refs/heads/z".as_slice(),
            b"refs/heads/x",
            b"refs/tags/x",
            b"refs/heads/a/b/x",
            b"refs/heads/notx",
            b"refs/y",
            b"refs/a/y",
            b"refs/ba/y",
            b"refs/ay",
            b"refs/\xff",
        ] {
            let expected =
                args.is_empty() || args.iter().any(|&p| name == p || name.ends_with(&[b"/".as_slice(), p].concat()));
            assert_eq!(matches(name), expected, "{name:?} {args:?}");
        }
    }
}

fn bad_ref<H: HashKind>(name: &[u8], id: Id<H>) -> Error {
    Error::invalid(format!("git show-ref: bad ref {} ({id})", String::from_utf8_lossy(name)))
}

struct Printer<'a, H: HashKind> {
    objects: ObjectStore<H>,
    out: &'a mut dyn Write,
    opts: &'a Options<'a>,
    width: usize,
    scratch: Vec<u8>,
    found: bool,
}

impl<H: HashKind> Printer<'_, H> {
    fn show(&mut self, name: &[u8], id: Id<H>, peel: Peel<H>) -> Result<()> {
        self.found = true;
        // Like odb_has_object, listing only needs existence. Avoid opening
        // and inflating pack data unless peeling needs the actual type.
        let inspect = self.opts.dereference && !self.opts.quiet && matches!(peel, Peel::Unknown);
        let is_tag = if inspect {
            self.objects
                .header(&id)
                .map_err(|e| if matches!(e.reason(), fori_core::Reason::Missing(_)) { bad_ref(name, id) } else { e })?
                .0
                == fori_core::ObjectKind::Tag
        } else {
            if !self.objects.contains(&id)? {
                return Err(bad_ref(name, id));
            }
            false
        };
        if self.opts.quiet {
            return Ok(());
        }
        self.line(name, id, false)?;
        if self.opts.dereference {
            let target = match peel {
                Peel::Peeled(id) => id,
                Peel::Unknown if is_tag => {
                    fori_history::peel(&self.objects, id, fori_history::Peel::Tags, &mut self.scratch)?.0
                }
                _ => return Ok(()),
            };
            self.line(name, target, true)?;
        }
        Ok(())
    }

    fn line(&mut self, name: &[u8], id: Id<H>, peeled: bool) -> Result<()> {
        let hex = id.hex();
        let value = if self.width >= hex.as_bytes().len() {
            hex.as_bytes()
        } else {
            revision::abbreviated(&self.objects, id, &hex, self.width)?
        };
        self.out.write_all(value).map_err(output_error)?;
        if peeled || !self.opts.hash {
            self.out.write_all(b" ").and_then(|()| self.out.write_all(name)).map_err(output_error)?;
        }
        self.out.write_all(if peeled { b"^{}\n" } else { b"\n" }).map_err(output_error)
    }
}

fn exclude<H: HashKind>(ctx: &mut Context<'_>, refs: &dyn fori_refs::RefStore<H>, prefix: &[u8]) -> Result<ExitStatus> {
    // Git enumerates before reading stdin. A later update must not change the
    // answer halfway through a stream, even for a repeated input name.
    let mut names = Vec::new();
    let mut spans = Vec::new();
    refs.display_pages(b"refs/", &mut |page| {
        for row in page.rows().filter(|row| row.name.starts_with(prefix)) {
            let start = names.len();
            names.extend_from_slice(row.name);
            spans.push(start..names.len());
        }
        Ok(())
    })?;
    let mut input = io::stdin().lock();
    // Match the 1024-byte fgets buffer, including room for its terminator.
    let mut buf = Vec::with_capacity(1023);
    loop {
        buf.clear();
        if input.by_ref().take(1023).read_until(b'\n', &mut buf).map_err(|e| Error::io("read", "stdin", e))? == 0 {
            break;
        }
        let line = buf.split(|&b| b == 0).next().unwrap_or_default();
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        let line = line.strip_suffix(b"^{}").unwrap_or(line);
        let name = line.rsplit(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n')).next().unwrap_or_default();
        if !name.starts_with(prefix) {
            continue;
        }
        if RefName::qualified(name).is_err() {
            let mut warning = name.to_vec();
            for byte in &mut warning {
                if byte.is_ascii_control() {
                    *byte = b'?';
                }
            }
            let mut err = io::stderr().lock();
            err.write_all(b"warning: ref '")
                .and_then(|()| err.write_all(&warning))
                .and_then(|()| err.write_all(b"' ignored\n"))
                .map_err(output_error)?;
            continue;
        }
        if spans.binary_search_by(|span| names.get(span.clone()).unwrap_or_default().cmp(name)).is_err() {
            ctx.line(line)?;
        }
    }
    Ok(ExitStatus::Success)
}
