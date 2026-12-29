use super::Person;
use crate::Context;
use fori_core::{Error, Result};

#[derive(Default)]
pub(crate) struct Map(Vec<Rule>);
struct Rule {
    old_name: Vec<u8>,
    old_email: Vec<u8>,
    name: Vec<u8>,
    email: Vec<u8>,
}
fn address(s: &[u8]) -> Option<(&[u8], &[u8], &[u8])> {
    let (name, rest) = s.split_at(s.iter().position(|&b| b == b'<')?);
    let rest = rest.strip_prefix(b"<")?;
    let (email, tail) = rest.split_at(rest.iter().position(|&b| b == b'>')?);
    Some((name.trim_ascii(), email, tail.strip_prefix(b">")?))
}
impl Map {
    pub(crate) fn load(&mut self, ctx: &Context<'_>) -> Result<()> {
        if ctx.repo.config.get("mailmap.file").is_some() || ctx.repo.config.get("mailmap.blob").is_some() {
            return Err(Error::unsupported("configured mailmap"));
        }
        let Some(root) = &ctx.repo.layout.worktree else { return Ok(()) };
        let path = root.join(".mailmap");
        match path.symlink_metadata() {
            Ok(meta) if !meta.is_file() => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(Error::io("inspect mailmap", path, e)),
            _ => {}
        }
        let bytes = std::fs::read(&path).map_err(|e| Error::io("read mailmap", path, e))?;
        for line in bytes.split(|&b| b == b'\n') {
            let line = line.split(|&b| b == b'#').next().unwrap_or_default();
            let Some((name, email, rest)) = address(line) else { continue };
            let (old_name, old_email, email) = match address(rest) {
                Some((old, addr, _)) => (old, addr, email),
                None => (b"".as_slice(), email, b"".as_slice()),
            };
            self.0.push(Rule {
                old_name: old_name.to_vec(),
                old_email: old_email.to_vec(),
                name: name.to_vec(),
                email: email.to_vec(),
            });
        }
        Ok(())
    }
    pub(crate) fn apply<'a>(&'a self, p: Person<'a>) -> Person<'a> {
        let mut result = p;
        for rule in self.0.iter().rev() {
            if !rule.old_email.eq_ignore_ascii_case(p.email)
                || !rule.old_name.is_empty() && !rule.old_name.eq_ignore_ascii_case(p.name)
            {
                continue;
            }
            if !rule.name.is_empty() {
                result.name = &rule.name;
            }
            if !rule.email.is_empty() {
                result.email = &rule.email;
            }
            break;
        }
        result
    }
}
