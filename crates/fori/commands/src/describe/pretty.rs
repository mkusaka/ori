//! Compile a describe placeholder once per log command. Unlike the standalone
//! command an unreachable tag produces an empty expansion, not an error.
use super::{
    Context, Error, HashKind, HashMap, History, Id, Name, ObjectStore, Options, Pattern, Result, names, nearest,
    output_error, ranges, revision,
};
use std::io::Write;

pub(crate) struct Description<'a, H: HashKind> {
    options: Options<'static>,
    names: HashMap<Id<H>, Name>,
    history: History<'a, H>,
    width: usize,
}

impl<'a, H: HashKind> Description<'a, H> {
    pub(crate) fn prepare(ctx: &Context<'_>, store: &'a ObjectStore<H>, mut pattern: &[u8]) -> Result<Option<Self>> {
        let mut selected = None;
        while let Some(pos) = pattern.iter().position(|&c| c == b'%') {
            let Some(rest) = pattern.get(pos.saturating_add(1)..) else { break };
            if let Some(after) = rest.strip_prefix(b"%") {
                pattern = after;
                continue;
            }
            pattern = rest;
            let rest = match rest {
                [b'+' | b'-' | b' ', tail @ ..] => tail,
                _ => rest,
            };
            let Some(tail) = rest.strip_prefix(b"(describe") else { continue };
            let Some(end) = tail.iter().position(|&c| c == b')') else { continue };
            let (spec, after) = tail.split_at(end);
            if !spec.is_empty() && !spec.starts_with(b":") {
                continue;
            }
            if selected.replace(spec).is_some_and(|prior| prior != spec) {
                return Err(Error::unsupported("different describe patterns in a single format"));
            }
            pattern = after;
        }
        let Some(spec) = selected else { return Ok(None) };
        Self::from_args(ctx, store, spec.strip_prefix(b":").unwrap_or_default()).map(Some)
    }

    pub(crate) fn from_args(ctx: &Context<'_>, store: &'a ObjectStore<H>, args: &[u8]) -> Result<Self> {
        let mut options = Options { candidates: 10, ..Default::default() };
        for arg in args.split(|&c| c == b',') {
            match arg {
                b"" => (),
                b"tags" => options.tags = true,
                _ if let Some(v) = arg.strip_prefix(b"tags=") => options.tags = fori_repo::config_boolean(Some(v))?,
                _ if let Some(v) = arg.strip_prefix(b"abbrev=") => options.abbrev = Some(revision::number(v)?),
                _ if let Some(v) = arg.strip_prefix(b"match=") => options.matches.push(Pattern::new(v, false, false)),
                _ if let Some(v) = arg.strip_prefix(b"exclude=") => {
                    options.excludes.push(Pattern::new(v, false, false))
                }
                _ => return Err(Error::unsupported("describe format option")),
            }
        }
        let width = match options.abbrev {
            Some(n) => n,
            None => revision::minimum(&ctx.repo.config, store)?,
        };
        let names = names(ctx, &options, store)?;
        // A commit without a description leaves the placeholder empty; only the command fails.
        options.always = true;
        let history = ranges::history(ctx, store)?;
        Ok(Self { options, names, history, width })
    }

    pub(crate) fn render(&mut self, store: &ObjectStore<H>, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        out.clear();
        let Some((name, depth)) = nearest(&mut self.history, &self.names, id, &self.options)? else { return Ok(()) };
        out.extend_from_slice(&name.text);
        if name.renamed.is_some() || depth > 0 && self.width != 0 {
            write!(out, "-{depth}-g").map_err(output_error)?;
            out.extend_from_slice(revision::abbreviated(store, id, &id.hex(), self.width.clamp(4, H::LEN * 2))?);
        }
        Ok(())
    }
}
