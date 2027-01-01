//! List and prune use the same expiry boundary. Only prune checks ownership
//! and reserves a registration for removal.
use super::{Context, Error, ExitStatus, Format, Registration, Result, Sha1, Sha256, manage, output_error};
use crate::options::{Argument, Flags};
use crate::prune_packed::Stamp;
use std::{ffi::OsString, io::ErrorKind};

const LIST: &str = "usage: git worktree list [-v | --porcelain [-z]]

    --[no-]porcelain      machine-readable output
    -v, --[no-]verbose    show extended annotations and reasons, if available
    --[no-]expire <expiry-date>
                          add 'prunable' annotation to missing worktrees older than <time>
    -z                    terminate records with a NUL character

";
const PRUNE: &str = "usage: git worktree prune [-n] [-v] [--expire <expire>]

    -n, --[no-]dry-run    do not remove, show only
    -v, --[no-]verbose    report pruned working trees
    --[no-]expire <expiry-date>
                          prune missing working trees older than <time>

";

pub(super) struct Expired {
    pub(super) index: Option<Stamp>,
}

impl Registration {
    pub(super) fn expired(&self, cutoff: u64) -> Result<Option<Expired>> {
        let file = self.root.join(".git");
        let missing_checkout = match file.symlink_metadata() {
            Ok(_) => false,
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => true,
            Err(e) => return Err(Error::io("inspect worktree", &file, e)),
        };
        let (index, old) = if missing_checkout {
            let path = self.dir.join("index");
            match path.symlink_metadata() {
                Ok(meta) if !meta.is_file() => (None, Some(false)),
                Ok(meta) => {
                    let stamp = Stamp::from_metadata(&meta);
                    (Some(stamp), Some(stamp.older_than_or_equal(cutoff)))
                }
                Err(e) if e.kind() == ErrorKind::NotFound => (None, None),
                Err(e) => return Err(Error::io("inspect worktree index", path, e)),
            }
        } else {
            (None, None)
        };
        Ok(crate::deletion::registration(missing_checkout, old).then_some(Expired { index }))
    }
}

fn cutoff_date(date: &[u8]) -> Result<u64> {
    let malformed = || Error::invalid(format!("malformed expiration date '{}'", String::from_utf8_lossy(date)));
    if date.is_empty() || date == b"-" || date.starts_with(b"--") {
        return Err(malformed());
    }
    if date.get(4) == Some(&b'-') && matches!(date.get(10), Some(b'T' | b' ')) {
        // Git can fall back to an approximate date outside its calendar range.
        // Never use a wider ISO parser's answer alone to authorize removal.
        let unsupported = || Error::unsupported("worktree expiry date");
        let text = std::str::from_utf8(date).map_err(|_| unsupported())?;
        let normalized;
        let iso = match text.rsplit_once(' ') {
            Some((clock, offset)) if clock.len() > 10 && offset.starts_with(['+', '-']) => {
                normalized = format!("{clock}{offset}");
                normalized.as_str()
            }
            _ => text,
        };
        let stamp = iso.parse::<jiff::Timestamp>().map_err(|_| unsupported())?;
        let seconds = crate::reflog::absolute_date(date).map_err(|_| unsupported())?;
        if u64::try_from(stamp.as_second()) != Ok(seconds) {
            return Err(unsupported());
        }
        return Ok(seconds);
    }
    crate::prune::collection_cutoff(date).map_err(|err| match err.reason() {
        fori_core::Reason::Invalid(_) => malformed(),
        _ => err,
    })
}

pub(super) fn run(ctx: &mut Context<'_>, args: &[OsString], prune: bool) -> Result<ExitStatus> {
    let help = if prune { PRUNE } else { LIST };
    let usage = || {
        eprint!("{help}");
        Ok(ExitStatus::Usage)
    };
    let mut flags = Flags::with_dash_operand(args);
    let (mut dry, mut verbose, mut porcelain, mut zero) = (false, false, false, false);
    let mut cutoff = u64::MAX;
    while let Some(arg) = flags.next_with_end_of_options() {
        let Argument::Flag(flag) = arg else { return usage() };
        match flag {
            b"v" => verbose = true,
            b"n" if prune => dry = true,
            b"z" if !prune => zero = true,
            b"h" | b"--help" | b"--help-all" => {
                ctx.out.write_all(help.as_bytes()).map_err(output_error)?;
                return Ok(ExitStatus::Success);
            }
            _ => {
                let Some(long) = flag.strip_prefix(b"--") else {
                    eprintln!("error: unknown switch `{}'", String::from_utf8_lossy(flag));
                    return usage();
                };
                let mut parts = long.splitn(2, |&c| c == b'=');
                let name = parts.next().unwrap_or_default();
                let value = parts.next();
                if matches!(name, b"n" | b"no" | b"no-") {
                    let other = if name == b"no-" { "expire" } else { "verbose" };
                    eprintln!(
                        "error: ambiguous option: {} (could be --no-{other} or --no-expire)",
                        String::from_utf8_lossy(name)
                    );
                    return usage();
                }
                let positive = !name.starts_with(b"no-");
                let key = name.strip_prefix(b"no-").unwrap_or(name);
                let matches = |option: &[u8]| !key.is_empty() && option.starts_with(key);
                if matches(b"expire") && positive {
                    let Some(date) = value.or_else(|| flags.value()) else {
                        eprintln!("error: option `expire' requires a value");
                        return Ok(ExitStatus::Usage);
                    };
                    cutoff = cutoff_date(date)?;
                    continue;
                }
                let option = if matches(b"verbose") {
                    verbose = positive;
                    "verbose"
                } else if matches(b"expire") {
                    cutoff = 0;
                    "expire"
                } else if !prune && matches(b"porcelain") {
                    porcelain = positive;
                    "porcelain"
                } else if prune && matches(b"dry-run") {
                    dry = positive;
                    "dry-run"
                } else {
                    eprintln!("error: unknown option `{}'", String::from_utf8_lossy(long));
                    return usage();
                };
                if value.is_some() {
                    let no = if positive { "" } else { "no-" };
                    eprintln!("error: option `{no}{option}' takes no value");
                    return Ok(ExitStatus::Usage);
                }
            }
        }
    }
    if prune {
        return manage::prune(ctx, dry, verbose, cutoff);
    }
    if porcelain && verbose {
        return Err(Error::invalid("options '--verbose' and '--porcelain' cannot be used together"));
    }
    if !porcelain && zero {
        return Err(Error::invalid("the option '-z' requires '--porcelain'"));
    }
    match (ctx.repo.layout.format, porcelain) {
        (Format::Sha1, true) => super::list::<Sha1>(ctx, zero, cutoff),
        (Format::Sha256, true) => super::list::<Sha256>(ctx, zero, cutoff),
        (Format::Sha1, false) => super::display::<Sha1>(ctx, verbose, cutoff),
        (Format::Sha256, false) => super::display::<Sha256>(ctx, verbose, cutoff),
    }
}
