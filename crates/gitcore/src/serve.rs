//! Serving requests with protocol version 2. Ported from serve.c.

use crate::bundle_uri::{bundle_uri_advertise, bundle_uri_command};
use crate::connect::text_line;
use crate::hash::HashAlgo;
use crate::ls_refs::{ls_refs, ls_refs_advertise};
use crate::pkt_line::{
    PACKET_READ_CHOMP_NEWLINE, PACKET_READ_DIE_ON_ERR_PACKET, PACKET_READ_GENTLE_ON_EOF, PacketReadStatus,
    PacketReader, packet_flush, packet_write, packet_write_fmt,
};
use crate::promisor_remote::{mark_promisor_remotes_as_accepted, promisor_remote_info};
use crate::protocol_caps::cap_object_info;
use crate::repository::Repository;
use crate::trace2;
use crate::upload_pack::{upload_pack_advertise, upload_pack_v2};
use crate::usage::b;
use crate::version::git_user_agent_sanitized;

/// `struct protocol_capability`
#[derive(Clone, Copy, PartialEq, Eq)]
enum Capability {
    Agent,
    LsRefs,
    Fetch,
    ServerOption,
    ObjectFormat,
    SessionId,
    ObjectInfo,
    BundleUri,
    PromisorRemote,
}

const CAPABILITIES: [Capability; 9] = [
    Capability::Agent,
    Capability::LsRefs,
    Capability::Fetch,
    Capability::ServerOption,
    Capability::ObjectFormat,
    Capability::SessionId,
    Capability::ObjectInfo,
    Capability::BundleUri,
    Capability::PromisorRemote,
];

type Command = fn(&'static Repository, &mut PacketReader<'_>) -> i32;

impl Capability {
    /// The name of the capability. The server uses this name when advertising this
    /// capability, and the client uses this name to specify this capability.
    fn name(self) -> &'static str {
        match self {
            Capability::Agent => "agent",
            Capability::LsRefs => "ls-refs",
            Capability::Fetch => "fetch",
            Capability::ServerOption => "server-option",
            Capability::ObjectFormat => "object-format",
            Capability::SessionId => "session-id",
            Capability::ObjectInfo => "object-info",
            Capability::BundleUri => "bundle-uri",
            Capability::PromisorRemote => "promisor-remote",
        }
    }

    /// Whether the capability is enabled.
    fn is_enabled(self, r: &'static Repository) -> bool {
        match self {
            Capability::SessionId => r.config_get_bool("transfer.advertisesid").unwrap_or(false),
            // disabled by default
            Capability::ObjectInfo => r.config_get_bool("transfer.advertiseobjectinfo").unwrap_or(false),
            Capability::BundleUri => bundle_uri_advertise(r),
            _ => true,
        }
    }

    /// `None` if the capability should not be advertised. If the value is not
    /// empty, the server will advertise this capability as `<name>=<value>` instead of
    /// `<name>`.
    fn advertise(self, r: &'static Repository) -> Option<Vec<u8>> {
        if !self.is_enabled(r) {
            return None;
        }
        Some(match self {
            Capability::Agent => git_user_agent_sanitized().to_vec(),
            Capability::LsRefs => ls_refs_advertise(r).to_vec(),
            Capability::Fetch => upload_pack_advertise(r),
            Capability::ObjectFormat => r.hash_algo().name().into(),
            Capability::SessionId => trace2::session_id(),
            // Currently only size and type are supported
            Capability::ObjectInfo => b"size type".to_vec(),
            Capability::PromisorRemote => promisor_remote_info(r)?,
            Capability::ServerOption | Capability::BundleUri => Vec::new(),
        })
    }

    /// The function called when a client requests the capability as a command, if it
    /// is one. It should use the reader to read the command specific part of the
    /// request. Every command MUST read until a flush packet is seen before sending
    /// a response.
    fn command(self) -> Option<Command> {
        match self {
            Capability::LsRefs => Some(ls_refs),
            Capability::Fetch => Some(upload_pack_v2),
            Capability::ObjectInfo => Some(cap_object_info),
            Capability::BundleUri => Some(bundle_uri_command),
            _ => None,
        }
    }

    /// Called when a client requests the capability as a non-command.
    ///
    /// For a capability of the form "foo=bar", the value is the content after the
    /// "=" (i.e., "bar"). For simple capabilities (just "foo"), there is none.
    fn receive(self, r: &'static Repository, value: Option<&[u8]>, client_hash_algo: &mut HashAlgo) {
        match self {
            Capability::ObjectFormat => {
                let Some(name) = value else { die!("object-format capability requires an argument") };
                *client_hash_algo =
                    HashAlgo::by_name(name).unwrap_or_else(|| die!("unknown object format '{}'", b(name)));
            }
            Capability::SessionId => trace2::data_string("transfer", None, "client-sid", value.unwrap_or_default()),
            Capability::PromisorRemote => {
                let Some(remotes) = value else { die!("promisor-remote capability requires an argument") };
                mark_promisor_remotes_as_accepted(r, remotes);
            }
            _ => {}
        }
    }

    /// `get_capability()`: also returns the value.
    fn find(key: &[u8]) -> Option<(Capability, Option<&[u8]>)> {
        CAPABILITIES.into_iter().find_map(|c| match key.strip_prefix(c.name().as_bytes())? {
            [] => Some((c, None)),
            [b'=', value @ ..] => Some((c, Some(value))),
            _ => None,
        })
    }
}

pub fn protocol_v2_advertise_capabilities(r: &'static Repository) {
    // serve by default supports v2
    packet_write_fmt(1, format_args!("version 2\n"));
    for c in CAPABILITIES {
        let Some(value) = c.advertise(r) else { continue };
        let separator = if value.is_empty() { "" } else { "=" };
        packet_write(1, &xstrfmt!("{}{}{}\n", c.name(), separator, b(&value)));
    }
    packet_flush(1);
}

fn receive_client_capability(r: &'static Repository, key: &[u8], client_hash_algo: &mut HashAlgo) -> bool {
    let found = Capability::find(key).filter(|(c, _)| c.command().is_none() && c.is_enabled(r));
    if let Some((c, value)) = found {
        c.receive(r, value, client_hash_algo);
    }
    found.is_some()
}

fn parse_command(r: &'static Repository, key: &[u8], command: &mut Option<Capability>) -> bool {
    let Some(out) = key.strip_prefix(b"command=") else { return false };
    let found = Capability::find(out);
    if let Some(command) = command {
        die!("command '{}' requested after already requesting command '{}'", b(out), command.name());
    }
    match found {
        Some((c, None)) if c.is_enabled(r) && c.command().is_some() => *command = Some(c),
        _ => die!(raw "invalid command '{}'", b(out)),
    }
    true
}

/// Returns whether the client is done.
fn process_request(r: &'static Repository, client_hash_algo: &mut HashAlgo) -> bool {
    let options = PACKET_READ_CHOMP_NEWLINE | PACKET_READ_GENTLE_ON_EOF | PACKET_READ_DIE_ON_ERR_PACKET;
    let mut reader = PacketReader::new(0, None, options);
    let mut seen_capability_or_command = false;
    let mut command = None;

    // Check to see if the client closed their end before sending another request. If
    // so we can terminate the connection.
    if reader.peek() == PacketReadStatus::Eof {
        return true;
    }
    reader.options &= !PACKET_READ_GENTLE_ON_EOF;

    loop {
        match reader.peek() {
            PacketReadStatus::Normal => {
                let line = text_line(&reader);
                if !parse_command(r, line, &mut command) && !receive_client_capability(r, line, client_hash_algo) {
                    die!(raw "unknown capability '{}'", b(line));
                }
                seen_capability_or_command = true;
                // Consume the peeked line
                reader.read();
            }
            // If no command and no keys were given then the client wanted to terminate
            // the connection.
            PacketReadStatus::Flush if !seen_capability_or_command => return true,
            // The flush packet isn't consumed here. This is so that the command can read
            // the flush packet and see the end of the request in the same way it would if
            // command specific arguments were provided after a delim packet.
            PacketReadStatus::Flush => break,
            PacketReadStatus::Delim => {
                // Consume the peeked line
                reader.read();
                break;
            }
            PacketReadStatus::Eof | PacketReadStatus::Error => BUG!("Should have already died when seeing EOF"),
            PacketReadStatus::ResponseEnd => BUG!("unexpected response end packet"),
        }
    }

    let Some(command) = command.and_then(Capability::command) else { die!("no command requested") };
    if *client_hash_algo != r.hash_algo() {
        die!("mismatched object format: server {}; client {}", r.hash_algo().name(), client_hash_algo.name());
    }
    command(r, &mut reader);
    false
}

pub fn protocol_v2_serve_loop(r: &'static Repository, stateless_rpc: bool) {
    let mut client_hash_algo = HashAlgo::Sha1;
    if stateless_rpc {
        // If stateless-rpc was requested then exit after a single request/response
        // exchange
        process_request(r, &mut client_hash_algo);
    } else {
        protocol_v2_advertise_capabilities(r);
        while !process_request(r, &mut client_hash_algo) {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities() {
        let find = |key: &'static str| Capability::find(key.as_bytes()).map(|(c, value)| (c.name(), value));
        assert_eq!(find("agent=git/2"), Some(("agent", Some(&b"git/2"[..]))));
        assert_eq!(find("ls-refs"), Some(("ls-refs", None)));
        assert_eq!(find("ls-refsx"), None);
        assert_eq!(find("object-format="), Some(("object-format", Some(&b""[..]))));
    }
}
