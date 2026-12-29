use crate::{Context, config::editor, pretty::Person};
use fori_core::{HashKind, Id, Result};
use fori_history::{Commit, History, Need, Page};
use std::collections::BTreeMap;

#[derive(Default)]
struct People(BTreeMap<Vec<u8>, usize>);
impl People {
    fn add(&mut self, name: &[u8]) {
        if name.is_empty() {
            return;
        }
        if let Some(count) = self.0.get_mut(name) {
            *count = count.saturating_add(1);
        } else {
            self.0.insert(name.to_vec(), 1);
        }
    }
    fn credit(self, line: &[u8], label: &[u8], me: &[u8], out: &mut Vec<u8>) {
        let mut people: Vec<_> = self.0.into_iter().collect();
        people.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        let Some(((first, n), rest)) = people.split_first() else { return };
        if rest.is_empty() && me.strip_prefix(first.as_slice()).is_some_and(|s| s.starts_with(b" <")) {
            return;
        }
        out.push(b'\n');
        out.extend_from_slice(line);
        out.extend_from_slice(label);
        out.extend_from_slice(first);
        if !rest.is_empty() {
            out.extend_from_slice(format!(" ({n}) and ").as_bytes());
            if let [(second, m)] = rest {
                out.extend_from_slice(second);
                out.extend_from_slice(format!(" ({m})").as_bytes());
            } else {
                out.extend_from_slice(b"others");
            }
        }
    }
}

pub(super) fn append<H: HashKind>(
    ctx: &Context<'_>,
    history: &mut History<'_, H>,
    head: Id<H>,
    tip: Id<H>,
    name: &[u8],
    limit: usize,
    out: &mut Vec<u8>,
) -> Result<()> {
    let mut walk = history.excluding(&[tip], &[head], Default::default())?;
    let mut page = Page::default();
    let mut authors = People::default();
    let mut via = People::default();
    let mut count = 0usize;
    let mut subjects = Vec::new();
    while walk.read_page(Need::Bodies, 128, &mut page)? {
        for (id, raw) in page.bodies() {
            let commit = Commit::<H>::parse(raw)?;
            let merge = commit.parents().nth(1).is_some();
            if count == 0 || merge {
                via.add(Person::parse(raw, b"committer ").name);
            }
            if merge {
                continue;
            }
            authors.add(Person::parse(raw, b"author ").name);
            count = count.saturating_add(1);
            if count > limit {
                continue;
            }
            subjects.extend_from_slice(b"  ");
            let start = subjects.len();
            for line in commit.message().trim_ascii_start().split(|&b| b == b'\n') {
                let line = line.trim_ascii_end();
                if line.is_empty() {
                    break;
                }
                if subjects.len() != start {
                    subjects.push(b' ');
                }
                subjects.extend_from_slice(line);
            }
            if subjects.len() == start {
                subjects.extend_from_slice(id.hex().as_bytes());
            }
            subjects.push(b'\n');
        }
    }
    let comment = editor::comment(ctx)?;
    authors.credit(comment, b" By ", &ctx.repo.config.author()?, out);
    via.credit(comment, b" Via ", &ctx.repo.config.committer()?, out);
    out.extend_from_slice(b"\n* ");
    out.extend_from_slice(name);
    out.push(b':');
    if count > limit {
        out.extend_from_slice(format!(" ({count} commits)").as_bytes());
        subjects.extend_from_slice(b"  ...\n");
    }
    out.push(b'\n');
    out.extend_from_slice(&subjects);
    Ok(())
}
