//! Listing refs with protocol version 2. Ported from ls-refs.c.

use crate::config::repo_config;
use crate::connect::text_line;
use crate::environment::{get_git_namespace, strip_namespace};
use crate::hash::ObjectId;
use crate::pkt_line::{PacketReadStatus, PacketReader, packet_fflush, packet_fwrite};
use crate::refs::{
    REF_ISSYMREF, Reference, RefsForEachRefOptions, get_main_ref_store, hidden_refs_to_excludes,
    parse_hide_refs_config, ref_is_hidden,
};
use crate::repository::{Repository, the_repository};
use crate::stdio;
use crate::usage::b;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Unborn {
    Ignore,
    Allow,
    /// Implies `Allow`.
    Advertise,
}

fn unborn_config(r: &'static Repository) -> Unborn {
    match r.config_get_string_tmp("lsrefs.unborn").as_deref() {
        // If there is no such config, advertise and allow it by default.
        None | Some(b"advertise") => Unborn::Advertise,
        Some(b"allow") => Unborn::Allow,
        Some(b"ignore") => Unborn::Ignore,
        Some(str) => die!("invalid value for '{}': '{}'", "lsrefs.unborn", b(str)),
    }
}

/// If we see this many or more "ref-prefix" lines from the client, we consider it
/// "too many" and will avoid using the prefix feature entirely.
const TOO_MANY_PREFIXES: usize = 65536;

/// `struct ls_refs_data`
#[derive(Default)]
struct LsRefs {
    peel: bool,
    symrefs: bool,
    prefixes: Vec<Vec<u8>>,
    hidden_refs: Vec<Vec<u8>>,
    unborn: bool,
}

impl LsRefs {
    /// Whether one of the prefixes is a prefix of the ref. If no prefixes were
    /// provided, all refs match.
    fn ref_match(&self, refname: &[u8]) -> bool {
        self.prefixes.is_empty() || self.prefixes.iter().any(|prefix| refname.starts_with(prefix))
    }

    fn send_ref(&self, ref_: &Reference<'_>) {
        let refname_nons = strip_namespace(ref_.name);
        if ref_is_hidden(refname_nons, ref_.name, &self.hidden_refs) {
            return;
        }
        let refname_nons = refname_nons.unwrap_or_default();
        if !self.ref_match(refname_nons) {
            return;
        }

        let oid = Some(ref_.oid).filter(|oid| !oid.is_null());
        let mut buf = match oid {
            Some(oid) => xstrfmt!("{} {}", oid, b(refname_nons)),
            None => xstrfmt!("unborn {}", b(refname_nons)),
        };
        if self.symrefs && ref_.flags & REF_ISSYMREF != 0 {
            let Ok(target) = get_main_ref_store(the_repository()).resolve_ref_unsafe(ref_.name, 0) else {
                die!("'{}' is a symref but it is not?", b(ref_.name));
            };
            addf!(buf, " symref-target:{}", b(strip_namespace(&target.name).unwrap_or_default()));
        }
        if self.peel
            && oid.is_some()
            && let Some(peeled) = ref_.get_peeled_oid(the_repository())
        {
            addf!(buf, " peeled:{}", peeled);
        }
        buf.push(b'\n');
        packet_fwrite(&mut stdio::stdout(), &buf);
    }

    fn send_possibly_unborn_head(&self) {
        let namespaced = [get_git_namespace(), b"HEAD"].concat();
        let Ok(resolved) = get_main_ref_store(the_repository()).resolve_ref_unsafe(&namespaced, 0) else {
            return; // bad ref
        };
        let oid: ObjectId = resolved.oid;
        let flags = resolved.flags;
        if !oid.is_null() || (self.unborn && self.symrefs && flags & REF_ISSYMREF != 0) {
            self.send_ref(&Reference { name: &namespaced, target: None, oid, peeled_oid: None, flags });
        }
    }
}

pub fn ls_refs(r: &'static Repository, request: &mut PacketReader<'_>) -> i32 {
    let mut data = LsRefs::default();
    // We only serve fetches over v2 for now, so respect only "uploadpack" config.
    // This may need to eventually be expanded to "receive", but we don't yet know how
    // that information will be passed to ls-refs.
    repo_config(Some(the_repository()), &mut |var: &[u8], value: Option<&[u8]>, _: &_| {
        parse_hide_refs_config(var, value, b"uploadpack", &mut data.hidden_refs)
    });

    while request.read() == PacketReadStatus::Normal {
        match text_line(request) {
            b"peel" => data.peel = true,
            b"symrefs" => data.symrefs = true,
            b"unborn" => data.unborn = unborn_config(r) != Unborn::Ignore,
            arg => {
                let Some(prefix) = arg.strip_prefix(b"ref-prefix ") else { die!("unexpected line: '{}'", b(arg)) };
                if data.prefixes.len() < TOO_MANY_PREFIXES {
                    data.prefixes.push(prefix.to_vec());
                }
            }
        }
    }
    if request.status != PacketReadStatus::Flush {
        die!("expected flush after ls-refs arguments");
    }

    // If we saw too many prefixes, we must avoid using them at all; as soon as we have
    // any prefix, they are meant to form a comprehensive list.
    if data.prefixes.len() >= TOO_MANY_PREFIXES {
        data.prefixes.clear();
    }

    data.send_possibly_unborn_head();
    if data.prefixes.is_empty() {
        data.prefixes.push(Vec::new());
    }

    let opts = RefsForEachRefOptions {
        exclude_patterns: hidden_refs_to_excludes(&data.hidden_refs),
        namespace: Some(get_git_namespace()),
        ..Default::default()
    };
    get_main_ref_store(r).for_each_ref_in_prefixes(&data.prefixes, &opts, &mut |ref_| {
        data.send_ref(ref_);
        0
    });
    packet_fflush(&mut stdio::stdout());
    0
}

/// The value of the capability, which is always advertised.
pub fn ls_refs_advertise(r: &'static Repository) -> &'static [u8] {
    if unborn_config(r) == Unborn::Advertise { b"unborn" } else { b"" }
}
