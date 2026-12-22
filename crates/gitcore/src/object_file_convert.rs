//! Conversion of objects to another hash algorithm. Ported from
//! object-file-convert.c.

use crate::commit::{add_header_signature, parse_buffer_signed_by_header};
use crate::gpg_interface::parse_signed_buffer;
use crate::hash::{HashAlgo, ObjectId};
use crate::hex::parse_oid_hex;
use crate::loose::{repo_loose_object_map_oid, repo_read_loose_object_map};
use crate::object::{ObjectType, parse_mode};
use crate::repository::Repository;
use crate::strbuf::add_lines;

/// `repo_oid_to_algop()`: the name in another hash algorithm.
pub fn repo_oid_to_algop(repo: &'static Repository, src: &ObjectId, to: HashAlgo) -> Option<ObjectId> {
    if src.algo() == to {
        return Some(*src);
    }
    repo_loose_object_map_oid(repo, src, to).or_else(|| {
        // We may have loaded the object map at repo initialization but
        // another process (perhaps upstream of a pipe from us) may have
        // written a new object into the map. If the object is missing,
        // let's reload the map to see if the object has appeared.
        repo_read_loose_object_map(repo);
        repo_loose_object_map_oid(repo, src, to)
    })
}

/// The name of the object, and the lengths of the mode and of the path, each
/// with the byte after it.
fn decode_tree_entry_raw(buf: &[u8], algo: HashAlgo) -> Option<(ObjectId, usize, usize)> {
    let hashsz = algo.rawsz();
    if buf.len() < hashsz + 3 || buf[buf.len() - (hashsz + 1)] != 0 {
        return None;
    }
    let (_, path) = parse_mode(buf)?;
    let len = path.iter().position(|&c| c == 0).filter(|&len| len > 0)? + 1;
    Some((ObjectId::from_raw(path.get(len..len + hashsz)?, algo), buf.len() - path.len(), len))
}

fn convert_tree_object(
    repo: &'static Repository,
    out: &mut Vec<u8>,
    from: HashAlgo,
    to: HashAlgo,
    mut buffer: &[u8],
) -> i32 {
    while !buffer.is_empty() {
        let Some((entry_oid, mode_len, path_len)) = decode_tree_entry_raw(buffer, from) else {
            return error!("failed to decode tree entry");
        };
        let Some(mapped_oid) = repo_oid_to_algop(repo, &entry_oid, to) else {
            return error!("failed to map tree entry for {}", entry_oid);
        };
        out.extend_from_slice(&buffer[..mode_len + path_len]);
        out.extend_from_slice(mapped_oid.raw());
        buffer = &buffer[mode_len + path_len + from.rawsz()..];
    }
    0
}

fn convert_tag_object(
    repo: &'static Repository,
    out: &mut Vec<u8>,
    from: HashAlgo,
    to: HashAlgo,
    buffer: &[u8],
) -> i32 {
    // Consume the object line
    let entry_len = from.hexsz() + 7;
    if !buffer.starts_with(b"object ") || buffer.get(entry_len) != Some(&b'\n') {
        return error!("bogus tag object");
    }
    let Some((oid, _)) = parse_oid_hex(&buffer[7..], from) else { return error!("bad tag object ID") };
    let Some(mapped_oid) = repo_oid_to_algop(repo, &oid, to) else {
        return error!("unable to map tree {} in tag object", oid);
    };
    // Is there a signature for our algorithm?
    let buffer = &buffer[entry_len + 1..];
    let (rest, oursig) = buffer.split_at(parse_signed_buffer(buffer));
    // Now, is there a signature for the other algorithm?
    let (mut payload, mut othersig) = (Vec::new(), Vec::new());
    parse_buffer_signed_by_header(rest, &mut payload, &mut othersig, to);

    addf!(*out, "object {}\n", mapped_oid);
    out.extend_from_slice(&payload);
    if !oursig.is_empty() {
        add_header_signature(out, oursig, from);
    }
    out.extend_from_slice(&othersig);
    0
}

fn convert_commit_object(
    repo: &'static Repository,
    out: &mut Vec<u8>,
    from: HashAlgo,
    to: HashAlgo,
    buffer: &[u8],
) -> i32 {
    /// Splits after the first line; `None` without a newline.
    fn split_line(buf: &[u8]) -> Option<(&[u8], &[u8])> {
        Some(buf.split_at(buf.iter().position(|&c| c == b'\n')? + 1))
    }
    let mut rest = buffer;
    while !rest.is_empty() && rest[0] != b'\n' {
        let Some((line, next)) = split_line(rest) else { return error!("bad {} in commit", "line") };
        let text = &line[..line.len() - 1];
        // Unlike the others, the first three need a value.
        let value = |key: &[u8]| text.strip_prefix(key).filter(|v| !v.is_empty());
        let named = [("tree", value(b"tree ")), ("parent", value(b"parent "))];
        rest = next;
        if let Some((name, hex)) = named.iter().find_map(|&(name, value)| value.map(|v| (name, v))) {
            let Some((oid, _)) = parse_oid_hex(hex, from).filter(|(_, end)| end.is_empty()) else {
                return error!("bad {} in commit", name);
            };
            let Some(mapped_oid) = repo_oid_to_algop(repo, &oid, to) else {
                return error!("unable to map {} {} in commit object", name, oid);
            };
            addf!(*out, "{} {}\n", name, mapped_oid);
        } else if value(b"mergetag ").is_some() {
            // Recover the tag object from the mergetag
            let mut tag = line[9..].to_vec();
            while rest.first() == Some(&b' ') {
                let Some((line, next)) = split_line(rest) else {
                    return error!("bad {} in commit", "mergetag continuation");
                };
                tag.extend_from_slice(&line[1..]);
                rest = next;
            }
            // Compute the new tag object
            let mut new_tag = Vec::new();
            if convert_tag_object(repo, &mut new_tag, from, to, &tag) != 0 {
                return -1;
            }
            // Write the new mergetag
            out.extend_from_slice(b"mergetag");
            add_lines(out, b" ", &new_tag);
        } else if ["author ", "committer ", "encoding ", "gpgsig"].iter().any(|key| line.starts_with(key.as_bytes())) {
            out.extend_from_slice(line);
        } else {
            // Unknown line fail it might embed an oid
            return -1;
        }
        // Consume any trailing continuation lines
        while rest.first() == Some(&b' ') {
            let Some((line, next)) = split_line(rest) else { return error!("bad {} in commit", "continuation") };
            out.extend_from_slice(line);
            rest = next;
        }
    }
    out.extend_from_slice(rest);
    0
}

/// `convert_object_file()`: `None` after an error if `gentle`.
pub fn convert_object_file(
    repo: &'static Repository,
    from: HashAlgo,
    to: HashAlgo,
    buf: &[u8],
    ty: ObjectType,
    gentle: bool,
) -> Option<Vec<u8>> {
    // Don't call this function when no conversion is necessary
    if from == to || ty == ObjectType::Blob {
        BUG!("Refusing noop object file conversion");
    }
    let mut out = Vec::new();
    let ret = match ty {
        ObjectType::Commit => convert_commit_object(repo, &mut out, from, to, buf),
        ObjectType::Tree => convert_tree_object(repo, &mut out, from, to, buf),
        ObjectType::Tag => convert_tag_object(repo, &mut out, from, to, buf),
        // Not implemented yet, so fail.
        _ => -1,
    };
    if ret == 0 {
        return Some(out);
    }
    if !gentle {
        die!("Failed to convert object from {} to {}", from.name(), to.name());
    }
    None
}
