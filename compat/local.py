"""What belongs to one machine and not to the repository.

ORI_WORK/withheld can have more lines for data files of the harnesses, at the same path as here: rules and cases that
are not published. added() gives them. Without that directory nothing is added; who uses it says so in the output.

clean() takes the paths and names of the machine out of records, before they are kept in the repository. Both manifests and
all records have /ori where the checkout was.
"""
import getpass, os, re, tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
WORK = Path(os.environ.get("ORI_WORK", ROOT / ".work"))
WITHHELD = WORK / "withheld"


def added(path):
    """The local lines for a file, named by its path in the repository."""
    file = WITHHELD / path
    return file.read_text() if file.is_file() else ""


def names():
    """(what the machine has, what is written instead), the longest first."""
    checkouts = {str(p) for base in (ROOT, WORK.absolute().parent, WORK.resolve().parent) for p in (base, base.resolve())} - {"/", "/ori"}
    # A worktree below .work of another checkout belongs to that one.
    checkouts |= {c.split("/.work/")[0] for c in checkouts if "/.work/" in c}
    pairs = {c: "/ori" for c in checkouts}
    home, user, host = str(Path.home()), getpass.getuser(), os.uname().nodename
    if len(home) > 1:
        pairs.setdefault(home, "/home/user")
    if folder := re.match(r"(?:/private)?(/var/folders/[^/]+/[^/]+)", tempfile.gettempdir()):
        pairs[folder[1]] = "/var/folders/ab/" + "x" * 30
    found = sorted(pairs.items(), key=lambda pair: -len(pair[0]))
    # The same paths as Perl quotes them, and as the name of a remote.
    found += [(re.sub(r"(\W)", r"\\\1", a), re.sub(r"(\W)", r"\\\1", b)) for a, b in found]
    found += [(re.sub(r"\W+", "-", a.strip("/")), re.sub(r"\W+", "-", b.strip("/"))) for a, b in found if a.startswith("/") and b == "/ori"]
    found += [(host, "host"), (host.split(".")[0], "host")]
    if len(user) > 5:  # not a word that the records have anyway
        found.append((user, "user"))
    return found


def clean(data):
    for a, b in names():
        data = data.replace(a.encode(), b.encode())
    return data
