//! Asking a server about objects without fetching them. Ported from
//! fetch-object-info.c.

use crate::connect::{
    check_stateless_delimiter, server_supports_feature, server_supports_v2, write_command_and_capabilities,
};
use crate::cstdlib::{c_str, strtoumax};
use crate::gettext::Translated;
use crate::hash::ObjectId;
use crate::object::ObjectType;
use crate::pkt_line::{PacketReadStatus, PacketReader, packet_buf_flush, packet_buf_write};
use crate::protocol::ProtocolVersion;
use crate::string_list::StringList;
use crate::usage::b;
use crate::wrapper::write_in_full;

/// `struct fetch_object_info_results`
#[derive(Debug, Default)]
pub struct FetchObjectInfoResults {
    /// One entry per object if the server knows the attribute.
    pub sizes: Option<Vec<usize>>,
    pub types: Option<Vec<ObjectType>>,
    /// The server does not have the object.
    pub unrecognized: Vec<bool>,
    /// What the caller is interested in.
    pub wants_size: bool,
    pub wants_type: bool,
}

/// Sends object-info command and its arguments into the request buffer.
fn send_object_info_request(
    fd_out: i32,
    server_options: Option<&StringList>,
    oids: &[ObjectId],
    ask_size: bool,
    ask_type: bool,
) {
    let mut req_buf = Vec::new();
    write_command_and_capabilities(&mut req_buf, "object-info", server_options);
    if ask_size {
        packet_buf_write(&mut req_buf, format_args!("size"));
    }
    if ask_type {
        packet_buf_write(&mut req_buf, format_args!("type"));
    }
    for oid in oids {
        packet_buf_write(&mut req_buf, format_args!("oid {oid}"));
    }
    packet_buf_flush(&mut req_buf);
    if !write_in_full(fd_out, &req_buf) {
        die_errno!("unable to write request to remote");
    }
}

fn parse_object_size(s: &[u8]) -> Option<usize> {
    if s.is_empty() || !s.iter().all(u8::is_ascii_digit) {
        return None;
    }
    // The value saturates upon overflow, which a file size does not reach.
    usize::try_from(strtoumax(s).0).ok().filter(|size| *size != usize::MAX)
}

/// Sends an object-info command and reads the results from packets.
pub fn fetch_object_info(
    version: ProtocolVersion,
    server_options: Option<&StringList>,
    oids: &[ObjectId],
    reader: &mut PacketReader<'_>,
    results: &mut FetchObjectInfoResults,
    stateless_rpc: bool,
    fd_out: i32,
) {
    results.unrecognized = vec![false; oids.len()];
    if version != ProtocolVersion::V2 {
        die!("object-info requires protocol v2");
    }
    if !server_supports_v2("object-info") {
        die!("object-info capability is not enabled on the server");
    }
    let ask_size = results.wants_size && server_supports_feature("object-info", "size", false);
    let ask_type = results.wants_type && server_supports_feature("object-info", "type", false);
    // Even if no options are left, we still send the oid so we get at least an
    // existence check.
    send_object_info_request(fd_out, server_options, oids, ask_size, ask_type);

    let wanted = usize::from(ask_size) + usize::from(ask_type);
    let (mut size_index, mut type_index) = (0, 0);
    for i in 1..=wanted {
        if reader.read() != PacketReadStatus::Normal {
            check_stateless_delimiter(stateless_rpc, reader, Translated(b"stateless delimiter expected".to_vec()));
            die!("object-info: expected {} attributes, got {}", wanted, i - 1);
        }
        match c_str(reader.line().unwrap_or_default()) {
            b"size" => {
                if !ask_size {
                    die!("object-info: unrequested 'size' attribute");
                }
                if results.sizes.replace(vec![0; oids.len()]).is_some() {
                    die!("object-info: duplicate 'size' attribute");
                }
                size_index = i;
            }
            b"type" => {
                if !ask_type {
                    die!("object-info: unrequested 'type' attribute");
                }
                if results.types.replace(vec![ObjectType::None; oids.len()]).is_some() {
                    die!("object-info: duplicate 'type' attribute");
                }
                type_index = i;
            }
            line => die!("object-info: unknown attribute '{}'", b(line)),
        }
    }

    for (i, oid) in oids.iter().enumerate() {
        if reader.read() != PacketReadStatus::Normal {
            die!("object-info: expected {} objects, got {}", oids.len(), i);
        }
        let line = c_str(reader.line().unwrap_or_default());
        let values: Vec<&[u8]> = line.split(|c| *c == b' ').collect();
        if values[0] != oid.to_string().as_bytes() {
            die!("object-info: expected OID: {}, got {}", oid, b(values[0]));
        }
        // If the response is two elements but the second one is an empty string,
        // that means that the OID is unrecognized by the server.
        if values.get(1).is_some_and(|value| value.is_empty()) {
            results.unrecognized[i] = true;
            continue;
        }
        // Because we only ask for attributes the server said it supports, we expect
        // the answer to have one value per requested attribute, plus the OID.
        if wanted + 1 != values.len() {
            die!("object-info: unexpected number of attributes: {}", b(line));
        }
        if let Some(sizes) = &mut results.sizes {
            let value = values[size_index];
            sizes[i] = parse_object_size(value)
                .unwrap_or_else(|| die!("object-info: object {} has invalid size {}", oid, b(value)));
        }
        if let Some(types) = &mut results.types {
            let value = values[type_index];
            types[i] = ObjectType::from_name(value)
                .unwrap_or_else(|| die!("object-info: object {} has invalid type '{}'", oid, b(value)));
        }
    }
    if reader.read() != PacketReadStatus::Flush {
        die!("object-info: expected flush after {} objects", oids.len());
    }
    check_stateless_delimiter(stateless_rpc, reader, Translated(b"stateless delimiter expected".to_vec()));
}
