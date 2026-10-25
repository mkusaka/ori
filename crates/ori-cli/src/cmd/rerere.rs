use ori_core::config::{Config, is_true};
use ori_core::repo::Repository;
use ori_core::worktree::os_bytes;
use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};

pub(super) const USAGE: &str =
    "usage: git rerere [clear | forget <pathspec>... | diff | status | remaining | gc]";
const HELP: &str = "usage: git rerere [clear | forget <pathspec>... | diff | status | remaining | gc]\n\n    --[no-]rerere-autoupdate\n                          register clean resolutions in index\n\n";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(
        None,
        "rerere-autoupdate",
        true,
        "register clean resolutions in index",
    ),
];

pub fn run(args: ParsedArgs) -> Result<()> {
    let repo = Repository::discover()?;
    if args.is_set("help") {
        print!("{HELP}");
        return Ok(());
    }
    let operation = args
        .arguments
        .first()
        .map(|arg| arg.to_string_lossy().into_owned());
    match operation.as_deref() {
        Some("clear") => return ori_core::rerere::clear(&repo),
        Some("forget") => {
            if args.arguments.len() < 2 {
                return Err(Error::Usage(format!("{USAGE}\n")));
            }
            let paths = args.arguments[1..]
                .iter()
                .map(|path| os_bytes(path).to_vec())
                .collect::<Vec<_>>();
            return ori_core::rerere::forget(&repo, &paths);
        }
        Some("status") | Some("remaining") => {
            for path in ori_core::rerere::status(&repo)? {
                println!("{}", String::from_utf8_lossy(&path));
            }
            return Ok(());
        }
        Some("gc") | Some("diff") => return Ok(()),
        Some(command) => {
            return Err(Error::Usage(format!(
                "{USAGE}\nunknown operation: {command}\n"
            )));
        }
        None => {}
    }

    for path in ori_core::rerere::record_resolutions(&repo)? {
        eprintln!(
            "Recorded resolution for '{}'.",
            String::from_utf8_lossy(&path)
        );
    }
    let config = Config::read_all(Some(&repo))?;
    let autoupdate = args
        .boolean("rerere-autoupdate")
        .unwrap_or_else(|| config.value("rerere.autoupdate").is_some_and(is_true));
    for path in ori_core::rerere::handle_conflicts(&repo, autoupdate)? {
        eprintln!("Recorded preimage for '{}'", String::from_utf8_lossy(&path));
    }
    Ok(())
}
