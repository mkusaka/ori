mod base;
pub(super) mod push;
mod quote;
use quote::Quote;
pub(crate) mod format;
pub(crate) mod object;
pub(crate) mod tracking;

use crate::{Context, ExitStatus, ranges, revision};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256};
use fori_odb::ObjectStore;
use fori_refs::{Peel, RefName, RefPage, RefRow};
use fori_repo::Pattern;
use format::Atom;
use object::Objects;
pub(crate) use push::Selectors;
use std::{cmp::Ordering, ffi::OsString, io::Write, os::unix::ffi::OsStrExt};

pub(super) struct Sort<'a> {
    atom: Atom<'a>,
    reverse: bool,
    numeric: bool,
    version: bool,
}

impl<'a> Sort<'a> {
    pub(super) fn parse(spec: &'a [u8]) -> Result<Self> {
        let reverse = spec.starts_with(b"-");
        let spec = spec.strip_prefix(b"-").unwrap_or(spec);
        let version = spec.strip_prefix(b"version:").or_else(|| spec.strip_prefix(b"v:"));
        let field = version.unwrap_or(spec);
        let mut atom = Atom::parse(field)?;
        let numeric = matches!(atom.key, b"objectsize" | b"numparent")
            || matches!(atom.key, b"contents" | b"raw") && atom.arg == b"size"
            || atom.key.ends_with(b"date") && !field.contains(&b':');
        if numeric && version.is_none() && atom.key.ends_with(b"date") {
            atom.arg = b"unix";
        }
        Ok(Self { atom, reverse, numeric, version: version.is_some() })
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Test {
    Point,
    Merged,
    Unmerged,
    Contains,
    Missing,
}

// Git's builtin/for-each-ref.c option order determines ambiguity diagnostics.
// The two negative history predicates take arguments, not boolean resets.
const NAMES: &[&[u8]] = &[
    b"shell",
    b"perl",
    b"python",
    b"tcl",
    b"omit-empty",
    b"count",
    b"format",
    b"start-after",
    b"color",
    b"exclude",
    b"sort",
    b"points-at",
    b"merged",
    b"contains",
    b"ignore-case",
    b"stdin",
    b"include-root-refs",
];

struct Query<'a, H: HashKind> {
    format: format::Format<'a>,
    sorts: Vec<Sort<'a>>,
    default_sort: bool,
    count: usize,
    start_after: Option<&'a [u8]>,
    tests: Vec<(Test, Id<H>)>,
    points: Vec<Id<H>>,
    patterns: Vec<(&'a [u8], Pattern)>,
    exclude: Vec<(&'a [u8], Pattern)>,
    tags: Option<crate::tag::Listing>,
    omit_empty: bool,
    roots: bool,
    stdin: bool,
    ignore_case: bool,
}

// parse-options reports bad option values without a synopsis. Post-parse
// usage errors include it, while invalid atoms remain fatal for all callers.
#[derive(Debug)]
enum ParseError {
    Option(String),
    Usage(String),
    Synopsis,
    Fatal(Error),
}

impl From<Error> for ParseError {
    fn from(error: Error) -> Self {
        Self::Fatal(error)
    }
}

impl ParseError {
    fn fatal(self) -> Error {
        match self {
            Self::Fatal(error) => error,
            Self::Synopsis => Error::invalid("invalid reference listing option"),
            Self::Option(message) => Error::invalid(message),
            Self::Usage(message) => {
                eprintln!("error: {message}");
                Error::invalid("unable to parse format string")
            }
        }
    }
}

pub(super) fn parse_count(value: &[u8], label: &str) -> std::result::Result<i32, String> {
    if value.is_empty() {
        return Err(format!("{label} expects a numerical value"));
    }
    let n = fori_repo::config_integer(value)
        .map_err(|_| format!("{label} expects an integer value with an optional k/m/g suffix"))?;
    i32::try_from(n).map_err(|_| {
        format!("value {} for {label} not in range [{},{}]", String::from_utf8_lossy(value), i32::MIN, i32::MAX)
    })
}

pub(super) fn colour_option(
    colour: crate::colour::Palette,
    value: &[u8],
) -> std::result::Result<crate::colour::Palette, &'static str> {
    match value {
        v if v.eq_ignore_ascii_case(b"always") => Ok(colour.force(true)),
        v if v.eq_ignore_ascii_case(b"never") => Ok(colour.force(false)),
        v if v.eq_ignore_ascii_case(b"auto") => Ok(colour.auto()),
        _ => Err("option `color' expects \"always\", \"auto\", or \"never\""),
    }
}

fn literal_prefix(pattern: &[u8]) -> &[u8] {
    pattern.split(|b| matches!(b, b'*' | b'?' | b'[' | b'\\')).next().unwrap_or_default()
}

impl<'a, H: HashKind> Query<'a, H> {
    // Use one contiguous scan even for overlapping patterns. Root and case-folded
    // queries enumerate everything before matching, including broken names.
    fn pattern_prefix(&self) -> Option<&'a [u8]> {
        if self.roots || self.ignore_case {
            return None;
        }
        let mut prefixes = self.patterns.iter().map(|(pattern, _)| literal_prefix(pattern));
        let mut common = prefixes.next()?;
        for prefix in prefixes {
            let len = common.iter().zip(prefix).take_while(|(a, b)| a == b).count();
            common = common.get(..len)?;
        }
        common.starts_with(b"refs/").then_some(common)
    }

    // ref-filter can stop on the last matching row only in backend order.
    fn iterative(&self) -> bool {
        let ordered = match self.sorts.as_slice() {
            [] => !self.default_sort || !self.ignore_case,
            [sort] => {
                !self.default_sort && !self.ignore_case && !sort.reverse && !sort.version && sort.atom.key == b"refname"
            }
            _ => false,
        };
        ordered
            && !self.tests.iter().any(|(test, _)| matches!(test, Test::Merged | Test::Unmerged))
            && !self.format.atoms().any(|a| matches!(a.key, b"ahead-behind" | b"is-base"))
    }

    fn parse(
        args: &'a [OsString],
        mut colour: crate::colour::Palette,
        format_first: bool,
        mut resolve: impl FnMut(Test, &[u8]) -> std::result::Result<Id<H>, ParseError>,
    ) -> std::result::Result<Option<Self>, ParseError> {
        let default = b"%(objectname) %(objecttype)\t%(refname)".as_slice();
        let mut template = default;
        let mut sort_specs = Vec::new();
        let mut default_sort = true;
        let mut count = 0;
        let mut points = Vec::new();
        let mut start_after = None;
        let mut tests = Vec::new();
        let mut patterns = Vec::new();
        let mut exclude = Vec::new();
        let mut omit_empty = false;
        let mut roots = false;
        let mut stdin = false;
        let mut styles = Vec::new();
        let mut ignore_case = false;
        let mut args = args.iter().map(|v| v.as_bytes());
        let mut options = true;
        while let Some(arg) = args.next() {
            if !options || !arg.starts_with(b"-") || arg == b"-" {
                patterns.push(arg);
                continue;
            }
            if matches!(arg, b"--" | b"--end-of-options") {
                options = false;
                continue;
            }
            if matches!(arg, b"--help" | b"--help-all") {
                return Ok(None);
            }
            let Some(long) = arg.strip_prefix(b"--") else {
                for &flag in arg.iter().skip(1) {
                    let style = match flag {
                        b'h' => return Ok(None),
                        b's' => Quote::Shell,
                        b'p' => Quote::Perl,
                        _ if flag.is_ascii() => {
                            return Err(ParseError::Usage(format!("unknown switch `{}'", char::from(flag))));
                        }
                        _ => {
                            return Err(ParseError::Usage(format!(
                                "unknown non-ascii option in string: `{}'",
                                String::from_utf8_lossy(arg)
                            )));
                        }
                    };
                    if !styles.contains(&style) {
                        styles.push(style);
                    }
                }
                continue;
            };
            let Some((key, enabled)) = crate::options::long_option(long, NAMES)? else {
                return Err(ParseError::Synopsis);
            };
            let value = long.splitn(2, |&b| b == b'=').nth(1);
            let option = || String::from_utf8_lossy(key);
            let mut required = || {
                value
                    .or_else(|| args.next())
                    .ok_or_else(|| ParseError::Option(format!("option `{}' requires a value", option())))
            };
            if value.is_some()
                && !matches!(key, b"merged" | b"contains")
                && (!enabled
                    || matches!(
                        key,
                        b"shell"
                            | b"perl"
                            | b"python"
                            | b"tcl"
                            | b"stdin"
                            | b"ignore-case"
                            | b"omit-empty"
                            | b"include-root-refs"
                    ))
            {
                let neg = if enabled { "" } else { "no-" };
                return Err(ParseError::Option(format!("option `{neg}{}' takes no value", option())));
            }
            match key {
                b"format" => template = if enabled { required()? } else { default },
                b"color" if enabled => {
                    colour = colour_option(colour, value.unwrap_or(b"always"))
                        .map_err(|msg| ParseError::Option(msg.into()))?;
                }
                b"color" => colour = colour.force(false),
                b"stdin" => stdin = enabled,
                b"ignore-case" => ignore_case = enabled,
                b"omit-empty" => omit_empty = enabled,
                b"include-root-refs" => roots = enabled,
                b"shell" | b"perl" | b"python" | b"tcl" => {
                    let style = match key {
                        b"shell" => Quote::Shell,
                        b"perl" => Quote::Perl,
                        b"python" => Quote::Python,
                        _ => Quote::Tcl,
                    };
                    styles.retain(|s| *s != style);
                    if enabled {
                        styles.push(style);
                    }
                }
                b"count" => {
                    count = if enabled {
                        parse_count(required()?, "option `count'").map_err(ParseError::Option)?
                    } else {
                        0
                    }
                }
                b"start-after" => start_after = enabled.then(required).transpose()?,
                b"exclude" if enabled => exclude.push(required()?),
                b"exclude" => exclude.clear(),
                b"sort" if enabled => sort_specs.push(required()?),
                b"sort" => {
                    sort_specs.clear();
                    default_sort = false;
                }
                b"points-at" if enabled => points.push(resolve(Test::Point, required()?)?),
                b"points-at" => points.clear(),
                b"merged" | b"contains" => {
                    let test = match (key, enabled) {
                        (b"merged", true) => Test::Merged,
                        (b"merged", false) => Test::Unmerged,
                        (_, true) => Test::Contains,
                        (_, false) => Test::Missing,
                    };
                    // Only the last argument defaults to HEAD, even if the next word looks like an option.
                    let target = value.or_else(|| args.next()).unwrap_or(b"HEAD");
                    tests.push((test, resolve(test, target)?));
                }
                _ => return Err(Error::unsupported("for-each-ref option").into()),
            }
        }
        let count =
            usize::try_from(count).map_err(|_| ParseError::Usage(format!("invalid --count argument: `{count}'")))?;
        if styles.len() > 1 {
            return Err(ParseError::Usage("more than one quoting style?".into()));
        }
        // Help and --no-sort take effect before sort fields are validated.
        let parse_format = || format::Format::parse(template, Some(colour.enabled()), styles.first().copied());
        let format = format_first.then(parse_format).transpose()?;
        // Git starts with a refname key; --no-sort removes it as well.
        if start_after.is_some() && sort_specs.len() + usize::from(default_sort) > 1 {
            return Err(Error::invalid("cannot use --start-after with custom sort options").into());
        }
        let sorts = sort_specs.into_iter().map(Sort::parse).collect::<Result<_>>()?;
        let format = match format {
            Some(format) => format,
            None => parse_format()?,
        };
        let compile = |raw: &'a [u8]| (raw, Pattern::new(raw, true, ignore_case));
        Ok(Some(Self {
            format,
            stdin,
            ignore_case,
            points,
            sorts,
            default_sort,
            count,
            start_after,
            tests,
            patterns: patterns.into_iter().map(compile).collect(),
            exclude: exclude.into_iter().map(compile).collect(),
            tags: None,
            omit_empty,
            roots,
        }))
    }
}

#[test]
fn help_precedes_sort_validation() -> Result<()> {
    let args = [OsString::from("--sort=bogus"), OsString::from("-h")];
    let parse = |args| Query::<Sha1>::parse(args, Default::default(), true, |_, _| unreachable!());
    assert!(parse(&args).map_err(ParseError::fatal)?.is_none());
    assert!(parse(&args[..1]).is_err());
    Ok(())
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    list_command(ctx, args, "for-each-ref")
}

// Option text from Git's builtin/for-each-ref.c and ref-filter.h.
const OPTIONS: &str = "
    -s, --[no-]shell      quote placeholders suitably for shells
    -p, --[no-]perl       quote placeholders suitably for perl
    --[no-]python         quote placeholders suitably for python
    --[no-]tcl            quote placeholders suitably for Tcl
    --[no-]omit-empty     do not output a newline after empty formatted refs

    --[no-]count <n>      show only <n> matched refs
    --[no-]format <format>
                          format to use for the output
    --[no-]start-after <marker>
                          start iteration after the provided marker
    --[no-]color[=<when>] respect format colors
    --[no-]exclude <pattern>
                          exclude refs which match pattern
    --[no-]sort <key>     field name to sort on
    --[no-]points-at <object>
                          print only refs which points at the given object
    --merged <commit>     print only refs that are merged
    --no-merged <commit>  print only refs that are not merged
    --contains <commit>   print only refs which contain the commit
    --no-contains <commit>
                          print only refs which don't contain the commit
    --[no-]ignore-case    sorting and filtering are case insensitive
    --[no-]stdin          read reference patterns from stdin
    --[no-]include-root-refs
                          also include root refs
";

pub(super) fn usage(out: &mut dyn Write, name: &str) -> Result<ExitStatus> {
    let synopsis = crate::help::reserved_usage(b"for-each-ref").ok_or_else(|| Error::invalid("missing ref usage"))?;
    writeln!(out, "{}\n{OPTIONS}", synopsis.replacen("for-each-ref", name, 1)).map_err(crate::output_error)?;
    Ok(ExitStatus::Success)
}

enum Listing<'a> {
    Refs(&'a str),
    Branches(&'a crate::branch::List),
}

pub(crate) fn list_command(ctx: &mut Context<'_>, args: &[OsString], name: &str) -> Result<ExitStatus> {
    crate::refs::default_config(ctx)?;
    dispatch(ctx, args, Listing::Refs(name))
}

// Branch and tag actions depend on the predicates left after resets. Resolve once, when the
// option consumes its argument, rather than passing names through a second parser.
#[derive(Default)]
pub(super) struct RefFilters<H: HashKind> {
    store: Option<ObjectStore<H>>,
    tests: Vec<(Test, Id<H>)>,
    pub(super) points: Vec<Id<H>>,
    pub(super) colour: Option<crate::colour::Palette>,
    pub(super) omit_empty: bool,
    pub(super) ignore_case: bool,
}

impl<H: HashKind> RefFilters<H> {
    fn objects(&mut self, ctx: &Context<'_>) -> Result<&ObjectStore<H>> {
        Ok(match self.store {
            Some(ref store) => store,
            None => self.store.insert(ctx.display_objects::<H>()?),
        })
    }

    pub(super) fn check_action(&mut self, ctx: &Context<'_>, sorts: &[Sort<'_>]) -> Result<()> {
        // Comparison atoms normally finish validation when the listing opens its object store.
        for sort in sorts {
            if matches!(sort.atom.key, b"ahead-behind" | b"is-base") {
                comparison_base(ctx, self.objects(ctx)?, sort.atom.arg)?;
            }
        }
        Ok(())
    }

    pub(super) fn add(&mut self, ctx: &Context<'_>, test: Test, name: &[u8]) -> Result<bool> {
        let id = match filter_target(ctx, self.objects(ctx)?, test, name) {
            Ok(id) => id,
            Err(ParseError::Option(message)) => {
                eprintln!("error: {message}");
                return Ok(false);
            }
            Err(e) => return Err(e.fatal()),
        };
        if test == Test::Point {
            self.points.push(id);
        } else {
            self.tests.push((test, id));
        }
        Ok(true)
    }

    pub(super) fn list_option(&self) -> Option<&'static str> {
        [
            (Test::Contains, "--contains"),
            (Test::Missing, "--no-contains"),
            (Test::Point, "--points-at"),
            (Test::Merged, "--merged"),
            (Test::Unmerged, "--no-merged"),
        ]
        .into_iter()
        .find_map(|(test, flag)| {
            let active =
                if test == Test::Point { !self.points.is_empty() } else { self.tests.iter().any(|(t, _)| *t == test) };
            active.then_some(flag)
        })
    }

    pub(super) fn list(
        self,
        ctx: &mut Context<'_>,
        tags: crate::tag::Listing,
        template: &[u8],
        sorts: Vec<Sort<'_>>,
    ) -> Result<ExitStatus> {
        let colour = match self.colour {
            Some(colour) => colour,
            None => ctx.reference_colour(true)?,
        };
        let query = Query {
            format: format::Format::parse(template, Some(colour.enabled()), None).map_err(ParseError::fatal)?,
            tags: Some(tags),
            tests: self.tests,
            points: self.points,
            sorts,
            default_sort: true,
            ignore_case: self.ignore_case,
            omit_empty: self.omit_empty,
            count: 0,
            start_after: None,
            patterns: Vec::new(),
            exclude: Vec::new(),
            roots: false,
            stdin: false,
        };
        let store = match self.store {
            Some(store) => store,
            None => ctx.display_objects::<H>()?,
        };
        list(ctx, store, query, None)
    }
}

pub(super) fn branches<H: HashKind>(
    ctx: &mut Context<'_>,
    args: &[OsString],
    opts: &crate::branch::List,
    filters: RefFilters<H>,
) -> Result<ExitStatus> {
    prepare(ctx, args, Listing::Branches(opts), filters)
}

fn dispatch(ctx: &mut Context<'_>, args: &[OsString], listing: Listing<'_>) -> Result<ExitStatus> {
    match ctx.repo.layout.format {
        Format::Sha1 => prepare::<Sha1>(ctx, args, listing, RefFilters::default()),
        Format::Sha256 => prepare::<Sha256>(ctx, args, listing, RefFilters::default()),
    }
}

fn prepare<H: HashKind>(
    ctx: &mut Context<'_>,
    args: &[OsString],
    listing: Listing<'_>,
    filters: RefFilters<H>,
) -> Result<ExitStatus> {
    let mut input = Vec::new();
    let colour = match &listing {
        Listing::Refs(_) => ctx.reference_colour(false)?,
        Listing::Branches(opts) => opts.colour.clone(),
    };
    let mut store = filters.store;
    let mut query = match Query::<H>::parse(args, colour, matches!(listing, Listing::Refs(_)), |test, name| {
        let objects = match &store {
            Some(objects) => objects,
            None => store.insert(ctx.display_objects::<H>()?),
        };
        filter_target(ctx, objects, test, name)
    }) {
        Ok(Some(query)) => query,
        Ok(None) => {
            return match listing {
                Listing::Refs(name) => usage(ctx.out, name),
                Listing::Branches(_) => crate::help::usage(ctx.out, b"branch"),
            };
        }
        Err(ParseError::Fatal(error)) => return Err(error),
        Err(ParseError::Option(message)) => {
            eprintln!("error: {message}");
            return Ok(ExitStatus::Usage);
        }
        Err(e) => {
            let Listing::Refs(name) = listing else { return Err(e.fatal()) };
            let mut err = std::io::stderr().lock();
            if let ParseError::Usage(message) = e {
                writeln!(err, "error: {message}").map_err(crate::output_error)?;
            }
            usage(&mut err, name)?;
            return Ok(ExitStatus::Usage);
        }
    };
    if query.stdin {
        if !query.patterns.is_empty() {
            return Err(Error::invalid("unknown arguments supplied with --stdin"));
        }
        std::io::Read::read_to_end(&mut std::io::stdin().lock(), &mut input)
            .map_err(|e| Error::io("read", "stdin", e))?;
        for line in input.split_inclusive(|&b| b == b'\n') {
            let pattern = line.strip_suffix(b"\r\n").or_else(|| line.strip_suffix(b"\n")).unwrap_or(line);
            // strbuf_getline consumes the entire record; strvec_push copies a C string.
            let pattern = pattern.split(|&b| b == 0).next().unwrap_or_default();
            query.patterns.push((pattern, Pattern::new(pattern, true, query.ignore_case)));
        }
    }
    if query.start_after.is_some() && !query.patterns.is_empty() {
        return Err(Error::invalid("cannot use --start-after with patterns"));
    }
    let mut branches = None;
    match listing {
        Listing::Refs(_) => (),
        Listing::Branches(opts) => {
            query.points = filters.points;
            query.tests = filters.tests;
            branches = Some(opts);
            if let Some(template) = opts.template() {
                query.format =
                    format::Format::parse(template, Some(opts.colour.enabled()), None).map_err(ParseError::fatal)?;
            }
        }
    }
    let store = match store {
        Some(store) => store,
        None => ctx.display_objects::<H>()?,
    };
    list(ctx, store, query, branches)
}

pub(crate) fn signature_field(arg: &[u8]) -> Result<u8> {
    Ok(match arg {
        b"" => b'G',
        b"grade" => b'?',
        b"key" => b'K',
        b"signer" => b'S',
        b"fingerprint" => b'F',
        b"primarykeyfingerprint" => b'P',
        b"trustlevel" => b'T',
        _ => return Err(Error::invalid("unknown signature field")),
    })
}

pub(crate) fn comparison_base<H: HashKind>(ctx: &Context<'_>, store: &ObjectStore<H>, arg: &[u8]) -> Result<Id<H>> {
    base::resolve(ctx, store, arg).map_err(|e| match e.reason() {
        fori_core::Reason::Invalid(_) | fori_core::Reason::Missing(_) => {
            Error::invalid(format!("failed to find '{}'", String::from_utf8_lossy(arg)))
        }
        _ => e,
    })
}

fn filter_target<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    test: Test,
    name: &[u8],
) -> std::result::Result<Id<H>, ParseError> {
    let result = if let Some(pattern) = name.strip_prefix(b":/") {
        revision::search(ctx, store, None, pattern)
    } else {
        revision::resolve::<H>(ctx, name).map(|r| r.id)
    };
    let id = result.map_err(|e| {
        if !revision::is_missing(&e) {
            return ParseError::Fatal(e);
        }
        let name = String::from_utf8_lossy(name);
        match test {
            Test::Merged | Test::Unmerged => ParseError::Fatal(Error::invalid(format!("malformed object name {name}"))),
            Test::Point => ParseError::Option(format!("malformed object name '{name}'")),
            _ => ParseError::Option(format!("malformed object name {name}")),
        }
    })?;
    if test == Test::Point {
        return Ok(id);
    }
    match fori_history::peel(store, id, fori_history::Peel::Tags, &mut Vec::new()) {
        Ok((commit, ObjectKind::Commit)) => return Ok(commit),
        Ok((target, kind)) => eprintln!("error: object {target} is a {}, not a commit", kind.name()),
        Err(e) if matches!(e.reason(), fori_core::Reason::Missing(_)) => (),
        Err(e) => return Err(e.into()),
    }
    Err(ParseError::Option(match test {
        Test::Merged => "option `merged' must point to a commit".into(),
        Test::Unmerged => "option `no-merged' must point to a commit".into(),
        _ => format!("no such commit {}", String::from_utf8_lossy(name)),
    }))
}

struct Row<'a, H: HashKind> {
    name: &'a [u8],
    symref: &'a [u8],
    packed: bool,
    id: Id<H>,
    peeled: Option<Id<H>>,
    key_start: usize,
    width: usize,
}

fn folded_cmp(a: &[u8], b: &[u8]) -> Ordering {
    a.iter().map(u8::to_ascii_lowercase).cmp(b.iter().map(u8::to_ascii_lowercase))
}

struct ListedRefs<'a, H: HashKind> {
    rows: &'a [RefRow<'a, H>],
    prefix: &'a [u8],
    store: &'a dyn fori_refs::RefStore<H>,
    files: bool,
    loose_spellings: Option<Vec<&'a [u8]>>,
}

impl<H: HashKind> ListedRefs<'_, H> {
    fn lookup(&mut self, name: &[u8]) -> Result<Option<Id<H>>> {
        if name.starts_with(b"refs/") && name.starts_with(self.prefix) {
            if let Ok(i) = self.rows.binary_search_by(|r| r.name.cmp(name)) {
                return Ok(self.rows.get(i).map(|r| r.id));
            }
            if !self.files {
                return Ok(None);
            }
            // Only a loose name can alias another spelling on disk. A loose
            // symbolic ref may have obtained its ID from packed-refs.
            let loose = self.loose_spellings.get_or_insert_with(|| {
                let mut names: Vec<_> =
                    self.rows.iter().filter(|r| !r.packed || r.symbolic.is_some()).map(|r| r.name).collect();
                names.sort_unstable_by(|a, b| folded_cmp(a, b));
                names
            });
            if loose.binary_search_by(|key| folded_cmp(key, name)).is_err() {
                return Ok(None);
            }
        }
        // Only the store can rule out case aliases and targets outside the scan.
        match tracking::target_id(self.store, name) {
            Err(e) if name.starts_with(b"refs/") && crate::refs::unresolved(&e) => Ok(None),
            result => result,
        }
    }
}

struct Reader<'a, H: HashKind> {
    refs: ListedRefs<'a, H>,
    head: &'a [u8],
    objects: Objects<'a, H>,
    scratch: Vec<u8>,
    signatures: std::collections::BTreeMap<Id<H>, crate::log::signatures::Details>,
    signature_message: bool,
    repo: &'a fori_repo::Repository,
    tracking: &'a [tracking::Tracking<'a>],
    warned: std::collections::BTreeSet<Vec<u8>>,
    push: Option<push::Push<'a>>,
    history: Option<fori_history::History<'a, H>>,
    bases: std::collections::BTreeMap<Vec<u8>, Vec<u8>>,
    comparisons: std::collections::BTreeMap<&'a [u8], Id<H>>,
    descriptions: std::collections::BTreeMap<&'a [u8], crate::describe::Description<'a, H>>,
    worktrees: std::collections::BTreeMap<Vec<u8>, std::path::PathBuf>,
    strict: bool,
}

impl<H: HashKind> Reader<'_, H> {
    fn name(&mut self, name: &[u8], arg: &[u8], out: &mut Vec<u8>) -> Result<()> {
        if name.is_empty() {
            return Ok(());
        }
        let rendered = match arg {
            b"" => name,
            b"short" => tracking::shorten(name, self.strict, &mut self.scratch, |candidate| {
                match self.refs.lookup(candidate) {
                    Ok(id) => Ok(id.is_some()),
                    Err(e) if e.is_not_found() || matches!(e.reason(), fori_core::Reason::Corrupt(_)) => Ok(false),
                    Err(e) => Err(e),
                }
            })?,
            _ => {
                let count = format::strip_count(arg)?;
                let n = count.unsigned_abs() as usize;
                let len = name.split(|&b| b == b'/').count();
                let strip = if count < 0 { len.saturating_sub(n) } else { n };
                let mut rest = name;
                for _ in 0..strip.min(len) {
                    rest = if arg.starts_with(b"r") {
                        rest.iter().rposition(|&b| b == b'/').and_then(|i| rest.get(..i)).unwrap_or_default()
                    } else {
                        rest.iter()
                            .position(|&b| b == b'/')
                            .and_then(|i| rest.get(i.saturating_add(1)..))
                            .unwrap_or_default()
                    };
                }
                rest
            }
        };
        out.extend_from_slice(rendered);
        Ok(())
    }

    fn field(&mut self, ctx: &Context<'_>, row: &mut Row<'_, H>, atom: Atom<'_>, out: &mut Vec<u8>) -> Result<()> {
        self.render_field(ctx, row, atom, out).map_err(|e| missing_object(e, row.name))
    }

    fn render_field(
        &mut self,
        ctx: &Context<'_>,
        row: &mut Row<'_, H>,
        atom: Atom<'_>,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        match atom.key {
            b"refname" | b"symref" => {
                let name = if atom.key == b"refname" { row.name } else { row.symref };
                self.name(name, atom.arg, out)?;
                if atom.peel && !name.is_empty() {
                    out.extend_from_slice(b"^{}");
                }
            }
            b"flag" => out.extend_from_slice(match (row.symref.is_empty(), row.packed) {
                (true, false) => b"",
                (true, true) => b"packed",
                (false, false) => b"symref",
                (false, true) => b"symref,packed",
            }),
            b"HEAD" => out.push(if row.name == self.head { b'*' } else { b' ' }),
            b"ahead-behind" | b"describe" => {
                let (tip, kind, _) = self.objects.peel(row.id, &[])?;
                if kind != ObjectKind::Commit {
                    if atom.key == b"ahead-behind" {
                        eprintln!("error: object {tip} is a {}, not a commit", kind.name());
                    }
                    return Ok(());
                }
                if atom.key == b"describe" {
                    if atom.peel && tip == row.id {
                        return Ok(());
                    }
                    let description =
                        self.descriptions.get_mut(atom.arg).ok_or_else(|| Error::invalid("missing description"))?;
                    description.render(self.objects.store, tip, &mut self.scratch)?;
                    out.extend_from_slice(&self.scratch);
                } else {
                    let base =
                        self.comparisons.get(atom.arg).ok_or_else(|| Error::invalid("missing comparison base"))?;
                    let history = self.history.as_mut().ok_or_else(|| Error::invalid("missing comparison walk"))?;
                    let counts = history.ahead_behind(tip, *base)?;
                    write!(out, "{} {}", counts.ahead, counts.behind).map_err(crate::output_error)?;
                }
            }
            b"is-base" => {
                if self.bases.get(atom.arg).is_some_and(|name| name == row.name) {
                    out.push(b'(');
                    out.extend_from_slice(atom.arg);
                    out.push(b')');
                }
            }
            b"objectname" if !atom.peel && !atom.arg.is_empty() => {
                let hex = row.id.hex();
                let width = row.width.max(short_width(atom.arg, self.objects.minimum)?);
                out.extend_from_slice(hex.as_bytes().get(..width).unwrap_or(hex.as_bytes()));
            }
            b"upstream" | b"push" => self.tracking_field(row.name, row.id, atom, out)?,
            b"worktreepath" => {
                if let Some(path) = self.worktrees.get(row.name) {
                    out.extend_from_slice(path.as_os_str().as_bytes());
                }
            }
            _ => {
                let id = if atom.peel {
                    let id = match row.peeled {
                        Some(id) => id,
                        None => self.objects.peel(row.id, &[])?.0,
                    };
                    row.peeled = Some(id);
                    if id == row.id {
                        return Ok(());
                    }
                    id
                } else {
                    row.id
                };
                if atom.key == b"signature" {
                    use std::collections::btree_map::Entry;
                    let details = match self.signatures.entry(id) {
                        Entry::Occupied(entry) => entry.into_mut(),
                        Entry::Vacant(entry) => {
                            if self.objects.store.read(&id, &mut self.scratch)? != ObjectKind::Commit {
                                return Ok(());
                            }
                            entry.insert(crate::log::signatures::Details::read::<H>(
                                ctx,
                                &self.scratch,
                                self.signature_message,
                            )?)
                        }
                    };
                    return details.field(signature_field(atom.arg)?, out);
                }
                self.objects.field(id, atom, out)?;
            }
        }
        Ok(())
    }
}

fn missing_object(error: Error, name: &[u8]) -> Error {
    match error.reason() {
        fori_core::Reason::Missing(id) => {
            Error::invalid(format!("missing object {id} for {}", String::from_utf8_lossy(name)))
        }
        _ => error,
    }
}

fn short_width(arg: &[u8], default: usize) -> Result<usize> {
    match arg.strip_prefix(b"short=") {
        Some(n) => Ok(format::unsigned(n)?.max(4)),
        None => Ok(default),
    }
}

fn abbreviate<H: HashKind>(objects: &Objects<'_, H>, rows: &mut [Row<'_, H>], q: &Query<'_, H>) -> Result<()> {
    let mut minimum = usize::MAX;
    for atom in q.format.atoms().chain(q.sorts.iter().map(|s| s.atom)) {
        if atom.key == b"objectname" && !atom.peel && !atom.arg.is_empty() {
            minimum = minimum.min(short_width(atom.arg, objects.minimum)?);
        }
    }
    if minimum != usize::MAX {
        let ids: Vec<_> = rows.iter().map(|r| r.id).collect();
        let mut widths = vec![0; ids.len()];
        objects.store.abbreviations(&ids, minimum, &mut widths)?;
        for (row, width) in rows.iter_mut().zip(widths) {
            row.width = width;
        }
    }
    Ok(())
}

fn list<H: HashKind>(
    ctx: &mut Context<'_>,
    store: ObjectStore<H>,
    mut q: Query<'_, H>,
    branches: Option<&crate::branch::List>,
) -> Result<ExitStatus> {
    let refs = revision::display_refs::<H>(&ctx.repo.layout)?;
    let iterative = branches.is_none() && q.tags.is_none() && q.iterative();
    let prefix = if q.roots {
        b"".as_slice()
    } else if let Some(prefix) = q.pattern_prefix() {
        prefix
    } else if q.tags.is_some()
        && !q
            .format
            .atoms()
            .chain(q.sorts.iter().map(|s| s.atom))
            .any(|atom| matches!(atom.key, b"refname" | b"symref" | b"upstream" | b"push") && atom.arg == b"short")
    {
        // Shortening checks collisions outside tags; keep that a batch lookup.
        b"refs/tags/"
    } else {
        branches.filter(|_| q.sorts.is_empty()).map_or(b"refs/".as_slice(), crate::branch::List::plain_prefix)
    };
    let mut pages = Vec::new();
    refs.display_pages(prefix, &mut |page| {
        pages.push(std::mem::take(page));
        Ok(())
    })?;
    let fields = || q.format.atoms().chain(q.sorts.iter().map(|s| s.atom));
    let needs_head = branches.is_some() || fields().any(|a| a.key == b"HEAD");
    let needs_tracking = fields().any(|a| matches!(a.key, b"upstream" | b"push"));
    let names: Vec<_> = if needs_head
        || needs_tracking
        || fields().any(|a| matches!(a.key, b"refname" | b"symref") && a.arg == b"short")
    {
        pages.iter().flat_map(RefPage::display_rows).collect()
    } else {
        Vec::new()
    };
    // Reuse the already enumerated direct branch for the checkout marker.
    // Unborn, indirect and detached heads retain normal resolution rules.
    let head = if needs_head {
        let listed = ctx.repo.discovered_head().and_then(|raw| {
            let name = raw.strip_prefix(b"ref:")?.trim_ascii();
            let row = names.get(names.binary_search_by(|r| r.name.cmp(name)).ok()?)?;
            row.symbolic.is_none().then(|| fori_refs::Resolved {
                name: name.to_vec(),
                id: Some(row.id),
                peel: row.peel,
            })
        });
        Some(match listed {
            Some(row) => row,
            None => revision::initial_head(ctx, &*refs)?,
        })
    } else {
        None
    };
    // Computing the default abbreviation opens every pack index. A plain
    // branch listing and the default full-id ref format never use it.
    let abbreviated = q
        .format
        .atoms()
        .chain(q.sorts.iter().map(|s| s.atom))
        .any(|a| matches!(a.key, b"objectname" | b"parent" | b"tree") && a.arg == b"short");
    let minimum = if let Some(n) = branches.and_then(crate::branch::List::minimum) {
        n
    } else if abbreviated || ctx.repo.config.get("core.abbrev").is_some_and(|v| v != b"auto") {
        revision::minimum(&ctx.repo.config, &store)?
    } else {
        usize::MAX
    };
    let mut mailmap = crate::pretty::mailmap::Map::default();
    if q.format.atoms().chain(q.sorts.iter().map(|s| s.atom)).any(Atom::mailmap) {
        mailmap.load(ctx)?;
    }
    let objects = Objects { store: &store, minimum, mailmap, raw: Vec::new(), loaded: None };
    let dangling: std::collections::BTreeSet<_> = pages.iter().flat_map(RefPage::dangling).collect();
    let counts = fields().any(|a| {
        matches!(a.key, b"upstream" | b"push") && matches!(a.arg, b"track" | b"trackshort" | b"track,nobracket")
    });
    let tracking = if needs_tracking {
        let listed = (prefix.is_empty() || prefix == b"refs/").then_some((names.as_slice(), &dangling));
        tracking::resolve_local(&ctx.repo.config, &*refs, listed)?
    } else {
        Vec::new()
    };
    let mut worktrees = std::collections::BTreeMap::new();
    // A detached-only or remote-only listing cannot show a linked checkout marker.
    if branches.is_some_and(|b| names.iter().any(|r| r.name.starts_with(b"refs/heads/") && b.accepts(r.name)))
        || fields().any(|a| a.key == b"worktreepath")
    {
        for wt in crate::worktree::registrations(ctx)? {
            if wt.bare {
                continue;
            }
            let name = if wt.head == b"HEAD"
                && let Some(head) = &head
            {
                head.name.clone()
            } else {
                let Some(head) = wt.resolve_head(&*refs)? else { continue };
                head.name
            };
            if name.starts_with(b"refs/heads/") {
                worktrees.insert(name, wt.root);
            }
        }
    }
    let detached = if branches.is_some_and(|b| b.accepts(b"HEAD"))
        && let Some(current) = &head
        && current.name == b"HEAD"
        && let Some(id) = current.id
    {
        Some((id, crate::branch::detached(ctx, refs.as_ref(), &store, id)?))
    } else {
        None
    };
    let mut reader = Reader {
        strict: ctx.repo.config.boolean("core.warnambiguousrefs", true)?,
        refs: ListedRefs {
            prefix,
            rows: &names,
            loose_spellings: None,
            files: ctx.repo.layout.ref_storage == fori_repo::RefStorage::Files,
            store: &*refs,
        },
        head: detached
            .as_ref()
            .map_or_else(|| head.as_ref().map_or(&[][..], |h| h.name.as_slice()), |(_, label)| label.as_slice()),
        objects,
        scratch: Vec::new(),
        signatures: Default::default(),
        signature_message: q
            .format
            .atoms()
            .chain(q.sorts.iter().map(|s| s.atom))
            .any(|a| a.key == b"signature" && a.arg.is_empty()),
        repo: &ctx.repo,
        tracking: &tracking,
        warned: branches.map(|list| list.warned.clone()).unwrap_or_default(),
        push: None,
        history: None,
        bases: Default::default(),
        comparisons: Default::default(),
        descriptions: Default::default(),
        worktrees,
    };
    let points = &q.points;
    let tests = &q.tests;
    let mut base_queries = std::collections::BTreeMap::new();
    // Branch and tag register sort atoms first; for-each-ref verifies the format first.
    let (before, after) = if branches.is_some() || q.tags.is_some() {
        (q.sorts.as_slice(), &[][..])
    } else {
        (&[][..], q.sorts.as_slice())
    };
    for atom in before.iter().map(|s| s.atom).chain(q.format.atoms()).chain(after.iter().map(|s| s.atom)) {
        match atom.key {
            b"ahead-behind" | b"is-base" => {
                let queries = if atom.key == b"is-base" { &mut base_queries } else { &mut reader.comparisons };
                let std::collections::btree_map::Entry::Vacant(entry) = queries.entry(atom.arg) else { continue };
                entry.insert(comparison_base(ctx, &store, atom.arg)?);
            }
            b"describe" if !reader.descriptions.contains_key(atom.arg) => {
                let pattern = [b"%(describe:".as_slice(), atom.arg, b")"].concat();
                let description = crate::describe::Description::prepare(ctx, &store, &pattern)?
                    .ok_or_else(|| Error::invalid("missing description"))?;
                reader.descriptions.insert(atom.arg, description);
            }
            _ => (),
        }
    }
    if counts || !reader.comparisons.is_empty() || !tests.is_empty() {
        reader.history = Some(ranges::history(ctx, &store)?);
    }
    // The backend reports names encountered during prefix enumeration, before
    // ref-filter applies the remainder of each wildcard expression.
    let mut broken = pages.iter().flat_map(RefPage::broken).peekable();
    let mut warn_before = |limit: Option<&[u8]>| -> Result<()> {
        while let Some(name) = broken.next_if(|name| limit.is_none_or(|end| *name < end)) {
            if dangling.contains(name)
                || q.start_after.is_some_and(|after| name <= after)
                || branches.is_some_and(|b| !b.accepts(name))
                || q.tags.is_some() && !name.starts_with(b"refs/tags/")
                || !q.roots
                    && !q.ignore_case
                    && !q.patterns.is_empty()
                    && !q.patterns.iter().any(|(p, _)| name.starts_with(literal_prefix(p)))
            {
                continue;
            }
            let issue = if RefName::new(name).is_ok() { "broken ref" } else { "ref with broken name" };
            writeln!(std::io::stderr().lock(), "warning: ignoring {issue} {}", String::from_utf8_lossy(name))
                .map_err(crate::output_error)?;
        }
        Ok(())
    };
    if !iterative {
        warn_before(None)?;
    }
    // Like ref-filter's gentle commit lookup, omit missing tips before
    // computing column widths. Plain listings need only the ref names.
    let needs_commit = branches.is_some_and(crate::branch::List::needs_commit) || !tests.is_empty();
    // Branch validates base arguments but only tag and for-each-ref select a winner.
    let find_base = branches.is_none() && !base_queries.is_empty();
    let mut rows = Vec::new();
    let extra = detached.as_ref().map(|(id, label)| RefRow {
        name: label,
        id: *id,
        symbolic: None,
        peel: Peel::NotTag,
        packed: false,
    });
    // Without generations, testing every tag repaints the same ancestry.
    // Defer a shared walk until the listing actually needs many checks.
    let repeated_base = match tests.as_slice() {
        [(mode @ (Test::Merged | Test::Unmerged), id)] if q.tags.is_some() => Some((*mode, *id)),
        _ => None,
    };
    let mut attempts = 0;
    let mut reachable = None;
    for reference in extra.into_iter().chain(pages.iter().flat_map(RefPage::display_rows)) {
        let name = reference.name;
        if iterative {
            warn_before(Some(name))?;
        }
        if q.start_after.is_some_and(|after| name <= after) {
            continue;
        }
        if let Some(short) = name.strip_prefix(b"refs/heads/")
            && let Some(warnings) = branches.and_then(|b| b.fork_warnings(short))
            && reader.warned.insert(short.to_vec())
        {
            for key in warnings {
                tracking::warn_dangling(key);
            }
        }
        if branches.is_some_and(|b| !b.accepts(name)) && !name.starts_with(b"(") {
            continue;
        }
        if q.tags.as_ref().is_some_and(|tags| !tags.accepts(name)) {
            continue;
        }
        let matches = |(prefix, pattern): &(&[u8], Pattern)| {
            pattern.matches(name)
                || name.strip_prefix(*prefix).is_some_and(|s| s.starts_with(b"/") || prefix.ends_with(b"/"))
        };
        if (!q.patterns.is_empty() && !q.patterns.iter().any(matches)) || q.exclude.iter().any(matches) {
            continue;
        }
        let id = reference.id;
        let symref = reference.symbolic.unwrap_or_default();
        // Cached peel data is not proof that the named object still exists.
        // Keep objectname-only listings cheap, but verify on the first * atom.
        let mut row = Row { name, symref, packed: reference.packed, id, peeled: None, key_start: 0, width: 0 };
        if !points.is_empty() || needs_commit {
            let (tip, kind, hit) = match reader.objects.peel(id, points) {
                Err(e) if points.is_empty() && matches!(e.reason(), fori_core::Reason::Missing(_)) => continue,
                Err(e) => return Err(missing_object(e, name)),
                Ok(result) => result,
            };
            if needs_commit && kind != ObjectKind::Commit {
                continue;
            }
            row.peeled = Some(tip);
            if !points.is_empty() && !hit {
                continue;
            }
            if let Some(history) = &mut reader.history
                && !tests.is_empty()
            {
                if let Some((mode, base)) = repeated_base {
                    if attempts == 16 && history.graph().is_none() {
                        // Keep the individual walk and its diagnostics if the cache cannot be built.
                        reachable = history.ancestors(&[base], None).ok().map(|set| (mode, set));
                    }
                    attempts += 1;
                }
                let accepted = if let Some((mode, ancestors)) = &reachable
                    && let Ok(pos) = history.position(tip)
                    && history.get(pos).is_ok()
                {
                    ancestors.contains(&pos) != (*mode == Test::Unmerged)
                } else {
                    matches_history(history, tip, tests, q.tags.is_some())?
                };
                if !accepted {
                    continue;
                }
            }
        }
        rows.push(row);
        if iterative && rows.len() == q.count {
            break;
        }
    }
    if iterative && (q.count == 0 || rows.len() < q.count) {
        warn_before(None)?;
    }
    if find_base {
        reader.bases = base::select(ctx, &store, base_queries, &rows)?;
    }
    abbreviate(&reader.objects, &mut rows, &q)?;
    let by_name = |a: &Row<'_, H>, b: &Row<'_, H>| {
        if q.ignore_case { folded_cmp(a.name, b.name).then(a.name.cmp(b.name)) } else { a.name.cmp(b.name) }
    };
    if q.ignore_case && q.sorts.is_empty() && (q.default_sort || branches.is_some()) {
        rows.sort_unstable_by(by_name);
    }
    if !iterative && !q.sorts.is_empty() {
        let mut suffixes = None;
        let mut keys = Vec::new();
        let mut arena = Vec::new();
        for row in &mut rows {
            row.key_start = keys.len();
            for sort in &q.sorts {
                let start = arena.len();
                reader.field(ctx, row, sort.atom, &mut arena)?;
                if sort.version {
                    // versioncmp compares C strings, even for binary %(raw) values.
                    if let Some(n) = arena.get(start..).and_then(|s| s.iter().position(|&c| c == 0)) {
                        arena.truncate(start + n);
                    }
                } else if sort.numeric && arena.len() == start {
                    // Inapplicable numeric fields sort as zero but still render empty.
                    arena.push(b'0');
                }
                if q.ignore_case
                    && !sort.version
                    && let Some(key) = arena.get_mut(start..)
                {
                    key.make_ascii_lowercase();
                }
                keys.push(start..arena.len());
            }
        }
        rows.sort_unstable_by(|a, b| {
            if detached.is_some() {
                let order = (b.name == reader.head).cmp(&(a.name == reader.head));
                if order != Ordering::Equal {
                    return order;
                }
            }
            // Validate in argument order but compare the last specified key first.
            for (i, sort) in q.sorts.iter().enumerate().rev() {
                let get = |start: usize| {
                    keys.get(start.saturating_add(i)).and_then(|r| arena.get(r.clone())).unwrap_or_default()
                };
                let (left, right) = (get(a.key_start), get(b.key_start));
                let order = if sort.version {
                    if left == right {
                        continue;
                    }
                    let suffixes = suffixes.get_or_insert_with(|| crate::ls_remote::version_suffixes(&ctx.repo.config));
                    crate::ls_remote::version_with_suffixes(left, right, suffixes)
                } else if sort.numeric {
                    left.len().cmp(&right.len()).then(left.cmp(right))
                } else {
                    left.cmp(right)
                };
                if order != Ordering::Equal {
                    return if sort.reverse { order.reverse() } else { order };
                }
            }
            by_name(a, b)
        });
    }
    let mut line = Vec::new();
    let mut columns =
        branches.and_then(|b| b.columns).or_else(|| q.tags.as_ref()?.columns).map(|mode| (mode, Vec::new()));
    if q.count != 0 {
        rows.truncate(q.count);
    }
    let width = branches.and_then(|b| rows.iter().map(|r| b.width(r.name)).max()).unwrap_or_default();
    for mut row in rows {
        line.clear();
        let marker = if row.name == reader.head {
            b'*'
        } else if reader.worktrees.contains_key(row.name) {
            b'+'
        } else {
            b' '
        };
        if branches.is_none_or(|b| b.prefix(row.name, row.symref, marker, width, &mut line)) {
            q.format.render(&mut line, |atom, out| {
                if atom.key == b"upstream"
                    && atom.arg == b"short"
                    && let Some((paint, reset)) = branches.and_then(crate::branch::List::upstream_colour)
                {
                    out.extend_from_slice(paint);
                    reader.field(ctx, &mut row, atom, out)?;
                    out.extend_from_slice(reset);
                    Ok(())
                } else {
                    reader.field(ctx, &mut row, atom, out)
                }
            })?;
        } else if !row.symref.is_empty() {
            line.extend_from_slice(b" -> ");
            reader.name(row.symref, b"short", &mut line)?;
        }
        if let Some(tags) = &mut q.tags {
            tags.append(&store, row.id, &mut line)?;
        }
        if q.omit_empty && line.is_empty() {
            continue;
        }
        if let Some((_, lines)) = &mut columns {
            // Tag feeds newline-delimited output to column; branch passes one C string per ref.
            if q.tags.is_some() && line.contains(&b'\n') {
                for part in line.split(|&b| b == b'\n') {
                    let part = part.strip_suffix(b"\r").unwrap_or(part);
                    lines.push(part.split(|&b| b == 0).next().unwrap_or_default().to_vec());
                }
            } else {
                if q.tags.is_some() && line.last() == Some(&b'\r') {
                    line.pop();
                }
                if let Some(nul) = line.iter().position(|&b| b == 0) {
                    line.truncate(nul);
                }
                lines.push(std::mem::take(&mut line));
            }
        } else {
            line.push(b'\n');
            ctx.out.write_all(&line).map_err(crate::output_error)?;
        }
    }
    drop(reader);
    if let Some((mode, lines)) = columns {
        mode.print(&lines, ctx.out, if q.tags.is_some() { 2 } else { 1 })?;
    }
    Ok(ExitStatus::Success)
}

fn matches_history<H: HashKind>(
    history: &mut fori_history::History<'_, H>,
    tip: Id<H>,
    tests: &[(Test, Id<H>)],
    tags: bool,
) -> Result<bool> {
    for mode in [Test::Merged, Test::Unmerged, Test::Contains, Test::Missing] {
        let mut any = None;
        for &(_, id) in tests.iter().filter(|(test, _)| *test == mode) {
            let hit = if matches!(mode, Test::Merged | Test::Unmerged) {
                history.is_ancestor(tip, id)
            } else if tags {
                crate::tag::contains(history, tip, id)
            } else {
                history.is_ancestor(id, tip)
            };
            let hit = match hit {
                Ok(hit) => hit,
                Err(error) => {
                    let fori_core::Reason::Missing(id) = error.reason() else { return Err(error) };
                    eprintln!("error: Could not read {id}\nerror: could not parse commit {id}");
                    return Err(Error::invalid("failed to check reachability"));
                }
            };
            any = Some(hit);
            if hit {
                break;
            }
        }
        if any == Some(matches!(mode, Test::Missing | Test::Unmerged)) {
            return Ok(false);
        }
    }
    Ok(true)
}
