use rustls::{
    ClientConfig, DigitallySignedStruct, Error, RootCertStore, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{self, WebPkiSupportedAlgorithms},
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime, pem::PemObject},
};
use std::{io, path::Path, sync::Arc};

// An explicit opt-out skips identity checks, not proof of key possession.
#[derive(Debug)]
struct Unverified(WebPkiSupportedAlgorithms);
impl ServerCertVerifier for Unverified {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        crypto::verify_tls12_signature(message, cert, signature, &self.0)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        crypto::verify_tls13_signature(message, cert, signature, &self.0)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_schemes()
    }
}

fn certificates(path: &Path) -> io::Result<Vec<CertificateDer<'static>>> {
    CertificateDer::pem_file_iter(path).map_err(io::Error::other)?.collect::<Result<_, _>>().map_err(io::Error::other)
}

pub(super) fn client(verify: bool, minimum: u8, [ca, dir, cert, key]: [&Path; 4]) -> io::Result<ClientConfig> {
    // The selected ring provider does not offer post-quantum key exchange.
    #[expect(deprecated, reason = "ring is the required provider")]
    let provider = Arc::new(crypto::ring::default_provider());
    let only13 = [&rustls::version::TLS13];
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(match minimum {
            12 => rustls::DEFAULT_VERSIONS,
            13 => &only13,
            _ => return Err(io::Error::other("invalid TLS minimum")),
        })
        .map_err(io::Error::other)?;
    let present = |p: &Path| !p.as_os_str().is_empty();
    let builder = if !verify {
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Unverified(provider.signature_verification_algorithms)))
    } else if present(ca) || present(dir) {
        let mut roots = RootCertStore::empty();
        if present(ca) {
            for root in certificates(ca)? {
                roots.add(root).map_err(io::Error::other)?;
            }
            if roots.is_empty() {
                return Err(io::Error::other("empty CA file"));
            }
        }
        if present(dir) {
            for entry in std::fs::read_dir(dir)? {
                let path = entry?.path();
                if path.is_file() {
                    for root in certificates(&path)? {
                        roots.add(root).map_err(io::Error::other)?;
                    }
                }
            }
        }
        if roots.is_empty() {
            return Err(io::Error::other("empty CA directory"));
        }
        builder.with_root_certificates(roots)
    } else {
        let verifier = rustls_platform_verifier::Verifier::new(provider).map_err(io::Error::other)?;
        builder.dangerous().with_custom_certificate_verifier(Arc::new(verifier))
    };
    if present(cert) {
        let key = PrivateKeyDer::from_pem_file(if present(key) { key } else { cert }).map_err(io::Error::other)?;
        builder.with_client_auth_cert(certificates(cert)?, key).map_err(io::Error::other)
    } else if present(key) {
        Err(io::Error::other("client key without certificate"))
    } else {
        Ok(builder.with_no_client_auth())
    }
}
