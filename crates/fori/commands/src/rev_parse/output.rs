use super::{Names, parseopt};
use crate::revision::{REF_RULES, ref_candidate};
use fori_core::{HashKind, Result};
use fori_refs::RefStore;

// A namespace iterator supplies a stripped name. Resolve that spelling, not
// necessarily the ref that produced it (including remote symbolic defaults).
pub(super) fn group_name<H: HashKind>(
    store: &dyn RefStore<H>,
    name: &[u8],
    mode: Names,
    warn: bool,
) -> Result<Vec<u8>> {
    let (Some(full), ambiguous) = resolve_name(store, name, warn)? else { return Ok(Vec::new()) };
    if ambiguous {
        eprintln!("error: refname '{}' is ambiguous", String::from_utf8_lossy(name));
        return Ok(Vec::new());
    }
    if mode == Names::Full { Ok(full) } else { shorten(store, &full, mode) }
}

pub(super) fn resolve_name<H: HashKind>(
    store: &dyn RefStore<H>,
    name: &[u8],
    warn: bool,
) -> Result<(Option<Vec<u8>>, bool)> {
    let mut found = None;
    for &(prefix, suffix) in REF_RULES {
        let candidate = [prefix, name, suffix].concat();
        let Some(reference) = ref_candidate(&candidate) else { continue };
        let resolved = store.resolve(reference)?;
        if resolved.id.is_none() {
            continue;
        }
        if found.is_some() {
            return Ok((found, true));
        }
        found = Some(resolved.name);
        if !warn {
            break;
        }
    }
    Ok((found, false))
}

pub(super) fn shorten<H: HashKind>(store: &dyn RefStore<H>, name: &[u8], mode: Names) -> Result<Vec<u8>> {
    if mode == Names::Loose {
        return Ok(crate::update_ref::shorten(store, name)?.to_vec());
    }
    // Strict shortening also checks rules later in the lookup order.
    'rule: for &(prefix, suffix) in REF_RULES.iter().rev() {
        let Some(short) = name.strip_prefix(prefix).and_then(|s| s.strip_suffix(suffix)) else { continue };
        if prefix.is_empty() {
            break;
        }
        for &(other, end) in REF_RULES {
            let candidate = [other, short, end].concat();
            if candidate != name
                && let Some(reference) = ref_candidate(&candidate)
                && store.resolve(reference)?.id.is_some()
            {
                continue 'rule;
            }
        }
        return Ok(short.to_vec());
    }
    Ok(name.to_vec())
}

// rev-parse splits a command line for other commands. These are independent
// exclusions, not a choice of one output mode, and only affect later arguments.
#[derive(Default)]
pub(super) struct Selection {
    pub(super) revs_only: bool,
    pub(super) no_revs: bool,
    pub(super) flags_only: bool,
    pub(super) no_flags: bool,
    pub(super) quoted: bool,
}

impl Selection {
    pub(super) fn verify(&mut self) {
        self.no_flags = true;
        self.revs_only = true;
    }

    pub(super) fn files(&self) -> bool {
        !self.revs_only && !self.flags_only
    }

    pub(super) fn separator(&self) -> bool {
        self.files() && !(self.no_flags && self.no_revs)
    }

    pub(super) fn revision_flags(&self) -> bool {
        !self.no_flags && !self.no_revs
    }

    pub(super) fn flag(&self, arg: &[u8]) -> bool {
        if self.no_flags {
            return false;
        }
        // This classification is deliberately narrower than rev-list's parser.
        let revision = arg.get(1).is_some_and(u8::is_ascii_digit)
            || arg.starts_with(b"-n")
            || matches!(
                arg,
                b"--dense"
                    | b"--header"
                    | b"--ignore-missing"
                    | b"--no-merges"
                    | b"--no-min-parents"
                    | b"--no-max-parents"
                    | b"--objects"
                    | b"--objects-edge"
                    | b"--parents"
                    | b"--pretty"
                    | b"--sparse"
                    | b"--topo-order"
                    | b"--date-order"
                    | b"--unpacked"
            )
            || [b"--max-age=".as_slice(), b"--min-age=", b"--max-count=", b"--min-parents=", b"--max-parents="]
                .iter()
                .any(|prefix| arg.starts_with(prefix));
        if revision { !self.no_revs } else { !self.revs_only }
    }

    pub(super) fn show(&self, out: &mut Vec<u8>, value: &[u8]) {
        if self.quoted {
            parseopt::quote(out, value, false);
            out.push(b' ');
        } else {
            out.extend_from_slice(value);
            out.push(b'\n');
        }
    }

    pub(super) fn revision(&self, out: &mut Vec<u8>, value: &[u8], negative: bool) {
        if self.no_revs || value.is_empty() {
            return;
        }
        if negative {
            out.push(b'^');
        }
        self.show(out, value);
    }
}
