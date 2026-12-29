//! Common mail formatting for log and format-patch.

/// Fold fields at a space, keeping the space on the continuation line.
/// The prefix (including patch numbering) counts towards the 78 columns.
pub(crate) fn fold(headers: &mut Vec<u8>, start: usize) {
    let Some(fields) = headers.get(start..) else { return };
    if fields.len() <= 78 || !fields.split(|&c| c == b'\n').any(|line| line.len() > 78) {
        return;
    }
    let fields = headers.split_off(start);
    for raw in fields.split_inclusive(|&c| c == b'\n') {
        let mut line = raw.strip_suffix(b"\n").unwrap_or(raw);
        if line.starts_with(b"From: ") || line.starts_with(b"Subject: ") {
            while line.len() > 78 {
                let Some(split) = line
                    .iter()
                    .take(79)
                    .rposition(|&c| c == b' ')
                    .filter(|&i| i != 0)
                    .or_else(|| line.iter().enumerate().skip(79).find(|(_, c)| **c == b' ').map(|(i, _)| i))
                else {
                    break;
                };
                let (left, right) = line.split_at(split);
                headers.extend_from_slice(left);
                headers.push(b'\n');
                line = right;
            }
        }
        headers.extend_from_slice(line);
        if raw.ends_with(b"\n") {
            headers.push(b'\n');
        }
    }
}

pub(crate) fn body(bytes: &[u8], mboxrd: bool, tabs: usize, out: &mut Vec<u8>) {
    for line in bytes.split_inclusive(|&b| b == b'\n') {
        let newline = line.ends_with(b"\n");
        let line = line.trim_ascii_end();
        if mboxrd {
            let mut start = line;
            while let Some(tail) = start.strip_prefix(b">") {
                start = tail;
            }
            if start.starts_with(b"From ") {
                out.push(b'>');
            }
        }
        super::expand(line, tabs, out);
        if newline {
            out.push(b'\n');
        }
    }
}
