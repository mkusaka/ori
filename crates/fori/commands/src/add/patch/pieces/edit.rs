//! Only the uncolored hunk crosses the editor boundary. Keep its preimage for retries.
use super::{Pieces, Step, body, invalid, ranges, start};
use crate::{
    add::patch::{Edit, answer},
    config::editor,
    output_error,
};
use fori_core::{Error, HashKind, Result};
use std::io::{BufRead, Write};

impl Pieces {
    pub(crate) fn interact<H: HashKind>(
        &mut self,
        repo: &fori_repo::Repository,
        out: &mut dyn Write,
        input: &mut impl BufRead,
        mut source: Edit<'_, H>,
    ) -> Result<bool> {
        let mut print = true;
        loop {
            match self.ask(out, input, print)? {
                Step::Done => return Ok(false),
                Step::Quit => return Ok(true),
                Step::Edit => (),
            }
            let (old, stage, checkout): (&[u8], _, _) = match &mut source {
                Edit::Checkout(check) => (&[], None, Some(check)),
                Edit::Stage(data, stage) => (data, Some(*stage), None),
                Edit::Restore(data) => (data, None, None),
                Edit::Manual(store, id, data, stage) => {
                    data.clear();
                    if let Some(id) = id {
                        store.read(id, data)?;
                    }
                    (data, Some(*stage), None)
                }
            };
            let prefix = editor::comment_prefix(&repo.config)?;
            let previous = self.current;
            let template = self.template(prefix)?;
            loop {
                let mut draft = editor::edit_in(repo, "addp-hunk-edit.diff", &template)?;
                remove_comments(&mut draft, prefix);
                if draft.is_empty() {
                    break;
                }
                let accepted = match &checkout {
                    Some(check) => check.edited(self, &draft)?,
                    None => self.edited(old, &draft, stage.map(|s| s.path))?,
                };
                if accepted {
                    if let Some(stage) = stage
                        && repo.config.get("apply.whitespace").is_some()
                    {
                        stage.whitespace(&repo.config, &self.assemble()?, true)?;
                    }
                    break;
                }
                if stage.is_none() && checkout.is_none() {
                    eprintln!("error: patch does not apply");
                    break;
                }
                let palette = &self.paint.interactive;
                let color = palette.slot("prompt", b"\x1b[1;34m");
                let reset = if color.is_empty() { b"" } else { palette.reset() };
                let question = b"Your edited hunk does not apply. Edit again (saying \"no\" discards!) [y/n]? ";
                if answer(out, input, &[color, question, reset].concat())? != b'y' {
                    break;
                }
            }
            print = previous != self.current;
        }
    }

    fn template(&self, prefix: &[u8]) -> Result<Vec<u8>> {
        let hunk = &self.hunks.get(self.current).ok_or_else(invalid)?.text;
        // Never strip actual patch lines when a configured prefix collides with diff syntax.
        if hunk.split(|&b| b == b'\n').any(|line| line.starts_with(prefix)) {
            return Err(Error::unsupported("comment prefix overlaps hunk content"));
        }
        let (action, reverse) = match self.prompt.split_ascii_whitespace().next() {
            Some("Stash") => ("stashing", false),
            Some("Unstage") => ("unstaging", true),
            Some("Apply") => ("applying", false),
            Some("Discard") => ("discarding", true),
            _ => ("staging", false),
        };
        let (context, delete) = if reverse { ('+', '-') } else { ('-', '+') };
        let mut template = Vec::new();
        template.extend_from_slice(prefix);
        template.extend_from_slice(b" Manual hunk edit mode -- see bottom for a quick guide.\n");
        template.extend_from_slice(hunk);
        for line in [
            "---",
            &format!("To remove '{context}' lines, make them ' ' lines (context)."),
            &format!("To remove '{delete}' lines, delete them."),
        ] {
            template.extend_from_slice(prefix);
            writeln!(template, " {line}").map_err(output_error)?;
        }
        template.extend_from_slice(prefix);
        template.extend_from_slice(b" Lines starting with ");
        template.extend_from_slice(prefix);
        template.extend_from_slice(b" will be removed.\n");
        for line in [
            &format!("If the patch applies cleanly, the edited hunk will immediately be marked for {action}."),
            "If it does not apply cleanly, you will be given an opportunity to",
            "edit again.  If all lines of the hunk are removed, then the edit is",
            "aborted and the hunk is left unchanged.",
        ] {
            template.extend_from_slice(prefix);
            writeln!(template, " {line}").map_err(output_error)?;
        }
        Ok(template)
    }
}

// Commit message cleanup would trim significant context and trailing spaces.
fn remove_comments(text: &mut Vec<u8>, prefix: &[u8]) {
    let mut kept = 0;
    let mut pos = 0;
    while let Some(tail) = text.get(pos..).filter(|s| !s.is_empty()) {
        let end = memchr::memchr(b'\n', tail).map_or(text.len(), |i| pos.saturating_add(i).saturating_add(1));
        if !tail.starts_with(prefix) {
            text.copy_within(pos..end, kept);
            kept = kept.saturating_add(end.saturating_sub(pos));
        }
        pos = end;
    }
    text.truncate(kept);
}

// Keep repeat edits and redisplay consistent with the counts used by apply.
pub(super) fn recount(text: &mut Vec<u8>) -> Result<()> {
    let mut words = text.splitn(4, |&b| b == b' ');
    words.next();
    let old = start(words.next(), b'-')?;
    let new = start(words.next(), b'+')?;
    let suffix = words.next().ok_or_else(invalid)?;
    let mut before = 0usize;
    let mut after = 0usize;
    for line in body(text)?.split_inclusive(|&b| b == b'\n') {
        if line.starts_with(b"@@ ") {
            return Ok(());
        }
        if matches!(line.first(), Some(b'-' | b' ' | b'\n')) {
            before = before.saturating_add(1);
        }
        if matches!(line.first(), Some(b'+' | b' ' | b'\n')) {
            after = after.saturating_add(1);
        }
    }
    let mut header = Vec::new();
    ranges(&mut header, old, before, new, after)?;
    header.push(b' ');
    text.splice(..text.len().saturating_sub(suffix.len()), header);
    Ok(())
}
