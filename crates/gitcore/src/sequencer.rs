//! Ported from sequencer.c, of which this only has the parts that other
//! modules need so far.

use crate::ident::{WantIdent, fmt_name};
use crate::strbuf::complete_line;
use crate::trailer::TrailerIterator;

pub const SIGN_OFF_HEADER: &[u8] = b"Signed-off-by: ";

/// Do not add a sign-off that is already in the footer.
pub const APPEND_SIGNOFF_DEDUP: u32 = 1 << 0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Footer {
    None,
    Conforming,
    /// Conforming, and it has the sign-off.
    HasSob,
    /// Conforming, and it ends with the sign-off.
    EndsWithSob,
}

/// `has_conforming_footer()`: `msg` does not include the ignored part.
fn has_conforming_footer(msg: &[u8], sob: &[u8]) -> Footer {
    let mut iter = TrailerIterator::new(msg);
    let mut footer = Footer::None;
    while iter.advance() {
        footer = match footer {
            _ if iter.raw.starts_with(sob) => Footer::EndsWithSob,
            Footer::HasSob | Footer::EndsWithSob => Footer::HasSob,
            Footer::None | Footer::Conforming => Footer::Conforming,
        };
    }
    footer
}

/// `append_signoff()`: adds a sign-off of the committer before the last
/// `ignore_footer` bytes.
pub fn append_signoff(msgbuf: &mut Vec<u8>, ignore_footer: usize, flag: u32) {
    let no_dup_sob = flag & APPEND_SIGNOFF_DEDUP != 0;
    let mut sob = [SIGN_OFF_HEADER, &fmt_name(WantIdent::Committer)].concat();
    sob.push(b'\n');

    if ignore_footer == 0 {
        complete_line(msgbuf);
    }

    let len = msgbuf.len() - ignore_footer;
    // If the whole message buffer is equal to the sob, pretend that we
    // found a conforming footer with a matching sob
    let has_footer =
        if msgbuf[..len] == sob[..] { Footer::EndsWithSob } else { has_conforming_footer(&msgbuf[..len], &sob) };

    let mut added = Vec::new();
    if has_footer == Footer::None {
        if len == 0 {
            // The buffer is completely empty.  Leave foom for
            // the title and body to be filled in by the user.
            added.extend_from_slice(b"\n\n");
        } else if len == 1 || msgbuf[len - 2] != b'\n' {
            // Buffer contains a single newline.  Add another
            // so that we leave room for the title and body.
            // Or it ends with a single newline.  Add another
            // so that there is an empty line between the message
            // body and the sob.
            added.push(b'\n');
        }
        // else, the buffer already ends with two newlines.
    }

    if has_footer != Footer::EndsWithSob && (!no_dup_sob || has_footer != Footer::HasSob) {
        added.extend_from_slice(&sob);
    }
    msgbuf.splice(len..len, added);
}
