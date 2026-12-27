#!/usr/bin/env python3
"""Controls of the comparison: every kind of difference must be found, and what
is normalised must not be. Uses upstream only."""
import argparse, base64, errno, fnmatch, hashlib, io, itertools, json, os, random, re, shutil, struct, subprocess, sys, tarfile, tempfile, threading, time, zipfile, zlib
from pathlib import Path

import compare, packs, parts, processes, programs, run, snapshot

WORK = Path(os.environ.get("ORI_WORK", Path(__file__).resolve().parents[2] / ".work"))
GIT = WORK / "upstream-install/bin/git"
# A git maintenance in the background would change a repository while its snapshot is taken.
QUIET = {"GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_COUNT": "1", "GIT_CONFIG_KEY_0": "maintenance.auto", "GIT_CONFIG_VALUE_0": "false"}
failures = 0


def check(name, good, shown=""):
    global failures
    failures += not good
    print("ok" if good else "NOT OK", name, "" if good else shown)


class Repository:
    def __init__(self, directory):
        self.top = Path(directory)
        self.trash = self.top / "trash"
        self.trash.mkdir()
        self.env = {"PATH": f"{WORK}/upstream-install/bin:/usr/bin:/bin", "HOME": str(self.top),
                    **QUIET, **{f"GIT_{who}_{key}": value for who in ("AUTHOR", "COMMITTER")
                    for key, value in (("NAME", "A"), ("EMAIL", "a@example.com"), ("DATE", "1112354055 +0200"))}}
        self.sh("""git init -q . && mkdir d && echo a >a && echo b >d/b && ln -s a l && git add . && git commit -qm one &&
                echo c >>a && git commit -qam two && git branch side && git tag -am tag v1 && git gc -q &&
                echo d >>a && git commit -qam three && git update-index --untracked-cache && git status >/dev/null &&
                git worktree add -q ../trash/w side 2>/dev/null; git repack -dq --write-midx""")
        self.snapshots = snapshot.Snapshots(self.trash, snapshot.Store(self.top / "store"), int(time.time()) + 3600, GIT)
        self.snapshots.take()

    def sh(self, script):
        subprocess.run(["sh", "-c", script], cwd=self.trash, env=self.env, check=True)

    def changes(self, script):
        self.sh(script)
        changed, removed, *_ = self.snapshots.take()
        return changed, removed


def flip(file, offset, value=None):
    """Changes one bit."""
    return (f"chmod u+w {file} && python3 -I -c 'import sys; f = open(sys.argv[1], \"r+b\"); d = bytearray(f.read()); "
            f"d[{offset}] ^= {value or 1}; f.seek(0); f.write(d)' {file}")


def states(directory):
    repo = Repository(directory)
    loose = "$(find .git/objects/?? -type f | sort | head -1)"
    for name, script, path in [
        ("a bit of an object name in the index", flip(".git/index", 12 + 40), ".git/index"),
        ("the mode in the index", "git update-index --chmod=+x a", ".git/index"),
        ("the stage in the index", "git update-index --force-remove a && printf '100644 %s 2\\ta\\n' "
         "$(git rev-parse HEAD:a) | git update-index --index-info", ".git/index"),
        ("assume-unchanged in the index", "git reset -q && git update-index --assume-unchanged a", ".git/index"),
        ("skip-worktree in the index", "git update-index --skip-worktree a", ".git/index"),
        ("the version of the index", "git update-index --index-version 4", ".git/index"),
        ("a missing cache tree", "git read-tree HEAD && git update-index --refresh -q; echo n >n && git add n", ".git/index"),
        ("the size in the index", "git reset -q && echo long >>a", "a"),
        ("the untracked cache", "echo u >u && git update-index --untracked-cache && git status >/dev/null", ".git/index"),
        ("a split index", "git update-index --split-index", ".git/index"),
        ("a ref", "git update-ref refs/heads/side HEAD~2", ".git/refs/heads/side"),
        ("a symbolic ref", "git symbolic-ref refs/x refs/heads/side", ".git/refs/x"),
        ("a packed ref", "sed 's/v1$/v2/' .git/packed-refs >sed.new && cat sed.new >.git/packed-refs && rm sed.new", ".git/packed-refs"),
        ("the message of a reflog", "sed '1s/$/x/' .git/logs/HEAD >sed.new && cat sed.new >.git/logs/HEAD && rm sed.new", ".git/logs/HEAD"),
        ("the time of a reflog", "sed '1s/1112354055/1112354056/' .git/logs/HEAD >sed.new && cat sed.new >.git/logs/HEAD && rm sed.new", ".git/logs/HEAD"),
        ("a loose object", "echo loose | git hash-object -w --stdin >/dev/null", ".git/objects/"),
        ("the contents of a loose object", flip(loose, 9), ".git/objects/"),
        ("a pack with other objects", "git repack -adq", ".git/objects/pack/pack-{"),
        ("the configuration", "git config a.b c", ".git/config"),
        ("a state file", "git rev-parse HEAD >.git/MERGE_HEAD", ".git/MERGE_HEAD"),
        ("a lock that is left", ": >.git/index.lock", ".git/index.lock"),
        ("the mode of a file", "chmod +x a", "a"),
        ("the mode of a directory", "chmod 700 d", "d/"),
        ("the target of a link", "ln -sf d l", "l"),
        ("an empty directory", "mkdir empty", "empty/"),
        ("a hard link", "ln a hard", "a"),
        ("the end of a large file", "dd if=/dev/zero of=large bs=1048576 count=5 2>/dev/null; echo 1 >>large", "large"),
        ("a second temporary file with the same contents", "echo x >.merge_file_aaaaaa && echo x >.merge_file_bbbbbb", ".merge_file_{6fcf9dfbd479ed82} 1"),
    ]:
        changed, removed = repo.changes(script)
        check(f"finds {name}", any(c.startswith(path) for c in [*changed, *removed]), str(changed)[:300])
    names = f"{'1' * 40} {'2' * 64}\\n", f"{'3' * 40} {'4' * 64}\\n"
    maps = [state_text(repo, ".git/objects/loose-object-idx", f"printf '# loose-object-idx\\n{''.join(lines)}' >.git/objects/loose-object-idx")
            for lines in (names, names[::-1], (names[0], names[1].replace("4", "5", 1)))]
    check("ignores the order of loose-object-idx, but no line", maps[0] == maps[1] != maps[2], str(maps))
    repo.snapshots.names.add({"1" * 40: "a" * 40})
    maps = [state_text(repo, ".git/objects/loose-object-idx", f"printf '# loose-object-idx\\n{''.join(lines)}' >.git/objects/loose-object-idx")
            for lines in (names, (names[0].replace("2", "6"), names[1]), (names[0], names[1].replace("4", "5", 1)))]
    check("ignores the other name of an object there only if the first one depends on the run", maps[0] == maps[1] != maps[2], str(maps))
    repo.snapshots.names = snapshot.Names()
    repo.sh("rm -f .git/index.lock .git/MERGE_HEAD .git/objects/loose-object-idx")
    repo.snapshots.take()
    changed, _ = repo.changes("git update-index --no-split-index --no-skip-worktree a; git reset -q --hard; sleep 1; "
                              "git update-index --really-refresh")
    before = repo.snapshots.state[".git/index"]
    repo.changes("sleep 1; cp a a.new && mv a.new a && git update-index --refresh")
    check("ignores the times and inodes in the index", repo.snapshots.state[".git/index"] == before)
    for name in "a", "d/b":  # long after the last snapshot, and long after the index was written
        changed, _ = repo.changes(f"sleep 0.2; touch {name}")
        check(f"finds that an index no longer has the times of {name}, which was written without it", ".git/index" in changed, str(changed))
        changed, _ = repo.changes("sleep 0.2")
        check("reads an index again without another result", not changed, str(changed))
    check("a difference between index and file is found when the index is written",
          "stat file-ctime-mtime " in state_text(repo, ".git/index", "sleep 1; touch a; git update-index --assume-unchanged d/b"))
    now = snapshot.Snapshots(repo.trash, snapshot.Store(repo.top / "store"), int(time.time()) - 5, GIT)
    now.take()
    one = subprocess.run(["sh", "-c", "GIT_COMMITTER_DATE= git reset -q HEAD~1 && sleep 2"], cwd=repo.trash, env=repo.env)
    text = now.store.get(now.take()[0][".git/logs/HEAD"].split()[1]).decode()
    check("shows times of the run as <now>", one.returncode == 0 and "> <now> " in text and "1112354055" in text, text)


def vanishing(directory):
    """What a process in the background removes while the snapshot is taken is not there; what cannot be read is shown."""
    for name in "gone", "kept", "secret":
        Path(directory, name).write_text(name)
    Path(directory, "link").symlink_to("kept")
    Path(directory, "secret").chmod(0)
    Path(directory, "closed").mkdir()
    Path(directory, "closed/file").touch()
    Path(directory, "closed").chmod(0o444)
    s = snapshot.Snapshots(directory, snapshot.Store(Path(directory).with_name("store")), 0, GIT)
    walk = s.walk

    def walk_and_remove():
        found = walk()
        for name in "gone", "link":
            assert name in found
            Path(directory, name).unlink()
        return found
    s.walk = walk_and_remove
    lines = s.take()[0]
    check("leaves out what vanishes before it is read", set(lines) == {"kept", "secret", "closed/", "closed/file"} and lines["kept"].startswith("file "), str(lines))
    read = Path.read_bytes

    def lost(path):
        if path.name == "kept":
            raise FileNotFoundError(errno.ENOENT, "No such file or directory")
        return read(path)
    try:
        Path.read_bytes = lost
        kept = snapshot.Snapshots(directory, snapshot.Store(Path(directory).with_name("store")), 0, GIT).take()[0].get("kept", "")
    finally:
        Path.read_bytes = read
    check("shows a file that cannot be found but is there", kept.startswith("unreadable "), kept)
    if os.geteuid():
        check("shows what cannot be read", lines["secret"].startswith("unreadable ") and lines["closed/file"] == "Permission denied", str(lines))
    else:
        print("skipped: root can read everything")


def state_text(repo, path, script):
    repo.changes(script)
    return repo.snapshots.store.get(repo.snapshots.state[path].split()[1]).decode()


def extensions(directory):
    """Where the entries of an index end and where its blocks begin, for the threads that read it."""
    env = {"PATH": "/usr/bin:/bin", "HOME": str(directory), "GIT_CONFIG_NOSYSTEM": "1"}
    for algorithm in "sha1", "sha256":
        def git(*arguments, **more):
            subprocess.run([GIT, "-C", Path(directory, algorithm), *arguments], env=env, check=True, **more)
        Path(directory, algorithm).mkdir()
        git("init", "-q", f"--object-format={algorithm}")
        size = hashlib.new(algorithm).digest_size
        entries = "".join(f"100644 {'1' * 2 * size}\tn{i:05}\n" for i in range(20005)).encode()
        for version in "2", "4":
            git("-c", "index.threads=2", "update-index", "--force-write-index", "--index-version", version, "--index-info", input=entries)
            data = Path(directory, algorithm, ".git/index").read_bytes()
            shown = snapshot.parse_index(data, [], {}).splitlines()
            check(f"finds the end and the blocks of the entries, {algorithm}, version {version}",
                  "EOIE offset valid hash valid" in shown and any(line.startswith("IEOT ") and "WRONG" not in line for line in shown), str(shown[20000:]))
            for what, name, offset, wrong in [
                ("where the entries end", b"EOIE", 11, "EOIE offset WRONG hash valid"), ("the hash of the extensions", b"EOIE", 15, "EOIE offset valid hash WRONG"),
                ("where a block begins", b"IEOT", 15, "at WRONG"), ("the number of entries in a block", b"IEOT", 19, "IEOT ")]:
                other = bytearray(data[:-size])
                other[other.rindex(name) + offset] ^= 1
                other += hashlib.new(algorithm, other).digest()
                now = snapshot.parse_index(bytes(other), [], {}).splitlines()
                different = [b for a, b in zip(shown, now) if a != b]
                check(f"finds a difference in {what}, {algorithm}, version {version}", len(now) == len(shown) and len(different) == 1 and wrong in different[0], str(different))


def object_names(directory):
    """Two repositories whose commits have the times of different seconds."""
    def shown(message, blob="b", now=True, script="", before="0"):
        trash = Path(directory) / "o"
        shutil.rmtree(trash, ignore_errors=True)
        trash.mkdir()
        env = {"PATH": f"{WORK}/upstream-install/bin:/usr/bin:/bin", "HOME": str(directory), **QUIET,
               **{f"GIT_{who}_{key}": value for who in ("AUTHOR", "COMMITTER") for key, value in (("NAME", "A"), ("EMAIL", "a@b"))},
               **({} if now else {"GIT_AUTHOR_DATE": "1112354055 +0200", "GIT_COMMITTER_DATE": "1112354055 +0200"})}
        s = snapshot.Snapshots(trash, snapshot.Store(Path(directory) / "w/store"), int(time.time()) - 1, GIT)
        subprocess.run(["sh", "-c", f"""sleep {before}; git init -q -b main . && echo {blob} >a && git add a && git commit -qm one &&
            git tag -am tag v1 && git commit -q --allow-empty -m '{message}' && git rev-parse HEAD >id && git rev-parse --short v1 >>id &&
            git add id && git commit -qm three && git update-index --add --cacheinfo 160000,$(git rev-parse HEAD~1),link &&
            git commit -qm link; {script}"""], cwd=trash, env=env, check=True)
        out = Path(tempfile.mkdtemp(dir=Path(directory) / "w")) / "run"
        out.mkdir()
        (out / "states.jsonl").write_text(json.dumps(["1", 0, *s.take()]) + "\n")
        (out / "result.json").write_text("{}")
        (out / "tap").write_text("")
        (out / "log.z").write_bytes(zlib.compress(b""))
        run = compare.Run(out, s.store)
        return {k: compare.text(v.split(" | ")[0], s.store) for k, v in run.states[0][2].items() if "/pack-" not in k or "idx" in k}
    first = shown("two")
    for name, same, other in [("loose", {}, {}), ("packed", *[{"script": "git gc -q; git commit-graph write; git multi-pack-index write"}] * 2)]:
        one = first if not same else shown("two", **same)
        two, message, blob = shown("two", before="1.1", **same), shown("TWO", **other), shown("two", blob="c", **other)
        check(f"ignores the time in {name} objects and in the names of all that depend on it", one == two,
              str([(k, one.get(k), two.get(k)) for k in {*one, *two} if one.get(k) != two.get(k)])[:900])
        check(f"finds another message in {name} objects", one != message and one[".git/refs/heads/main" if not same else ".git/packed-refs"]
              != message[".git/refs/heads/main" if not same else ".git/packed-refs"])
        check(f"finds another file in {name} objects", one != blob)
    names = snapshot.Names()
    names.add({"ab" * 20: "cd" * 20})
    same = [names.replace(text.replace("N", "ab" * 20).encode()).decode() for text in ("0052N HEAD", "N", "want N", "52N", "00052N", "ababab1 abababa")]
    check("shows another name of an object also behind the length of a packet, and in no other longer number",
          same == ["0052" + "cd" * 20 + " HEAD", "cd" * 20, "want " + "cd" * 20, "52" + "ab" * 20, "00052" + "ab" * 20, "ababab1 " + ("cd" * 20)[:7]], str(same))
    trace = "\"$(printf 'trace: built-in: git x\\n{}trace: exec: y')\""
    three = [shown("two", now=False, blob=trace.format(more)) for more in
             ("", "trace: resolved executable dir: /x/bin\\n", "trace: resolved executable\\n")]
    ids = [run["id"] for run in three]
    runs = [argparse.Namespace(result={}, states=[["1", 0, {f"objects/{'1' * 2}/{'1' * 38}": v}, [], {}]]) for v in
            ("object a 444 links 1 | x", "object b 444 links 1", "object b 644 links 1", "object a 444 links 1 | y")]
    kinds = [[kind for kind, *_ in compare.compare_states(runs[0], run)] for run in runs]
    check("compares objects by the names of their normal form, but also the modes and bytes", kinds == [[], [], ["state"], ["layout"]], str(kinds))
    check("ignores what only a relocatable build traces, also in the names of objects, and no other line",
          ids[0] == ids[1] != ids[2] and three[0]["a"] != three[1]["a"], str(ids))
    s = snapshot.Snapshots(directory, snapshot.Store(Path(directory) / "w/store"), 1000, GIT)
    s.until = 2000

    def certificate(key="A", time=1500, nonce="1500-" + "0" * 40, to="dst", signed="x"):
        return s.blob(f"certificate version 0.1\npusher SHA256:{key * 43} {time} +0000\npushee {to}\nnonce {nonce}\n\nline\n"
                      f"-----BEGIN SSH SIGNATURE-----\n{signed}\n-----END SSH SIGNATURE-----\n".encode())
    others = [certificate(**c) for c in (dict(key="B", time=1501, signed="y"), dict(nonce="1501-" + "1" * 40), dict(time=500), dict(nonce="500-" + "0" * 40),
                                         dict(nonce="1500-" + "0" * 39), dict(to="x"), dict(signed=""))]
    check("ignores the key, time, signature and a nonce of the run in a push certificate, but nothing else",
          [o == certificate() for o in others] == 2 * [True] + 5 * [False], str(others))
    for name in "file", "link":
        same = [s.blob(f"<<<<<<< .merge_{name}_{x}\n{y}\n".encode()) for x, y in (("a1B2c3", "x"), ("zzzzzz", "x"), ("a1B2c3", "y"), ("a1B2c3d", "x"))]
        check(f"ignores only the random part of .merge_{name}_XXXXXX in a blob", same[0] == same[1] and len({*same}) == 3, str(same))
    # A committed index
    def index(script, wait=0):
        shutil.rmtree(there := Path(directory) / "i", ignore_errors=True)
        there.mkdir()
        time.sleep(wait)
        subprocess.run(["sh", "-c", f"git init -q; echo 1 >a; echo 2 >b; git add a b; {script}"], cwd=there, check=True,
                       env={"PATH": f"{WORK}/upstream-install/bin:/usr/bin:/bin", "HOME": str(directory), **QUIET})
        return (there / ".git/index").read_bytes()
    raw = index(":"), index(":", 1.1), index("git update-index --chmod=+x a"), index("echo 3 >b; git add b")
    text = [s.blob(data) for data in raw]
    check("shows an index in a blob without the times, but with anything else", raw[0] != raw[1] and text[0] == text[1] and len({*text}) == 3, str(text))
    check("leaves a blob that only begins as an index", s.blob(raw[0][:-30]) != text[0] and s.blob(b"DIRC" + b"x" * 40) == b"DIRC" + b"x" * 40)
    check("keeps the names of objects with fixed times", shown("two", now=False)["id"].split()[-2:] == subprocess.run(
        [GIT, "-C", Path(directory) / "o", "rev-parse", "HEAD~2", "v1"], capture_output=True, text=True).stdout.replace("\n", " ").split()[:1]
        + [subprocess.run([GIT, "-C", Path(directory) / "o", "rev-parse", "--short", "v1"], capture_output=True, text=True).stdout.strip()])


def messages(directory):
    """What is replaced in commits and tags, and what is not."""
    s = snapshot.Snapshots(directory, snapshot.Store(Path(directory) / "store"), int(time.time()) - 9, GIT)
    s.take()
    now = int(time.time())
    commit = "tree 1\nauthor A <a@b> {} +0000\ncommitter A <a@b> {} +0000\n{}\nmessage\n{}"
    armour = "-----BEGIN {0} SIGNATURE-----\n{1}-----END {0} SIGNATURE-----\n"
    header = "gpgsig " + armour.replace("\n{1}", "\n {1} ")

    def shown(*parts, text=commit):
        return s.message(text.format(*parts).encode())
    plain = shown(now, now, "", "")
    check("replaces the time of the run", plain == shown(now - 1, now, "", "") and plain.count(b"<now>") == 2, str(plain))
    check("replaces no time before or after it", len({plain, *(shown(now + n, now, "", "") for n in (3600, -3600))}) == 3)
    signed = [shown(now, now, header.format(kind, body), "") for kind, body in
              (("PGP", "\n a\n"), ("PGP", "\n b\n"), ("PGP", "\n"), ("SSH", "\n a\n"))]
    check("replaces a signature, but not its kind or an empty one", signed[0] == signed[1] and len({plain, *signed}) == 4, str(signed))
    check("replaces no signature in the message of a commit", shown(now, now, "", armour.format("PGP", "a\n")) !=
          shown(now, now, "", armour.format("PGP", "b\n")))
    def merged(body="a", kind="PGP", said="gpg: Signature made Fri Dec 25 08:31:08 2026 UTC", more="gpg: using DSA key 1", first="# "):
        lines = f"-----BEGIN {kind} SIGNATURE-----\n{body}\n-----END {kind} SIGNATURE-----\n{said}\n{more}".splitlines()
        return shown(now, now, "", "".join(f"{first}{line}\n" for line in lines))
    ssh = 'Good "git" signature with ED25519 key SHA256:'
    same = [merged(), merged("b", said="gpg: Signature made Sat Dec 26 08:31:08 2026 UTC")], [merged("a", "SSH", ssh + "a" * 43), merged("b", "SSH", ssh + "b" * 43)]
    other = [merged(more="gpg: using DSA key 2"), merged(said="gpg: BAD signature"), merged(kind="SSH"), merged("a", "SSH", ssh.replace("Good", "Bad") + "a" * 43),
             merged(first=""), merged("b", first="")]
    check("replaces a signature that git fmt-merge-msg has added as a comment, and what it says of the time or key, but nothing else",
          all(a == b for a, b in same) and len({*(a for a, _ in same), *other}) == 8, str((same, other)))
    tag = "object 1\ntype commit\ntag v\ntagger A <a@b> {} +0000\n\nmessage\n{}{}"
    a, b, c, d = (shown(now, armour.format("PGP", body), after, text=tag) for body, after in (("a\n", ""), ("b\n", ""), ("a\n", "x"), ("b\n", "x")))
    check("replaces the signature at the end of a tag, but not text before the end", a == b != c != d, str((a, b, c, d)))


def layouts(directory):
    """Damage in files that a parser could overlook."""
    trash = Path(directory) / "r"
    env = {"PATH": f"{WORK}/upstream-install/bin:/usr/bin:/bin", "HOME": str(directory), **QUIET}
    for who in "AUTHOR", "COMMITTER":
        env |= {f"GIT_{who}_NAME": "A", f"GIT_{who}_EMAIL": "a@b", f"GIT_{who}_DATE": "1112354055 +0200"}
    subprocess.run(["sh", "-c", "git init -q r; cd r; for i in 1 2 3; do git commit -q --allow-empty -m $i; git repack -q; done"], cwd=directory, env=env, check=True)
    s = snapshot.Snapshots(trash, snapshot.Store(Path(directory) / "store"), int(time.time()) + 3600, GIT)
    lines = []
    for n in 0, 1:
        pack = sorted(path.name for path in trash.glob(".git/objects/pack/*.pack"))[n]
        for path in trash.glob(".git/objects/pack/multi-pack-index*"):
            path.unlink()
        subprocess.run([GIT, "multi-pack-index", "write", "--bitmap", f"--preferred-pack={pack}"], cwd=trash, env=env, check=True, stderr=subprocess.DEVNULL)
        s.take()
        lines.append(compare.split(s.state[".git/objects/pack/multi-pack-index"]))
    check("shows another preferred pack of a multi-pack-index as a difference in the layout only", lines[0][0] == lines[1][0] and lines[0][1] != lines[1][1], str(lines))
    commit = "git init -q r; cd r; git commit -q --allow-empty -m one; "
    table = "git init -q --ref-format=reftable r; cd r; git commit -q --allow-empty -m one; " \
            "for i in $(seq 900); do echo create refs/heads/f$i HEAD; done | git update-ref --stdin; git pack-refs"

    def flip(at):
        def change(data):
            data[at] ^= 1
        return change

    def store(data):
        data[:] = zlib.compress(zlib.decompress(data), 0)
    for name, script, file, change in [
        ("the checksum of a reftable", table, ".git/reftable/*.ref", flip(-1)),
        ("a position in the footer of a reftable", table, ".git/reftable/*.ref", flip(-20)),
        ("a loose object that is not compressed", commit, ".git/objects/??/*", store),
        ("the checksum of .mtimes", commit + "echo x | git hash-object -w --stdin >/dev/null; git repack -q --cruft -d -a",
         ".git/objects/pack/*.mtimes", flip(-1)),
        ("a time in a commit-graph", commit + "git commit-graph write --reachable", ".git/objects/info/commit-graph", flip(-21)),
        ("the checksum of a multi-pack-index", commit + "git repack -dq --write-midx", ".git/objects/pack/multi-pack-index", flip(-1)),
    ]:
        shutil.rmtree(trash, ignore_errors=True)
        subprocess.run(["sh", "-c", script], cwd=directory, env=env, check=True, stderr=subprocess.DEVNULL)
        s = snapshot.Snapshots(trash, snapshot.Store(Path(directory) / "store"), int(time.time()) + 3600, GIT)
        s.take()
        path = next(trash.glob(file))
        mode, data = path.stat().st_mode, bytearray(path.read_bytes())
        path.chmod(0o644)
        change(data)
        path.write_bytes(data)
        path.chmod(mode)
        changed, *_ = s.take()
        check(f"finds {name}", changed)


PROGRAM = r"""
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <pthread.h>
#ifdef __APPLE__
#include <sys/sysctl.h>
#endif
#include <sys/time.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
int main(int argc, char **argv)
{
	const char *how = argv[1];
	char data[4];
	int status;
	if (!strcmp(how, "write")) write(1, "out\n", 4);
	if (!strcmp(how, "printf")) printf("out\n");
	if (!strcmp(how, "dprintf")) dprintf(1, "%s\n", "out");
	if (!strcmp(how, "perror")) { errno = 0; perror("out"); }
	if (!strcmp(how, "pwrite")) pwrite(1, "out\n", 4, 0);
	if (!strcmp(how, "dup")) write(dup(1), "out\n", 4);
	if (!strcmp(how, "fcntl")) write(fcntl(1, F_DUPFD_CLOEXEC, 9), "out\n", 4);
	if (!strcmp(how, "files")) { while (open("/dev/null", 0) >= 0); write(1, "out\n", 4); }
	if (!strcmp(how, "read")) write(1, data, read(0, data, 4));
	if (!strcmp(how, "getchar")) { putchar(getchar()); puts("ut"); }
	if (!strcmp(how, "fork")) { if (!fork()) { write(1, "out\n", 4); _exit(3); } waitpid(-1, &status, 0); }
	if (!strcmp(how, "background")) {
		int ends[2];
		pipe(ends);
		for (int i = 0; i < 200; i++) {
			if (!fork()) { if (fork()) _exit(0); _exit(3); }
			waitpid(-1, &status, 0);
		}
		close(ends[1]);
		read(ends[0], data, 1);  /* until all have ended */
	}
	if (!strcmp(how, "clock")) {
		pthread_mutex_t m = PTHREAD_MUTEX_INITIALIZER;
		pthread_cond_t c = PTHREAD_COND_INITIALIZER;
		struct timespec t; struct timeval v;
		time_t seconds = time(NULL);
#ifdef __APPLE__
		int cpus = 0, mib[2] = { CTL_HW, HW_AVAILCPU };
		size_t len = sizeof(cpus);
		sysctl(mib, 2, &cpus, &len, NULL, 0);
#else
		int cpus = sysconf(_SC_NPROCESSORS_ONLN);
#endif
		gettimeofday(&v, NULL);
		clock_gettime(CLOCK_REALTIME, &t);
		printf("%ld %ld %ld", (long)seconds, (long)v.tv_sec, (long)t.tv_sec);
		t.tv_sec += 1;
		pthread_mutex_lock(&m);
		status = pthread_cond_timedwait(&c, &m, &t);
		printf(" %d %ld %d", status == ETIMEDOUT, (long)time(NULL), cpus);
	}
	exit(5);
}
"""


def observer(directory):
    top = Path(directory)
    (top / "s/bin").mkdir(parents=True)
    (top / "s/libexec/git-core").mkdir(parents=True)
    (top / "s/share").mkdir()
    (top / "x.c").write_text(PROGRAM)
    subprocess.run(["cc", "-w", *(["-Wl,-headerpad,0x1000"] if sys.platform == "darwin" else ["-pthread"]), "-o", top / "s/bin/x", top / "x.c"], check=True)
    programs.observed(top / "s", top / "p")
    programs.observed(top / "s", top / "q", {"x"})
    check("leaves programs out", (top / "p/bin/x").exists() and not (top / "q/bin/x").exists())
    sides = {side: {"programs": dict.fromkeys(f"libexec/git-core/git-{name}" for name in names)}
             for side, names in (("upstream", "a gui p4 svn"), ("ori", "a pickaxe")) for names in [names.split()]}
    check("finds programs of one side only", programs.one_sided({**sides, "left out": ["git-gui", "git-svn"]}) ==
          {"upstream": ["libexec/git-core/git-p4"], "ori": ["libexec/git-core/git-pickaxe"]})
    log = top / "log"

    def observe(how, given=b"out\n", **more):
        log.write_bytes(b"")
        with open(top / "output", "wb") as out:
            subprocess.run(["/bin/sh", "-c", 'ulimit -S -n 100; exec "$0" "$@"', top / "p/bin/x", how], input=given, stdout=out, stderr=out,
                           env={"ORI_OBSERVE": str(log), "PATH": "/bin", **more})
        return processes.read(log.read_bytes(), [])
    for how in "write", "printf", "dprintf", "perror", "pwrite", "dup", "fcntl", "files", "read", "getchar":
        p, = observe(how)
        data = (top / "output").read_bytes()
        check(f"sees what a program writes with {how}", data[:3] == b"out" and data == p.streams[2 if how == "perror" else 1][0]
              and (p.status, p.lost, p.children) == (5, 0, []), f"{data} {p}")
    p, = observe("fork")
    check("sees a process without a program of its own", p.streams[1][1] == 0 and [(c.argv, c.status, c.streams[1][0]) for c in p.children]
          == [(["(fork)"], 3, b"out\n")], str(p))
    found = [(p.status, [[(g.status, g.children) for g in c.children] for c in p.children]) for p in observe("background")]
    check("sees the parent of a process also if that ends at once", found == [(5, [[(3, [])]] * 200)], str(found)[:300])
    for start in 0, 1700000000, int(time.time()) + 9000:
        Path(f"{log}.same").write_text(str(start or ""))
        if not start:
            Path(f"{log}.same").unlink()
        begin, now = time.monotonic(), int(time.time() - .01)  # time() is a little behind on Linux.
        observe("clock")
        *shown, cpus = [int(n) for n in (top / "output").read_text().split()]
        check("shows it one processor" if start else "shows it all processors", (cpus == 1) == (start > 0), str(cpus))
        start = start or now
        check(f"lets a program begin at {start}", len(shown) == 5 and shown.pop(3) == 1 and .9 < time.monotonic() - begin < 9
              and all(0 <= n - start <= 1 for n in shown[:3]) and 1 <= shown[3] - start <= 3, str(shown))
    Path(f"{log}.same").unlink()
    kinds = [[kind for kind, *_ in compare.compare_processes(observe("read"), other, "")] for other in
             (observe("read"), observe("read", b"oot\n"), observe("read", GIT_X="1"))]
    check("finds other input and other variables", kinds == [[], ["stdin", "stdout"], ["variables"]], str(kinds))


def damaged(directory):
    """Trees that end before the name of an entry does, as t5413 writes them, loose and in a pack."""
    env = {"PATH": f"{WORK}/upstream-install/bin:/usr/bin:/bin", "HOME": str(directory), **QUIET}
    for packed in "", "echo $o | git pack-objects -q .git/objects/pack/pack && git prune-packed":
        seen = []
        for number, content in enumerate(("abc", "abd", "100644 broken", "abc")):
            trash = Path(directory, f"{number}{bool(packed)}")
            trash.mkdir()
            subprocess.run(["sh", "-ec", f"git init -q . && o=$(echo '{content}' | git hash-object --literally -t tree -w --stdin); {packed}"],
                           cwd=trash, env=env, check=True, stdout=subprocess.DEVNULL)
            changed, *_ = snapshot.Snapshots(trash, snapshot.Store(Path(directory, "store")), int(time.time()) - 1, GIT).take()
            seen.append(sorted((path, line) for path, line in changed.items() if "/objects/" in path))
        check(f"records damaged trees, {'packed' if packed else 'loose'}, and sees that they differ",
              seen[0] == seen[3] and seen[0] != seen[1] and seen[0] != seen[2], str(seen))


def bitmaps(directory):
    """No bit of a bitmap, a reverse index or a multi-pack-index can change, with a correct trailer, without a difference in
    the normal form; the order of the objects in packs can."""
    env = {"PATH": f"{WORK}/upstream-install/bin:/usr/bin:/bin", "HOME": str(directory), **QUIET}
    for who in "AUTHOR", "COMMITTER":
        env |= {f"GIT_{who}_NAME": "A", f"GIT_{who}_EMAIL": "a@b", f"GIT_{who}_DATE": "1112354055 +0200"}

    def sh(script, cwd):
        subprocess.run(["sh", "-ec", script], cwd=cwd, env=env, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    def sealed(data, rawsz):
        return bytes(data) + snapshot.algorithm(rawsz)(bytes(data)).digest()
    for name, rawsz in ("sha1", 20), ("sha256", 32):
        trash = Path(directory, name)
        trash.mkdir()
        sh(f"""git init -q --object-format={name}; git config pack.writeBitmapLookupTable true; git config bitmapPseudoMerge.all.pattern refs/
            git config bitmapPseudoMerge.all.threshold now; git config bitmapPseudoMerge.all.stableThreshold never
            for i in $(seq 120); do mkdir -p d$((i % 4)); echo $i >d$((i % 4))/f; git add .; git commit -q -m $i; git branch b$i; done
            git tag -am t t; git repack -q -d; echo x >x; git add x; git commit -q -m x; git repack -q -d
            git multi-pack-index write --bitmap; cp .git/objects/pack/multi-pack-index .""", trash)
        s = snapshot.Snapshots(trash, snapshot.Store(Path(directory) / "store"), int(time.time()) + 3600, GIT)
        s.take()

        def normal(data):
            if data[:4] == b"BITM":
                return packs.parse_bitmap(data, s.owners, s.objects, s.names)
            if data[:4] == b"RIDX":
                return packs.parse_reverse(data, s.owners, rawsz)
            return packs.layer_text(packs.Layer(data, None, None, s.indexes, s.packs), s.names)
        directory_of_packs = trash / ".git/objects/pack"
        files = [next(directory_of_packs.glob("*.bitmap")), max(directory_of_packs.glob("pack-*.rev"), key=lambda path: path.stat().st_size), directory_of_packs / "multi-pack-index"]
        for path in files:
            data, missed, first = path.read_bytes(), [], normal(path.read_bytes())
            check(f"reads {path.suffix or path.name}, {name}", not re.search("WRONG|known", first) and (path.suffix != ".bitmap" or "pseudo-merge of" in first), first[:500])
            # The first four bytes are looked at before.
            bits = [*range(32, 8 * (len(data) - rawsz), 11 if path.suffix == ".bitmap" else 37)]
            if path.suffix == ".bitmap":  # and all of the sizes and offsets at the end of the pseudo-merges
                objects = len(s.owners[data[12:12 + rawsz]].bits)
                end = len(data) - rawsz - 4 * objects - 16 * int.from_bytes(data[8:12], "big")
                check(f"knows where the pseudo-merges end, {name}", int.from_bytes(data[end - 8:end], "big") < end and int.from_bytes(data[end - 24:end - 20], "big") == first.count("pseudo-merge of"))
                bits += range(8 * (end - 24), 8 * end)
            for bit in bits:
                changed = bytearray(data[:-rawsz])
                changed[bit // 8] ^= 1 << bit % 8
                try:
                    if normal(sealed(changed, rawsz)) == first:
                        missed.append(bit)
                except (packs.Corrupt, ValueError, IndexError, KeyError, struct.error):
                    pass
            check(f"finds every bit of {path.suffix or path.name}, {name}", not missed, str(missed[:20]))
        # One object fewer in the bitmap of one commit, through the whole comparison and with the rules of t5326
        path, before = files[0], dict(s.state)
        data = path.read_bytes()
        r = packs.Bits(data, 12 + rawsz)
        for _ in range(4):
            r.ewah(exact=True)
        changed = bytearray(data[:-rawsz])
        changed[r.position + 6 + 8 + 8 + 7] ^= 1  # its first literal word
        path.chmod(0o644)
        path.write_bytes(sealed(changed, rawsz))
        path.chmod(0o444)
        s.take()
        shown = next(p for p in before if p.endswith(".bitmap"))
        sides = [argparse.Namespace(result={}, states=[("1", 0, {shown: line}, [], {})]) for line in (before[shown], s.state[shown])]
        found = list(compare.compare_states(*sides))
        known = [r for r in compare.read_rules(compare.DIFFERENCES.read_text()) if r[0] == "t5326-*"]
        text = s.store.get(s.state[shown].split()[1]).decode(errors="replace")
        check(f"finds one object that is missing in the bitmap of a commit, {name}", [f[0] for f in found] == ["state"] and "WRONG without" in text
              and not any(compare.by_rules(compare.about(known, f[0], f[2]), *(compare.text(v, s.store).splitlines() for v in f[3:]))[1] for f in found), str(found))
        # What the test "git fsck correctly identifies good and bad bitmaps" does; the objects are checked all the same.
        texts = [normal(data[:12] + b"bogus" + sound[17:]) for sound in (data, sealed(changed, rawsz))]
        check(f"reads a bitmap whose owner a test has damaged, {name}", all(f"checksum WRONG, names it as {b'bogus'.hex()}..." in text for text in texts)
              and ["WRONG without" in text for text in texts] == [False, True], str([text[:300] for text in texts]))
        # Another order of the same objects is a difference in the layout only.
        sh("rm .git/objects/pack/multi-pack-index*; touch -t 200001010000 $(ls .git/objects/pack/*.pack | head -1); git multi-pack-index write --bitmap", trash)
        one = s.take() and s.state[shown]
        sh("rm .git/objects/pack/multi-pack-index*; touch $(ls .git/objects/pack/*.pack | head -1); touch -t 200001010000 $(ls .git/objects/pack/*.pack | tail -1);"
           "git multi-pack-index write --bitmap", trash)
        two = s.take() and s.state[shown]
        one, two = compare.split(one), compare.split(two)
        check(f"takes another order in a bitmap as a difference in the layout only, {name}", one[0] == two[0] and one[1] != two[1], f"{one} {two}")
        # Layers, also those that no chain names, and packs with other names
        sh("""rm .git/objects/pack/multi-pack-index*; git multi-pack-index write --incremental --bitmap
            for i in 1 2; do echo $i >y; git add y; git commit -q -m y$i; git repack -q -d; git multi-pack-index write --incremental --bitmap $n; n=--no-write-chain-file; done
            mkdir o; for f in .git/objects/pack/pack-*.*; do cp $f o/$(basename $f | sed s/pack-/other-/); done""", trash)
        s.take()
        layered = [s.store.get(line.split()[1]) for p, line in s.state.items() if "index.d/multi" in p and p.endswith(("x", "p"))]
        others = {line.split()[0] for p, line in s.state.items() if p.startswith("o/") and p.endswith(".rev")}
        check(f"reads the layers of a multi-pack-index and packs with other names, {name}", len(layered) == 6 and all(text[:5] in (b"midx ", b"bitma") for text in layered)
              and not any(b"WRONG" in text or b"known" in text for text in layered) and others == {"rev"}, f"{others} {[t[:300] for t in layered]}")
        # A pack that does not have what its index says
        path = min(directory_of_packs.glob("*.pack"), key=lambda path: path.stat().st_size)
        data = bytearray(path.read_bytes()[:-rawsz])
        data[-1] ^= 1
        path.chmod(0o644)
        path.write_bytes(sealed(data, rawsz))
        s.take()
        check(f"finds a damaged pack, {name}", b"WRONG" in {s.store.get(line.split()[1]) for p, line in s.state.items() if p.endswith(".pack")})


def formats(directory):
    """No bit of a reftable, a commit-graph with changed paths, or an index with an untracked cache can change without a difference."""
    env = {"PATH": f"{WORK}/upstream-install/bin:/usr/bin:/bin", "HOME": str(directory), **QUIET}
    for who in "AUTHOR", "COMMITTER":
        env |= {f"GIT_{who}_NAME": "A", f"GIT_{who}_EMAIL": "a@b", f"GIT_{who}_DATE": "1112354055 +0200"}
    for name, rawsz in ("sha1", 20), ("sha256", 32):
        trash = Path(directory, name)
        trash.mkdir()
        subprocess.run(["sh", "-ec", f"""git init -q --object-format={name} --ref-format=reftable
            for i in $(seq 40); do mkdir -p d$((i % 4)); echo $i >d$((i % 4))/f; git add .; git commit -q -m $i; done
            git rev-list HEAD >l; for i in $(seq 25); do n=0; while read o; do n=$((n + 1)); echo "create refs/heads/x$i-$n $o"; done <l; done >u
            git update-ref --stdin <u; rm l u; git pack-refs --all; git commit-graph write --reachable --changed-paths
            git config core.untrackedCache true; echo d >d1/.gitignore; echo z >d1/new
            git update-index --index-version 4 --force-untracked-cache; git status; sleep 1; git status"""],
                       cwd=trash, env=env, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        s = snapshot.Snapshots(trash, snapshot.Store(Path(directory) / "store"), int(time.time()) + 3600, GIT)
        s.take()
        table = max((trash / ".git/reftable").glob("*.ref"), key=lambda path: path.stat().st_size)
        for path, read in ((table, lambda data: snapshot.parse_reftable(data, s.now)),
                           (trash / ".git/objects/info/commit-graph", lambda data: snapshot.parse_graph(data, s.names, s.now)),
                           (trash / ".git/index", lambda data: snapshot.parse_index(data, [trash], {}))):
            data = path.read_bytes()
            first, missed, body = read(data), [], data if path == table else data[:-rawsz]
            check(f"reads {path.name if path != table else 'reftable'}, {name}", "WRONG" not in first and
                  ("block o" in first and "block i" in first if path == table else "BDAT" in first or "untracked dir" in first), first[:500])
            for bit in range(32, 8 * len(body), 8 * len(body) // 1000 | 1):
                changed = bytearray(body)
                changed[bit // 8] ^= 1 << bit % 8
                try:
                    if read(bytes(changed) if path == table else bytes(changed) + snapshot.algorithm(rawsz)(changed).digest()) == first:
                        missed.append(bit)
                except (packs.Corrupt, ValueError, IndexError, KeyError, struct.error, zlib.error):
                    pass
            check(f"finds every bit of {path.name if path != table else 'reftable'}, {name}", not missed, str(missed[:20]))


def restarts(directory):
    """A script that watches runs again only if it failed and fseventsd started meanwhile; if that happens each time it was not run."""
    saved, script = (run.pairs, run.events.started, run.events.watching), "t0001-watch"
    different = ("state", "1", "x", "-", "-", "not repeated")
    try:
        for number, (title, listed, fails, exits, starts, runs, lost) in enumerate((
                ("differs with a new start, then not", True, 1, 0, [1, 0], 2, False),
                ("differs with a new start, then without one", True, 9, 0, [1, 0], 2, False),
                ("fails on both sides with a new start, then not", True, 1, 1, [1, 0], 2, False),
                ("differs without a new start", True, 1, 0, [0], 1, False),
                ("not in the list, differs with a new start", False, 1, 0, [1], 1, False),
                ("equal with a new start", True, 0, 0, [1], 1, False),
                ("differs with a new start four times", True, 9, 0, [1] * 4, 4, True))):
            base, done = Path(directory, str(number)), []

            def pairs(script, base, lane, directory, timeout):
                done.append(len(done) + 1)
                failing = done[-1] <= fails
                for side in "upstream", "ori":
                    (out := base / lane / script[:-3] / side).mkdir(parents=True)
                    (out / "result.json").write_text(json.dumps({"exit": int(failing and exits), "failure": None, "timeout": False}))
                    (out / "states.jsonl").write_text('["done", 0, {}, [], {}]\n')
                    (out / "tap").write_text("1..0 # SKIP x\n")
                    (out / "log.z").write_bytes(zlib.compress(b""))
                (base / lane / script[:-3] / "number").write_text(str(done[-1]))
                return [different] if failing and not exits else []
            times = iter([x for n, start in enumerate(starts) for x in (f"{n}", f"{n + start}")])
            run.pairs, run.events.started, run.events.watching = pairs, lambda: next(times), lambda kind: {f"{script}.sh"} if listed else set()
            _, found, failures = run.run_script(f"{script}.sh", base, "x", 1)
            kept = [(base / "repeated/x" / f"{script}.{n}" / "number").read_text() for n in range(1, runs)]
            classes = {d[-1] for d in found}
            check(f"events: {title}", len(done) == runs and kept == [str(n) for n in range(1, runs)] and (base / "x" / script / "number").read_text() == str(runs)
                  and (run.events.LOST in classes) == lost == bool(compare.lost(base / "x" / script)) and (bool(classes & {*compare.UNEXPLAINED}) == (fails >= runs and not exits))
                  and len(failures) == (min(fails, runs) if listed else 0) and next(times, None) is None, f"{done} {kept} {found} {failures}")
    finally:
        run.pairs, run.events.started, run.events.watching = saved


def reftables(directory):
    trash = Path(directory) / "r"
    env = {"PATH": f"{WORK}/upstream-install/bin:/usr/bin:/bin", "HOME": str(directory), "GIT_CONFIG_NOSYSTEM": "1",
           "GIT_COMMITTER_NAME": "A", "GIT_COMMITTER_EMAIL": "a@example.com", "GIT_COMMITTER_DATE": "1112354055 +0200",
           "GIT_AUTHOR_NAME": "A", "GIT_AUTHOR_EMAIL": "a@example.com", "GIT_AUTHOR_DATE": "1112354055 +0200"}

    def sh(script):
        subprocess.run(["sh", "-c", script], cwd=trash.parent, env=env, check=True)
    results = []
    for extra in "", "", "git -C r update-ref refs/heads/f199 HEAD~1", "git -C r update-ref -m other refs/heads/f7 HEAD~1":
        sh("rm -rf r; git init -q --ref-format=reftable r; cd r; git commit -q --allow-empty -m one; "
           "git commit -q --allow-empty -m two; git tag -am x v1; "
           "for i in $(seq 200); do echo create refs/heads/f$i HEAD; done | git update-ref --create-reflog --stdin;"
           "git pack-refs; git symbolic-ref refs/x refs/heads/f1")
        sh(extra or ":")
        s = snapshot.Snapshots(trash, snapshot.Store(Path(directory) / "store"), int(time.time()) + 3600, GIT)
        s.take()
        results.append({k: v for k, v in s.state.items() if "/reftable/" in k})
        text = "\n".join(s.store.get(v.split()[1]).decode() for k, v in s.state.items() if k.endswith(".ref"))
    check("reads all refs and logs of a reftable", text.count("ref refs/heads/f") == 201 and
          text.count("log refs/heads/f") == 201, str(text.count("log refs/heads/f")))
    check("ignores the random part of the names of reftables", results[0] == results[1])
    check("finds a ref in a reftable", results[0] != results[2])
    check("finds a log in a reftable", results[2] != results[3])


def recorder(directory):
    """How the thread that takes the snapshots ends."""
    def states(number, *reports, quits=0, killed=False):
        """The tests that it has written, and the state that it takes after each. The last report gets no reply if the script was killed then."""
        top = Path(directory) / str(number)
        (top / "trash").mkdir(parents=True)
        (top / "log").touch()
        r = run.Recorder(top / "pipe", top / "log", top / "trash", snapshot.Store(top / "store"), top / "states", GIT)
        r.start()
        for report in reports:
            (top / "pipe").write_text(f"{report}\n")
            if report != reports[-1] or not killed:
                (top / "pipe.reply").read_text()
        if quits:
            # As end(), but the thread does not read in between.
            with open(top / "pipe", "wb", buffering=0) as pipe:
                for _ in range(quits):
                    pipe.write(b"quit")
            r.join(5)
        found = r.is_alive()
        r.end()
        return [json.loads(line)[0] for line in (top / "states").read_text().splitlines()], found
    found = [states(n, *reports, quits=quits) for n, (reports, quits) in enumerate(((["1"], 1), (["1", "done"], 2), ([], 5)))]
    check("ends without another state if it is told to more than once before it reads", found == [(["1"], False), (["1", "done"], False), ([], False)], str(found))
    found = states("killed", "1", "2", killed=True)[0]
    check("keeps the last state of a script that was killed after its report", len(found) == 2 and re.fullmatch(r"2\n?(quit)*", found[1]), str(found))


def runs(directory):
    top = Path(directory)
    programs.observed(WORK / "upstream-install", top / "p")
    log = top / "log"
    env = {"PATH": f"{top}/p/bin:/usr/bin:/bin", "HOME": str(top), "GIT_CONFIG_NOSYSTEM": "1", "ORI_OBSERVE": str(log),
           "GIT_EXEC_PATH": f"{top}/p/libexec/git-core"}

    def observe(script):
        log.write_bytes(b"")
        subprocess.run(["sh", "-c", script], cwd=top, env=env, capture_output=True)
        return processes.read(log.read_bytes(), [])

    def found(a, b):
        return {kind for kind, *_ in compare.compare_processes(observe(a), observe(b), "")}
    observe("git init -q r")
    base = "cd r; git rev-parse --git-dir; git -c alias.x='!git rev-parse --is-bare-repository; exit $(cat code)' x"
    (top / "r/code").write_text("3")
    tree = observe(base)
    check("reads the tree of processes", [len(tree), tree[1].status, tree[0].streams[1][0]] == [2, 3, b".git\n"]
          and any(compare.name(g)[0] == "git" for c in tree[1].children for g in c.children), str(tree))
    check("two equal runs are equal", found(base, base) == set(), str(found(base, base)))
    check("finds an argument", "started" in found(base, base.replace("--git-dir", "--git-common-dir")))
    check("finds a missing child", "started" in found(base, base.replace("git rev-parse --is-bare-repository;", ":;")))
    for name, one, two in [
        ("status", "echo 3 >r/code", "echo 4 >r/code"),
        ("stdout", "git -C r config core.bare true", "git -C r config core.bare false"),
        ("stderr", "echo a >r/other", "rm -f r/other"),
    ]:
        def after(change):
            observe(change)
            return observe(f"{base}; GIT_DIR=$(cat other) git rev-parse")
        kinds = {kind for kind, *_ in compare.compare_processes(after(one), after(two), "")}
        check(f"finds the {name}", name in kinds, str(kinds))
    long = [observe(f"cd r; (dd if=/dev/zero bs=1048576 count=5; echo {end}) 2>/dev/null >l; "
                    "git update-ref refs/l $(git hash-object -w l); git cat-file blob refs/l")
            for end in "12"]
    ends = [[compare.text(v, None) for v in (x, y)] for kind, *_, x, y in compare.compare_processes(*long, "") if kind == "stdout"]
    check("finds a difference at the end of a long output", len(ends) == 2 and all(x != y for x, y in ends), str(len(ends)))
    first, second = (b"".join(processes.HEAD.pack(0x5342534F, len(p), ord(k), pid, a, 0, time) + p for k, pid, a, time, p in [
        ("S", 7, 0, 0, b"/\0git\0one\0"), ("E", 7, 0, 5, b""),
        ("A", 8, 0, later, struct.pack("<i", 7)), ("S", 8, 0, later, b"/\0git\0two\0")]) for later in (6, 6 + 10 ** 9))
    check("knows a process id that is used again", [len(processes.read(log, [])) for log in (first, second)] == [1, 2])
    for clock in "tick", "tock":
        Path(f"{log}.{clock}").touch()
        observe("cd r; git rev-parse; git rev-parse; git rev-parse")
        Path(f"{log}.{clock}").unlink()
        # The clock of the records is not that of the seconds, but as fast.
        times = [time for _, kind, *_, time, _ in processes.records(log.read_bytes()) if kind == "S"]
        check(f"forces the clock ({clock})", len(times) == 3 and times[2] - times[1] > 5 * 10 ** 8, str(times))
    statuses = 0, 1, 129, 141, 143, "signal 1", "signal 13", "signal 15", None
    made = [processes.Process(1, ["git", "x"], observed=True, status=status) for status in statuses]
    hidden = [(p.status, q.status) for p in made for q in made if p is not q and [d[0] for d in compare.compare_processes([p], [q], "")] != ["status"]]
    check("no signal and no status counts as another one", hidden == [], str(hidden))
    raised = [processes.Process(1, ["git", "x"], observed=True, signals=signals) for signals in ([], [13], [15], ["13 to another process"])]
    hidden = [(p.signals, q.signals) for p in raised for q in raised if p is not q and [d[0] for d in compare.compare_processes([p], [q], "")] != ["signals"]]
    check("no raised signal is left out", hidden == [], str(hidden))

    def item(kind, pid, a=0, b=0, payload=b""):
        return processes.HEAD.pack(0x5342534F, len(payload), ord(kind), pid, a, b, 1) + payload
    start = item("S", 1, payload=b"/\0git\0x\0") + item("P", 1, 2, 0, b"/git\0git\0y\0") + item("S", 2, payload=b"/\0git\0y\0") + item("E", 2, 0)
    ends = [processes.read(start + item("W", 1, 2, status), [])[0].children[0].status for status in (0, 1 << 8, 13)]
    check("believes the parent, not the exit() before a signal or another status", ends == [0, 1, "signal 13"], str(ends))
    child = observe("cd r; git -c alias.x='!kill -9 $$' x")[0].children[0]
    check("sees the signal that ended a child", child.status == "signal 9", str(child))


def refused(_):
    """A rule that would accept everything without saying so does not even start."""
    def read(*fields):
        try:
            return compare.read_rules("\t".join(["t1-*", "both", "state", "x", "y", "proven", "z"][:4] + [*fields, "proven", "z"]) + "\n")
        except SystemExit:
            return None
    check("refuses rules with a pattern for everything", not any(read(*([way + pattern])) for way in ("", *compare.WAYS) for pattern in ("", "x*", "x|", "(x)?")),
          str([way + pattern for way in ("", *compare.WAYS) for pattern in ("", "x*", "x|", "(x)?") if read(way + pattern)]))
    check("takes the others", all(read(lines) for lines in ("*", "order", "marks", *compare.FORMS, *(way + "x+" for way in ("", *compare.WAYS)))))


def results(_):
    """The rules with the results of proofs.py for one file that was made from another: each side must have its own result for its own file."""
    midx, stale = ".git/objects/pack/multi-pack-index", "0" * 12
    known = [r for r in compare.RULES if r[3].startswith(compare.WRITTEN)]
    if sys.platform != "darwin":
        return check("has the results of the bitmaps only for macOS", not known)

    def ruled(script, kind, where, test, sides, made_from):
        rules = [r for r in known if fnmatch.fnmatch(script, r[0].partition(":")[0])]
        return compare.by_rules(compare.about(rules, kind, where, test), *sides, None, lambda side, path: f"x | {made_from[side]}{stale}")[1]

    def refused(script, kind, where, test, own, other, more, made_from, swapped):
        """Both ways are explained, and nothing else is."""
        def f(sides, files=made_from, script=script, where=where, test=test):
            return ruled(script, kind, where, test, sides, files)
        return f((own, other)) and not any((
            f((own, more)), f((more, other)), f((own, other), (made_from[0], stale)), f((own, other), (stale, made_from[1])),
            swapped and f((other, own)), f((own, other), test="1"), f((own, other), script="t5319-x"), f((own, other), where="where")))
    pack = ".git/objects/pack/pack-{2ac6e7636210b96d}"
    for test, where in ("265", f"{pack}.bitmap"), ("267", f"{midx}-{{}}.bitmap"):
        rule, = [r for r in known if r[0] == f"t5326-*:{test}"]
        table = [k.split("=") for k in rule[3].split(" ")[3:]]
        good = [refused("t5326-x", "layout", where, test, [f"bitmap 1 | {one[1]}"], [f"bitmap 1 | {two[1]}"], [f"bitmap 1 | {table[n - 2][1]}"], (one[0], two[0]), True)
                and not ruled("t5326-x", "layout", where, test, ([f"bitmap 1 | {one[1]}"], [f"bitmap 2 | {two[1]}"]), (one[0], two[0]))
                for n, one in enumerate(table) for two in [table[n - 1]]]
        check(f"t5326.{test}: calls it proven, not equal", rule[4] == "proven", rule[4])
        check(f"t5326.{test}: takes the bitmap of upstream for the pack that a side has, and no other", len(good) > 3 and all(good), str(good))
    rows = list(zip(*(compare.TABLE[name].items() for name in compare.TABLE)))
    for script, test, kind, where, column in (("t5326-x", "222", "layout", f"{midx}-{{}}.bitmap", "bitmap"), ("t5327-x", "205", "layout", f"{midx}-{{}}.rev", "rev"),
                                              ("t5327-x", "205", "layout", midx, "index")):
        x, y, z = (compare.TABLE[column][row[0][0]] for row in rows[:3])
        made = rows[0][0][0], rows[1][0][0]
        check(f"{script[:5]}.{test} {column}: takes what belongs to the index of each side, and nothing else",
              refused(script, kind, where, test, [f"m 1 | {x}"], [f"m 1 | {y}"], [f"m 1 | {z}"], made, True), column)


def marks(directory):
    """The rule for the size 0 of racy entries needs that the index had been written in the second of the file, and that the file can be converted."""
    top = Path(directory)
    programs.observed(WORK / "upstream-install", top / "p", {"git-gui"})
    log = top / "log"

    def recorded(name, content, pause):
        """After git add and one more git add with other attributes `pause` seconds later than the file."""
        trash = top / name
        trash.mkdir()
        log.write_bytes(b"")
        s = snapshot.Snapshots(trash, snapshot.Store(top / "store"), int(time.time()) + 3600, GIT)
        script = f"""git init -q . && echo '*.txt -text' >.gitattributes && : >x && git add x && {sys.executable} -c 'import time; time.sleep(1.02 - time.time() % 1)' &&
            printf '{content}' >f.txt && sleep {pause} && git add f.txt && echo '*.txt text' >.gitattributes && echo x >x && git add x"""
        subprocess.run(["sh", "-c", script], cwd=trash, check=True, env={"PATH": f"{top}/p/bin:/usr/bin:/bin", "HOME": directory, "ORI_OBSERVE": str(log), **QUIET})
        return s, argparse.Namespace(states=[["1", 0, *s.take()]], processes=processes.read(log.read_bytes(), [10 ** 9]))

    def ruled(s, run, x, y):
        known = [r for r in compare.read_rules(compare.DIFFERENCES.read_text()) if r[0] == "t0027-*"]
        return compare.by_rules(known, x, y, lambda side, entry: compare.Run.raced(run, "1", ".git/index", entry))[1]
    (top / "owner").mkdir()
    (top / "owner/a").write_text("a")
    s = snapshot.Snapshots(top / "owner", snapshot.Store(top / "store"), int(time.time()) + 3600, GIT)
    before = s.take()[0]["a"]
    group = os.stat(top / "owner/a").st_gid
    other = next((g for g in (*os.getgroups(), *([12345] if os.getuid() == 0 else [])) if g != group), None)
    if other is not None:
        os.chown(top / "owner/a", -1, group := other)
    else:  # a user with one group cannot give the file another one: here the directory seems to have it
        s.__class__ = type("Other", (snapshot.Snapshots,), {"usual": property(lambda _: (os.getuid(), group + 1), lambda *_: None)})
    check("finds another group of a file", "owner" not in before and s.take()[0]["a"] == f"{before} owner {os.getuid()} {group}")
    results = {}
    for name, content, pause in ("racy", "a\\r\\nb\\r\\n", 0), ("later", "a\\r\\nb\\r\\n", 1.1), ("lf", "a\\nb\\n", 0):
        s, run = recorded(name, content, pause)
        lines = s.store.get(run.states[0][2][".git/index"].split()[1]).decode().splitlines()
        size = len(content.replace("\\r", "r").replace("\\n", "n"))
        whole, zero = ([re.sub(r"(?<=\tstat file size )\d+(?= valid 0 extended 0 flags 0000 length 5$)", str(n), line) for line in lines] for n in (size, 0))
        if zero != lines:  # an entry that got the size 0 although it is not racy
            path = top / name / ".git/index"
            data = bytearray(path.read_bytes()[:-20])
            position = data.index(b"f.txt\0")
            data[position - 23] ^= 1
            path.write_bytes(bytes(data) + hashlib.sha1(data).digest())
            wrong, = [line for line in s.store.get(s.take()[0][".git/index"].split()[1]).decode().splitlines() if "f.txt" in line]
            check("finds a size in an index that is neither 0 nor that of the file", f"stat file-size size {size ^ 1} " in wrong, wrong)
            data[position - 26:position - 22] = bytes(4)
            path.write_bytes(bytes(data) + hashlib.sha1(data).digest())
            run.states.append(["1", 0, *s.take()])
            run.states.pop(0)
        results[name] = zero == lines, "f.txt" in run.states[0][5].get(".git/index", {}), ruled(s, run, whole, zero), \
            [ruled(s, argparse.Namespace(states=states, processes=p), whole, zero) for states, p in (
                (run.states, []), ([state[:5] for state in run.states], run.processes))]
    check("takes the size 0 of a racy entry only if the index had been written in the second of a file that can be converted",
          results == {"racy": (True, True, "proven", ["", ""]), "later": (False, True, "", ["", ""]), "lf": (False, True, "", ["", ""])}, str(results))


def texts(_):
    a, b = list("abcabcabc"), list("acbabcabc")
    check("finds the longest common subsequence", len(compare.longest(a, b)) == 8
          and all(a[i] == b[j] for i, j in compare.longest(a, b)), str(compare.longest(a, b)))

    def one(name, start, last, **more):
        return processes.Process(0, ["git", name], start=start, last=last, **more)

    def compared(p, q):
        return [kind for kind, *_ in compare.compare_processes(p, q, "")]

    def simple(a, b):
        """The same by the definition, with a table of all lengths."""
        rows = [[0] * (len(b) + 1) for _ in range(len(a) + 1)]
        for i, j in itertools.product(reversed(range(len(a))), reversed(range(len(b)))):
            rows[i][j] = rows[i + 1][j + 1] + 1 if a[i] == b[j] else max(rows[i + 1][j], rows[i][j + 1])
        found, i, j = [], 0, 0
        while i < len(a) and j < len(b):
            if a[i] == b[j]:
                found.append((i, j))
            i, j = (i + 1, j + 1) if a[i] == b[j] else (i + 1, j) if rows[i + 1][j] >= rows[i][j + 1] else (i, j + 1)
        return found
    numbers = random.Random(1)
    pairs = [[[numbers.randrange(kinds) for _ in range(numbers.randrange(40))] for _ in range(2)] for kinds in (2, 3, 9, 30) for _ in range(300)]
    wrong = [pair for pair in pairs if len(compare.longest(*pair)) != len(simple(*pair)) or any(pair[0][i] != pair[1][j] for i, j in compare.longest(*pair))
             or any(p >= q for x, y in itertools.pairwise(compare.longest(*pair)) for p, q in zip(x, y))]
    check(f"a common subsequence is one of the longest, for {len(pairs)} pairs", not wrong, str(wrong[:1]))
    # As t5004: every second line is equal; a cubic time would take hours here.
    began, large = time.process_time(), [[f"{side}{i}" if i % 2 else "x" for i in range(30_000)] for side in "ab"]
    check("thirty thousand lines, every second one equal, in a few seconds", len(compare.longest(*large)) == 15_000 and time.process_time() - began < 60, f"{time.process_time() - began} s")
    product, looked_at = compare.PRODUCT, compare.LOOKED_AT
    try:
        less, more = ["x", *(f"y {i}" for i in range(200)), "z"], ["x", *(w for i in range(200) for w in (f"y {i}", "x")), "z"]
        known = compare.explained(less, more, more[:-2] + more[-1:])
        for name, value in ("PRODUCT", 5000), ("LOOKED_AT", 300):
            compare.PRODUCT, compare.LOOKED_AT = product, looked_at
            setattr(compare, name, value)
            compare.segments.cache_clear()
            check(f"explains nothing beyond the limit {name}, but what is equal", known and not compare.explained(less, more, more[:-2] + more[-1:])
                  and compare.explained(less, more, more) and not compare.explained(less, less, more))
        compare.PRODUCT = 5
        check("beyond the limit only the begin and the end are common", compare.longest([*"abcdef"], [*"axcdyf"]) == [(0, 0), (5, 5)])
        side = [[one(name, 2 * n, 2 * n + 1) for n, name in enumerate(names)] for names in (["a", "b", "c", "d", "e"], ["a", "x", "c", "y", "e"], ["a", "d", "c", "b", "e"])]
        check("beyond the limit no difference of processes is lost", compared(side[0], side[1]) == ["started"] * 4 and compared(side[0], side[2]) == ["order"],
              str([compared(side[0], other) for other in side[1:]]))
    finally:
        compare.PRODUCT, compare.LOOKED_AT = product, looked_at
        compare.segments.cache_clear()

    together, apart = [one("a", 0, 5), one("b", 1, 6)], [one("a", 0, 1), one("b", 2, 3)]
    daemon = one("daemon", 0, 9)
    kinds = [compared(p, q) for p, q in ((together, together[::-1]), (together, apart[::-1]), (apart, together[::-1]),
                                         (apart, apart[::-1]), ([daemon, *apart], [daemon, *apart[::-1]]))]
    check("ignores the order only of processes that ran at the same time in upstream",
          kinds == [[], [], ["order"], ["order"], ["order"]], str(kinds))
    kinds = [compared([one("x", 0, 1, **p)], [one("x", 0, 1, **q)]) for p, q in
             ((dict(observed=True), {}), (dict(program="/a/git"), dict(program="/usr/bin/git")),
              (dict(observed=True, cwd="/a"), dict(observed=True, cwd="/b")), (dict(observed=True, cwd="/T/git-difftool.0Q8c03/right"), dict(observed=True, cwd="/T/git-difftool.Rere7X/right")))]
    check("finds another program and another directory", kinds == [["program"], ["program"], ["directory"], []], str(kinds))
    kinds = [compared([one("x", 0, 1, observed=True, variables=[f"GIT_QUARANTINE_PATH=/{a}"])],
                      [one("x", 0, 1, observed=True, variables=[f"GIT_QUARANTINE_PATH=/{b}"])]) for a, b in
             (("o/tmp_objdir-incoming-a1b2c3", "o/tmp_objdir-incoming-d4e5f6"), ("o/tmp_objdir-incoming-a1b2c3", "p/tmp_objdir-incoming-a1b2c3"),
              ("o/tmp_objdir-incoming-a1b2c3", "o/tmp_objdir-incoming-a1b2"), ("o/tmp_objdir-other-a1b2c3", "o/tmp_objdir-other-d4e5f6"))]
    check("ignores only the random part of the quarantine in variables", kinds == [[], *[["variables"]] * 3], str(kinds))
    tars = []
    for when, mode, contents in (1, 0o644, "a"), (2, 0o644, "a"), (1, 0o755, "a"), (1, 0o644, "b"):
        out = io.BytesIO()
        with tarfile.open(fileobj=out, mode="w", format=tarfile.USTAR_FORMAT) as t:
            info = tarfile.TarInfo("name")
            info.size, info.mtime, info.mode = 1, when, mode
            t.addfile(info, io.BytesIO(contents.encode()))
        tars.append(compare.archive(out.getvalue()).splitlines())
    check("compares the members of tar files with their headers", len(set(map(str, tars))) == 4, str(tars))
    check("explains the time of a member if upstream varies there", compare.explained(tars[0], tars[1], tars[1])
          and not compare.explained(tars[0], tars[0], tars[1]) and not compare.explained(tars[0], tars[1], tars[2]))
    for name in ".merge_file_{}\t{}\n", "/tmp/git-blob-{}/{}\n", "GIT_SHALLOW_FILE=/r/.git/shallow_{}\nx={}\n", "get http://x/a /r/.git/objects/bundles/tmp_uri_{}\n{}\n":
        a, b, c = (compare.text(name.format(*parts).encode(), None) for parts in
                   [("a1b2c3", "one"), ("d4e5f6", "one"), ("a1b2c3", "two")])
        check(f"ignores the random part of {name.strip()}", a == b != c, a + b + c)
    check("shows values that are not text, too", [compare.text(value, None) for value in (["15 to 2"], None, 1, True)] == ["['15 to 2']", "None", "1", "True"])
    a, b, *others = (compare.text(name.encode(), None) for name in ("/objects/bundles/tmp_uri_abcdef", "/objects/bundles/tmp_uri_ghijkl",
                     "/objects/bundles/tmp_url_ghijkl", "/objects/bundle/tmp_uri_ghijkl", "/objects/bundles/tmp_uri_ghijklm"))
    check("takes only tmp_uri_XXXXXX in objects/bundles for random", a == b and a not in others and len(set(others)) == 3, str((a, b, others)))
    folder = "/var/folders/ab/" + "x" * 30 + "/T/"
    for first, second, others in (folder + "a1B2_c3D4e/0001-x.patch", folder + "zzzzzzzzzz/0001-x.patch", [folder + "a1B2_c3D4e/0001-y.patch", folder + "a1B2_c3D4/0001-x.patch", folder + "a/a1B2_c3D4e/0001-x.patch", "/x" + folder + "a1B2_c3D4e/0001-x.patch"]), \
            ("/private" + folder + "a1B2_c3D4e", "/private" + folder + "zzzzzzzzzz", [folder + "a1B2_c3D4e"]), ("/tmp/a1B2_c3D4e", "/tmp/zzzzzzzzzz", ["/tmp/a1B2_c3D4ef", "/tmq/a1B2_c3D4e"]), \
            ("/var/tmp/a1B2_c3D4e/0001-x.patch", "/var/tmp/zzzzzzzzzz/0001-x.patch", ["/var/tmp/a1B2_c3D4e/0001-y.patch", "/var/tmp/a1B2_c3D4ef/0001-x.patch", "/x/var/tmp/a1B2_c3D4e/0001-x.patch"]), \
            ("/r/.git/.gitsendemail.header.a1B2_c", "/r/.git/.gitsendemail.header.zzzzzz", ["/r/.git/.gitsendemail.msg.zzzzzz", "/r/.git/.gitsendemail.header.zzzzzzz", "/r/.git/.gitsendemail.header.zzzzzz.x"]):
        a, b, *rest = map(compare.argument, (first, second, *others))
        check(f"takes only the random part of the names of git send-email for random: {first}", a == b and a not in rest, str((a, b, rest)))
    ed, ec = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI", "ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABB"
    for key, size, end in (ed, 43, " a key"), (ec, 87, "= a key"):
        x, y, *rest = map(compare.argument, (f"-S{key}{'x' * size}{end}", f"-S{key}{'/' * size}{end}", f"-S{key}{'y' * size}{end}s", f"-S{key}{'y' * (size - 1)}{end}",
                                             f"-S{key[:-1]}A{'y' * size}{end}", f"-S{key.replace('ed', 'ex').replace('256', '384')}{'y' * size}{end}", f"-s{key}{'y' * size}{end}"))
        check(f"takes only the part of an SSH key that ssh-keygen makes for random: {key.split()[0]}", x == y and x not in rest and len({*rest}) == 5, str((x, y, rest)))
    x, y, *rest = (compare.readable(data, is_file) for data, is_file in ((ssh_signature(1), True), (ssh_signature(2), True), (ssh_signature(1), False), (ssh_signature(2) + b"\0", True),
                   *((ssh_signature(2, **other), True) for other in ({"name": b"file"}, {"algorithm": b"sha256"}, {"kind": b"ssh-rsa"}, {"size": 65}))))
    check("shows of a file with one binary SSH signature all but the numbers", x == y and x not in rest and len({*rest}) == 6, str((x, y, rest)))
    packet = lambda *number, **other: base64.b64decode("".join(pgp(*number, **other)[2:-2]))
    x, y, *rest = (compare.readable(data, is_file) for data, is_file in ((packet(1), True), (packet(2), True), (packet(1), False), (packet(1) + b"\0", True), (packet(1) * 2, True),
                                                                         (packet(2, key=b"\2" * 20), True), (packet(2, algorithm=1), True)))
    check("shows of a file with binary signatures of GnuPG all but the times and numbers", x == y and x not in rest and len({*rest}) == 5, str((x, y, rest)))
    armoured = lambda *packets: [compare.FILE_ARMOUR[0], "Comment: x", "", *(text[i:i + 64] for text in [base64.b64encode(b"".join(packets)).decode()] for i in range(0, len(text), 64)),
                                 "=" + base64.b64encode(compare.checksum(b"".join(packets))).decode(), compare.FILE_ARMOUR[1]]
    x, y, *rest = (compare.signatures(armoured(*these)) for these in ((packet(1), packet(3)), (packet(2), packet(4)), (packet(1),), (packet(1), packet(3, key=b"\2" * 20)), (packet(1), b"\1\2")))
    check("shows an armoured file with two signatures likewise", x == y and x not in rest and len({*map(str, rest)}) == 3, str((x, y, rest)))
    line = "<> [cgi:error] [pid {}] AH1: {}"
    x, y, z, w = (compare.text(line.format(*v).replace("<>", "[Fri Dec 25 08:31:08.123456 2026]").encode(), None) for v in (("12:tid 12", "a"), ("13:tid 13", "a"), ("12:tid 12", "b"), ("12:x 12", "a")))
    check("ignores the numbers of a process and its thread in the log of Apache", x == y and len({x, z, w}) == 3, str((x, y, z, w)))
    x, y, z, w = (compare.argument(f"socks4://localhost/var/tmp/tmp.{v}") for v in ("XuGZYsKBSE/%2530.sock", "KeCtCceCQK/%2530.sock", "KeCtCceCQK/x.sock", "KeCtCceCQKx/%2530.sock"))
    check("ignores the random part of the name that mktemp -d gives to a directory", x == y and len({x, z, w}) == 3, str((x, y, z, w)))
    left, line, other = "r/.git/objects/bundles/tmp_uri_{}", "file 1 644 links 1", "file 2 644 links 1"

    def run(*states):
        return argparse.Namespace(result={}, states=list(compare.bundles([[str(n), 0, *state] for n, state in enumerate(states, 1)])))

    def differ(x, y):
        return [d[:3] for d in compare.compare_states(run(*x), run(*y))]
    one = [({left.format("aaaaaa"): line}, []), ({left.format("bbbbbb"): line, left.format("cccccc"): other}, []), ({}, [left.format("aaaaaa")])]
    two = [({left.format("zzzzzz"): line}, []), ({left.format("yyyyyy"): other, left.format("xxxxxx"): line}, []), ({}, [left.format("zzzzzz")])]
    check("files of bundles that are left are the same under other random names", differ(one, two) == [], str(differ(one, two)))
    wrong = [[two[0], ({left.format("yyyyyy"): other, left.format("xxxxxx"): other}, []), two[2]],  # other contents
             [two[0], ({left.format("yyyyyy"): other}, []), two[2]],  # one is missing
             [*two[:2], ({}, [])],  # one more is left
             [*two[:2], ({left.format("yyyyyy"): line}, [left.format("zzzzzz")])],  # one has got other contents
             [({"r/.git/objects/bundles/tmp_url_zzzzzz": line}, []), two[1], ({}, [])],  # another name
             [({"s/.git/objects/bundles/tmp_uri_zzzzzz": line}, []), two[1], ({}, [])],  # another repository
             [({left.format("zzzzzz.temp"): line}, []), two[1], ({}, [])]]  # not the finished file
    temp = [[({left.format(name): line}, [])] for name in ("aaaaaa.temp", "bbbbbb.temp", "bbbbbb.tmp", "bbbbbb")]
    check("the file that a download is written to first is the same under another random name", differ(*temp[:2]) == [] and all(differ(temp[0], x) for x in temp[2:]))
    drafts = [[({name: contents}, [])] for name, contents in (("r/.git/.gitsendemail.msg.aaaaaa", line), ("r/.git/.gitsendemail.msg.bbbbbb", line), ("r/.git/.gitsendemail.msg.bbbbbb", other),
                                                              ("r/.git/.gitsendemail.msg.bbbbbbb", line), ("r/.gitsendemail.msg.bbbbbb", line))]
    check("a message that git send-email leaves is the same under another random name, and only that", differ(*drafts[:2]) == [] and all(differ(drafts[0], x) for x in drafts[2:]))
    check("and stay listed with other contents, another number, another name or in another place", all(differ(one, x) for x in wrong), str([differ(one, x) for x in wrong]))
    for first, same, other in [("/x/.tmp-12-pack", "/x/.tmp-13-pack", "/y/.tmp-12-pack"),
                               ("--keep=fetch-pack 1 on a", "--keep=fetch-pack 2 on a", "--keep=receive-pack 1 on a"),
                               ("--refs-snapshot=/o/bitmap-ref-tips_abcdef", "--refs-snapshot=/o/bitmap-ref-tips_ghijkl",
                                "--refs-snapshot=/p/bitmap-ref-tips_abcdef")]:
        a, b, c = (compare.TEMPORARY.sub("<>", argument) for argument in (first, same, other))
        check(f"ignores only the temporary part of {first}", a == b != c, a + b + c)
    line = "13:31:17.0{} a.c:{}  | d0 | main  | region_leave | r1  |  0.01{} |  0.000{} | index  | label:{}\n"
    event = '{{"event":"{}","sid":"x","time":"2026-01-01T0{}:00:00.0Z","file":"a.c","line":{},"t_abs":0.0{}}}\n'
    a, b, c = (compare.text(line.format(*v).encode(), None) for v in
               [("44432", 12, 3456, 131, "x"), ("55555", 7, 5555, 132, "x"), ("44432", 12, 3456, 131, "y")])
    check("ignores times and source lines of trace2, but no labels", a == b != c, a + b + c)
    brief = "13:31:17.0{} a.c:{}|d0|main|region_leave|r1|0.01{}|0.000{}|index|label:{}\n"
    a, b, c = (compare.text(brief.format(*v).encode(), None) for v in
               [("44432", 12, 3456, 131, "x"), ("55555", 7, 5555, 132, "x"), ("44432", 12, 3456, 131, "y")])
    check("the same for the brief form", a == b != c, a + b + c)
    a, b, c = (compare.text(event.format(*v).encode(), None) for v in
               [("exit", 1, 2, 3), ("exit", 4, 5, 6), ("data", 1, 2, 3)])
    check("the same for its events", a == b != c, a + b + c)
    line = lambda *parts: b"".join(b"%04x%s" % (len(p) + 4, p) for p in parts) + b"0000"
    a, b, c, d = (compare.text(v, None) for v in (line(b"x\n", b"\2ab", b"\2c"), line(b"x\n", b"\2a", b"\2bc"),
                                                  line(b"x\n", b"\2a", b"\1bc"), line(b"x\n", b"\2ab", b"\2d")))
    pairs = [(line(b"a", b"b"), line(b"a\nb")), (line(b"a") + b"0000", line(b"a", b"0000")), (b"\xff", b"\\xff")]
    check("shows different packets and bytes differently", all(compare.text(x, None) != compare.text(y, None) for x, y in pairs))
    check("ignores where packets of a side band end, but not the band or the data", a == b and a != c and a != d, a + b + c + d)
    a, b, *others = (compare.text(v, None) for v in (line(b"x", b"PACKab", b"\2c") + b"ok a\n", line(b"x", b"PACKa", b"b\2c") + b"ok a\n",
                                                     line(b"x", b"PACKa", b"bc") + b"ok b\n",
                                                     line(b"x", b"PACKabc") + line(b"y"), line(b"xPACKab", b"c"), line(b"xPACKa", b"bc")))
    check("ignores where packets of a pack end, and only of a pack", a == b and a not in others and others[2] != others[3], a + b + str(others))
    a, b, *others = (compare.text(f'127.0.0.1 - - [24/Dec/2026:01:28:22 +0000] "{v}\n'.encode(), None) for v in (
        'POST /a/git-receive-pack HTTP/1.1" 200 578', 'POST /a/git-receive-pack HTTP/1.1" 200 583', 'POST /a/git-receive-pack HTTP/1.1" 401 578',
        'POST /a/git-upload-pack HTTP/1.1" 200 578', 'POST /a/git-upload-pack HTTP/1.1" 200 583'))
    check("ignores the size only of the answers of git receive-pack", a == b and a not in others and others[1] != others[2], a + b)
    name = 'PUT /a/objects/50/{}_{} HTTP/1.1" 201 323'
    a, b, c = (compare.text(f'127.0.0.1 - - [24/Dec/2026:01:28:22 +0000] "{name.format(x * 38, y * 40)}\n'.encode(), None) for x, y in ("aa", "ab", "ba"))
    check("ignores only the token in a temporary name of git http-push", a == b != c, a + b + c)
    logs = ['127.0.0.1 - {} [24/Dec/2026:01:28:2{} +0000] "GET /{} HTTP/1.1" 200 57\n',
            "[Wed Dec 23 23:04:23.50906{1} 2026] [cgi:error] [pid 7{1}] [client 127.0.0.1:5{1}] {0} AH01215: {2}\n"]
    for log in logs:
        a, b, *others = (compare.text(log.format(*v).encode(), None) for v in (("-", 1, "x"), ("-", 2, "x"), ("u", 1, "x"), ("-", 1, "y"), ("u", 2, "x")))
        check("ignores times, processes and ports in the logs of the server, but no user or request", a == b and a not in others and others[0] == others[2], a + b)
    event = '{{"event":"{}","sid":"20260101T000000.00000{}Z-Hx-P0000000{}","thread":"main","pid":{}}}\n'
    a, b, c = ("".join(event.format(*v) for v in lines) for lines in
               [(("x", 1, 1, 1), ("y", 2, 2, 2), ("z", 1, 1, 3)), (("x", 3, 3, 4), ("z", 3, 3, 5), ("y", 4, 4, 6)),
                (("x", 3, 3, 4), ("y", 4, 4, 6), ("z", 4, 4, 5))])
    a, b, c = (compare.text(lines.encode(), None) for lines in (a, b, c))
    check("ignores the order of parallel processes in events, but not which has an event", a == b != c, a + b + c)
    one, two = "20260101T000000.000001Z-Hx-P00000001", "20260101T000000.000001Z-Hx-P0000000{}"
    event = '{{"event":"{}","sid":"{}/{}","thread":"main","argv":["git","--keep={}-pack {} on x"]}}\n'
    a, b, *others = (compare.text("".join(event.format(name, one, two.format(n), what, pid) for name, n, what, pid in lines).encode(), None)
                     for lines in [(("a", 2, "fetch", 5), ("b", 3, "fetch", 6)), (("b", 2, "fetch", 7), ("a", 3, "fetch", 8)),
                                   (("a", 2, "fetch", 5), ("b", 2, "fetch", 6)), (("a", 2, "receive", 5), ("b", 3, "fetch", 6)),
                                   (("a", 2, "fetch", 5), ("a", 3, "fetch", 6))])
    check("ignores which of two parallel processes writes first, and their ids in arguments", a == b and a not in others, a + b)
    a, b, c = (compare.text(b'{"event":"error","msg":"%d","fmt":"' + v + b'"}\n', None) for v in
               (rb'in \"%-*.5d\" %5llu%%', rb'in \"%s\" %s%%', rb'at \"%s\" %s%%'))
    check("ignores only the kind of conversion in formats", a == b != c and '"msg":"%d"' in a, a + b + c)
    same = b"13:31 a.c:7 | 0.012345 |"
    check("leaves other files with times as they are", compare.text(same, None) == same.decode())
    zips = []
    for when, contents in (1, "a"), (2, "a"), (1, "b"):
        out = io.BytesIO()
        with zipfile.ZipFile(out, "w") as z:
            z.writestr(zipfile.ZipInfo("name", (2026, 1, when, 0, 0, 0)), contents)
        zips.append(compare.text(b"before" + out.getvalue(), None))
    check("compares the members of zip files with their directory", len(set(zips)) == 3, str(zips))
    rules = [["*", "*", ".*", lines, rule, ""] for lines, rule in (("t.*", "environment"), ("p.*", "proven"))]
    results = [compare.by_rules(rules + more, *lines)[1] for more, lines in [
        ([], (["t 1", "x"], ["x"])), ([], (["t 1", "p", "x"], ["x"])), ([], (["p", "x"], ["p", "x"])), ([], (["t 1", "x"], ["y"])),
        ([], (["x", "y"], ["y", "x"])), ([["", "", "", "order", "proven", ""]], (["x", "y"], ["y", "x"])),
        ([["", "", "", "order", "proven", ""]], (["x", "y"], ["y"])),
        *(([["", "", "", r"order but q \d", "proven", ""]], (["x", "q 1", "y"], right)) for right in (["y", "x", "q 2", "q 3"], ["y", "q 1"], ["x", "y", "q"]))]]
    check("applies rules only to what they name", results == ["environment", "proven", "", "", "", "proven", "", "proven", "", ""], str(results))
    codes = [compare.by_rules([["", "", "", "0|141", "proven", ""]], [x], [y])[1] for x, y in (("0", "141"), ("0", "128"), ("signal 13", "0"))]
    check("explains only the statuses that a rule names", codes == ["proven", "", ""], str(codes))
    check("explains only lines that come and go in upstream", compare.explained(["a", "b", "c"], ["a"], ["a", "c"])
          and not compare.explained(["a", "b"], ["a"], ["b"]) and not compare.explained(["a", "b"], ["a"], ["a", "b", "b"])
          and not compare.explained(["a", "b"], ["a"], ["a", "b", "d"]))
    check("explains only words that change in upstream", compare.explained(["a 1 b"], ["a 2 b"], ["a 3 b"])
          and not compare.explained(["a 1 b"], ["a 2 b"], ["a 1 c"]))
    check("explains only the same kind of word", compare.explained(["a 1234abc"], ["a 77aa66b"], ["a 9876fed"])
          and not any(compare.explained(["a 1234abc"], ["a 77aa66b"], [x]) for x in ("a (null)", "a 9876fedc", "a")))
    check("explains no other order than upstream has", compare.explained(list("abcd"), list("acbd"), list("acbd"))
          and not compare.explained(list("abcd"), list("acbd"), list("bacd"))
          and not compare.explained(list("abcd"), list("abcd"), list("acbd"))
          and not compare.explained(["a", "b", "c 1"], ["a", "b", "c 2"], ["b", "a", "c 3"]))
    check("explains no line that is missing because upstream moves it", not compare.explained(list("abcd"), list("acbd"), list("acd")))
    entry = "100644 e69de29bb2d1d6434b8b29ae775ad8c2e48c5391 0 {}\tstat file size {} valid 0"
    index = [[entry.format("a", a), entry.format("b", b)] for a, b in [(1, 2), (0, 2), (1, 0), (1, 3)]]
    check("knows the marks of racy entries", compare.racy(*index[:2]) and compare.racy(index[0], index[2])
          and not compare.racy(index[0], index[3]) and not compare.racy(index[0], index[0]))
    trace = "packet: {:>12}> {}\n"
    a, b, c = ("".join(trace.format(*v) for v in lines) for lines in
               [(("fetch", 1), ("upload-pack", 2), ("fetch", 3)), (("upload-pack", 2), ("fetch", 1), ("fetch", 3)),
                (("fetch", 3), ("fetch", 1), ("upload-pack", 2))])
    a, b, c = (compare.text(lines.encode(), None) for lines in (a, b, c))
    check("ignores the order of packets only between two programs", a == b != c, a + b + c)
    a, b, c, d = (compare.text(b"stateless-connect\n" + v, None) for v in (
        b"push\n\nok\n\n0008ACK\n00000008\x01abc0000", b"push\n\nok\n\n0008ACK\n00000006\x01a0007\x01bc0000",
        b"push\n\nok\n\n0008ACK\n00000008\x01abd0000", b"fetch\n\nok\n\n0008ACK\n00000008\x01abc0000"))
    check("shows packets after the answers of a remote helper, and these", a == b and a not in (c, d), a + b + c + d)
    dump = "base {}\n100644 {} 0\tx\nreplacements:{}\ndeletions:\n"
    a, b, *others = (compare.text(v.encode(), None) for v in (dump.format("1" * 40, "3" * 40, " 1"), dump.format("2" * 40, "3" * 40, " 1"), dump.format("2" * 40, "4" * 40, " 1"),
                                                             dump.format("2" * 40, "3" * 40, " 1 2"), dump.format("1" * 40, "3" * 40, " 1").replace("replace", "x")))
    check("ignores the hash of the shared index in what test-tool shows, and nothing else there", a == b and a not in others, a + str(others))
    a, b = (compare.text(f"base {n * 40}\nx\n".encode(), None) for n in "12")
    check("compares it in other files", a != b)
    tls = "=> Send SSL data, {} bytes (0x00000{})\n=> Send SSL data: {}\n<= Recv SSL data: {}\n== Info:  start date: Dec 24 16:0{}:33 2026 GMT\n== Info:  subject: CN={}\n<= Recv header: date: Thu, 24 Dec 2026 16:0{}:34 GMT\n"
    a, b, *others = (compare.text(tls.format(*v).encode(), None) for v in ((5, 5, "..a", "x", 1, "h", 1), (5, 5, "b..", "..", 2, "h", 2), (6, 6, "b..", "..", 2, "h", 2), (5, 5, "b..", "..", 2, "i", 2)))
    check("ignores the bytes of TLS and the times of its certificate in the output of curl, but not how many bytes, or for whom", a == b and a not in others, a + str(others))
    a, b = (compare.text(f"=> Send header: {v}\n=> Send data: {v}\n".encode(), None) for v in "xy")
    check("compares what is sent beside that", a != b)
    head, piece = "<= Recv header: Date: Thu, 24 Dec 2026 04:{}:58 GMT\n== Info: Found bundle for host: 0x{} [serially]\n", "{} data, {:010} bytes (0x{:08x})\n{}"
    data = lambda *parts, way="<= Recv", at="": "".join(at + line + "\n" for part in parts for line in piece.format(
        way, len(part), len(part), "\n".join(f"{way} data: {part[i:i + 60]}" for i in range(0, len(part), 60))).splitlines())
    long, at = "x" * 100, "04:19:58.123456 http.c:1020              "
    a, b, *others = (compare.text(v.encode(), None) for v in (
        head.format(19, "7f0") + data(long, "0..") + "end\n", head.format(20, "6a10") + data(long[:70], long[70:] + "0..") + "end\n",
        head.format(19, "7f0") + data(long, "0.") + "end\n", head.format(19, "7f0") + data(long, "1..") + "end\n",
        head.format(19, "7f0") + data(long) + "end\n" + data("0.."), head.format(19, "7f0").replace("Date", "Expires") + data(long, "0..") + "end\n"))
    check("ignores in which pieces curl got the data, but no byte, no place and no other header", a == b and a not in others, a + b + str(others))
    a, b, c, d = (compare.text(data(*v, way=way, at=at).encode(), None) for *v, way in
                  (("ab", "cd", "<= Recv"), ("abcd", "<= Recv"), ("ab", "cd", "=> Send"), ("abcd", "=> Send")))
    check("the same in GIT_TRACE_CURL, but not for what is sent", a == b and c != d, a + b + c + d)
    a, b, *others = (compare.text(f'<= Recv header: ETag: {v}\n'.encode(), None) for v in ('W/"39-663"', 'W/"39-77a"', 'W/"3a-663"', '"39-663"'))
    check("ignores the time in an ETag, but not the size", a == b and a not in others, a + b + str(others))
    perf = "11:22:33.123456 f.c:{}            | d{} | {:<24} | {:<12} |     | {:9.6f} |           |              | {}\n"
    lines = [(0, "main", "start", "x"), (1, "main", "start", "y"), (1, "main", "child_exit", "[ch0] pid:{} code:0"), (0, "main", "child_ready", "[ch1] pid:{} ready:ready"),
             (1, "th01:ipc-accept", "thread_start", ""), (1, "th02:ipc-worker", "thread_start", ""), (1, "th02:ipc-worker", "region_enter", "label:handle_client"),
             (1, "th02:ipc-worker", "data", "request:1"), (1, "th02:ipc-worker", "region_enter", "label:handle_client"), (1, "th02:ipc-worker", "data", "request:2"), (1, "th03:ipc-worker", "thread_start", "")]
    show = lambda lines, pid: compare.text("".join(perf.format(i + pid, depth, thread, event, i + .5, what.format(pid)) for i, (depth, thread, event, what) in enumerate(lines)).encode(), None)
    # The other threads get other numbers, the second client another worker, and the processes write at other times.
    moved = [lines[1], lines[0], lines[3], lines[2], (1, "th03:ipc-accept", "thread_start", ""), (1, "th01:ipc-worker", "thread_start", ""), *((d, "th01:ipc-worker", *e) for d, _, *e in lines[8:10]),
             lines[5], *lines[6:8]]
    a, b, *others = show(lines, 7), show(moved, 77), show(lines[:-1], 7), show([*lines[:9], (1, "th02:ipc-worker", "data", "request:3"), lines[10]], 7), \
        show([lines[0], lines[2], lines[1], *lines[3:]], 7), show([(*x[:3], x[3].replace("code:0", "code:1")) for x in lines], 7), show([lines[7], *lines[:7], *lines[8:]], 7)
    check("groups GIT_TRACE2_PERF by depth and thread, without the numbers of threads and processes, and compares the rest", a == b and a not in others, a + b)
    event = '{{"event":"{}","sid":"20261224T182120.004464Z-Hd2818c95-P0000{}","thread":"{}","time":"1",{}}}\n'
    enter = '"nesting":1,"category":"fsmonitor","label":"handle_client"'
    request = '"category":"fsmonitor","key":"request","value":"{}"'.format
    show = lambda *lines: compare.text("".join(event.format(*x) for x in lines).encode(), None)
    a, b, *others = (show(("start", p, "main", '"x":1'), ("thread_start", p, one, '"x":1'), ("region_enter", p, one, enter), ("data", p, one, request(r)), ("thread_start", p, two, '"x":1'),
                          ("region_enter", p, two, enter), ("data", p, two, request(q))) for p, one, two, r, q in
                     (("1111", "th01:ipc-worker", "th02:ipc-worker", "1798136480002623000", "builtin:0.12.20261224T182120.004464Z:0"),
                      ("2222", "th02:ipc-worker", "th01:ipc-worker", "builtin:0.345.20261225T182120.004464Z:0", "1798136480007054000"),
                      ("1111", "th01:ipc-worker", "th02:ipc-worker", "1798136480002623000", "builtin:0.12.20261224T182120.004464Z:1"),
                      ("1111", "th01:ipc-worker", "th02:ipc-worker", "1798136480002623000", "builtin:1.12.20261224T182120.004464Z:0"),
                      ("1111", "th01:ipc-worker", "th02:ipc-worker", "17981364800026230", "builtin:0.12.20261224T182120.004464Z:0"),
                      ("1111", "th01:ipc-worker", "th02:fsm-listen", "1798136480002623000", "builtin:0.12.20261224T182120.004464Z:0")))
    check("in events the workers share the clients, and of a token the session and the number of the event count", a == b and a not in others, a + b)
    trace = "requested token: {0}\nfsmonitor: unsupported V1 protocol '{0}'\ncookie-wait: '{1}-{2}' '/t/.git/fsmonitor--daemon/cookies/{1}-{2}'\ncookie-seen: '{1}-{2}'\nTruncate: mark (0,{0:.10})\nresponse token: builtin:0.{1}.20261224T131017.003369Z:{3}\n"
    a, b, *others = (compare.text(trace.format(str(v[0]), *v[1:]).encode(), None) for v in ((1798117917001952000, 12, 0, 0), (1798117917002533000, 345, 0, 0), (0, 12, 0, 0), (1798117917001952000, 12, 1, 0), (1798117917001952000, 12, 0, 1)))
    check("of the names in GIT_TRACE_FSMONITOR only the process and the time are ignored", a == b and a not in others, a + str(others))
    a, b, *others = (compare.text(v.encode(), None) for v in (*(event.format("cmd_ancestry", "1111", "main", f'"ancestry":[{x}]') for x in (
        '"git","bash","Python","Python","bash","launchd"', '"git","bash","Python","launchd"', '"git","git","bash","Python","launchd"', '"bash","Python","launchd"', '"git","sh","Python","launchd"')),))
    check("ignores among the parents of a process only those of the script", a == b and a not in others, a + str(others))
    a, b, *others = (compare.text(perf.format(1, 0, "main", "cmd_ancestry", 1, f"ancestry:[{x}]").encode(), None) for x in ("git bash Python Python bash", "git bash Python", "git git bash Python", "git sh Python"))
    check("likewise in GIT_TRACE2_PERF", a == b and a not in others, a + str(others))
    # What git checkout sends to its worker, as C and as ori have it in memory
    oid = bytes(range(20)) + bytes(12)
    line = lambda data: f"{len(data) + 4:04x}".encode() + data
    c_item = lambda number, mode, crlf, ident, encoding, path, oid=oid: line(struct.pack("=Q32sIIIiQQ", number, oid, 1, mode, crlf, ident, len(encoding), len(path)) + encoding + path)
    item = lambda number, mode, crlf, ident, encoding, path, oid=oid: line(struct.pack("=QB32sIBBI", number, 1, oid, mode, crlf, ident, len(encoding)) + encoding + path)
    first = 0, 0o100644, 5, 1, b"utf-16", b"a/b"
    a, b, *others = (compare.worker_items(v + b"0000") for v in (c_item(*first), item(*first), item(1, *first[1:]), item(0, 0o100755, *first[2:]), item(*first[:2], 6, *first[3:]), item(*first[:3], 0, *first[4:]),
                                                                item(*first[:4], b"utf-8", b"a/b"), item(*first[:5], b"a/c"), item(*first, oid[::-1]), item(*first)[:-1] + b"\0", item(*first) * 2))
    check("compares each field of what a checkout worker gets, not its place", a and a == b and a not in others, str((a, b, others)))
    check("and leaves what is no such item", {compare.worker_items(v) for v in (item(*first)[:-1], b"000", line(b"x" * 80), b"zzzz")} == {None})
    kinds = [compared(*([processes.Process(0, ["git", name], start=0, last=1, observed=True, streams={0: [v, len(v), 0], 1: [b"", 0, 0], 2: [b"", 0, 0]})] for v in pair)) for name, pair in
             (("checkout--worker", (c_item(*first), item(*first))), ("checkout--worker", (c_item(*first), item(*first[:5], b"a/c"))), ("other", (c_item(*first), item(*first))))]
    check("does so only for that program", kinds == [[], ["stdin"], ["stdin"]], str(kinds))
    side = lambda *parts: b"".join(line(p) for p in parts) + b"0000"
    a, b, *others = (compare.text(side(*v), None) for v in ((b"packfile\n", b"\2Total 3", b"\1PACKab", b"\1c", b"\2\n"), (b"packfile\n", b"\2Total 3", b"\2\n", b"\1PACKa", b"\1bc"), (b"packfile\n", b"\2Total 3", b"\2\n", b"\1PACKa", b"\1cb"),
                                                           (b"packfile\n", b"\2Total 4", b"\2\n", b"\1PACKa", b"\1bc"), (b"\1PACKabc", b"packfile\n", b"\2Total 3", b"\2\n"), (b"packfile\n", b"\2Total 3", b"\1PACKabc")))
    check("puts the parts of each side band together while a pack is sent, and changes no byte", a == b and a not in others, a + str(others))
    a, b = (compare.text(side(*v), None) for v in ((b"\1x", b"\2y", b"\1z"), (b"\1xz", b"\2y")))
    check("not where no pack is sent", a != b)
    for path, good in ("/v/T//.git_cron_edit_tmp{}", True), ("/v/T/git-difftool.{}/left/", True), ("/v/T/git-difftoolx.{}/left/", False), ("/v/T/git-difftool.{}x/left", False), ("/v/T//.git_cron_edit_x{}", False), ("/v/T//.git_cron_edit_tmp{}x", False), \
            ("/r/.git/schedule_daily_{}.xml", True), ("/r/.git/schedule_daily_{}", True), ("/r/.git/schedule_x_{}.xml", False), ("/r/.git/schedule_daily_{}.xmlx", False):
        kinds = [compare.name(processes.Process(0, ["crontab", path.format(v)], start=0, last=1)) for v in ("dTu1N5", "SIzNkp")]
        check(f"the random name of a file for crontab or schtasks or a directory of git difftool: {path}", (kinds[0] == kinds[1]) == good, str(kinds))
    rate = "Writing objects: 100% ({}/12), {} KiB | {}/s, done.\n(1/1), 306 bytes | {}/s, done."
    a, b, *others = (compare.text(rate.format(*v, v[2]).encode(), None) for v in ((12, "1.02", "349.00 KiB"), (12, "1.02", "1.02 MiB"), (12, "1.03", "1.02 MiB"), (11, "1.02", "1.02 MiB")))
    check("ignores the rate of a transfer, but not what is transferred", a == b and a not in others, a + b + str(others))


def pgp(number, kind=0, key=b"\1" * 20, algorithm=17, hashed_with=8, extra=b""):
    """The lines of a signature as GnuPG makes them; NUMBER decides about the time and the numbers in it."""
    part = lambda data: struct.pack(">H", len(data)) + data
    sub = lambda kind, value: bytes([len(value) + 1, kind]) + value
    body = bytes([4, kind, algorithm, hashed_with]) + part(sub(33, b"\4" + key) + sub(2, struct.pack(">I", 1700000000 + number)) + extra) + part(sub(16, key[-8:]))
    body += bytes([number, 7]) + 2 * (struct.pack(">H", 160 - number) + bytes([255 >> number]) + bytes([number]) * 19)
    packet = bytes([0x88, len(body)]) + body
    text = lambda data: base64.b64encode(data).decode()
    return [compare.ARMOUR[0], "", *(text(packet)[i:i + 64] for i in range(0, len(text(packet)), 64)), "=" + text(compare.checksum(packet)), compare.ARMOUR[1]]


def gpgsm(number, digest=b"\1" * 32, certificate=b"\2" * 40, digits=256, wrong=b"", indefinite=True):
    """The same of gpgsm, a structure in DER or, as gpgsm writes the outer part, with lengths that are not known before."""
    def node(tag, *inside, open_=False):
        body = b"".join(inside)
        size = len(body)
        return bytes([tag, 0x80]) + body + b"\0\0" if open_ and indefinite else bytes([tag]) + (bytes([size]) if size < 128 else b"\x82" + size.to_bytes(2)) + body
    name = lambda number: node(6, bytes.fromhex("2a864886f70d01") + bytes(number))
    when = node(0x17, b"2612250849%02dZ" % number)
    signer = node(0x30, node(2, b"\1"), node(0x30, name([1, 1])), node(0x30, name([2, 1])),
                  node(0xa0, node(0x30, name([9, 5]), node(0x31, when)), node(0x30, name([9, 4]), node(0x31, node(4, digest)))),
                  node(0x30, name([1, 1])), node(4, bytes([number]) * digits), wrong)
    data = node(0x30, name([7, 2]), node(0xa0, node(0x30, node(2, b"\1"), node(0x31), node(0x30, name([7, 1])), node(0xa0, node(0x30, certificate[:0], node(4, certificate))),
                                                  node(0x31, signer), open_=True), open_=True), open_=True)
    text = base64.b64encode(data).decode()
    return [compare.CMS_ARMOUR[0], *(text[i:i + 64] for i in range(0, len(text), 64)), compare.CMS_ARMOUR[1]]


def ssh_signature(number, name=b"git", algorithm=b"sha512", kind=b"ssh-ed25519", size=64):
    string = lambda v: struct.pack(">I", len(v)) + v
    return b"SSHSIG\0\0\0\1" + b"".join(map(string, (string(kind) + string(bytes([number]) * 32), name, b"", algorithm, string(kind) + string(bytes([number + 5]) * size))))


def answer(body, *chunks, length=None, status="200 OK", end=True, more=""):
    """The lines of an answer in a trace of curl: in chunks of these sizes, or with its length."""
    header = lambda text: [f"<= Recv header, {len(text) + 2:010} bytes (0x{len(text) + 2:08x})", f"<= Recv header: {text}"]
    data, at = "" if chunks else body, 0
    for size in chunks:
        data, at = f"{data}{size:x}..{body[at:at + size]}..", at + size
    data += ("0...." if chunks and end else "") + more
    return ["=> Send header: GET /x HTTP/1.1", *header(f"HTTP/1.1 {status}"), *header("Transfer-Encoding: chunked" if chunks else f"Content-Length: {length or len(body)}"),
            *header("Content-Type: x"), f"<= Recv data, {len(data)} bytes: {data}", "== Info: Connection #0 to host 127.0.0.1 left intact"]


def background(_):
    """The parents of processes that a program leaves in the background."""
    def log(*records):
        out = b""
        for at, pid, kind, a, *strings in records:
            payload = struct.pack("<i", strings[0]) if kind == "A" else b"".join(s.encode() + b"\0" for s in strings)
            out += processes.HEAD.pack(0x5342534F, len(payload), ord(kind), pid, a, 0, int(at * 10 ** 9)) + payload
        return out

    def tree(found):
        return [(p.argv[-1], p.status, tree(p.children)) for p in found]
    gc = [(0, 5, "A", 0, 1), (0, 5, "S", 0, "/", "gc"), (.1, 6, "F", 5), (.2, 5, "E", 0)]
    for name, late in ("at once", .3), ("a long time after its parent", 9):
        found = tree(processes.read(log(*gc, (late, 6, "E", 3)), []))
        check(f"knows the parent of a process that ends {name}", found == [("gc", 0, [("(fork)", 3, [])])], str(found))
    found = tree(processes.read(log((0, 4, "A", 0, 1), (0, 4, "S", 0, "/", "top"), (0, 5, "X", 4, "gc", "gc"), *gc, (.3, 4, "W", 5), (9, 6, "E", 3)), []))
    check("also if somebody has waited for the parent", found == [("top", None, [("gc", 0, [("(fork)", 3, [])])])], str(found))
    found = tree(processes.read(log(*gc, (.3, 7, "F", 6), (8, 7, "X", 1, "repack", "repack"), (9, 7, "S", 0, "/", "repack"), (9, 6, "E", 3)), []))
    check("knows what a process in the background starts", found == [("gc", 0, [("(fork)", 3, [("repack", None, [])])])], str(found))
    found = tree(processes.read(log(*gc[:2], gc[3], (9, 8, "A", 0, 5), (9, 8, "S", 0, "/", "new")), []))
    check("gives what a shell starts no parent that had its process id long before", found == [("gc", 0, []), ("new", None, [])], str(found))


def rules(_):
    """What each rule explains, and real differences beside that, which it must leave."""
    every = compare.read_rules(compare.DIFFERENCES.read_text())
    line = "t1-*\t{}state\tx\torder\tproven\twhy"
    read = [[r[0] for r in compare.read_rules(line.format(f"{on}\t"), system)] for on in ("darwin", "linux", "both") for system in ("darwin", "linux")]
    check("applies a rule only on its system", read == [["t1-*"], [], [], ["t1-*"], ["t1-*"], ["t1-*"]], str(read))
    for bad in line.format(""), line.format("windows\t"), line.format("\t"):
        try:
            compare.read_rules(bad)
            check(f"refuses a rule without a system: {bad!r}", False)
        except SystemExit:
            check(f"refuses a rule without a system: {bad!r}", True)
    other = {"darwin": "linux", "linux": "darwin"}[sys.platform]
    only = [r for r in every if r not in compare.read_rules(compare.DIFFERENCES.read_text(), other)]
    check("has the rules of this system and no others", compare.examined() == compare.read_rules(compare.DIFFERENCES.read_text() + compare.LOCAL, sys.platform)
          and bool(only) and all(r in compare.examined() for r in only) and any(r not in compare.examined() for r in every))
    H, G, I = "1" * 40, "2" * 40, "f2377b316d0d92e3c29a2d6dba598ca02fb80e9c"
    entry = lambda oid, path, stat, size: f"100644 {oid} 0 {path}\tstat {stat} size {size} valid 0 extended 0 flags 0000 length {len(path)}"
    log = '127.0.0.1 - {} <> "{} {}/x HTTP/1.1" {}'.format
    asked, put, move = log("-", "PUT", "/auth/dumb", "401 421"), log("u", "PUT", "/auth/dumb", "201 9"), log("u", "MOVE", "/auth/dumb", "201 9")
    push = "git push http://127.0.0.1:55540/auth/dumb/test_repo.git HEAD > git remote-http x"
    sent, got, token = "=> Send header: ", "<= Recv header: ", "<opaquelocktoken:" + "0" * 36 + ">"
    old, new = (f"{got}Last-Modified: Thu, 24 Dec 2026 04:38:{n} GMT" for n in (41, 47))
    archive = "git archive --remote=http://h/auth/smart/bare.git HEAD > git remote-http x"
    kept = "trace: built-in: git index-pack --stdin --fix-thin '--keep=fetch-pack {} on host' --promisor".format
    fetch = "git -C local fetch > git remote-http origin http://127.0.0.1:55703/one_time_script/repo"
    refused = "git send-email --dry-run main > git-send-email --dry-run main > git rev-parse --verify --quiet main"
    usage = [line.replace("\\", "") for r in every if r[0] == "t7407-*:6" for line in r[3].removeprefix("block ").split("\\n")]
    ours, theirs = (f"fatal: {who}: not our ref b67c31d27ec6d7218077d10c29bda2862c072fc8" for who in ("git upload-pack", "remote error: upload-pack"))
    sub = [("2edac7811406b9e43f9a35ae5ec4737a14123c98", ".gitmodules", 48), ("cb86f59c3a97156b1a8c87577a2f4c0c1afbd887", "frotz/nitfol", 6)]
    index = [[entry(oid, path, stat, size) for oid, path, size in sub] for stat in ("file", "file-ctime-mtime-ino")]
    a = "78981922613b2afb6025042ff6bd878ac1994e85"
    tag = lambda *signature, payload="message": ["object " + H, "type commit", "", payload, *signature]
    one, two = pgp(1), pgp(2)
    signed = lambda signature, payload="message", first="gpgsig ": ["tree " + H, *(prefix + line for prefix, line in zip([first, *" " * len(signature)], signature)), "", payload]
    get = '127.0.0.1 - - <> "GET /smart_namespace/repo.git/objects/{} HTTP/1.1" {} {}'.format
    ipc = lambda names: ["file 644 links 1", *(f"sent:{c}{n:0>8} rcvd:{c}{n:0>8}" for c, n in names.split()), "client (good 4)"]
    asks = [get("aa/1", 200, 10), get("bb/2", 200, 20)]
    def ssh(number, prefix, first, **other):
        data = base64.b64encode(ssh_signature(number, **other)).decode()
        return [first + compare.SSH_ARMOUR[0], *(prefix + data[i:i + 70] for i in range(0, len(data), 70)), prefix + compare.SSH_ARMOUR[1]]
    offset = "incorrect object offset for oid[{}] = {}: 70{} != {}".format
    marked = [("1b76360d2432b69f970d2ce5cd6f0772e85f8f22", "name  with 'sq' and $x", 46), ("351f4ba825db77a6a48f03bd3652b8660539c8d9", "test.i", 100)]
    checked = lambda *sizes: [entry(oid, path, "file", size) for (oid, path, _), size in zip(marked, sizes)]
    bug = ["START", "init handshake complete", "IN: clean a 57 [OK] -- OUT: 57 . [OK]", "STOP"]
    ed = "0b968294884af115eb5a1b941b3dabd48470c3bb"
    packed3 = [[f"{oid} commit 217", f"{oid} tree 69", f"{oid} blob 6"] for oid in (H, G)]
    count, always = "echo . >>count; sed s/^/clean:/", 'test-tool rot13-filter --always-delay --log="/r/trash directory.t2082-x/delayed.log" clean smudge delay'
    cleaned = ["START", "init handshake complete", *(f"IN: clean {name}.d 5 [OK] -- OUT: 5 . [OK]" for name in "WX"), "STOP"]
    hello = "100644 ce013625030ba8dba906f756967f9e9ca394464a 0 hello\tstat {} size 6 valid 0 extended 0 flags 0000 length 5".format
    schedule = "error: unable to create '/r/trash directory/repo/.git/objects/schedule.lock': {}.".format
    said = '[GNUPG:] SIG_ID {} 2026-12-{} {}'.format
    valid = lambda day, seconds, key="A" * 40, rest="0 4 0 1 10 00": f"[GNUPG:] VALIDSIG {key} 2026-12-{day} {seconds} {rest} {key}"
    old_fetch = "git -C http_child -c protocol.version=2 fetch http://127.0.0.1:1/one_time_script/http_parent > git remote-http x"
    dumb = lambda name, answer: f'127.0.0.1 - - <> "GET /auth/dumb/repo.git/objects/{name * 2}/{name * 38} HTTP/1.1" {answer}'
    sent_off, modified = "== Info: Request completely sent off", "<= Recv header: Last-Modified: Fri, 25 Dec 2026 07:37:2{} GMT".format
    keep = "trace: built-in: git index-pack --stdin --fix-thin '--keep=fetch-pack {} on host' --promisor --fsck-objects".format
    said_by = "<> [cgi:error] <> [client 127.0.0.1:<>] AH01215: stderr from /t/git-http-backend: {}".format
    filters = [f"fatal: {what}filter 'blob:none' not supported" for what in ("", "remote error: ")]
    fetching = "git fetch --recurse-submodules origin refs/changes/3:refs/heads/my_branch"
    wire = "packet:   fetch-pack< {}".format
    huge, trace_of = "\x1b[32m+\x1b[m\x1b[32m", "trace: built-in: git fast-{} --x".format
    old_pack, new_pack = (f"P pack-{name}.pack" for name in ("672d890c96136722b9834703f2b2d9e00b95a292", "99ea051c2bd7708f7813b09286b0fc5545dda95d"))
    server = "git -C server -c repack.writebitmaps=false repack -a -d > "
    tls, got_data = ["<= Recv SSL data, 0000000005 bytes (0x00000005)", "<= Recv SSL data: <>"], lambda data: f"<= Recv data, {len(data)} bytes: {data}"
    task, bits = "trace: run_command: git -c fetch.bundleURI= fetch --append one", lambda digit: f"Found bitmap for '{H}'. 768 bits / {digit * 8} checksum"
    enter = "<time> <place> | d0 | main                     | {} | r1  | {} | {} | {}".format
    lock_lines = [enter("region_enter", "<time>", "         ", "index        | label:do_write_index /t/worktree/.git/index.lock"), enter("region_enter", "<time>", "         ", "cache_tree   | ..label:write"),
               enter("region_leave", "<time>", "<time>", "cache_tree   | ..label:write"), *(enter("data        ", "<time>", "<time>", f"index        | ..write/{what}") for what in ("version:3", "cache_nr:5")),
               enter("region_leave", "<time>", "<time>", "index        | label:do_write_index /t/worktree/.git/index.lock")]
    marked_root = "untracked dir '' valid {} check_only False exclude 23dda0c04bfe9f71e3477f4d9f66afc14ad1fad1 []".format
    place = "/r/trash directory.t6500-x/expired/pack"
    expired = f"git -C cruft--max-size gc --cruft --expire-to={place} > git repack -d --expire-to={place} > git pack-objects --local {place} --cruft --non-empty"
    delay = "test-tool rot13-filter --log=bug.log clean smudge delay"
    packed = [f"{H} commit 200 130 12", f"{G} blob   7 16 142", "non delta: 2 objects", "x.pack: ok", f"objects/pack/pack-{H}.pack: ok"]
    deepest = "tree /deep/deeper1/deepest "
    parts = ("region_enter", "", 1, "index", '"label":"do_write_index","msg":"/t/sparse-index/.git/index.lock"'), ("region_enter", "", 2, "cache_tree", '"label":"write"'), \
        ("region_leave", '"t_rel":"<time>",', 2, "cache_tree", '"label":"write"'), ("data", '"t_abs":"<time>","t_rel":"<time>",', 2, "index", '"key":"write/version","value":"3"'), \
        ("data", '"t_abs":"<time>","t_rel":"<time>",', 2, "index", '"key":"write/cache_nr","value":"27"'), \
        ("region_leave", '"t_rel":"<time>",', 1, "index", '"label":"do_write_index","msg":"/t/sparse-index/.git/index.lock"')
    event = [f'{{"event":"{what}","sid":"<0>/<1>","thread":"main","time":"<time>","file":"<place>","repo":1,{times}"nesting":{n},"category":"{kind}",{rest}}}'
             for what, times, n, kind, rest in parts]
    written = lambda size: entry("ec932cccb47c0e03981d9c1c58aba68b439a0f10", "test.t", "file-ctime-mtime", size)
    for script, kind, where, x, y, others in [
        ("t0021-x", "state", "repo/bug.log", bug * 2, bug, [([*bug, "IN: clean b 57 [OK] -- OUT: 57 . [OK]"],), (bug[:-1],), ([*bug, "x"],), ("where", "repo-cloned/bug.log"), ("t0022-x",)]),
        ("t0021-x:28", "started", f"git commit -m test commit > sh -c {' '.join([delay] * 2)}", ["started"], ["-"],
         [("where", f"git clone repo repo-cloned > sh -c {' '.join([delay] * 2)}"), ("where", "git commit -m test commit > git gc")]),
        ("t0021-x:30", "signals", "git commit -m test commit", ["['15 to another process']"], ["[]"], [("t0021-x:31",), ("t0021-x:3",), (["['9 to another process']"],), (["['11']"],), ("where", "git commit -m x")]),
        ("t0021-x", "state", ".git/index", [entry("e69de29bb2d1d6434b8b29ae775ad8c2e48c5391", "empty-in-repo", "file", 18)], [entry("e69de29bb2d1d6434b8b29ae775ad8c2e48c5391", "empty-in-repo", "file", 0)],
         [([entry("e69de29bb2d1d6434b8b29ae775ad8c2e48c5391", "empty-in-repo", "file", 17)],), ([entry("e69de29bb2d1d6434b8b29ae775ad8c2e48c5391", "empty-in-worktree", "file", 18)],)]),
        ("t1092-x", "state", "trace2.txt", ["{}", *event, "{}"], ["{}", "{}"],
         [(["{}", *event[:-1], "{}"],), (["{}", *event[1:], "{}"],), (["{}"],), (["{}", *event[:4], event[4].replace("27", "28"), event[5], "{}"],),
          ([*(line.replace("<0>/<1>", "<0>") for line in event), "{}", "{}"],), ("where", "trace"), ("t1091-x",)]),
        ("t1092-x", "state", "sparse-checkout/.git/index", ["tree . -1 -", deepest + "-1 -"], ["tree . -1 -", f"{deepest}1 aaff74984cccd156a469afa7d9ab10e4777beb24"],
         [([f"{deepest}-1 -"],), (["tree . -1 -", f"{deepest}1 {H}"],), (["tree . -1 -"],), (["tree . 1 " + H, deepest + "-1 -"],), ("where", "full-checkout/.git/index")]),
        *((script, "stdout", command, [f"/a/upstream-install/{path}"], [f"/b/programs/ori/{path}"],
           [([f"/b/programs/ori/{path}x"],), ([f"/b/elsewhere/{path}"],), ([],), ([f"/b/programs/ori/{path}", "x"],), ("where", "git version")])
          for script, command, path in (("t0001-x", "git --exec-path", "libexec/git-core"), ("t0001-x", "git var GIT_ATTR_SYSTEM", "etc/gitattributes"),
                                        ("t0001-x", "git --man-path", "share/man"))),
        ("t0021-x", "stdout", "git commit -m one", [" 9 files changed, 8 insertions(+)"], [" 9 files changed, 9 insertions(+)"],
         [([" 9 files changed, 7 insertions(+)"],), ([],), ([" 8 files changed, 9 insertions(+)"],), ([" 9 files changed, 9 insertions(+)", "x"],), ("where", "git commit -m two"), ("t0022-x",)]),
        ("t0021-x:16", "stdout", "git commit -m one", [" 9 files changed, 39 insertions(+)"], [" 9 files changed, 9 insertions(+)"],
         [([" 9 files changed, 11 insertions(+)"],), ([" 9 files changed, 37 insertions(+)"],), ([" 9 files changed, 9 insertions(+)", "x"],), ("t0021-x:17",), ("where", "git commit -m two")]),
        ("t0021-x:16", "started", f"git commit -m two > sh -c {' '.join([count] * 2)}", ["started"], ["-"],
         [("t0021-x:15",), ("where", f"git add -- file > sh -c {' '.join([count] * 2)}"), ("where", f"git commit -m two > sh -c {count}")]),
        ("t2082-x:5", "started", f"git commit -m delayed > sh -c {' '.join([always] * 2)}", ["started"], ["-"],
         [("t2082-x:4",), ("where", f"git add -A > sh -c {' '.join([always] * 2)}"), ("where", f"git commit -m delayed > sh -c {always}")]),
        ("t2082-x:5", "signals", "git commit -m delayed", ["['15 to another process']"], ["[]"], [("t2082-x:4",), (["['9 to another process']"],), ("where", "git add -A")]),
        ("t2082-x:5", "state", "delayed.log", ["file 644 links 1", *cleaned, *cleaned, "START"], ["file 644 links 1", *cleaned, "START"],
         [(["file 644 links 1", *cleaned],), (["file 644 links 1", *cleaned[:-1], "START"],), (["file 644 links 1", *cleaned, *cleaned[:3], "START"],), ("t2082-x:4",), ("where", "x.log")]),
        *((t, *rest) for t in ("t5326-x", "t5327-x") for rest in [
            ("layout", ".git/objects/pack/multi-pack-index-{}.bitmap", ["1"], ["2"], [("t5310-x",), ("where", ".git/objects/pack/pack-{}.bitmap")]),
            ("layout", ".git/objects/pack/multi-pack-index", ["1"], ["2"], [("t5310-x",), ("where", ".git/objects/pack/multi-pack-index-chain")]),
            ("state", "actual", ["a", "b"], ["b", "a"], [(["a"],), (["b", "a", "a"],), (["b", "c"],), ("where", "expect")]),
            ("stdout", "git rev-list --objects --use-bitmap-index second", ["a", "b"], ["b", "a"], [(["a"],), (["b", "c"],), ("where", "git rev-list --objects second")]),
            ("layout", "partial-clone.git/objects/pack/pack-{}.pack", ["1"], ["2"], [("where", ".git/objects/pack/pack-{}.pack")]),
            ("state", "partial-clone.git/have", packed, [packed[3], f"{G} blob   5 21 90 1 {H}", packed[0], f"objects/pack/pack-{G}.pack: ok", "non delta: 1 object", "chain length = 1: 1 object"],
             [([packed[0], *packed[2:]],), ([packed[0], packed[1].replace("blob", "tree"), *packed[2:]],), ([*packed[:4], f"objects/pack/pack-{G}.pack: bad"],),
              ([*packed, "error: x"],), ([*packed[:3], "x.pack: bad", packed[4]],), ("where", "have")]),
            ("stdout", "git clone --no-local --bare . clone.git > sh -c git-upload-pack x", ["1"], ["2"], [("where", "git fetch . > sh -c git-upload-pack x")]),
            ("stdin", "git clone --no-local --bare . clone.git > git index-pack --stdin x", ["1"], ["2"], [("where", "git fetch . > git index-pack --stdin x")]),
            ("started", f"git verify-pack -v objects/pack/pack-{H}.pack", ["-"], ["started"], [("where", "git verify-pack -v x")])]),
        ("t5334-x", "stdout", "git -c core.multiPackIndex=false cat-file --batch-all-objects --batch-check --unordered", [*packed3[0], *packed3[1]], [*packed3[1], *packed3[0]], [
            (packed3[0],), ([*packed3[1], *packed3[0], "x"],), ([*packed3[1], *packed3[0][::-1]],), ([*packed3[1][:2], *packed3[0], packed3[1][2]],),
            ([*packed3[1], *packed3[1]],), ("t5310-x",), ("where", "git cat-file --batch-all-objects --batch-check")]),
        ("t5326-x", "layout", ".git/objects/pack/pack-{12}.bitmap.bak", ["1"], ["2"], [("where", ".git/objects/pack/pack-{12}.bitmap"), ("t5310-x",)]),
        ("t0027-x", "state", ".git/index", ["a", *checked(74, 0)], ["a", *checked(0, 74)], [
            (["b", *checked(0, 74)],), (["a", *checked(0, 74), "x"],), (["a", *checked(75, 74)],), (["a", checked(0)[0].replace("stat file", "stat file-size"), checked(0, 74)[1]],),
            (["a", checked(0)[0].replace("1b763", "2b763"), checked(0, 74)[1]],), ("t0022-x",), ("where", "x/.git/index")]),
        # Two rules for lines of one file
        ("t0021-x", "state", ".git/index", [*checked(46, 0), written(57)], [*checked(0, 100), written(0)],
         [([*checked(0, 100), written(5)],), ([*checked(5, 100), written(0)],), ([checked(0)[0], written(0)],), ([*checked(0, 100), written(0), "x"],)]),
        ("t0021-x", "state", ".git/index", checked(46, 100), checked(0, 100), [
            (checked(45, 100),), (checked(100, 46),), (checked(46),), ([checked(0)[0].replace("1b763", "2b763"), checked(0, 100)[1]],),
            ([checked(0)[0].replace("valid 0", "valid 1"), checked(0, 100)[1]],), ("t0022-x",), ("where", "x/.git/index")]),
        ("t5319-x", "layout", ".git/objects/pack/pack-{12}.pack", ["1"], ["2"], [("t5310-x",), ("where", ".git/objects/pack/multi-pack-index-{}.bitmap")]),
        ("t5319-x", "state", ".git/objects/info/packs", [f"P pack-{H}.pack"], [f"P pack-{G}.pack"], [("t5310-x",), ([f"P pack-{G}.pack", "P x.pack"],), ([],)]),
        ("t5319-x", "stdout", "git repack -d > git pack-objects x", [H], [G], [("t5310-x",), ([],), (["x"],)]),
        ("t5319-x", "stdout", "git cat-file --batch-check --unordered", [H, G], [G, H], [("t5310-x",), ([G],), ([G, G],), ("where", "git cat-file --batch-check")]),
        ("t5319-x", "started", f"git repack -d > git multi-pack-index write --preferred-pack=pack-{H}.pack x", ["-"], ["started"],
         [("t5310-x",), ("where", "git repack -d > git multi-pack-index write x")]),
        ("t5319-x", "stderr", "git rev-list --test-bitmap HEAD", ["a", f"Located via pack '{H}'."], ["a", f"Located via pack '{G}'."], [(["b", f"Located via pack '{G}'."],), (["a"],)]),
        ("t5319-x", "state", ".git/index", [entry(ed, "file_101", "file", 8196), "x"], [entry(ed, "file_101", "file-ctime-mtime", 8196), "x"], [
            ([entry(ed, "file_102", "file-ctime-mtime", 8196), "x"],), ([entry(ed, "file_101", "file-ctime-mtime", 8197), "x"],), ([entry(ed, "file_101", "file-ctime-mtime-ino", 8196), "x"],),
            ([entry(H, "file_101", "file-ctime-mtime", 8196), "x"],), ([entry(ed, "file_101", "file-ctime-mtime", 8196), "y"],), ("t5318-x",), ("where", "x/.git/index")]),
        ("t5319-x", "state", "actual", ["a", f"test-64-{H}.idx"], ["a", f"test-64-{G}.idx"], [(["a", f"test-65-{G}.idx"],), (["a"],)]),
        ("t5319-x", "state", f"objects64/pack/test-64-{H}.idx", ["-"], ["x"], [("where", f"objects64/pack/test-65-{H}.idx")]),
        ("t5319-x", "state", "objects64/pack/multi-pack-index", [f"{I} test-64-{H}"], [f"{I} test-64-{G}"], [([f"{I} test-65-{G}"],), (["checksum WRONG", f"{I} test-64-{G}"],)]),
        ("t5319-x", "state", "err", [offset(61, I, "be4", "be4")], [offset(61, I, "c91", "c91")], [([offset(61, I, "c91", "c92")],), ([offset(60, I, "c91", "c91")],), ([offset(61, H, "c91", "c91")],)]),
        ("t5540-x", "state", "httpd/access.log", [asked, put, move], [move, put], [([asked, move],), ([asked, put, move, put],), ([put, move, log("-", "MKCOL", "/auth/dumb", "401 421")],), ([put, move, log("-", "PUT", "/dumb", "401 421")],)]),
        ("t5540-x", "stderr", push, ["== Info: Request completely sent off", "a", old], ["a", "== Info: Request completely sent off", new], [(["b", new],), (["a", new, "error: x"],), (["a", new, sent + "Accept: x"],)]),
        ("t5540-x", "stderr", push + " > git-http-push --helper-status x", [sent + "PUT /x", sent + f"If: ({token})", got + "HTTP/1.1 401 x", got + "Content-Length: 1"],
         [got + "HTTP/1.1 401 x", sent + "PUT /x", sent + "PUT /x", "== Info: Connection #1 to host x left intact"],
         [([sent + "PUT /x"],), ([got + "HTTP/1.1 401 x", sent + "PUT /y"],), ([got + "HTTP/1.1 401 x", sent + "PUT /x", "error: x"],), ([got + "HTTP/1.1 401 x", sent + "PUT /x", sent + "If: (x)"],)]),
        ("t3600-x", "state", ".git/modules/sub/index", *index, [([index[1][0].replace("size 48", "size 0"), index[1][1]],), (index[1][:1],), ([index[1][0].replace("2edac", "3edac"), index[1][1]],), ("where", ".git/index")]),
        ("t1092-x", "state", "full-checkout/.git/index", [entry(a, "folder1/a", "file", 2)], [entry(a, "folder1/a", "file-ctime-mtime", 2)],
         [([entry(a, "folder1/a", "file", 0)],), ([entry(a, "folder1/b", "file", 2)],), ([entry(a, "folder1/a", "zero", 2)],), ("where", "sparse-checkout/.git/index")]),
        ("t5003-x", "status", archive, ["0"], ["141"], [(["128"],), ("where", "git archive HEAD")]),
        ("t5003-x", "stdout", archive, ["= x", "# 0002"], ["= x"], [(["= y"],), (["= x", "# 0000"],), (["= x", "# 0002", "= z"],)]),
        ("t5526-x", "stderr", "git fetch --recurse-submodules same-name-2", ["From x", ours, theirs, "Errors"], ["From x", theirs, ours, "Errors"], [(["From x", ours, "Errors"],), (["Errors", theirs, ours, "From x"],)]),
        *((script, kind, where, tag(*one), tag(*two), [(tag(*two, payload="massage"),), (tag(),), (tag(*pgp(2, key=b"\2" * 20)),), (other,), ("where", "x")]) for script, kind, where, other in (
            ("t4202-x:132", "state", "forged", "t4202-x:131"), ("t4202-x:132", "stdout", "git cat-file tag signed_tag_bad", "t4202-x:133"))),
        ("t7003-x:31", "stdout", f"git filter-branch -f --msg-filter cat > git-filter-branch -f --msg-filter cat > git cat-file commit {H}", signed(one), signed(two),
         [(signed(two, payload="massage"),), (signed(two)[:-1],), (signed(pgp(2, key=b"\2" * 20)),), (signed(two, first="gpgsix "),), ("t7003-x:30",), ("where", f"git cat-file commit {H}")]),
        ("t4202-x:136", "state", "raw", ["object x", "A" * 64, "A" * 20 + "=="], ["object x", "A" * 64, "B" * 20 + "=="],
         [(["object y", "A" * 64, "B" * 20 + "=="],), (["object x", "A" * 64],), (["object x", "A" * 64, "x"],), (["object x", "A" * 64, G],), ("t4202-x:135",), ("where", "x")]),
        ("t5534-x:9", "state", "push", ["nonce 1", "= " + "A" * 64, "= =eC6y"], ["nonce 1", "= " + "B" * 64, "= =A7zV"],
         [(["nonce 2", "= " + "B" * 64, "= =A7zV"],), (["nonce 1", "= " + "B" * 64],), (["nonce 1", "= " + "B" * 65, "= =A7zV"],), (["nonce 1", "= " + G, "= =A7zV"],), ("t5534-x:6",), ("where", "x")]),
        ("t2080-x:2", "variables", "git -C various_sequential checkout --recurse-submodules B2 > git submodule foreach --quiet > git rev-parse --git-dir",
         ["A=1", "GIT_TRACE2_PARENT_NAME=checkout/_run_dashed_"], ["A=1", "GIT_TRACE2_PARENT_NAME=checkout/submodule"],
         [(["A=2", "GIT_TRACE2_PARENT_NAME=checkout/submodule"],), (["A=1", "GIT_TRACE2_PARENT_NAME=x"],), (["A=1"],), ("t2080-x:7",), ("where", "git submodule foreach > x")]),
        *((script, kind, where, ["x", *(prefix + line for line in first)], ["x", *(prefix + line for line in second)],
           [(["y", *(prefix + line for line in second)],), (["x", *(prefix + line for line in second[:-1])],), (["x"],), *((["x", *(prefix + line for line in wrong)],) for wrong in worse), other, ("where", "x")])
          for first, second, worse, prefix, places in (
              (gpgsm(1), gpgsm(2), [gpgsm(2, digest=b"\3" * 32), gpgsm(2, certificate=b"\3" * 40), gpgsm(2, digits=128), gpgsm(2, wrong=b"\5\0"), gpgsm(2, indefinite=False)], "", [
                  ("t9305-x", "state", "output", ("t9304-x",)), ("t9306-x", "stdin", "git -C import fast-import --quiet --signed-tags=abort-if-invalid", ("t9304-x",)),
                  ("t9350-x:22", "stdout", "git fast-export --signed-tags=verbatim x509-signed", ("t9350-x:21",))]),
              (one, two, [pgp(2, key=b"\2" * 20)], "", [
                  ("t1461-x:300", "state", "actual", ("t1461-x:299",)), ("t1461-x:424", "stdout", "git cat-file commit third-signed", ("t1461-x:423",)),
                  ("t6300-x:301", "stdout", "git for-each-ref --format=%(contents:signature) refs/tags/signed-empty", ("t6300-x:300",)),
                  ("t5801-x:25", "stdin", "git push origin signed-tag-2 > git remote-testgit origin /t/server", ("t5801-x:24",)),
                  ("t6050-x:34", "state", "orig", ("t6050-x:33",)), ("t7510-x:12", "state", "forged1", ("t7510-x:14",)), ("t7030-x:9", "state", "forged1", ("t7030-x:8",)), ("t7030-x:9", "stdout", "git cat-file tag seventh-signed", ("t7030-x:10",)),
                  ("t5573-x:1", "state", "bad/raw", ("t5573-x:2",)), ("t7612-x:1", "state", "forged", ("t7612-x:2",)), ("t7612-x:1", "stdout", "git cat-file commit side-bad", ("t7612-x:2",)), ("t5573-x:1", "stdout", "git cat-file commit HEAD", ("t5573-x:2",)), ("t9305-x", "stdout", "git fast-export --signed-commits=verbatim openpgp-signing", ("t9304-x",))]),
              (one, two, [pgp(2, key=b"\2" * 20)], "# ", [("t6050-x:35", "state", "actual", ("t6050-x:36",)), ("t6200-x:6", "stdout", "git fmt-merge-msg", ("t6200-x:5",)),
                                                           ("t7600-x:77", "stdout", "git cat-file -p HEAD", ("t7600-x:76",))]))
          for script, kind, where, other in places),
        ("t7030-x:10", "stderr", "git verify-tag --raw initial", [said("a" * 27, 24, 1798188194), valid(24, 1798188194)], [said("b" * 27, 25, 1798188195), valid(25, 1798188195)],
         [([said("b" * 27, 25, 1798188195), valid(25, 1798188195, key="B" * 40)],), ([valid(25, 1798188195)],), ([said("b" * 27, 25, 1798188195), valid(25, 1798188195).replace("VALIDSIG", "BADSIG")],),
          ("t7030-x:11",), ("where", "git verify-tag initial")]),
        ("t7030-x:13", "state", "expect.stderr.1", [valid(24, "20261224T204259")], [valid(25, "20261225T204300")],
         [([valid(25, "20261225T204300", key="B" * 40)],), ([valid(25, "20261225T204300", rest="0 4 0 1 8 00")],), ([valid(25, "20261225T2043")],), ([valid(25, "20261225T204300"), "x"],), ("t7030-x:14",), ("where", "expect")]),
        ("t5573-x:3", "stdin", "git pull --ff-only --verify-signatures bad > git fetch --update-head-ok bad > git unpack-objects -q --pack_header=2,3", ["1"], ["2"],
         [("t5573-x:2",), ("where", "git pull --ff-only bad > git fetch --update-head-ok bad"), ("where", "git unpack-objects -q --pack_header=2,3")]),
        ("t7510-x:9", "stderr", "git verify-commit --raw initial", [said("a" * 27, 24, 1798188194), valid(24, 1798188194)], [said("b" * 27, 25, 1798188195), valid(25, 1798188195)],
         [([said("b" * 27, 25, 1798188195), valid(25, 1798188195, key="B" * 40)],), ([said("b" * 27, 25, 1798188195), valid(25, 1798188195, rest="0 4 0 1 8 00")],), ([said("b" * 26, 25, 1), valid(25, 1798188195)],),
          ([valid(25, 1798188195)],), ([said("b" * 27, 25, 1798188195), valid(25, 1798188195).replace("VALIDSIG", "BADSIG")],), ("t7510-x:8",), ("where", "git verify-commit initial")]),
        ("t4202-x:95", "stdout", "git log --oneline --reverse", ["1", "2", "3"], ["1", "2", "3", "4"], [(["1", "2", "4"],), ([],), (["2", "3"],), (["1", "2", "x", "4"],), ("t4202-x:94",), ("where", "git log --oneline")]),
        ("t4202-x:95", "status", "git log --oneline --reverse", ["None"], ["0"], [(["1"],), (["signal 9"],), ("t4202-x:94",), ("where", "git log --oneline")]),
        ("t0007-x:18", "stdout", "git var GIT_ATTR_SYSTEM #2", ["/w/upstream-install/etc/gitattributes"], ["/w/x/programs/ori/etc/gitattributes"], [(["/etc/gitattributes"],), (["/w/x/programs/ori/etc/gitattributes", "x"],), ("where", "git var GIT_ATTR_GLOBAL")]),
        ("t9902-x:265", "stdout", "git --list-cmds=main,others,alias,nohelpers", ["p4", "rm", "svn"], ["rm"], [([],), (["rm", "x"],), (["mv"],), ("t9902-x:264",), ("where", "git help -a")]),
        ("t7610-x:25", "state", "actual", ["/var/tmp/git-mergetool-tpjnuu/both_LOCAL_661187", "x"], ["/var/tmp/git-mergetool-EKcrdY/both_LOCAL_672996", "x"],
         [(["/var/tmp/git-mergetool-EKcrdY/both_BASE_672996", "x"],), (["/var/tmp/git-mergetool-EKcrdY/both_LOCAL_672996", "y"],), ("t7610-x:24",), ("where", "expect")]),
        ("t5702-x:76", "status", old_fetch, ["0"], ["141"], [(["128"],), ("t5702-x:75",), ("where", "git -C http_child fetch")]),
        ("t5702-x:76", "stdout", old_fetch, ["= x", "# 0002"], ["= x"], [(["= y"],), (["= x", "# 0000"],), ("t5702-x:75",)]),
        ("t5541-x:38", "state", "httpd/www/push-cert", ["nonce 1798184251-" + H, "", "A" * 64, "A" * 20 + "==", "=dlkI"], ["nonce 1798184255-" + G, "", "B" * 64, "B" * 20 + "==", "=abcd"],
         [(["nonce 1798184255-" + G[1:], "", "B" * 64, "B" * 20 + "==", "=abcd"],), (["nonce 1798184255-" + G, "", "B" * 64, "=abcd"],), (["nonce 1798184255-" + G, "x", "B" * 64, "B" * 20 + "==", "=abcd"],),
          ("t5541-x:37",), ("where", "httpd/www/x")]),
        ("t5550-x", "state", "httpd/access.log", [dumb("a", "200 9"), dumb("b", "401 421"), dumb("b", "200 9")], [dumb("b", "200 9"), dumb("a", "401 421"), dumb("a", "200 9")],
         [([dumb("b", "200 9")],), ([dumb("a", "200 9"), dumb("b", "404 9")],), ([dumb("a", "200 9"), dumb("b", "200 9"), dumb("c", "200 9")],), ("where", "httpd/error.log")]),
        ("t5550-x:46", "stderr", "git ls-remote http://127.0.0.1:55550/dumb/repo.git #2 > git remote-http x", [sent_off, "=> Send header: a", "=> Send header: b", modified(1)], ["=> Send header: b", modified(2), "=> Send header: a"],
         [(["=> Send header: b", modified(2)],), (["=> Send header: b", "=> Send header: a", "=> Send header: c"],), ("t5550-x:44",), ("where", "git ls-remote http://127.0.0.1:55550/smart/repo.git > git remote-http x")]),
        ("t5561-x", "state", "out", ["HTTP/1.1 200 OK", "Date: " + modified(1)[31:], "Content-Length: 1156", "x"], ["HTTP/1.1 200 OK", "Date: " + modified(2)[31:], "Transfer-Encoding: chunked", "x"],
         [(["HTTP/1.1 200 OK", "Date: " + modified(2)[31:], "Content-Length: 1157", "x"],), (["HTTP/1.1 200 OK", "Date: " + modified(2)[31:], "Transfer-Encoding: chunked", "y"],), (["HTTP/1.1 200 OK", "x"],), ("where", "exp")]),
        ("t5616-x:24", "state", "trace", ["trace: a", keep(1), "trace: b"], ["trace: b", keep(2), "trace: a"], [(["trace: a", keep(2)],), (["trace: b", keep(2), "trace: c"],), ("t5616-x:25",), ("where", "x")]),
        ("t5514-x:13", "state", "trace", [task, "trace: built-in: git fetch --append one", "trace: built-in: git upload-pack x"], [task, "trace: built-in: git upload-pack x", "trace: built-in: git fetch --append one"],
         [(["trace: built-in: git upload-pack x", task, "trace: built-in: git fetch --append one", "x"],), ([task, "trace: built-in: git upload-pack x"],), ("t5514-x:12",), ("where", "x")]),
        ("t6002-x:52", "state", "actual", ["a (dist=1)", "b (dist=1)"], ["b (dist=1)", "a (dist=1)"], [(["a (dist=1)"],), (["b (dist=2)", "a (dist=1)"],), ("t6002-x:51",), ("where", "x")]),
        ("t5327-x:49", "stderr", "git rev-list --test-bitmap HEAD", [bits("a"), "OK!"], [bits("b"), "OK!"], [([bits("b"), "BAD"],), ([bits("b").replace("768", "x"), "OK!"],), ("t5327-x:48",), ("where", "git rev-list --test-bitmap x")]),
        ("t5540-x:21", "state", "httpd/access.log", [log("-", "PROPFIND", "/auth/dumb/test_repo.git", "401 421"), log("u", "PROPFIND", "/auth/dumb/test_repo.git", "207 1")], [log("u", "PROPFIND", "/auth/dumb/test_repo.git", "207 1")],
         [([],), ([log("u", "PROPFIND", "/auth/dumb/test_repo.git", "404 1")],), ("t5540-x:20",), ("where", "x")]),
        ("t7063-x:38", "state", "trace.output", ["a", *lock_lines, "b"], ["a", "b"], [(["a", *lock_lines[:-1], "b"],), (["a"],), (["a", *(line.replace("cache_nr:5", "cache_nr:4") for line in lock_lines), "b"],), ("t7063-x:37",), ("where", "x")]),
        ("t0028-x:10", "stderr", "git reset --hard HEAD", ["source (test.utf16, considered utf-16):", "| 0: ff", "| 8: 6c", "", "x"], ["x"],
         [(["y"],), (["source (test.utf16, considered utf-16):", "", "x"],), (["source (other.utf16, considered utf-16):", "| 0: ff", "", "x"],), ("t0028-x:11",), ("where", "git reset --soft HEAD")]),
        ("t3701-x:51", "stdout", "git add -p", ["a", huge + " " * 9], ["a", huge + " " * 7 + "\x1b[1;34m(1/1) Stage addition [y]?"], [(["b", huge + " "],), (["a", huge + "Y"],), (["a"],), ("t3701-x:50",), ("where", "git add -e")]),
        ("t5331-x:13", "stdout", "git pack-objects --stdin-packs pack", ["4a438cd8cc203883be8cb12a1a163c6799413e3d"], ["10236ba8a3ce5c4d6d941469f704292e15add19e"], [([H],), ([],), ("t5331-x:12",), ("where", "git pack-objects pack")]),
        ("t5700-x:20", "state", "log", ["a", got_data("ab"), wire(1), got_data("cd"), wire(2)], ["a", wire(1), "<= Recv data, 0000000003 bytes (0x00000003)", wire(2), "<= Recv data: abc", got_data("d")],
         [(["a", wire(1), got_data("abce"), wire(2)],), (["a", wire(2), got_data("abcd"), wire(1)],), ([wire(1), got_data("abcd"), wire(2)],), ([got_data("abcd"), "a", wire(1), wire(2)],), ("t5700-x:19",), ("where", "x")]),
        ("t5801-x:4", "state", "vcs-fetch.trace", ["a", trace_of("import"), trace_of("export"), "b"], ["a", trace_of("export"), trace_of("import"), "b"],
         [(["a", trace_of("export"), "b"],), ([trace_of("export"), trace_of("import"), "a", "b"][::-1],), ("t5801-x:5",), ("where", "x")]),
        ("t2200-x:17", "state", ".git/index", ["a", "tree /dir2 -1 -"], ["a", "tree /dir2 1 d4c9d4a004f68fc63a3747b8000742f09497ba9c"], [(["a", "tree /dir2 1 " + H],), (["a", "tree /dir1 -1 -"],), (["a"],), ("t2200-x:15",), ("where", "x")]),
        ("t3700-x:29", "state", ".git/index", ["tree . -1 -", "tree /1 -1 -"], ["tree . -1 -", "tree /1 3 " + H], [(["tree . 1 " + H, "tree /1 -1 -"],), (["tree . -1 -"],), ("t3700-x:28",), ("where", "x")]),
        ("t7705-x:3", "state", "geometric-incremental-cruft/.git/objects/info/packs", ["P a", "P b", old_pack], ["P b", "P a", new_pack], [(["P a", "P b"][:1],), (["P b", "P a", old_pack.replace("6", "7")],), ("t7705-x:4",)]),
        ("t6135-x:23", "stderr", "git restore -W -S .", [], ["label\u263a is not a valid attribute name: .gitattributes:10"], [(["label\u263a is not a valid attribute name: .gitattributes:11"],), (["fatal: x"],), ("t6135-x:22",), ("where", "git restore .")]),
        ("t5710-x:26", "stdin", server + "git pack-objects x", ["a", "b"], ["b", "a"], [(["a"],), (["b", "c"],), ("t5710-x:27",), ("where", "git pack-objects x")]),
        ("t5710-x:26", "stdout", server + "git pack-objects x", [H], [G], [(["x"],), ([],), ("t5710-x:27",)]),
        ("t5710-x:26", "started", server + "git pack-objects x", ["-"], ["started"], [("t5710-x:27",), ("where", server + "git prune-packed")]),
        ("t1092-x:51", "state", "sparse-index/.git/index", [entry(a, "deep/a", "file", 2)], [entry(a, "deep/a", "file-ctime-mtime", 2)],
         [([entry(a, "deep/a", "file", 0)],), ([entry(a, "deep/a", "file-ino", 2)],), ([entry(a, "deep/b", "file-ctime-mtime", 2)],), ("t1092-x:50",), ("where", "x/.git/index")]),
        *(("t5326-x:" + test, "layout", ".git/objects/pack/" + where, ["1"], ["2"], [("t5310-x",), ("where", ".git/objects/pack/pack-{1}.keep")]) for test, where in (
            ("265", "pack-{12}.pack"), ("267", "multi-pack-index"), ("353", "pack-{12}.bitmap.bak"), ("124", "multi-pack-index-{}.bitmap"))),
        ("t5326-x:115", "layout", "repo/.git/objects/pack/multi-pack-index", ["1"], ["2"], [("t5310-x",), ("where", "repo/.git/objects/pack/multi-pack-index.d")]),
        ("t5326-x:116", "stderr", "git rev-list --test-bitmap refs/tags/old-tip", [bits("a"), "OK!"], [bits("b"), "OK!"], [([bits("b"), "x"],), ("t5326-x:117",)]),
        ("t5326-x:265", "state", ".git/objects/info/packs", [f"P pack-{H}.pack"], [f"P pack-{G}.pack"], [([],), ("t5326-x:264",)]),
        ("t5326-x:265", "stdout", "git pack-objects --all --stdout --progress", ["1"], ["2"], [("t5326-x:264",), ("where", "git pack-objects --all --stdout")]),
        ("t5327-x:271", "layout", ".git/objects/pack/multi-pack-index-{}.rev", ["1"], ["2"], [("t5310-x",)]),
        ("t5327-x:272", "stderr", "git rev-list --test-bitmap HEAD~", [bits("a"), "OK!"], [bits("b"), "OK!"], [([bits("b"), "x"],), ("t5327-x:274",)]),
        ("t5327-x:301", "stdout", "git rev-list --objects --use-bitmap-index second", ["a", "b"], ["b", "a"], [(["a"],), (["b", "c"],), ("where", "git rev-list --objects second")]),
        ("t5334-x:17", "layout", ".git/objects/pack/multi-pack-index.d/multi-pack-index-{5}.midx", ["1"], ["2"], [("t5334-x:16",), ("where", ".git/objects/pack/multi-pack-index.d/multi-pack-index-chain")]),
        ("t5334-x:17", "stdout", "git multi-pack-index write --bitmap --incremental --no-write-chain-file --base=none", [H], [G], [([],), (["x"],), ("t5334-x:16",)]),
        ("t0411-x:3", "state", "err", ["Cloning", "error: git upload-pack: x", "remote: y"], ["Cloning", "remote: y", "error: git upload-pack: x"],
         [(["Cloning", "remote: y"],), (["remote: y", "Cloning", "error: git upload-pack: x", "z"],), (["Cloning", "remote: z", "error: git upload-pack: x"],), ("t0411-x:4",), ("where", "x")]),
        ("t5616-x:26", "state", "err", ["x", *filters], ["x", *filters[::-1]], [(["x", filters[0]],), ([*filters[::-1], "y"],), ("t5616-x:27",), ("where", "x")]),
        ("t5526-x:40", "order", fetching, ["a", "b"], ["b", "a"], [(["a"],), (["b", "c"],), ("t5526-x:41",), ("where", "git fetch origin")]),
        ("t7527-x:18", "state", ".git/trace", ["a", "event: rapid/nested/dir2"], ["a", "inotify_event: '/t/rapid/nested/dir9/subdir', mask=0x40000100 IN_CREATE|IN_ISDIR", "event: rapid/nested/dir9/subdir", "event: rapid/nested/dir2"],
         [(["a"],), (["a", "event: rapid/nested/dir2", "event: rapid/nested/dir2/x"],), ("t7527-x:19",), ("where", "x")]),
        ("t5561-x", "state", "httpd/error.log", ["a", said_by("Repository "), said_by("not exported"), "b"], ["a", said_by("Repository not exported"), "b"],
         [(["a", said_by("Repository not"), "b"],), ([said_by("Repository not exported"), "a", "b"],), (["a", said_by("Repository not exported").replace("client 127", "client 128"), "b"],), ("where", "httpd/access.log")]),
        ("t5541-x:43", "state", "httpd/error.log", ["a"], ["a", "<> [cgi:error] <> (32)Broken pipe: [client 127.0.0.1:<>] AH02651: Error writing request body to script /t/httpd/error-no-report.sh"],
         [(["b"],), (["a", "<> [cgi:error] <> (32)Broken pipe: [client 127.0.0.1:<>] AH02651: Error writing request body to script /t/git-http-backend"],), ("t5541-x:42",), ("where", "x")]),
        ("t4202-x:131", "state", "pubring.kbx", ["1"], ["2"], [("t4202-x:130",), ("where", "x.kbx")]),
        ("t2080-x:5", "variables", "git clone --recurse-submodules --branch B2 various various_parallel_clone > git submodule update --recursive > git rev-parse --git-dir",
         ["GIT_TRACE2_PARENT_NAME=clone/_run_dashed_"], ["GIT_TRACE2_PARENT_NAME=clone/submodule"], [(["GIT_TRACE2_PARENT_NAME=x"],), ("where", "git clone --branch B2 various various_parallel_clone > x")]),
        ("t5534-x:9", "stdin", "git receive-pack dst #2", ["= " + "A" * 64], ["= " + "B" * 64], [(["= " + G],), ("where", "git receive-pack dst2")]),
        ("t7527-x:35", "stderr", "git fsmonitor--daemon start > git fsmonitor--daemon run --detach --ipc-threads=8",
         ["BUG: compat/fsmonitor/fsm-listen-linux.c:144: double remove of watch for '/t/T1/T2/T3'"], ["BUG: crates/gitcore/src/fsm_listen_linux.rs:175: double remove of watch for '/t/T1/T2/T3'"],
         [(["BUG: crates/gitcore/src/fsm_listen_linux.rs:175: x"],), ([],), ("t7527-x:36",), ("where", "git fsmonitor--daemon start")]),
        ("t7004-x", "stdout", "git cat-file tag signed-tag", tag(*one), tag(*two), [
            (tag(*two, payload="massage"),), (tag(),), (tag(*two[:-1]),), (tag(*two, "x"),), ([*tag(), *two[:1], "Comment: x", *two[1:]],),
            *((tag(*pgp(2, **{what: value})),) for what, value in (("kind", 1), ("key", b"\2" * 20), ("algorithm", 1), ("hashed_with", 10), ("extra", b"\2\x1cx"))),
            (tag(*two[:3], two[3][:9] + ("A" if two[3][9] != "A" else "B") + two[3][10:], *two[4:]),),
            ("t7510-x",), ("where", "git cat-file commit signed-tag")]),
        ("t5551-x", "state", "httpd/httpd.pid.v25J7L", ["-"], ["file 600 links 1", "12"], [("where", "httpd/httpd.pid.lock"), ("where", "httpd/access.log"), ("where", "httpd.pid"), ("where", "x/httpd/httpd.pid")]),
        ("t5559-x", "state", "httpd/httpd.pem", ["1"], ["2"], [("t5551-x",), ("where", "httpd/access.log"), ("where", "httpd/x.pem"), ("where", "x/httpd/httpd.pem")]),
        ("t5559-x", "state", "httpd/.rnd", ["1"], ["2"], [("t5551-x",), ("where", "httpd/x.rnd")]),
        ("t5703-x:24", "status", fetch, ["0"], ["141"], [(["128"],), ("t5703-x:23",), ("t5003-x",), ("where", "git fetch"), ("where", "git -C local fetch")]),
        ("t5703-x:28", "stdout", fetch, ["= ERR x", "# 0002"], ["= ERR x"], [(["= ERR y"],), (["= ERR x", "# 0000"],), (["= ERR x", "# 0002", "= z"],), ("t5703-x:27",)]),
        ("t9001-x:107", "status", refused, ["0"], ["None"], [(["1"],), (["signal 13"],), ("t9001-x:106",), ("t9002-x:107",), ("where", refused.replace(" main", " x")), ("where", "git rev-parse --verify --quiet main")]),
        ("t7407-x:6", "stderr", "git -C clone2 submodule foreach -- --not-an-option", [], usage, [(usage[:-1],), ([*usage, "fatal: x"],), ([*usage[1:], usage[0]],), ("t7407-x:5",), ("where", "git submodule foreach -- x"), ("where", "git -C clone submodule foreach -- --not-an-option")]),
        *((f"t7400-x:{n}", stream, where, [], usage, [(usage[:-1],), ([*usage, "fatal: x"],), ([*usage[1:], usage[0]],), ("t7400-x:5",), ("where", "git submodule add")])
          for n, stream, where in ((2, "stdout", "git submodule -h"), (3, "stderr", "git submodule --recursive"), (4, "stderr", "git submodule --"), (72, "stderr", "git submodule no-such-subcommand"))),
        *((script, kind, where, ["x", *ssh(1, prefix, first)], ["x", *ssh(2, prefix, first)],
           [(["y", *ssh(2, prefix, first)],), (["x", *ssh(2, prefix, first, name=b"file")],), (["x", *ssh(2, prefix, first, algorithm=b"sha256")],), (["x", *ssh(2, prefix, first)[:-1]],),
            (["x", *ssh(2, prefix, first, size=65)],), (["x", *ssh(2, prefix, first, kind=b"ssh-rsa")],), (["x"],), other, ("where", "x")])
          for script, kind, where, prefix, first, other in (
              ("t6200-x:8", "state", "actual", "# ", "# ", ("t6200-x:5",)), ("t6200-x:9", "stdout", "git fmt-merge-msg", "# ", "# ", ("t6200-x:30",)), ("t9305-x", "state", "output", "", "", ("t9304-x",)),
              ("t9305-x", "stdin", "git -C new fast-import --quiet --signed-commits=strip", "", "", ("t9306-x",)), ("t9350-x:37", "stdout", "git -C new cat-file commit refs/heads/ssh-signing", " ", "gpgsig ", ("t9350-x:36",)),
              ("t9306-x:8", "state", "output", "", "", ("t9304-x",)), ("t9306-x:20", "stdout", "git -C import cat-file tag ssh-signed", "", "", ("where", "git -C import cat-file tag gpg-signed")),
              ("t7528-x:16", "state", "forged1", " ", "gpgsig ", ("t7528-x:18",)))),
        ("t6423-x:71", "state", "12n2/.git/index", [hello("file")], [hello("file-ctime")], [([hello("file-mtime")],), ([hello("file-ctime").replace("size 6", "size 0")],), ("t6423-x:70",), ("where", "12n1/.git/index")]),
        ("t7900-x:82", "stderr", "git -C repo maintenance start --scheduler=systemd", [schedule("Result too large"), "fatal: x"], [schedule("File exists"), "fatal: x"],
         [([schedule("Permission denied"), "fatal: x"],), ([schedule("File exists"), "fatal: y"],), ([schedule("File exists")],), ("t7900-x:81",), ("where", "git maintenance start --scheduler=systemd")]),
        ("t7508-x:130", "state", "slowstatus/.git/index", ["a", marked_root("None")], ["a", marked_root("file size 192")],
         [(["a", marked_root("file size 224")],), (["a", marked_root("file size 192").replace("False", "True")],), (["a", marked_root("file size 192").replace("23dd", "33dd")],), (["b", marked_root("file size 192")],),
          ("t7508-x:129",), ("where", ".git/index")]),
        ("t6500-x:28", "state", "expired/pack-{d5848feb86a612c1}.pack", ["-"], ["pack 444 links 1 | 7fa6f4e502a1eec253038a309fb4c44f96f4ac5d", "right"],
         [(["pack 444 links 1 | " + H, "right"],), (["pack 444 links 1 | 7fa6f4e502a1eec253038a309fb4c44f96f4ac5d", "x"],), ("t6500-x:29",), ("where", "expired/pack-{d5848feb86a612c2}.pack")]),
        ("t6500-x:28", "stdout", expired, [], ["e3d12029aaf1970626ea6fb8fcf7468e37b137e9"], [([H],), ("t6500-x:27",), ("where", expired.replace(" --cruft --non", " --non"))]),
        ("t6200-x:30", "stdout", "git fetch origin > sh -c x > git-upload-pack /t/.", ["1"], ["2"], [("t6200-x:29",), ("where", "git fetch origin"), ("where", "git fetch other > git-upload-pack /t/.")]),
        ("t6200-x:30", "stdin", "git fetch origin > git index-pack --stdin --fix-thin", ["1"], ["2"], [("t6200-x:29",), ("where", "git fetch origin > git unpack-objects")]),
        ("t6200-x:30", "layout", "remote/.git/objects/pack/pack-{b1a76387e0918d2a}.idx", ["idx b1a76387e0918d2a0df4c3142ccf4a7952b0005c 444 links 1 | " + H], ["idx b1a76387e0918d2a0df4c3142ccf4a7952b0005c 444 links 1 | " + G],
         [(["idx b1a76387e0918d2a0df4c3142ccf4a7952b0005c 644 links 1 | " + G],), ("t6200-x:29",), ("where", ".git/objects/pack/pack-{b1a76387e0918d2a}.idx")]),
        ("t7800-x:84", "stderr", "git difftool --dir-diff --no-symlinks --extcmd /t/modify-both-files branch", ["a", "warning: temporary files exist in '/t d/git-difftool.p5y8Th'."], ["a", "warning: temporary files exist in '/t d/git-difftool.LhwKvh'."],
         [(["a", "warning: temporary files exist in '/t d/git-difftool.LhwKv'."],), (["b", "warning: temporary files exist in '/t d/git-difftool.LhwKvh'."],), ("t7800-x:83",), ("where", "git diff")]),
        ("t7610-x:25", "state", "actual", ["a", f"/var/folders/ab/{'x' * 30}/T/git-mergetool-XXXXXX.5w1NYVLxok/both_LOCAL_47405"], ["a", f"/var/folders/ab/{'x' * 30}/T/git-mergetool-XXXXXX.o1YQP5J9h7/both_LOCAL_4538"],
         [(["a", f"/var/folders/ab/{'x' * 30}/T/git-mergetool-XXXXXX.o1YQP5J9h7/both_REMOTE_45384"],), (["b", f"/var/folders/ab/{'x' * 30}/T/git-mergetool-XXXXXX.o1YQP5J9h7/both_LOCAL_4538"],), (["a", "./both_LOCAL_45384"],), ("t7610-x:24",)]),
        ("t9300-x:178", "state", "before", [".git/objects/pack/tmp_pack_fTVwIS"] * 2, [".git/objects/pack/tmp_pack_9sL5ht"] * 2, [([".git/objects/pack/tmp_pack_9sL5ht"],), ([".git/objects/pack/tmp_pack_9sL5ht", ".git/objects/pack/tmp_idx_9sL5ht"],), ("t9300-x:177",), ("where", "x")]),
        ("t9300-x:194", "state", "err", ["Total: 5", "Memory total:          2493 KiB", "       pools:          2141 KiB"], ["Total: 5", "Memory total:           422 KiB", "       pools:           109 KiB"],
         [(["Total: 6", "Memory total:           422 KiB", "       pools:           109 KiB"],), (["Total: 5", "Memory total:           422 KiB"],), ("t9300-x:193",), ("where", "x")]),
        ("t9902-x:265", "stdout", "git --list-cmds=main,others,alias,nohelpers", ["am", "cvsserver", "p4", "x"], ["x", "am"], [(["am"],), (["am", "x", "y"],), ("t9902-x:264",), ("where", "git --exec-path")]),
        ("t9902-x:270", "state", "out", ["am ", "x "], ["am ", "cvsserver ", "x "], [(["am "],), (["am ", "cvsserver", "y "],), ("where", "y")]),
        ("t0301-x:2", "stdout", "git x > git credential-cache store > git credential-cache--daemon /t/socket", ["ok", "warning: not storing ephemeral credential"], ["ok", "username=u", "password=p"],
         [(["username=u"],), (["ok", "fatal: x"],), ("t0301-x:3",), ("where", "git credential-cache get")]),
        ("t7406-x:58", "state", "trace.out", ["trace: exec: git-submodule update --init", "trace: built-in: git clone a", "trace: built-in: git clone b"],
         ["trace: built-in: git submodule update --init", "trace: run_command: git rev-parse --git-dir", "trace: built-in: git clone b", "trace: built-in: git clone a"],
         [(["trace: built-in: git submodule update --init", "trace: built-in: git clone a"],), (["trace: built-in: git clone a", "trace: built-in: git clone b", "trace: built-in: git fetch x"],),
          (["trace: built-in: git clone a", "trace: built-in: git clone b", "trace: run_command: git submodule--helper clone x"],), ("t7406-x:56",), ("where", "x")]),
        ("t7527-x:63", "variables", "git -C super submodule absorbgitdirs > git rev-parse --git-dir", ["A=1", "GIT_TRACE2_PARENT_NAME=_run_dashed_"], ["A=1", "GIT_TRACE2_PARENT_NAME=submodule"],
         [(["A=2", "GIT_TRACE2_PARENT_NAME=submodule"],), (["A=1", "GIT_TRACE2_PARENT_NAME=x"],), (["A=1"],), ("t7527-x:62",), ("where", "git submodule foreach > x")]),
        ("t5710-x:8", "state", "err", ["a", "fatal: x", "remote: x"], ["a", "remote: x", "fatal: x"], [(["a", "remote: x"],), (["a", "remote: y", "fatal: x"],), ("t5710-x:7",), ("t5711-x:8",), ("where", "trace")]),
        ("t5710-x:16", "state", "trace", ["trace: a", "trace: b", kept(1)], ["trace: b", kept(2), "trace: a"],
         [(["trace: a", kept(2)],), (["trace: b", kept(2), "trace: c"],), (["trace: b", kept("x"), "trace: a"],), (["trace: b", kept(2) + " x", "trace: a"],), ("t5710-x:15",), ("where", "err")]),
        ("t7006-x", "state", "pager-env.out", ["A=1", "TEXTDOMAINDIR=/a/upstream-install/share/locale"], ["A=1", "TEXTDOMAINDIR=/b/19fe/install/share/locale"],
         [(["A=2", "TEXTDOMAINDIR=/b/19fe/install/share/locale"],), (["A=1"],), (["A=1", "TEXTDOMAINDIR=/b/elsewhere/share/locale"],), (["A=1", "TEXTDOMAIN=/b/19fe/install/share/locale"],), ("t7005-x",), ("where", "x")]),
        ("t7422-x", "status", "git submodule status --recursive > git submodule--helper status --recursive --", ["None"], ["signal 13"],
         [(["0"],), (["signal 15"],), (["141"],), ("t7421-x",), ("where", "git submodule status --recursive"), ("where", "git submodule status > git submodule--helper status --")]),
        ("t0052-x:8", "state", "actual", ipc("A1 A2 B1 B2"), ipc("B1 A1 B2 A2"), [(ipc("B2 A1 B1 A2"),), (ipc("A1 B1 A2"),), (ipc("A1 B1 A2 B3"),), ([*ipc("B1 A1 B2 A2")[:-1], "client (good 3)"],), ([*ipc("B1 A1 B2 A2"), "x"],), ("t0052-x:7",), ("where", "expect")]),
        ("t5551-x", "state", "httpd/access.log", asks, asks[::-1], [(asks[:1],), ([asks[0], get("bb/2", 404, 20)],), ([asks[0], get("bb/2", 200, 21)],), ([*asks, asks[0]],), ("t5549-x",)]),
        ("t5551-x", "state", "err", answer("abcdef", 6), answer("abcdef", 2, 4), [
            (answer("abcdeg", 2, 4),), (answer("abcde", 5),), (answer("abcdef", 2, 4, status="404 Not Found"),), (answer("abcdef", 2, 4)[:-3],),
            (answer("abcdef", 2, 4, end=False),), ([*answer("abcdef", 2, 4), "=> Send header: x"],), ("t5550-x",), ("where", "actual")]),
        ("t5564-x:4", "state", "trace", answer("abcdef", 6), answer("abcdef", 2, 4), [(answer("abcdeg", 2, 4),), (answer("abcdef", 2, 4, end=False),), ("t5564-x:3",), ("where", "x")]),
        ("t5559-x", "state", "err", [*tls, got_data("ab"), *tls, got_data("cd"), sent_off, "=> Send header: x"], [sent_off, *tls, *tls, got_data("abcd"), "=> Send header: x"],
         [([*tls, got_data("abce"), sent_off, "=> Send header: x"],), ([got_data("ab"), "=> Send header: x", got_data("cd"), sent_off],), ([*tls, got_data("abcd"), "=> Send header: x"],),
          ([*tls, got_data("ab"), "<= Recv header: x", got_data("cd"), sent_off, "=> Send header: x"],), ([*tls, got_data("abcd").replace("4 bytes", "5 bytes"), sent_off, "=> Send header: x"],),
          ("t5558-x",), ("where", "httpd/access.log")]),
        ("t5551-x", "state", "trace", answer("abcdef"), answer("abcdef", 6), [(answer("abcdeg", 6),), (answer("abcdef", length=7),), (answer("abcdef", 6, more="x"),)]),
    ]:
        def explained(script, where, y):
            script, _, test = script.partition(":")
            known = [r for r in every if fnmatch.fnmatch(script, r[0].partition(":")[0]) and not r[1].startswith("*")]
            known = [[*r[:4], r[4].removesuffix(" threads"), r[5]] for r in known]
            return compare.by_rules(compare.about(known, kind, where, test), x, y, lambda *_: True)[1]
        found = [explained(script, where, y)] + [
            explained(script, other[1], y) if other[0] == "where" else explained(script, where, *other) if isinstance(other[0], list) else explained(*other, where, y)
            for other in others]
        check(f"rule for {script} {kind} {where[:60]}: explains what is proven and nothing beside it", found[0] and not any(found[1:]), str(found))


def classes(directory):
    """The class of a difference, from made-up runs in which one file has one line."""
    def classified(out=None, **values):
        out = out or Path(tempfile.mkdtemp(dir=directory)) / "lane/script"
        for name, value in values.items():
            run = out / name.replace("_", "-")
            run.mkdir(parents=True)
            (run / "result.json").write_text('{"forced": [1]}' if "ck" in name else "{}")
            tests = [v if isinstance(v, dict) else {"file": v} for v in (value if isinstance(value, list) else [value])]
            (run / "states.jsonl").write_text("".join(json.dumps([str(i), 0, v, [], {}]) + "\n" for i, v in enumerate(tests, 1)) + json.dumps(["done", 0, {}, [], {}]) + "\n")
            (run / "log.z").write_bytes(zlib.compress(b""))
            (run / "tap").write_text("".join(f"ok {i}\n" for i, _ in enumerate(tests, 1)) + f"1..{len(tests)}\n")
        return [d[-1] for d in compare.differences(out)]
    rule = ["*", "state", "file", r".* t\tstat .*", "proven", ""]
    entry = "1 0 {}\tstat {} size {} valid 0"
    mark, other = ([entry.format("a", "file", n) for n in (0, 5)], [entry.format("t", "file-ctime-mtime", n) for n in (0, 57)])
    examined, compare.examined = compare.examined, lambda: [rule]
    for wanted, runs in [
        ([""], dict(upstream=mark[0], ori=mark[1])),
        ([""], dict(upstream=f"{mark[0]}\n{other[0]}", ori=f"{mark[1]}\n{other[1]}")),
        (["proven"], dict(upstream=other[0], ori=other[1])),
        (["", "proven"], dict(upstream=[mark[0], f"{mark[0]}\n{other[0]}"], ori=[mark[1], f"{mark[1]}\n{other[1]}"])),
        (["proven", ""], dict(upstream=[other[0], f"{mark[0]}\n{other[0]}"], ori=[other[1], f"{mark[1]}\n{other[1]}"])),
    ]:
        found = classified(**runs)
        check(f"finds marks beside what a rule explains: {runs}", found == wanted, str(found))
    # The times and the inode in an index: upstream alone must have had both forms, with any clock.
    line = "index\n100644 " + "1" * 40 + " 0 {}\tstat file{} size {} valid 0 extended 0 flags 0000 length 1"
    a, times, inode, both, size = (line.format("a", stat, 5) for stat in ("", "-ctime-mtime", "-ino", "-ctime-mtime-ino", "-size"))
    # A wrong one, which upstream has as often: the size, the contents or the name of an entry.
    others = [line.format("a", "", 0), a.replace("1" * 40, "2" * 40), line.format("b", "", 5)]
    for wanted, runs in [
        (["proven"], dict(upstream=a, ori=times, upstream_tick=times, ori_tick=times)), (["proven"], dict(upstream=times, ori=a, upstream_same=a, ori_same=a)),
        (["not repeated"], dict(upstream=a, ori=times, upstream_2=a, ori_2=a)), (["unclear"], dict(upstream=a, ori=times, ori_2=times, upstream_2=inode)),
        (["proven"], dict(upstream=a, ori=both, upstream_2=inode, ori_2=inode, upstream_3=times, ori_3=times)),
        (["proven"], dict(upstream=f"{a}\nx", ori=f"{times}\nx", upstream_2=f"{times}\nx", ori_2=f"{times}\nx")),
        (["proven"], dict(upstream=a, ori=line.format("a", "-ctime-mtime", 0), upstream_same=line.format("a", "-ino", 0), ori_same=a, upstream_same2=both, ori_same2=both)),
        ([""], dict(upstream=a, ori=line.format("a", "-ctime-mtime", 0), upstream_same=both, ori_same=line.format("a", "-ctime-mtime", 0))),
        ([""], dict(upstream=a, ori=line.format("a", "-ctime-mtime", 6), upstream_same=line.format("a", "-ctime-mtime", 6).replace("size 6", "size 7"), ori_same=line.format("a", "-ctime-mtime", 6))),
        *(([""], dict(upstream=a, ori=wrong, upstream_same=both, ori_same=wrong)) for wrong in (size, *others, f"{times}\ny")),
    ]:
        found = classified(**runs)
        check(f"the times or the inode in an index: gives {runs} the class {wanted}", found == wanted, str(found))
    # Contents that have other names of objects in them are only in memory
    out = Path(directory) / "renamed/lane/script"
    store, name = snapshot.Store(out.parents[1] / "contents"), "ab" * 20
    for side in "upstream", "ori":
        classified(out, **{side: {"tag": f"file {store.put(f'{side} object {name}'.encode())} 644"}})
        path = out / side / "states.jsonl"
        path.write_text("".join(json.dumps([*row[:4], {name: "cd" * 20}]) + "\n" for row in map(json.loads, path.read_text().splitlines())))
    shown = compare.described(out, everything=True)
    check("shows contents with other names of objects", all(f"{side} object {'cd' * 20}" in shown for side in ("upstream", "ori")), shown)
    # Further runs of upstream alone: one of them must have the whole form of ori.
    x, y, z = ({"file": f"{n}\n", "other": f"{n}{n}\n"} for n in "xyz")
    for number, (wanted, further) in enumerate([
        (["seen"] * 2, [x, y]), ([""] * 2, [x, z]), ([""] * 2, []), ([""] * 2, [{**x, "file": y["file"]}, {**x, "other": y["other"]}]),
        ([""] * 2, [{**y, "third": "1\n"}]), ([""] * 2, [{"file": y["file"]}]), (["seen"] * 2, [z, {**x, "file": y["file"]}, y])]):
        out = Path(directory) / f"more{number}/label/lane/script"
        for n, form in enumerate(further):
            classified(out.parents[2] / "upstream-more/lane/script", **{f"{n:03}": form})
        found = classified(out, upstream=x, ori=y)
        check(f"accepts only a form of the whole test that upstream gave: {further}", found == wanted, str(found))
    stores = [snapshot.Store(out.parents[i] / "more-text" / name) for i, name in ((3, "label/contents"), (3, "upstream-more/contents"))]
    whole, divided, different = (*(f"file {[store.put(data) for store in stores][0]} 644 links 1" for data in (b"0007\x02ab0000", b"0006\x02a0006\x02b0000", b"0007\x02ac0000")),)
    out = out.parents[3] / "more-text/label/lane/script"
    for n, third in enumerate([different, divided]):
        classified(out.parents[2] / "upstream-more/lane/script", **{f"{n:03}": {**y, "third": third}})
        found = classified(out, upstream={**x, "third": whole}, ori={**y, "third": whole}) if not n else [d[-1] for d in compare.differences(out)]
        check(f"counts another division of the same packets as no difference of a further run: {third}", found == [["", ""], ["seen"] * 2][n], str(found))
    out = Path(directory) / "more6/label/lane/script"
    (out.parents[2] / "upstream-more/build.json").write_text('{"upstream": "another"}')
    check("does not take the runs of another upstream", [d[-1] for d in compare.differences(out)] == [""] * 2)
    # The rule for threads needs both pairs with one processor, equal there.
    rule = ["*", "state", "file", r"P [0-9a-f]{4}", "proven threads", ""]
    p, q, equal = "P 1111", "P 2222", dict(upstream_same="P 3333", ori_same="P 3333", upstream_same2="P 3333", ori_same2="P 3333")
    for wanted, runs in [
        (["proven"], dict(upstream=p, ori=q, upstream_2=p, ori_2=p, **equal)),
        (["not repeated"], dict(upstream=p, ori=q, upstream_2=p, ori_2=p)),
        (["not repeated"], dict(upstream=p, ori=q, upstream_2=p, ori_2=p, upstream_same=p, ori_same=p)),
        (["not repeated"], dict(upstream=f"{p}\nx", ori=f"{q}\ny", upstream_2=f"{p}\nx", ori_2=f"{p}\nx", **equal)),
        ([""], dict(upstream=p, ori=q, **{**equal, "ori_same": q, "ori_same2": q})),
        (["not repeated"], dict(upstream=p, ori=q, upstream_2=p, ori_2=p, **{**equal, "ori_same2": q})),
    ]:
        found = classified(**runs)
        check(f"threads: gives {runs} the class {wanted}", found == wanted, str(found))
    compare.examined = examined
    a, b, c = "x 1", "x 2", "y 1 z"
    x, y, z = ({f"objects/{c * 2}/{c * 38}": "commit 10"} for c in "123")
    o = lambda c, n, kind="commit": {"file": a, f".git/objects/{c}a/": "dir 755", f".git/objects/{c}a/{str(c) * 38}": f"{kind} {n}"}
    index = [f"1 0 a\tstat file size {n} valid 0" for n in (0, 5)]
    for wanted, runs in [
        # Another object, also where upstream has one that varies
        (["nondeterministic", "", "nondeterministic"], dict(upstream=x, ori=y, upstream_2=z, ori_2=y)),
        (["", ""], dict(upstream=x, ori=y, upstream_2=x, ori_2=y)),
        (["not repeated"], dict(upstream=index[0], ori=index[1], upstream_2=index[0], ori_2=index[0])),
        (["not repeated"], dict(upstream=index[0], ori=index[1], upstream_2=index[1], ori_2=index[0], upstream_tick=index[0])),
        (["proven"], dict(upstream=index[0], ori=index[1], upstream_tick=index[0], ori_tick=index[0], upstream_tock=index[1], ori_tock=index[1])),
        ([""], dict(upstream=index[0], ori=index[1], upstream_2=index[1], ori_2=index[1], upstream_tick=index[0], ori_tick=index[1])),
        (["not repeated"], dict(upstream=index[0], ori=index[1], upstream_tick=index[1], ori_tick=index[1])),
        ([""], dict(upstream=a, ori=a, upstream_2=a, ori_2=a, upstream_tick=a, ori_tick=b)),
        # A mark counts where it begins, not when something else in the index changes later.
        (["not repeated"], dict(upstream=[index[0], index[0] + "\nx"], ori=[index[1], index[1] + "\nx"], upstream_2=index[0], ori_2=index[0])),
        (["nondeterministic", "unclear"], dict(upstream=["x 1", "x 1 a"], ori=["x 2", "x 2 b"], upstream_2=["x 3", "x 3 a"], ori_2=["x 4", "x 4 b"])),
        ([""], dict(upstream=index[0], ori=index[1], upstream_2=index[0], ori_2=index[1])),
        ([], dict(upstream=a, ori=a)),
        ([""], dict(upstream=a, ori=b)),
        ([""], dict(upstream=a, ori=b, upstream_2=a, ori_2=b, upstream_3=a, ori_3=b, upstream_tick=a)),
        (["not repeated"], dict(upstream=a, ori=b, upstream_2=a, ori_2=a)),
        (["not repeated"], dict(upstream=a, ori=a, upstream_2=a, ori_2=b)),
        (["not repeated"], dict(upstream=a, ori=b, upstream_2=a, ori_2=a, upstream_tick=c)),
        (["clock"], dict(upstream=a, ori=b, upstream_2=a, ori_2=a, upstream_tick=a, upstream_tock=b)),
        (["nondeterministic"], dict(upstream=a, ori=b, upstream_2=b, ori_2=a, upstream_tick=b)),
        (["unclear"], dict(upstream=a, ori=b, upstream_2=c, ori_2=b)),
        (["timing"], dict(upstream=a, ori=b, upstream_2=c, ori_2=b, upstream_same=a, ori_same=a)),
        (["timing"], dict(upstream=x, ori=dict(x, new="l"), upstream_same=x, ori_same=x)),
        # A directory with a random name counts as the same only if upstream has such a one each time, with the same in it.
        (["nondeterministic"] * 3, dict(upstream={"git-difftool.a1b2c3/": "dir 700"}, ori={"git-difftool.d4e5f6/": "dir 700"}, upstream_2={"git-difftool.g7h8i9/": "dir 700"}, ori_2={"git-difftool.d4e5f6/": "dir 700"})),
        (["nondeterministic", "", "nondeterministic"], dict(upstream={"git-difftool.a1b2c3/": "dir 700"}, ori={"git-difftool.d4e5f6/": "dir 755"}, upstream_2={"git-difftool.g7h8i9/": "dir 700"}, ori_2={"git-difftool.d4e5f6/": "dir 755"})),
        # An object whose name depends on the time is the same difference in all pairs; its directory, too.
        (["timing"] * 4, dict(upstream=dict(file=a), ori=o(1, 10), upstream_2=dict(file=a), ori_2=o(2, 20), upstream_same=x, ori_same=x)),
        (["", "", "", ""], dict(upstream=dict(file=a), ori=o(1, 10), upstream_2=dict(file=a), ori_2=o(2, 20))),
        ([""] * 6, dict(upstream=dict(file=a), ori=o(1, 10), upstream_2=dict(file=a), ori_2=o(2, 20), upstream_same=dict(file=a), ori_same=o(3, 30))),
        (["not repeated"] * 4, dict(upstream=dict(file=a), ori=o(1, 10), upstream_2=dict(file=a), ori_2=o(2, 20, "tag"), upstream_same=x, ori_same=x)),
        (["not repeated"] * 2, dict(upstream=dict(file=a), ori=o(1, 10), upstream_2=dict(file=a), ori_2=dict(file=a), upstream_same=x, ori_same=x)),
        # It is still there, also in another way, under another name or only in the second pair.
        ([""], dict(upstream=a, ori=b, upstream_same=a, ori_same=b)),
        ([""], dict(upstream=a, ori=b, upstream_same=b, ori_same=a)),
        ([""], dict(upstream=a, ori=b, upstream_same=a, ori_same=a, upstream_same2=a, ori_same2=b)),
        (["", ""], dict(upstream=a, ori=a, upstream_same=x, ori_same=y)),
        (["", "", ""], dict(upstream=dict(file=a), ori=dict(file=a, p="l"), upstream_same=x, ori_same=y)),
        # The other clock changes what happens, one side is missing, or it was not always there.
        ([""], dict(upstream=a, ori=b, upstream_same=[], ori_same=[])),
        ([""], dict(upstream=a, ori=b, upstream_same=a)),
        (["not repeated"], dict(upstream=a, ori=b, upstream_2=a, ori_2=a, upstream_same=a, ori_same=a)),
        ([""], dict(upstream=a, ori=a, upstream_same=a, ori_same=b)),
        # Upstream varies there with the same clock, too; with other clocks that says nothing.
        (["nondeterministic"], dict(upstream=a, ori=a, upstream_same=a, ori_same=b, upstream_same2=b, ori_same2=a)),
        (["not repeated"], dict(upstream=a, ori=a, upstream_2=b, ori_2=b, upstream_same=a, ori_same=b, upstream_same2=a, ori_same2=a)),
    ]:
        found = classified(**runs)
        check(f"gives {runs} the class {wanted}", found == wanted, str(found))


def split(directory):
    """parts.py, and that compare.py puts together only what belongs together."""
    scope = parts.in_scope(run.UP / "t")
    for number in 1, 6:
        plan = parts.plan(scope, number)
        check(f"each script in scope is in one of {number} parts and those before them", scope == sorted(s for these in plan.values() for s in these))
    check("a script without a time comes first", parts.plan([*scope, "t0000-x.sh"], 6)["packs"] == plan["packs"]
          and "t0000-x.sh" in [s for these in parts.plan([*scope, "t0000-x.sh"], 200).values() for s in these[:1]])
    numbers = [name[:5] for name in scope]
    check("no two scripts have the same port", len({*numbers}) == len(numbers), str({n for n in numbers if numbers.count(n) > 1}))
    label = Path(directory, "x")

    def part(name, script="a", **other):
        build = {"upstream": "u", "ori": "o", "harness": "h", "left out": [], **{k.replace("_", " "): v for k, v in other.items()}}
        base = label.with_name(name)
        shutil.rmtree(base, ignore_errors=True)
        (base / "lane" / script).mkdir(parents=True)
        (base / "lane" / script / "done").touch()
        (base / "build.json").write_text(json.dumps(build))

    for wrong, name, args in [("", "x.z", {}), ("", "x.t1517", dict(script="c", left_out=["p"])), ("", "xy", dict(ori="p")),
                              ("x.z has other ori than x.packs", "x.z", dict(ori="p")), ("x.z has other upstream than x.packs", "x.z", dict(upstream="s")),
                              ("x.z has other harness than x.packs", "x.z", dict(harness="i")), ("x.z left out other programs than x.packs", "x.z", dict(left_out=["p"])),
                              ("a is in x.packs and x.z", "x.z", dict(script="a"))]:
        for old in directory.glob("x*"):
            shutil.rmtree(old)
        part("x.packs")
        part(name, **{"script": "b", **args})
        bases, problems = compare.recorded(label, "lane")
        check(f"puts {name} {args} beside x.packs: {wrong or 'right'}", problems == [wrong] * bool(wrong)
              and [b.name for b in bases] == sorted({"x.packs", name} - {"xy"}), str((bases, problems)))
    order, work = [], run.WORK
    run.WORK = directory

    def second():
        with run.alone("lane", "a.sh"):
            order.append(2)
    try:
        with run.alone("lane", "a.sh"), run.alone("lane", "b.sh"):
            thread = threading.Thread(target=second)
            thread.start()
            thread.join(0.3)
            order.append(1)
        thread.join()
    finally:
        run.WORK = work
    check("a script does not run twice at the same time, others do", order == [1, 2], str(order))


def cut(directory):
    """A run that did not come to its end is never equal, also if both sides stop at the same place."""
    whole = dict(result={"exit": 0, "timeout": False, "failure": None}, states=["1", "2", "done"], tap="ok 1\nnot ok 2 - x # TODO known breakage\n1..2\n", log=b"")
    ends = {
        "all is there": {}, "skipped": dict(states=["done"], tap="1..0 # SKIP x\n"),
        "cut off after 9 seconds, in the test after 1": dict(result={"exit": -1, "timeout": True, "limit": 9}, states=["1"], tap="ok 1\n"),
        "cut off after 9 seconds, in the test after 0": dict(result={"exit": -1, "timeout": True, "limit": 9}, states=[], tap=""),
        "cut off after 9 seconds, in the test after done": dict(result={"exit": -1, "timeout": True, "limit": 9}),
        "after test 1: x": dict(result={"exit": 0, "timeout": False, "failure": "after test 1: x"}),
        "no process could be started": dict(tap="sh: fork: Resource temporarily unavailable\n1..0 # SKIP x\n", states=["done"]),
        "ended early, exit status 1: 0 tests, planned unknown, last state none": dict(result={"exit": 1}, states=[], tap="FATAL: x\n"),
        "ended early, exit status 1: 1 tests, planned unknown, last state 1": dict(result={"exit": 1}, states=["1"], tap="ok 1\n"),
        "ended early, exit status 0: 1 tests, planned 2, last state done": dict(states=["1", "done"], tap="ok 1\n1..2\n"),
        "ended early, exit status 0: 2 tests, planned 2, last state 2": dict(states=["1", "2"]),
        "ended early, exit status 0: 2 tests, planned 2, last state done": dict(states=["1", "done"]),
        "ended early, exit status 0: 0 tests, planned unknown, last state done": dict(states=["done"], tap="1..0\t\n"),
    }

    def write(out, end, value="x"):
        out.mkdir(parents=True)
        (out / "result.json").write_text(json.dumps(end["result"]))
        (out / "states.jsonl").write_text("".join(json.dumps([test, 0, {"file": value} if test == "1" else {}, [], {}]) + "\n" for test in end["states"]))
        (out / "tap").write_text(end["tap"])
        (out / "log.z").write_bytes(zlib.compress(end["log"]))
    for wanted, other in ends.items():
        out, end = Path(tempfile.mkdtemp(dir=directory)) / "lane/script", {**whole, **other}
        for side in "upstream", "ori":
            write(out / side, end)
        found, right = compare.differences(out), wanted in ("all is there", "skipped")
        check(f"both sides: {wanted}", found == ([] if right else [("run", "end", side, wanted, "-", compare.CUT) for side in ("ori", "upstream")])
              and any(d[-1] in compare.UNEXPLAINED for d in found) != right and (compare.count(found) == "equal") == right, str(found))
    outs = [directory / "many/lane" / name for name in "cab"]
    for out, value in zip(outs, "xyz"):
        write(out / "upstream", whole)
        write(out / "ori", whole, value)
    one, two = (list(compare.many(compare.evaluated, outs, jobs)) for jobs in (1, 2))
    check("evaluates several scripts at once with the same result, in the given order", one == two and [row.split("\t")[0] for row, *_ in one] == [*"cab"]
          and [len(lines) for _, _, lines, *_ in one] == [0, 1, 1] and "NOT COMPLETE" in one[0][1], str((one, two)))
    out, base, own, tools = outs[0], directory / "many", compare.evaluated, compare.rules_and_programs
    (base / "build.json").write_text("{}")
    (out / "done").touch()
    calls = []
    compare.evaluated = lambda out: calls.append(out) or own(out)

    def counted(what, change, wanted):
        """Whether the script is evaluated once more after a change, and that the result is the one without what is kept."""
        change()
        calls.clear()
        found = compare.saved(out)
        check(f"evaluates {'again' if wanted else 'nothing again'} {what}", bool(calls) == wanted and found == own(out), str((calls, found)))

    def other(tools):
        compare.rules_and_programs = lambda: tools
    try:
        for change in [("at first", lambda: None, True), ("without a change", lambda: None, False), ("with another recording", lambda: write(out / "ori-2", whole, "z") or write(out / "upstream-2", whole), True),
                       ("after that", lambda: None, False), ("with a longer log", lambda: (out / "ori/log.z").write_bytes(zlib.compress(b"") + b" "), True), ("with other rules", lambda: other("x"), True),
                       ("with other programs", lambda: (base / "build.json").write_text('{"ori": 1}'), True),
                       ("in the end", lambda: None, False)]:
            counted(*change)
    finally:
        compare.evaluated, compare.rules_and_programs = own, tools
    check("finds in the output of a program that it could start no process", compare.cut_short(**{**whole, "log": b"x: Resource temporarily unavailable"}) == "no process could be started")
    short = {**whole, **ends["cut off after 9 seconds, in the test after 0"]}
    for side in "upstream", "ori":
        for later in "-2", "-same":
            out = Path(tempfile.mkdtemp(dir=directory)) / "lane/script"
            for name, value in ("upstream", "x"), ("ori", "y"):
                write(out / name, whole, value)
                write(out / (name + later), short if name == side else whole)
            found = compare.differences(out)
            check(f"a cut {side}{later} is open and does not explain a difference", sorted(d[-1] for d in found) == ["", compare.CUT], str(found))
    out = Path(tempfile.mkdtemp(dir=directory)) / "lane/script"
    write(out / "upstream", whole)
    write(out / "ori", {**whole, "result": {"exit": 1}})
    check("another exit status of the script is a difference", compare.differences(out) == [("exit", "end", "", 0, 1, "")], str(compare.differences(out)))


def servers(directory):
    here, name = Path(directory).resolve() / "here", Path(directory).resolve() / "here2"
    here.mkdir()
    name.mkdir()
    started = [subprocess.Popen(["sleep", "60"], cwd=here, start_new_session=True),
               subprocess.Popen(["sh", "-c", "sleep 60; :", f"{here}/x"], cwd="/", start_new_session=True),
               subprocess.Popen(["sleep", "2"], cwd=here), subprocess.Popen(["sleep", "60"], cwd=name)]
    threading.Thread(target=lambda: [p.wait() for p in started], daemon=True).start()
    found = run.end_all(here)
    check("finds and ends what still runs in the directory of a script, and nothing else",
          found == ["sh -c sleep 60; : <directory>/x", "sleep 60"] and [p.poll() is None for p in started] == [False] * 3 + [True], str(found))
    started[3].kill()
    check("has ended all", run.end_all(here) == [])
    sides = [argparse.Namespace(result={"left": left}, states=[]) for left in (["httpd"], ["httpd"], [])]
    kinds = [list(compare.compare_states(sides[0], side)) for side in sides]
    check("finds a program that only one side left", kinds == [[], [], [("left", "end", "httpd", "still running", "-")]], str(kinds))


def main():
    with tempfile.TemporaryDirectory() as directory:
        for test in texts, background, rules, classes, states, vanishing, extensions, object_names, messages, layouts, damaged, bitmaps, formats, restarts, refused, results, marks, reftables, observer, recorder, runs, split, cut, servers:
            sub = Path(directory, test.__name__)
            sub.mkdir()
            test(sub)
            subprocess.run(["chmod", "-R", "u+rwx", sub])
            shutil.rmtree(sub, ignore_errors=True)
    sys.exit(bool(failures))


if __name__ == "__main__":
    main()
