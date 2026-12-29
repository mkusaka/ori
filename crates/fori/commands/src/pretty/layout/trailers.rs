use super::literal;

#[derive(Default)]
pub(crate) struct Settings<'a> {
    only: bool,
    value: bool,
    key: bool,
    unfold: bool,
    keys: Vec<&'a [u8]>,
    separator: Option<&'a [u8]>,
    delimiter: Option<&'a [u8]>,
}

impl<'a> Settings<'a> {
    pub(crate) fn parse(options: &'a [u8]) -> Option<Self> {
        let mut settings = Self::default();
        for arg in options.split(|&c| c == b',') {
            let mut parts = arg.splitn(2, |&c| c == b'=');
            let name = parts.next()?;
            let value = parts.next();
            let flag = match name {
                b"" if value.is_none() => continue,
                b"key" => {
                    let key = value?;
                    settings.keys.push(key.strip_suffix(b":").unwrap_or(key));
                    settings.only = true;
                    continue;
                }
                b"separator" => {
                    settings.separator = Some(value?);
                    continue;
                }
                b"key_value_separator" => {
                    settings.delimiter = Some(value?);
                    continue;
                }
                b"only" => &mut settings.only,
                b"keyonly" => &mut settings.key,
                b"valueonly" => &mut settings.value,
                b"unfold" => &mut settings.unfold,
                _ => return None,
            };
            *flag = fori_repo::config_boolean(value).ok()?;
        }
        Some(settings)
    }
}

fn field(line: &[u8]) -> Option<(&[u8], &[u8])> {
    let (name, rest) = line.split_at(line.iter().position(|&c| c == b':')?);
    let name = name.trim_ascii_end();
    if name.is_empty() || !name.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'-') {
        return None;
    }
    Some((name, rest.strip_prefix(b":")?.trim_ascii()))
}

fn continuation(line: &[u8]) -> bool {
    matches!(line.first(), Some(b' ' | b'\t'))
}

// A prose paragraph containing a colon is not necessarily a trailer block.
fn recognized(block: &[u8]) -> bool {
    let mut fields = 0usize;
    let mut other = 0usize;
    let mut known = false;
    for line in block.split(|&b| b == b'\n') {
        if continuation(line) {
            continue;
        }
        if let Some((name, _)) = field(line) {
            fields += 1;
            known |= name.eq_ignore_ascii_case(b"signed-off-by");
        } else {
            other += 1;
        }
    }
    fields != 0 && (other == 0 || known && fields.saturating_mul(3) >= other)
}

pub(crate) fn render(msg: &[u8], options: &[u8], out: &mut Vec<u8>) {
    let Some(settings) = Settings::parse(options) else {
        out.extend_from_slice(b"%(trailers:");
        literal(options, out);
        out.push(b')');
        return;
    };
    let trimmed = msg.trim_ascii_end();
    let Some(at) = trimmed.windows(2).rposition(|w| w == b"\n\n") else { return };
    let start = at.saturating_add(2);
    let block = trimmed.get(start..).unwrap_or_default();
    if !recognized(block) {
        return;
    }
    // An unfiltered block preserves the original spacing and final line terminator.
    if !settings.only
        && !settings.key
        && !settings.value
        && !settings.unfold
        && settings.keys.is_empty()
        && settings.separator.is_none()
        && settings.delimiter.is_none()
    {
        let tail = msg.get(trimmed.len()..).unwrap_or_default();
        out.extend_from_slice(block);
        out.extend_from_slice(tail.split_inclusive(|&b| b == b'\n').next().unwrap_or_default());
        return;
    }
    let mut lines = block.split(|&c| c == b'\n').peekable();
    let mut emitted = false;
    while let Some(line) = lines.next() {
        let pair = field(line);
        let selected = match pair {
            Some((name, _)) => {
                settings.keys.is_empty() || settings.keys.iter().any(|key| key.eq_ignore_ascii_case(name))
            }
            None => !settings.only,
        };
        if selected {
            if emitted && let Some(sep) = settings.separator {
                literal(sep, out);
            }
            if let Some((name, value)) = pair {
                if !settings.value {
                    out.extend_from_slice(name);
                }
                if !settings.key {
                    if !settings.value {
                        literal(settings.delimiter.unwrap_or(b": "), out);
                    }
                    out.extend_from_slice(value);
                }
            } else {
                out.extend_from_slice(line);
            }
        }
        while let Some(next) = lines.next_if(|line| continuation(line)) {
            if selected && (!settings.key || pair.is_none()) {
                if settings.unfold {
                    out.push(b' ');
                    out.extend_from_slice(next.trim_ascii_start());
                } else {
                    out.push(b'\n');
                    out.extend_from_slice(next);
                }
            }
        }
        if selected {
            emitted = true;
            if settings.separator.is_none() {
                out.push(b'\n');
            }
        }
    }
}
