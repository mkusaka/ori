use std::ffi::OsString;
use std::io::{self, Read};

use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs, ParsedOption};

pub(super) const USAGE: &str = "usage: git am [<options>] [(<mbox>|<Maildir>)...]";
const HELP: &str = "usage: git am [<options>] [(<mbox> | <Maildir>)...]\n   or: git am [<options>] (--continue | --skip | --abort)\n\n    -i, --[no-]interactive\n                          run interactively\n    -n, --no-verify       bypass pre-applypatch and applypatch-msg hooks\n        --verify          opposite of --no-verify\n    -3, --[no-]3way       allow fall back on 3way merging if needed\n    -q, --[no-]quiet      be quiet\n    -s, --[no-]signoff    add a Signed-off-by trailer to the commit message\n    -u, --[no-]utf8       recode into utf8 (default)\n    -k, --[no-]keep       pass -k flag to git-mailinfo\n        --[no-]keep-non-patch pass -b flag to git-mailinfo\n    -m, --[no-]message-id pass -m flag to git-mailinfo\n        --[no-]keep-cr    pass --keep-cr flag to git-mailsplit for mbox format\n    -c, --[no-]scissors   strip everything before a scissors line\n        --quoted-cr <action>\n                          pass it through git-mailinfo\n        --[no-]whitespace <action>\n                          pass it through git-apply\n        --[no-]ignore-space-change\n                          pass it through git-apply\n        --[no-]ignore-whitespace\n                          pass it through git-apply\n        --[no-]directory <root>\n                          pass it through git-apply\n        --[no-]exclude <path> pass it through git-apply\n        --[no-]include <path> pass it through git-apply\n    -C <n>                pass it through git-apply\n    -p <num>              pass it through git-apply\n        --[no-]patch-format <format>\n                          format the patch(es) are in\n        --[no-]reject      pass it through git-apply\n        --[no-]resolvemsg ... override error message when patch failure occurs\n        --continue         continue applying patches after resolving a conflict\n    -r, --resolved        synonyms for --continue\n        --skip            skip the current patch\n        --abort           restore the original branch and abort the patching operation\n        --quit            abort the patching operation but keep HEAD where it is\n        --show-current-patch[=(diff|raw)]\n                          show the patch being applied\n        --retry           try to apply current patch again\n        --allow-empty     record the empty patch as an empty commit\n        --[no-]committer-date-is-author-date\n                          lie about committer date\n        --[no-]ignore-date use current timestamp for author date\n        --[no-]rerere-autoupdate\n                          update the index with reused conflict resolution if possible\n    -S, --[no-]gpg-sign[=<key-id>]\n                          GPG-sign commits\n        --empty (stop|drop|keep)\n                          how to handle empty patches\n\n";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(
        Some('3'),
        "3way",
        false,
        "try a three-way merge if the patch does not apply",
    ),
    Opt::boolean(Some('s'), "signoff", false, "add a Signed-off-by trailer"),
    Opt::boolean(Some('q'), "quiet", false, "be quiet"),
    Opt::boolean(Some('k'), "keep", false, "pass -k flag to git mailinfo"),
    Opt::boolean(
        None,
        "keep-non-patch",
        false,
        "pass -b flag to git mailinfo",
    ),
    Opt::boolean(
        None,
        "committer-date-is-author-date",
        false,
        "use the author date as the committer date",
    ),
    Opt::boolean(
        None,
        "ignore-date",
        false,
        "use the current date for the author date",
    ),
    Opt::boolean(
        None,
        "no-verify",
        false,
        "bypass the pre-applypatch and applypatch-msg hooks",
    ),
    Opt::boolean(
        None,
        "continue",
        false,
        "continue applying patches after resolving a conflict",
    ),
    Opt::boolean(None, "skip", false, "skip the current patch"),
    Opt::boolean(None, "abort", false, "abort the patching session"),
    Opt::boolean(
        None,
        "show-current-patch",
        false,
        "show the patch being applied",
    ),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(HELP.to_owned()));
    }
    if parsed.is_set("continue")
        || parsed.is_set("skip")
        || parsed.is_set("abort")
        || parsed.is_set("show-current-patch")
    {
        return Err(Error::fatal("no am session in progress"));
    }
    let mut input = Vec::new();
    if parsed.arguments.is_empty() {
        io::stdin().read_to_end(&mut input)?;
    } else {
        for path in &parsed.arguments {
            input.extend_from_slice(&std::fs::read(path)?);
        }
    }
    let messages = split_messages(&input);
    if messages.is_empty() {
        return Err(Error::fatal("could not parse patch"));
    }
    for raw in messages {
        let mail = parse_mail(raw);
        if mail.patch.is_empty() {
            return Err(Error::fatal("Patch is empty."));
        }
        if let Err(error) = super::apply::apply_patch(ParsedArgs::default(), &mail.patch) {
            if !parsed.is_set("3way") || !super::apply::patch_already_applied(&mail.patch)? {
                return Err(error);
            }
            continue;
        }
        let add = ParsedArgs {
            arguments: vec![OsString::from(".")],
            ..ParsedArgs::default()
        };
        super::add::run(add)?;
        let subject = mail.subject;
        let mut message = subject.clone();
        let body = mail.message.trim_ascii();
        if !body.is_empty() {
            message.extend_from_slice(b"\n\n");
            message.extend_from_slice(body);
        }
        if !message.ends_with(b"\n") {
            message.push(b'\n');
        }
        if parsed.is_set("signoff") {
            let config = ori_core::config::Config::read_all(None)?;
            if let Some(identity) = config.value("user.name").zip(config.value("user.email")) {
                if !message.ends_with(b"\n") {
                    message.push(b'\n');
                }
                message.extend_from_slice(
                    format!("\nSigned-off-by: {} <{}>\n", identity.0, identity.1).as_bytes(),
                );
            }
        }
        let mut commit_args = ParsedArgs::default();
        commit_args.options.push(option(
            "message",
            Some(OsString::from(
                String::from_utf8_lossy(&message).into_owned(),
            )),
        ));
        commit_args.options.push(option("quiet", None));
        commit_args.options.push(option("no-verify", None));
        if !mail.author.is_empty() {
            commit_args
                .options
                .push(option("author", Some(OsString::from(mail.author))));
        }
        if !parsed.is_set("ignore-date") && !mail.date.is_empty() {
            commit_args
                .options
                .push(option("date", Some(OsString::from(mail.date))));
        }
        super::commit::run(commit_args)?;
        if !parsed.is_set("quiet") {
            println!("Applying: {}", String::from_utf8_lossy(&subject));
        }
    }
    Ok(())
}

fn option(name: &str, value: Option<OsString>) -> ParsedOption {
    ParsedOption {
        name: name.to_owned(),
        value,
        negated: false,
    }
}

struct Mail {
    author: String,
    date: String,
    subject: Vec<u8>,
    message: Vec<u8>,
    patch: Vec<u8>,
}
fn split_messages(input: &[u8]) -> Vec<&[u8]> {
    let mut starts = input
        .windows(5)
        .enumerate()
        .filter_map(|(at, window)| {
            (window == b"From " && (at == 0 || input[at - 1] == b'\n')).then_some(at)
        })
        .collect::<Vec<_>>();
    if starts.is_empty() {
        return if input.is_empty() {
            Vec::new()
        } else {
            vec![input]
        };
    }
    starts.push(input.len());
    starts.windows(2).map(|w| &input[w[0]..w[1]]).collect()
}
fn parse_mail(raw: &[u8]) -> Mail {
    let lines = raw.split_inclusive(|b| *b == b'\n').collect::<Vec<_>>();
    let mut headers = Vec::<(Vec<u8>, Vec<u8>)>::new();
    let mut body_at = lines.len();
    let mut current: Option<usize> = None;
    for (i, line) in lines.iter().enumerate() {
        let line = line
            .strip_suffix(b"\n")
            .unwrap_or(line)
            .strip_suffix(b"\r")
            .unwrap_or(line.strip_suffix(b"\n").unwrap_or(line));
        if i == 0 && line.starts_with(b"From ") {
            continue;
        }
        if line.is_empty() {
            body_at = i + 1;
            break;
        }
        if (line.starts_with(b" ") || line.starts_with(b"\t"))
            && let Some(index) = current
        {
            headers[index].1.extend_from_slice(line.trim_ascii());
        } else if let Some(colon) = line.iter().position(|b| *b == b':') {
            headers.push((
                line[..colon].to_ascii_lowercase(),
                line[colon + 1..]
                    .iter()
                    .copied()
                    .skip_while(|b| b.is_ascii_whitespace())
                    .collect(),
            ));
            current = Some(headers.len() - 1);
        }
    }
    let get = |key: &[u8]| {
        headers
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_slice())
            .unwrap_or_default()
    };
    let from = String::from_utf8_lossy(get(b"from")).into_owned();
    let author = if from.contains('<') {
        from
    } else {
        String::new()
    };
    let date = String::from_utf8_lossy(get(b"date")).into_owned();
    let mut subject = get(b"subject").to_vec();
    if subject.starts_with(b"[PATCH")
        && let Some(end) = subject.iter().position(|b| *b == b']')
    {
        subject.drain(..=end);
        while subject.first().is_some_and(u8::is_ascii_whitespace) {
            subject.remove(0);
        }
    }
    let body = lines[body_at..].concat();
    let patch_at = body
        .windows(11)
        .position(|w| w == b"diff --git ")
        .or_else(|| body.windows(7).position(|w| w == b"Index: "));
    let (message, patch) = if let Some(at) = patch_at {
        (body[..at].to_vec(), body[at..].to_vec())
    } else {
        (body, Vec::new())
    };
    let mut message = message;
    if message.windows(4).any(|w| w == b"---\n")
        && let Some(at) = message.windows(4).position(|w| w == b"---\n")
    {
        message.truncate(at);
    }
    while message.last().is_some_and(u8::is_ascii_whitespace) {
        message.pop();
    }
    message.extend_from_slice(b"\n");
    Mail {
        author,
        date,
        subject,
        message,
        patch,
    }
}
