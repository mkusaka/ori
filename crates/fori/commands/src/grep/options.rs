use super::pattern::{Origin, Pattern, Settings, Syntax};
use crate::revision::number;
use fori_core::{Error, Result};
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

#[derive(Default, PartialEq, Clone, Copy)]
pub(super) enum Output {
    #[default]
    Lines,
    Count,
    Names(bool),
}

#[derive(Default, PartialEq, Clone, Copy)]
pub(super) enum Source {
    #[default]
    Work,
    Cached,
    Untracked,
    Directory,
}

#[derive(Default, PartialEq, Clone, Copy)]
pub(super) enum Binary {
    #[default]
    Report,
    Skip,
    Text,
}

#[derive(Default)]
pub(super) struct Options {
    pub binary: Binary,
    pub textconv: bool,
    pub open: Option<super::open::Open>,
    pub source: Source,
    pub exclude: Option<bool>,
    pub recurse: bool,
    pub colour: super::colour::Mode,
    pub colours: Option<Box<super::colour::Colours>>,
    pub output: Output,
    pub invert: bool,
    pub quiet: bool,
    pub line: bool,
    pub column: bool,
    pub hide: bool,
    pub full_name: bool,
    pub only: bool,
    pub heading: bool,
    pub separate: bool,
    pub zero: bool,
    pub all: bool,
    pub function: bool,
    pub body: bool,
    pub before: usize,
    pub after: usize,
    pub max: Option<usize>,
    pub depth: Option<usize>,
    pub threads: usize,
    pub groups: Groups,
    pub patterns: Vec<Pattern>,
    pub explicit_paths: bool,
    pub paths: Vec<OsString>,
    pub revisions: Vec<OsString>,
}

pub(super) type Groups = Vec<Vec<(bool, Term)>>;

pub(super) enum Term {
    Leaf(usize),
    Nested(Groups),
}

enum Input<'a> {
    Pattern(Vec<u8>, Origin<'a>),
    Open,
    Close,
}

#[derive(Default)]
struct Parser<'a> {
    opts: Options,
    settings: Settings,
    atoms: Vec<(bool, bool, Input<'a>)>,
    depth: usize,
    and: bool,
    not: bool,
    pending: bool,
}

impl<'a> Parser<'a> {
    fn atom(&mut self, bytes: &[u8], origin: Origin<'a>) {
        for part in bytes.split(|&b| b == b'\n') {
            self.atoms.push((self.and, self.not, Input::Pattern(part.to_vec(), origin)));
            self.and = false;
            self.not = false;
            self.pending = false;
        }
    }

    fn bracket(&mut self, opening: bool) -> Result<()> {
        let input = if opening {
            if self.depth >= 32 {
                return Err(Error::unsupported("grep expression nesting"));
            }
            self.depth = self.depth.saturating_add(1);
            Input::Open
        } else {
            self.depth =
                self.depth.checked_sub(1).ok_or_else(|| Error::invalid("incomplete pattern expression group: )"))?;
            if self.pending {
                return Err(Error::invalid("missing grep operand"));
            }
            Input::Close
        };
        self.atoms.push((self.and, self.not, input));
        self.and = false;
        self.not = false;
        self.pending = opening;
        Ok(())
    }

    fn file(&mut self, cwd: &Path, bytes: &'a [u8]) -> Result<()> {
        let content = if bytes == b"-" {
            let mut content = Vec::new();
            std::io::stdin().lock().read_to_end(&mut content).map_err(|e| Error::io("read patterns", "stdin", e))?;
            content
        } else {
            let path = cwd.join(OsStr::from_bytes(bytes));
            std::fs::read(&path).map_err(|e| Error::io("read patterns", path, e))?
        };
        // Git numbers nonempty patterns, not physical lines (builtin/grep.c:file_callback).
        for (i, line) in content
            .split_inclusive(|&b| b == b'\n')
            .map(|s| s.strip_suffix(b"\r\n").or_else(|| s.strip_suffix(b"\n")).unwrap_or(s))
            .filter(|s| !s.is_empty())
            .enumerate()
        {
            self.atom(line, Origin::File(bytes, i.saturating_add(1)));
        }
        Ok(())
    }

    fn source(&mut self, source: Source) -> Result<()> {
        if self.opts.source != Source::Work && self.opts.source != source {
            return Err(Error::invalid("conflicting grep sources"));
        }
        self.opts.source = source;
        Ok(())
    }

    fn short(&mut self, key: u8) -> Result<()> {
        let opts = &mut self.opts;
        match key {
            b'F' => self.settings.syntax = Syntax::Fixed,
            b'E' => self.settings.syntax = Syntax::Extended,
            b'G' => self.settings.syntax = Syntax::Basic,
            b'P' => self.settings.syntax = Syntax::Perl,
            b'w' => self.settings.word = true,
            b'r' => opts.depth = None,
            b'a' => opts.binary = Binary::Text,
            b'I' => opts.binary = Binary::Skip,
            b'p' => opts.function = true,
            b'W' => opts.body = true,
            b'i' => self.settings.fold = true,
            b'v' => opts.invert = true,
            b'n' => opts.line = true,
            b'h' => opts.hide = true,
            b'H' => opts.hide = false,
            b'o' => opts.only = true,
            b'z' => opts.zero = true,
            b'q' => opts.quiet = true,
            b'L' => opts.output = Output::Names(false),
            b'l' if opts.output != Output::Names(false) => opts.output = Output::Names(true),
            b'c' if opts.output == Output::Lines => opts.output = Output::Count,
            b'l' | b'c' => (),
            _ => return Err(Error::unsupported("grep option")),
        }
        Ok(())
    }

    fn long(&mut self, key: &[u8]) -> Result<()> {
        match key {
            b"--cached" => self.source(Source::Cached)?,
            b"--recurse-submodules" => self.opts.recurse = true,
            b"--no-recurse-submodules" => self.opts.recurse = false,
            b"--untracked" => self.source(Source::Untracked)?,
            b"--exclude-standard" => self.opts.exclude = Some(true),
            b"--no-exclude-standard" => self.opts.exclude = Some(false),
            b"--no-index" => self.source(Source::Directory)?,
            b"--column" => self.opts.column = true,
            b"--no-column" => self.opts.column = false,
            b"--no-line-number" => self.opts.line = false,
            b"--full-name" => self.opts.full_name = true,
            b"--no-full-name" => self.opts.full_name = false,
            b"--no-recursive" => self.opts.depth = Some(0),
            b"--recursive" => return self.short(b'r'),
            b"--text" => return self.short(b'a'),
            b"--textconv" => self.opts.textconv = true,
            b"--no-textconv" => self.opts.textconv = false,
            b"--invert-match" => return self.short(b'v'),
            b"--ignore-case" => return self.short(b'i'),
            b"--word-regexp" => return self.short(b'w'),
            b"--extended-regexp" => return self.short(b'E'),
            b"--basic-regexp" => return self.short(b'G'),
            b"--fixed-strings" => return self.short(b'F'),
            b"--perl-regexp" => return self.short(b'P'),
            b"--line-number" => return self.short(b'n'),
            b"--files-with-matches" | b"--name-only" => return self.short(b'l'),
            b"--files-without-match" => return self.short(b'L'),
            b"--null" => return self.short(b'z'),
            b"--only-matching" => return self.short(b'o'),
            b"--count" => return self.short(b'c'),
            b"--quiet" => return self.short(b'q'),
            b"--show-function" => return self.short(b'p'),
            b"--function-context" => return self.short(b'W'),
            b"--heading" => self.opts.heading = true,
            b"--break" => self.opts.separate = true,
            b"--all-match" => self.opts.all = true,
            b"--no-color" => self.opts.colour = super::colour::Mode::Force(false),
            b"--color" => self.opts.colour = super::colour::Mode::Force(true),
            b"--not" => {
                self.not = !self.not;
                self.pending = true;
            }
            b"--and" | b"--or" => {
                if self.atoms.is_empty() || self.pending {
                    return Err(Error::invalid("missing grep operand"));
                }
                self.and = key == b"--and";
                self.pending = true;
            }
            _ => return Err(Error::unsupported("grep option")),
        }
        Ok(())
    }

    fn value(&mut self, cwd: &Path, key: &[u8], value: &'a [u8]) -> Result<()> {
        match key {
            b"e" => self.atom(value, Origin::Option),
            b"f" => self.file(cwd, value)?,
            b"A" | b"--after-context" => self.opts.after = number(value)?,
            b"B" | b"--before-context" => self.opts.before = number(value)?,
            b"C" | b"--context" => {
                self.opts.after = number(value)?;
                self.opts.before = self.opts.after;
            }
            b"m" | b"--max-count" if value == b"-1" => self.opts.max = None,
            b"--max-depth" if value == b"-1" => self.opts.depth = None,
            b"m" | b"--max-count" => self.opts.max = Some(number(value)?),
            b"--max-depth" => self.opts.depth = Some(number(value)?),
            b"--threads" => self.opts.threads = number(value)?,
            b"--color" => self.opts.colour = super::colour::Mode::parse(value)?,
            _ => return Err(Error::unsupported("grep option with value")),
        }
        Ok(())
    }

    fn finish(mut self, mut rest: &[OsString]) -> Result<Options> {
        if self.atoms.is_empty()
            && let Some((arg, tail)) = rest.split_first()
        {
            self.atom(arg.as_bytes(), Origin::Command);
            rest = tail;
        }
        if self.depth != 0 {
            return Err(Error::invalid("unmatched ( for expression group"));
        }
        if self.atoms.is_empty() || self.pending {
            return Err(Error::invalid("missing grep pattern"));
        }
        // Keep the original grouping rather than distributing AND over OR:
        // distribution can grow exponentially and changes --all-match.
        if let Some(open) = &mut self.opts.open
            && let [(_, false, Input::Pattern(bytes, _))] = self.atoms.as_slice()
        {
            open.fold = self.settings.fold;
            open.jump = Some(bytes.clone());
        }
        let mut stack = Vec::new();
        let mut groups = Groups::new();
        for (and, not, input) in self.atoms {
            let (and, not, term) = match input {
                Input::Pattern(bytes, origin) => {
                    let id = self.opts.patterns.len();
                    self.opts.patterns.push(origin.compile(&bytes, self.settings)?);
                    (and, not, Term::Leaf(id))
                }
                Input::Open => {
                    stack.push((and, not, std::mem::take(&mut groups)));
                    continue;
                }
                Input::Close => {
                    let (and, not, previous) = stack.pop().ok_or_else(|| Error::invalid("missing grep group"))?;
                    (and, not, Term::Nested(std::mem::replace(&mut groups, previous)))
                }
            };
            if !and {
                groups.push(Vec::new());
            }
            let group = groups.last_mut().ok_or_else(|| Error::invalid("missing grep operand"))?;
            group.push((not, term));
        }
        self.opts.groups = groups;
        if let Some(i) = rest.iter().position(|a| a == "--") {
            self.opts.explicit_paths = true;
            let (revs, paths) = rest.split_at(i);
            self.opts.revisions.extend_from_slice(revs);
            self.opts.paths.extend(paths.iter().skip(1).cloned());
        } else {
            self.opts.paths.extend_from_slice(rest);
        }
        Ok(self.opts)
    }
}

pub(super) fn parse(config: &fori_repo::Config, cwd: &Path, args: &[OsString]) -> Result<Options> {
    let mut p = Parser::default();
    p.opts.threads = usize::try_from(config.integer("grep.threads", 0)?).map_err(|_| Error::invalid("grep.threads"))?;
    p.opts.recurse = config.boolean("submodule.recurse", false)?;
    p.opts.line = config.boolean("grep.linenumber", false)?;
    p.opts.column = config.boolean("grep.column", false)?;
    p.settings.utf = super::utf_locale();
    let pattern_type = match config.raw("grep.patterntype") {
        Some(None) => return Err(Error::invalid("missing value for 'grep.patterntype'")),
        other => other.flatten(),
    };
    p.settings.syntax = match pattern_type {
        None | Some(b"default") if config.boolean("grep.extendedregexp", false)? => Syntax::Extended,
        None | Some(b"default" | b"basic") => Syntax::Basic,
        Some(b"extended") => Syntax::Extended,
        Some(b"fixed") => Syntax::Fixed,
        Some(b"perl") => Syntax::Perl,
        Some(value) => {
            return Err(Error::invalid(format!("bad grep.patterntype argument: {}", String::from_utf8_lossy(value))));
        }
    };
    let mut args = args.iter();
    while let Some(arg) = args.as_slice().first() {
        let bytes = arg.as_bytes();
        if bytes == b"--" {
            if p.atoms.is_empty() {
                args.next();
            }
            break;
        }
        if matches!(bytes, b"(" | b")") {
            p.bracket(bytes == b"(")?;
            args.next();
            continue;
        }
        let Some(flags) = bytes.strip_prefix(b"-") else { break };
        args.next();
        let mut next = || args.next().map(|s| s.as_bytes()).ok_or_else(|| Error::invalid("missing grep argument"));
        if flags.starts_with(b"-") {
            if bytes == b"--open-files-in-pager" {
                p.opts.open = crate::pager::program(config, None).map(|s| super::open::Open::new(s.as_bytes()));
            } else if let Some(program) = bytes.strip_prefix(b"--open-files-in-pager=") {
                p.opts.open = Some(super::open::Open::new(program));
            } else if let Some(i) = memchr::memchr(b'=', bytes) {
                let (key, value) = bytes.split_at(i);
                p.value(cwd, key, value.get(1..).unwrap_or_default())?;
            } else if matches!(
                bytes,
                b"--threads"
                    | b"--max-depth"
                    | b"--max-count"
                    | b"--context"
                    | b"--before-context"
                    | b"--after-context"
            ) {
                p.value(cwd, bytes, next()?)?;
            } else {
                p.long(bytes)?;
            }
        } else {
            let mut keys = flags.iter();
            while let Some(&key) = keys.next() {
                if key == b'O' {
                    p.opts.open = if keys.as_slice().is_empty() {
                        crate::pager::program(config, None).map(|s| super::open::Open::new(s.as_bytes()))
                    } else {
                        Some(super::open::Open::new(keys.as_slice()))
                    };
                    break;
                }
                if b"efABCm".contains(&key) {
                    let value = if keys.as_slice().is_empty() { next()? } else { keys.as_slice() };
                    p.value(cwd, &[key], value)?;
                    break;
                }
                p.short(key)?;
            }
        }
    }
    p.finish(args.as_slice())
}

#[test]
fn expression_groups() -> Result<()> {
    let config = fori_repo::Config::default();
    let cwd = Path::new(".");
    assert!(parse(&config, cwd, &[OsString::from("(")]).is_err());
    let args = ["--column", "--not", "(", "--not", "-e", "foo", "--or", "--not", "-e", "baz", ")"].map(OsString::from);
    let opts = parse(&config, cwd, &args)?;
    let body = b"foo\nbaz\nx foo baz\n";
    let candidate = opts.candidate(body).ok_or_else(|| Error::invalid("excluded nested expression"))?;
    let mut result = super::Matches::default();
    opts.search(candidate, b"a", super::FileKind::default(), &mut result)?;
    assert_eq!(result.bytes, b"a:3:x foo baz\n");
    Ok(())
}

#[test]
fn quiet_files_without_matches() -> Result<()> {
    for flags in ["-qL", "-Lq", "-Lql"] {
        let args = [OsString::from(flags), OsString::from("needle")];
        let opts = parse(&fori_repo::Config::default(), Path::new("."), &args)?;
        let mut result = super::Matches::default();
        let hit = opts.candidate(b"needle\n").ok_or_else(|| Error::invalid("excluded hit"))?;
        opts.search(hit, b"a", super::FileKind::default(), &mut result)?;
        assert!(!result.hit);
        let miss = opts.candidate(b"hay\n").ok_or_else(|| Error::invalid("excluded miss"))?;
        opts.search(miss, b"b", super::FileKind::default(), &mut result)?;
        assert!(result.hit);
        assert!(result.bytes.is_empty());
    }
    Ok(())
}
