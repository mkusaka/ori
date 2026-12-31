use fori_core::{Error, Result};
use std::{env, os::unix::ffi::OsStrExt};

#[derive(Clone, Debug, PartialEq)]
pub struct Tls {
    pub verify: bool,
    pub http2: bool,
    pub(crate) minimum: u8,
    pub(crate) paths: [Vec<u8>; 4],
}
impl Default for Tls {
    fn default() -> Self {
        Self { verify: true, http2: false, minimum: 12, paths: Default::default() }
    }
}

impl Tls {
    pub fn transport(&self, original: bool) -> ([u8; 2], [&[u8]; 4]) {
        let mut paths = self.paths.each_ref().map(Vec::as_slice);
        if !original {
            paths[2..].fill(&[]);
        }
        ([u8::from(self.verify || !original), self.minimum], paths)
    }

    /// Apply a URL-selected key. The command parses sslVerify with its normal boolean parser.
    pub fn set(&mut self, name: &[u8], value: Option<&[u8]>) -> Result<()> {
        let get = || value.ok_or_else(|| Error::invalid("TLS setting needs a value"));
        let index = match name {
            b"sslcainfo" => 0,
            b"sslcapath" => 1,
            b"sslcert" => 2,
            b"sslkey" => 3,
            b"sslversion" => {
                self.minimum = match get()? {
                    b"" | b"tlsv1.2" => 12,
                    b"tlsv1.3" => 13,
                    _ => return Err(Error::unsupported("http.sslVersion (expected tlsv1.2 or tlsv1.3)")),
                };
                return Ok(());
            }
            _ => return Err(Error::unsupported(format!("http.{}", String::from_utf8_lossy(name)))),
        };
        let path = get()?;
        if path.is_empty() || path.len() > 65536 || path.contains(&0) || path.starts_with(b"~") {
            return Err(Error::unsupported(format!("http.{} path", String::from_utf8_lossy(name))));
        }
        self.paths[index] = path.to_vec();
        Ok(())
    }

    pub fn environment(&mut self) -> Result<()> {
        self.apply_env(env::vars_os())
    }

    fn apply_env(&mut self, vars: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>) -> Result<()> {
        for (key, value) in vars {
            let name = match key.as_bytes() {
                b"GIT_SSL_NO_VERIFY" => {
                    self.verify = false;
                    continue;
                }
                b"GIT_SSL_CAINFO" => b"sslcainfo".as_slice(),
                b"GIT_SSL_CAPATH" => b"sslcapath",
                b"GIT_SSL_CERT" => b"sslcert",
                b"GIT_SSL_KEY" => b"sslkey",
                b"GIT_SSL_VERSION" => b"sslversion",
                b"GIT_SSL_CERT_TYPE" | b"GIT_SSL_KEY_TYPE" if value.as_bytes().eq_ignore_ascii_case(b"PEM") => continue,
                k if k.starts_with(b"GIT_SSL_") || k.starts_with(b"GIT_PROXY_SSL_") => {
                    return Err(Error::unsupported(key.to_string_lossy().into_owned()));
                }
                _ => continue,
            };
            self.set(name, Some(value.as_bytes()))?;
        }
        if self.paths[2].is_empty() && !self.paths[3].is_empty() {
            return Err(Error::invalid("http.sslKey requires http.sslCert"));
        }
        Ok(())
    }
}

#[test]
fn overrides_and_redirect_policy() -> Result<()> {
    let mut tls = Tls::default();
    assert!(tls.verify);
    tls.set(b"sslcainfo", Some(b"configured"))?;
    tls.apply_env([
        ("GIT_SSL_CAINFO".into(), "override".into()),
        ("GIT_SSL_CAPATH".into(), "roots".into()),
        ("GIT_SSL_CERT".into(), "chain".into()),
        ("GIT_SSL_KEY".into(), "key".into()),
        ("GIT_SSL_NO_VERIFY".into(), "0".into()),
    ])?;
    assert_eq!(tls.transport(true), ([0, 12], [b"override".as_slice(), b"roots", b"chain", b"key"]));
    assert_eq!(tls.transport(false), ([1, 12], [b"override".as_slice(), b"roots", b"", b""]));
    for key in ["GIT_SSL_CERT_TYPE", "GIT_SSL_KEY_TYPE"] {
        tls.apply_env([(key.into(), "pem".into())])?;
        assert!(tls.apply_env([(key.into(), "DER".into())]).is_err_and(|e| e.to_string().contains(key)));
    }
    for key in ["GIT_SSL_CIPHER_LIST", "GIT_PROXY_SSL_CERT"] {
        assert!(tls.apply_env([(key.into(), "ignored".into())]).is_err_and(|e| e.to_string().contains(key)));
    }
    Ok(())
}
