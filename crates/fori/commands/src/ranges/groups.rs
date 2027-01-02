//! A sequence of exclusions applies only to the next reference group.
use crate::Context;
use fori_core::{Error, HashKind, Id, Result};
use fori_refs::{RefName, RefRow, RefStore};
use fori_repo::Pattern;

pub(crate) fn ref_name<'a>(name: &'a [u8], prefix: &[u8]) -> &'a [u8] {
    if prefix == b"refs/" { name } else { name.strip_prefix(prefix).unwrap_or(name) }
}

pub(crate) struct Group {
    pub(crate) prefix: &'static [u8],
    pattern: Option<Pattern>,
}

impl Group {
    pub(crate) fn glob(value: &[u8]) -> Self {
        Self { prefix: b"refs/", pattern: Some(pattern(b"refs/", value)) }
    }

    pub(crate) fn parse(arg: &[u8]) -> Option<Self> {
        let mut parts = arg.splitn(2, |&b| b == b'=');
        let key = parts.next()?;
        let glob = parts.next();
        let prefix: &[u8] = match key {
            b"--glob" => return glob.map(Self::glob),
            b"--all" if glob.is_none() => b"refs/",
            b"--branches" => b"refs/heads/",
            b"--tags" => b"refs/tags/",
            b"--remotes" => b"refs/remotes/",
            _ => return None,
        };
        Some(Self { prefix, pattern: glob.map(|g| pattern(prefix, g)) })
    }

    pub(crate) fn visit<H: HashKind>(
        &self,
        ctx: &Context<'_>,
        refs: &dyn RefStore<H>,
        exclusions: Exclusions,
        linked: bool,
        mut visit: impl FnMut(&[u8], Id<H>, Option<RefRow<'_, H>>) -> Result<()>,
    ) -> Result<()> {
        let mut collect = |page: &mut fori_refs::RefPage<H>| {
            for row in page.rows() {
                if self.pattern.as_ref().is_some_and(|p| !p.matches(row.name))
                    || exclusions.excludes(ref_name(row.name, self.prefix))
                {
                    continue;
                }
                visit(row.name, row.id, Some(row))?;
            }
            Ok(())
        };
        // Display ranges include linked heads and can reuse one listing.
        if linked {
            refs.display_pages(self.prefix, &mut collect)?;
        } else {
            super::ref_pages(refs, self.prefix, collect)?;
        }
        if self.prefix == b"refs/" && self.pattern.is_none() {
            if !exclusions.excludes(b"HEAD")
                && let Some(id) = refs.resolve(RefName::new(b"HEAD")?)?.id
            {
                visit(b"HEAD", id, None)?;
            }
            if linked {
                super::other_heads(ctx, refs, |name, id| {
                    if !exclusions.excludes(name) {
                        visit(name, id, None)?;
                    }
                    Ok(())
                })?;
            }
        }
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct Exclusions {
    patterns: Vec<Pattern>,
    hidden: Option<Hidden>,
}

struct Hidden {
    namespace: Vec<u8>,
    rules: Vec<Vec<u8>>,
}

impl Exclusions {
    pub(crate) fn push(&mut self, ctx: &Context<'_>, arg: &[u8]) -> Result<()> {
        if let Some(pattern) = arg.strip_prefix(b"--exclude=") {
            self.patterns.push(Pattern::new(pattern, false, false));
            return Ok(());
        }
        let section = arg.strip_prefix(b"--exclude-hidden=").unwrap_or_default();
        let key: &[u8] = match section {
            b"fetch" => b"fetch.hiderefs",
            b"receive" => b"receive.hiderefs",
            b"uploadpack" => b"uploadpack.hiderefs",
            _ => {
                return Err(Error::invalid(format!(
                    "unsupported section for hidden refs: {}",
                    String::from_utf8_lossy(section)
                )));
            }
        };
        if self.hidden.is_some() {
            return Err(Error::invalid("--exclude-hidden= passed more than once"));
        }
        let mut namespace = Vec::new();
        if let Some(value) = ctx.repo.local_env("GIT_NAMESPACE") {
            for component in value.as_encoded_bytes().split(|&b| b == b'/').filter(|part| !part.is_empty()) {
                namespace.extend_from_slice(b"refs/namespaces/");
                namespace.extend_from_slice(component);
                namespace.push(b'/');
            }
        }
        let mut rules = Vec::new();
        for (_, name, value) in ctx.repo.config.entries() {
            if name == key || name == b"transfer.hiderefs" {
                let rule = value.ok_or_else(|| Error::invalid("missing value for hideRefs"))?;
                rules.push(rule.to_vec());
            }
        }
        self.hidden = Some(Hidden { namespace, rules });
        Ok(())
    }

    pub(crate) fn incompatible(&self, arg: &[u8]) -> bool {
        let key = arg.split(|&b| b == b'=').next().unwrap_or_default();
        if self.hidden.is_some() && matches!(key, b"--branches" | b"--tags" | b"--remotes") {
            eprintln!(
                "error: options '--exclude-hidden' and '{}' cannot be used together",
                String::from_utf8_lossy(key)
            );
            return true;
        }
        false
    }

    pub(crate) fn excludes(&self, name: &[u8]) -> bool {
        self.patterns.iter().any(|p| p.matches(name))
            || self.hidden.as_ref().is_some_and(|h| {
                hidden(name, name.strip_prefix(h.namespace.as_slice()), h.rules.iter().map(Vec::as_slice))
            })
    }
}

pub(crate) fn hidden<'a>(
    name: &[u8],
    stripped: Option<&[u8]>,
    rules: impl DoubleEndedIterator<Item = &'a [u8]>,
) -> bool {
    rules
        .rev()
        .find_map(|rule| {
            let pattern = rule.strip_prefix(b"!").unwrap_or(rule);
            let (candidate, mut prefix) = match pattern.strip_prefix(b"^") {
                Some(full) => (name, full),
                None => (stripped?, pattern),
            };
            while let Some(shorter) = prefix.strip_suffix(b"/") {
                prefix = shorter;
            }
            let tail = candidate.strip_prefix(prefix)?;
            (tail.is_empty() || tail.starts_with(b"/")).then_some(!rule.starts_with(b"!"))
        })
        .unwrap_or(false)
}

pub(crate) fn pattern(prefix: &[u8], glob: &[u8]) -> Pattern {
    let glob = if prefix == b"refs/" { glob.strip_prefix(prefix).unwrap_or(glob) } else { glob };
    let mut bytes = [prefix, glob].concat();
    if !glob.iter().any(|b| b"*?[".contains(b)) {
        if !bytes.ends_with(b"/") {
            bytes.push(b'/');
        }
        bytes.push(b'*');
    }
    Pattern::new(&bytes, false, false)
}
