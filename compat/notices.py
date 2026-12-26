#!/usr/bin/env python3
"""Collects the copyright and licence notices of the upstream sources that ori is ported from.

usage: notices.py UPSTREAM_REPOSITORY >NOTICES

Reads the comments of v2.98.0 that speak of a copyright, a licence or an author. Only parts that
are not ported at all are left out: Windows, the tests, contrib and the separate programs.
"""
import collections, re, subprocess, sys
from pathlib import Path

TAG = "v2.98.0"
LEFT_OUT = re.compile(r"(t|contrib|git-gui|gitk-git|Documentation|po|perl/FromCPAN|ci|sha1collisiondetection)/"
                      r"|compat/(mingw|win32|vcbuild|nedmalloc|terminal-)|.*win32.*")


def git(*args):
    return subprocess.run(["git", "-C", sys.argv[1], *args], check=True, capture_output=True).stdout


def comments(name, text):
    if name.endswith((".c", ".h")):
        for block in re.findall(r"/\*.*?\*/|(?:^[ \t]*//.*\n)+", text, re.S | re.M):
            yield [re.sub(r"^\s*(/\*+|\*+/|\*|//)?\s?|\s*\*+/\s*$", "", l).rstrip() for l in block.splitlines()]
    else:
        for block in re.findall(r"(?:^#.*\n)+", text, re.M):
            yield [re.sub(r"^#+!?\s?", "", l).rstrip() for l in block.splitlines() if not l.startswith("#!")]


modules = {}
for line in (Path(__file__).parents[1] / "docs/porting-map.tsv").read_text().splitlines():
    if not line.startswith("#") and line.count("\t") >= 1:
        modules[line.split("\t")[0]] = line.split("\t")[1]

notices = collections.defaultdict(list)
for name in git("ls-tree", "-r", "--name-only", TAG).decode().splitlines():
    if LEFT_OUT.match(name) or not name.endswith((".c", ".h", ".sh", ".perl", ".pm", ".py")):
        continue
    text = git("show", f"{TAG}:{name}").decode(errors="replace")
    found = [c for c in comments(name, text)
             if re.search(r"copyright|\blicen[sc]ed? |public domain|\(c\) ?\d{4}", "\n".join(c), re.I | re.M)
             or re.search(r"\bWritten by [A-Z]", "\n".join(c))]
    for lines in found:
        while lines and not lines[0]:
            lines.pop(0)
        while lines and not lines[-1]:
            lines.pop()
        notices["\n".join(lines)].append(name)

print(f"""Notices of the sources that ori is ported from
==============================================

ori is a port of Git {TAG[1:]} (https://git-scm.com). It is distributed under the
GNU General Public License, version 2; see LICENSE. The authors of Git keep the
copyright of what was ported; Git's history names them all.

Git puts this note before the licence:

   Note that the only valid version of the GPL as far as this project
   is concerned is _this_ particular version of the license (ie v2, not
   v2.2 or v3.x or whatever), unless explicitly otherwise stated.

   HOWEVER, in order to allow a migration to GPLv3 if that seems like
   a good idea, I also ask that people involved with the project make
   their preferences known. In particular, if you trust me to make that
   decision, you might note so in your copyright message, ie something
   like

          This file is licensed under the GPL v2, or a later version
          at the discretion of Linus.

    might avoid issues. But we can also just decide to synchronize and
    contact all copyright holders on record if/when the occasion arises.

                          Linus Torvalds

Some files came to Git with notices of their own. They follow here, each with the
files of Git and, where one corresponds, the module of ori. The LGPL-2.1, which
some of them name, is in LICENSES/LGPL-2.1, and the licence of the reftable
library in LICENSES/reftable. This file is made by compat/notices.py.""")
for text, files in sorted(notices.items(), key=lambda n: n[1]):
    print("\n" + "-" * 78)
    for name in files:
        module = modules.get(name) or modules.get(re.sub(r"\.h$", ".c", name))
        print(name + (f" -> {module}" if module else ""))
    print("\n" + "\n".join(("  " + l).rstrip() for l in text.splitlines()))
