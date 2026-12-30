use super::{Context, Error, ExitStatus, HashKind, Options, OsStrExt, OsString, Result, for_each_ref, usage_error};
use for_each_ref::Test;
use std::io::Write;

const FLAGS: &[&[u8]] = &[
    b"list",
    b"delete",
    b"verify",
    b"annotate",
    b"message",
    b"file",
    b"trailer",
    b"edit",
    b"sign",
    b"cleanup",
    b"local-user",
    b"force",
    b"create-reflog",
    b"column",
    b"contains",
    b"with",
    b"without",
    b"merged",
    b"omit-empty",
    b"sort",
    b"points-at",
    b"format",
    b"color",
    b"ignore-case",
];

pub(crate) fn usage(out: &mut dyn Write, all: bool) -> Result<ExitStatus> {
    let synopsis = crate::help::reserved_usage(b"tag").ok_or_else(|| Error::invalid("missing tag usage"))?;
    let aliases = if all {
        "    --with <commit>       print only tags that contain the commit\n    --without <commit>    print only tags that don't contain the commit\n"
    } else {
        ""
    };
    writeln!(
        out,
        "{synopsis}

    -l, --list            list tag names
    -n[<n>]               print <n> lines of each tag message
    -d, --delete          delete tags
    -v, --verify          verify tags

Tag creation options
    -a, --[no-]annotate   annotated tag, needs a message
    -m, --message <message>
                          tag message
    -F, --[no-]file <file>
                          read message from file
    --[no-]trailer <trailer>
                          add custom trailer(s)
    -e, --[no-]edit       force edit of tag message
    -s, --[no-]sign       annotated and GPG-signed tag
    --[no-]cleanup <mode> how to strip spaces and #comments from message
    -u, --[no-]local-user <key-id>
                          use another key to sign the tag
    -f, --[no-]force      replace the tag if exists
    --[no-]create-reflog  create a reflog

Tag listing options
    --[no-]column[=<style>]
                          show tag list in columns
    --contains <commit>   print only tags that contain the commit
    --no-contains <commit>
                          print only tags that don't contain the commit
{aliases}    --merged <commit>     print only tags that are merged
    --no-merged <commit>  print only tags that are not merged
    --[no-]omit-empty     do not output a newline after empty formatted refs
    --[no-]sort <key>     field name to sort on
    --[no-]points-at <object>
                          print only tags of the object
    --[no-]format <format>
                          format to use for the output
    --[no-]color[=<when>] respect format colors
    -i, --[no-]ignore-case
                          sorting and filtering are case insensitive\n"
    )
    .map_err(crate::output_error)?;
    Ok(ExitStatus::Success)
}

#[derive(Default)]
struct Mode(Option<(u8, &'static str)>);

impl Mode {
    fn select(&mut self, action: u8, spelling: &'static str) -> bool {
        let (first, label) = *self.0.get_or_insert((action, spelling));
        if first != action {
            eprintln!("error: options '{spelling}' and '{label}' cannot be used together");
        }
        first == action
    }
}

pub(super) fn run<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opt = Options::default();
    let config = &ctx.repo.config;
    for value in config.all("tag.sort") {
        let Some(value) = value else {
            eprintln!("error: missing value for 'tag.sort'");
            if let Some((i, (source, _, _))) =
                config.entries().enumerate().find(|(_, (_, key, v))| *key == b"tag.sort" && v.is_none())
                && let (Some(file), Some(line)) = (&source.file, config.entry_line(i))
            {
                let file =
                    ctx.repo.layout.worktree.as_ref().and_then(|root| file.strip_prefix(root).ok()).unwrap_or(file);
                return Err(Error::invalid(format!(
                    "bad config variable 'tag.sort' in file '{}' at line {line}",
                    file.display()
                )));
            }
            return Err(Error::invalid("unable to parse 'tag.sort' from command-line config"));
        };
        opt.sorts.push(value.to_vec());
    }
    let mut mode = Mode::default();
    let mut filters = for_each_ref::TagFilters::<H>::default();
    let mut args = args.iter().map(|s| s.as_bytes());
    while let Some(arg) = args.next() {
        if matches!(arg, b"--" | b"--end-of-options") {
            opt.names.extend(args);
            break;
        }
        if !arg.starts_with(b"-") || arg == b"-" {
            opt.names.push(arg);
            continue;
        }
        if matches!(arg, b"--help" | b"--help-all") {
            return usage(ctx.out, arg == b"--help-all");
        }
        let Some(long) = arg.strip_prefix(b"--") else {
            let mut flags = arg.strip_prefix(b"-").unwrap_or_default();
            if flags.len() >= 3 && !flags.starts_with(b"m") && FLAGS.iter().any(|s| s.starts_with(flags)) {
                eprintln!("error: did you mean `--{}` (with two dashes)?", String::from_utf8_lossy(flags));
                return Ok(ExitStatus::Usage);
            }
            while let [flag, tail @ ..] = flags {
                match flag {
                    b'h' => return usage(ctx.out, false),
                    b'l' | b'd' | b'v' => {
                        let label = match flag {
                            b'l' => "-l",
                            b'd' => "-d",
                            _ => "-v",
                        };
                        if !mode.select(*flag, label) {
                            return Ok(ExitStatus::Usage);
                        }
                    }
                    b'i' => filters.ignore_case = true,
                    b'a' => opt.annotate = true,
                    b'f' => opt.force = true,
                    b'e' => opt.edit = true,
                    b's' => opt.sign = Some(true),
                    b'n' => {
                        opt.lines = match tail {
                            [] => Some(1),
                            _ => match for_each_ref::parse_count(tail, "switch `n'") {
                                Ok(-1) => None,
                                Ok(n) => Some(n),
                                Err(msg) => {
                                    eprintln!("error: {msg}");
                                    return Ok(ExitStatus::Usage);
                                }
                            },
                        };
                        break;
                    }
                    b'm' | b'F' | b'u' => {
                        let Some(value) = (if tail.is_empty() { args.next() } else { Some(tail) }) else {
                            eprintln!("error: switch `{}' requires a value", char::from(*flag));
                            return Ok(ExitStatus::Usage);
                        };
                        match flag {
                            b'm' => opt.messages.push(value),
                            b'F' => opt.file = Some(value),
                            _ => opt.signing_key = Some(value),
                        }
                        break;
                    }
                    _ => {
                        eprintln!("error: unknown switch `{}'", char::from(*flag));
                        return usage_error();
                    }
                }
                flags = tail;
            }
            continue;
        };
        let negative;
        let names = if long == b"with" || long.starts_with(b"with=") {
            &[b"with".as_slice()][..]
        } else if long.starts_with(b"no-") {
            negative = FLAGS
                .iter()
                .copied()
                .filter(|key| !matches!(*key, b"list" | b"delete" | b"verify" | b"message" | b"with" | b"without"))
                .collect::<Vec<_>>();
            &negative[..]
        } else {
            FLAGS
        };
        let Some((key, enabled)) = crate::options::long_option(long, names)? else { return usage_error() };
        let value = long.splitn(2, |&b| b == b'=').nth(1);
        let name = String::from_utf8_lossy(key);
        if matches!(key, b"contains" | b"merged" | b"with" | b"without") || (key == b"points-at" && enabled) {
            let test = match (key, enabled) {
                (b"with" | b"contains", true) => Test::Contains,
                (b"without" | b"contains", _) => Test::Missing,
                (b"points-at", _) => Test::Point,
                (b"merged", true) => Test::Merged,
                _ => Test::Unmerged,
            };
            let target = value.or_else(|| args.next()).unwrap_or(b"HEAD");
            if !filters.add(ctx, test, target)? {
                return Ok(ExitStatus::Usage);
            }
            continue;
        }
        if enabled
            && matches!(key, b"message" | b"file" | b"trailer" | b"cleanup" | b"local-user" | b"format" | b"sort")
        {
            let Some(value) = value.or_else(|| args.next()) else {
                eprintln!("error: option `{name}' requires a value");
                return Ok(ExitStatus::Usage);
            };
            match key {
                b"message" => opt.messages.push(value),
                b"file" => opt.file = Some(value),
                b"trailer" => opt.trailers.push(value.to_vec()),
                b"cleanup" => opt.cleanup = Some(value),
                b"local-user" => opt.signing_key = Some(value),
                b"format" => opt.format = Some(value),
                _ => opt.sorts.push(value.to_vec()),
            }
            continue;
        }
        if value.is_some() && (!enabled || !matches!(key, b"column" | b"color")) {
            let neg = if enabled { "" } else { "no-" };
            eprintln!("error: option `{neg}{name}' takes no value");
            return Ok(ExitStatus::Usage);
        }
        match key {
            b"list" | b"delete" | b"verify" => {
                let (action, label) = match key {
                    b"list" => (b'l', "--list"),
                    b"delete" => (b'd', "--delete"),
                    _ => (b'v', "--verify"),
                };
                if !mode.select(action, label) {
                    return Ok(ExitStatus::Usage);
                }
            }
            b"annotate" => opt.annotate = enabled,
            b"edit" => opt.edit = enabled,
            b"force" => opt.force = enabled,
            b"sign" => opt.sign = Some(enabled),
            b"create-reflog" => opt.log = enabled,
            b"ignore-case" => filters.ignore_case = enabled,
            b"column" => {
                let style = if enabled { value.unwrap_or(b"always") } else { b"never" };
                if crate::column::Mode::listing(&ctx.repo.config, b"tag", Some(style)).is_err() {
                    eprintln!("error: unsupported option '{}'", String::from_utf8_lossy(style));
                    return Ok(ExitStatus::Usage);
                }
                opt.column = Some(style);
            }
            // A negated filename supplies no new path; an earlier -F still applies.
            b"file" => (),
            b"cleanup" => opt.cleanup = None,
            b"local-user" => opt.signing_key = None,
            b"trailer" => opt.trailers.clear(),
            b"format" => opt.format = None,
            b"points-at" => filters.points.clear(),
            b"sort" => opt.sorts.clear(),
            b"omit-empty" => filters.omit_empty = enabled,
            b"color" => {
                let colour = match filters.colour.take() {
                    Some(colour) => colour,
                    None => ctx.colour("tag")?,
                };
                let value = if enabled { value.unwrap_or(b"always") } else { b"never" };
                match for_each_ref::colour_option(colour, value) {
                    Ok(colour) => filters.colour = Some(colour),
                    Err(message) => {
                        eprintln!("error: {message}");
                        return Ok(ExitStatus::Usage);
                    }
                }
            }
            _ => return usage_error(),
        }
    }
    if opt.signing_key.is_some() {
        opt.sign = Some(true);
    }
    super::execute(ctx, opt, mode.0.map(|(action, _)| action), filters)
}
