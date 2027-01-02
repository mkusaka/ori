use super::{Error, RefName, Result, unsupported};

#[derive(Clone, Copy)]
pub(super) enum Reset {
    Original,
    Found,
}

impl Reset {
    pub(super) fn option(arg: &[u8]) -> Result<Option<Self>> {
        if arg == b"--reset-when-found" {
            return Ok(Some(Self::Original));
        }
        arg.strip_prefix(b"--reset-when-found=").map(Self::parse).transpose()
    }

    pub(super) fn parse(value: &[u8]) -> Result<Self> {
        match value {
            b"original" => Ok(Self::Original),
            b"found" => Ok(Self::Found),
            _ => Err(Error::invalid(format!(
                "invalid value for '--reset-when-found': '{}'",
                String::from_utf8_lossy(value)
            ))),
        }
    }

    pub(super) fn contents(self) -> &'static [u8] {
        match self {
            Self::Original => b"original\n",
            Self::Found => b"found\n",
        }
    }
}

pub(super) struct Session<'a> {
    pub bad: &'a str,
    pub good: &'a str,
    pub first_parent: bool,
    pub no_checkout: bool,
    pub reset: Option<Reset>,
    pub write_terms: bool,
    pub revisions: Vec<&'a [u8]>,
    pub paths: usize,
}

impl<'a> Session<'a> {
    pub(super) fn parse(
        command: &[u8],
        args: &[&'a [u8]],
        terms: &'a [u8],
        mut revision: impl FnMut(&[u8]) -> Result<bool>,
    ) -> Result<Self> {
        let mut session = Self {
            bad: "bad",
            good: "good",
            first_parent: false,
            no_checkout: false,
            reset: None,
            write_terms: false,
            revisions: Vec::new(),
            paths: args.len(),
        };
        if command == b"start" {
            let mut iter = args.iter().copied().enumerate();
            while let Some((i, arg)) = iter.next() {
                match arg {
                    b"--no-checkout" => session.no_checkout = true,
                    b"--first-parent" => session.first_parent = true,
                    _ if arg == b"--reset-when-found" || arg.starts_with(b"--reset-when-found=") => {
                        session.reset = Reset::option(arg)?;
                    }
                    b"--" => {
                        session.paths = i;
                        break;
                    }
                    _ if [b"--term-good".as_slice(), b"--term-bad", b"--term-old", b"--term-new"]
                        .iter()
                        .any(|term| arg == *term || arg.strip_prefix(*term).is_some_and(|s| s.starts_with(b"="))) =>
                    {
                        let mut option = arg.splitn(2, |&b| b == b'=');
                        let key = option.next();
                        let value = option
                            .next()
                            .or_else(|| iter.next().map(|(_, arg)| arg))
                            .ok_or_else(|| Error::invalid("'' is not a valid term"))?;
                        let term = std::str::from_utf8(value).map_err(|_| unsupported())?;
                        match key {
                            Some(b"--term-bad" | b"--term-new") => session.bad = term,
                            Some(b"--term-good" | b"--term-old") => session.good = term,
                            _ => return Err(unsupported()),
                        }
                        session.write_terms = true;
                    }
                    _ if arg.starts_with(b"--") => {
                        return Err(Error::invalid(format!("unrecognized option: '{}'", String::from_utf8_lossy(arg))));
                    }
                    _ if revision(arg)? => session.revisions.push(arg),
                    _ => {
                        session.paths = i;
                        break;
                    }
                }
            }
            session.write_terms |= !session.revisions.is_empty();
        } else {
            if !terms.is_empty() {
                let mut lines = std::str::from_utf8(terms).map_err(|_| unsupported())?.lines();
                session.bad = lines.next().ok_or_else(unsupported)?;
                session.good = lines.next().ok_or_else(unsupported)?;
                if lines.next().is_some() {
                    return Err(unsupported());
                }
            } else if matches!(command, b"new" | b"old") {
                session.bad = "new";
                session.good = "old";
            }
            if command != session.bad.as_bytes()
                && command != session.good.as_bytes()
                && !matches!(command, b"next" | b"skip")
            {
                return Err(Error::invalid(format!(
                    "Invalid command: you're currently in a {}/{} bisect",
                    session.bad, session.good
                )));
            }
            session.write_terms = terms.is_empty() && !matches!(command, b"next" | b"skip");
            session.revisions.extend_from_slice(args);
        }
        session.validate()?;
        Ok(session)
    }

    fn validate(&self) -> Result<()> {
        if self.bad == self.good || matches!(self.bad, "good" | "old") || matches!(self.good, "bad" | "new") {
            return Err(unsupported());
        }
        for term in [self.bad, self.good] {
            if matches!(
                term,
                "help"
                    | "start"
                    | "skip"
                    | "next"
                    | "reset"
                    | "visualize"
                    | "view"
                    | "replay"
                    | "log"
                    | "run"
                    | "terms"
            ) || term.contains(['\'', '!'])
            {
                return Err(unsupported());
            }
            RefName::new(format!("refs/bisect/{term}").as_bytes())
                .map_err(|_| Error::invalid(format!("'{term}' is not a valid term")))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::Session;

    #[test]
    fn custom_terms_round_trip() {
        let s = Session::parse(
            b"start",
            &[b"--term-old", b"broken", b"--term-new=fixed", b"--first-parent", b"HEAD"],
            b"",
            |_| Ok(true),
        )
        .unwrap();
        assert!(s.first_parent && s.write_terms);
        assert_eq!(s.revisions, [b"HEAD".as_slice()]);
        let resumed = Session::parse(b"fixed", &[], b"fixed\nbroken\n", |_| Ok(false)).unwrap();
        assert_eq!((s.bad, s.good), (resumed.bad, resumed.good));
        assert!(!resumed.write_terms);
    }

    #[test]
    fn revisions_end_at_first_path() {
        let args = [b"HEAD".as_slice(), b"-directory", b"--first-parent"];
        let session = Session::parse(b"start", &args, b"", |arg| Ok(arg == b"HEAD")).unwrap();
        assert_eq!(session.revisions, [b"HEAD"]);
        assert_eq!(session.paths, 1);
        assert!(!session.first_parent);
    }

    #[test]
    fn reject_ambiguous_terms() {
        for pair in [b"skip\nold\n".as_slice(), b"good\nbad\n", b"yes\nyes\n", b"a..b\nold\n"] {
            assert!(Session::parse(b"next", &[], pair, |_| Ok(false)).is_err());
        }
        assert!(Session::parse(b"new", &[], b"bad\ngood\n", |_| Ok(false)).is_err());
    }
}
