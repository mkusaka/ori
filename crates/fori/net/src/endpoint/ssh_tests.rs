use super::*;

#[test]
fn plain_authorities_and_home_paths_keep_their_storage() -> Result<()> {
    for name in [b"loopback".as_slice(), b"a@b@host", b"user@::1", b"user@\xffhost", b"u:x@host"] {
        let authority = OsStr::from_bytes(name).to_owned();
        let path = decode(b"/~me/a%20path/%ff")?;
        let host_ptr = authority.as_bytes().as_ptr();
        let path_ptr = path.as_bytes().as_ptr();
        let Endpoint::Ssh { host, port, path } = ssh_target(authority, path)? else { panic!() };
        assert_eq!(host.as_bytes(), name);
        assert_eq!(host.as_bytes().as_ptr(), host_ptr);
        assert_eq!(port, None);
        assert_eq!(path.as_bytes(), b"~me/a path/\xff");
        assert_eq!(path.as_bytes().as_ptr(), path_ptr);
    }
    Ok(())
}

#[test]
fn literal_runs_around_escapes_preserve_invalid_sequences() -> Result<()> {
    for n in [0, 1, 15, 16, 31, 32, 63, 64, 128] {
        let run = vec![b'x'; n];
        for (encoded, expected) in [
            (b"%%25%aF%".as_slice(), b"%%\xaf%".as_slice()),
            (b"%g1%2G%2", b"%g1%2G%2"),
            (b"%252f%23+%2B", b"%2f#++"),
            (b"\xff%80/", b"\xff\x80/"),
        ] {
            let bytes = [run.as_slice(), encoded, &run].concat();
            assert_eq!(decode(&bytes)?.as_bytes(), [run.as_slice(), expected, &run].concat());
        }
        for bad in [b"%00".as_slice(), b"\0", b"%\0a", b"%%00"] {
            assert!(decode(&[run.as_slice(), bad, &run].concat()).is_err());
        }
    }
    Ok(())
}

#[test]
fn decoded_delimiters_still_select_the_right_host_and_port() -> Result<()> {
    for (url, host, port, path) in [
        (b"ssh://a%40b%3A0022/%7eme".as_slice(), b"a@b".as_slice(), Some("0022"), b"~me".as_slice()),
        (b"git+ssh://a%40%5B%3A%3A1%5D:9/%25", b"a@::1", Some("9"), b"/%"),
        (b"ssh+git://a%3Ab@host:/a%2fb", b"a:b@host", None, b"/a/b"),
        (b"a@[::1]:%7eme", b"a@::1", None, b"%7eme"),
        (b"ssh://user@a:b:c/%ff", b"user@a:b:c", None, b"/\xff"),
    ] {
        let Endpoint::Ssh { host: actual, port: number, path: repo } = Endpoint::parse(url)? else { panic!() };
        assert_eq!(actual.as_bytes(), host);
        assert_eq!(number.as_deref(), port);
        assert_eq!(repo.as_bytes(), path);
    }
    for bad in [b"ssh://user@x%5Bbad%5D/path".as_slice(), b"ssh://h%3A65536/path", b"ssh://h%00/path", b"ssh://h/a%00b"]
    {
        assert!(Endpoint::parse(bad).is_err());
    }
    Ok(())
}
