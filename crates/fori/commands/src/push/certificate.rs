//! A push certificate binds the advertised challenge, options and exact outgoing ref commands.
use super::{Context, Error, HashKind, Result, Update, transfer};
use crate::signature;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Signing {
    #[default]
    Off,
    Required,
    IfAsked,
}

pub(super) fn nonce(value: &[u8]) -> Result<&[u8]> {
    // send-pack.c: never let a receiver inject a second signed header.
    if value.len() >= 256 || !value.iter().all(|b| b.is_ascii_alphanumeric() || b"-./+=_".contains(b)) {
        return Err(Error::invalid("the receiving end asked to sign an invalid nonce"));
    }
    Ok(value)
}

pub(super) fn sign<H: HashKind>(
    ctx: &Context<'_>,
    url: &[u8],
    nonce: &[u8],
    options: &[&[u8]],
    changes: &[Update<'_, H>],
) -> Result<Vec<u8>> {
    let url = transfer::anonymize(url);
    if url.iter().any(u8::is_ascii_control) || options.iter().any(|s| s.iter().any(|b| matches!(b, 0 | b'\n' | b'\r')))
    {
        return Err(Error::invalid("invalid push certificate header"));
    }
    let (id, key) = signature::push_key(ctx)?;
    if id.is_empty() || id.iter().any(u8::is_ascii_control) {
        return Err(Error::invalid("invalid push certificate identity"));
    }
    let mut body = b"certificate version 0.1\npusher ".to_vec();
    body.extend_from_slice(&id);
    body.push(b' ');
    body.extend_from_slice(fori_repo::parse_date("")?.as_bytes());
    body.push(b'\n');
    for (name, value) in [(b"pushee ".as_slice(), url.as_ref()), (b"nonce ", nonce)] {
        if !value.is_empty() {
            body.extend_from_slice(name);
            body.extend_from_slice(value);
            body.push(b'\n');
        }
    }
    for option in options {
        body.extend_from_slice(b"push-option ");
        body.extend_from_slice(option);
        body.push(b'\n');
    }
    body.push(b'\n');
    for change in changes {
        body.extend_from_slice(change.old.hex().as_bytes());
        body.push(b' ');
        body.extend_from_slice(change.new.hex().as_bytes());
        body.push(b' ');
        body.extend_from_slice(change.name);
        body.push(b'\n');
    }
    let armor = signature::sign(ctx, &body, Some(&key)).map_err(|error| match error.reason() {
        fori_core::Reason::Invalid(message) if message.trim().is_empty() => {
            Error::invalid("failed to sign the push certificate")
        }
        _ => error,
    })?;
    if ![
        b"-----BEGIN PGP SIGNATURE-----\n".as_slice(),
        b"-----BEGIN SSH SIGNATURE-----\n",
        b"-----BEGIN SIGNED MESSAGE-----\n",
    ]
    .iter()
    .any(|prefix| armor.starts_with(prefix))
    {
        return Err(Error::invalid("invalid push certificate signature"));
    }
    body.extend_from_slice(&armor);
    Ok(body)
}

#[test]
fn challenge_must_be_a_single_bounded_token() {
    assert!(nonce(b"123-az./+=_").is_ok());
    assert!(nonce(&[b'x'; 255]).is_ok());
    assert!(nonce(&[b'x'; 256]).is_err());
    assert!(nonce(b"abc\npush-option extra").is_err());
}
