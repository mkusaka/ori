"""Copies of an installation whose programs load observe.c."""
import hashlib, os, shutil, struct, subprocess
from pathlib import Path

LIBRARY = b"@loader_path/observe.dylib\0"

# Never copied, from neither side: `git gui -h` and `git citool -h` of t1517 open a window and wait
# for its end. Upstream has them only when it is installed. compat/harness runs it in its
# build directory, where they are not beside the other programs.
GUI = {"git-gui", "git-gui--askpass", "git-gui--askyesno", "git-citool", "gitk"}


def one_sided(build):
    """The programs that only one side has in a run, from its build.json."""
    names = {side: set(build[side]["programs"]) for side in ("upstream", "ori")}
    return {side: sorted(p for p in names[side] - names[other] if Path(p).name not in build.get("left out", ())) for side, other in (("upstream", "ori"), ("ori", "upstream"))}


def with_library(data, name):
    """Adds a load command for the library to a Mach-O file."""
    count, size = struct.unpack_from("<II", data, 16)
    end = 32 + size
    length = (24 + len(LIBRARY) + 7) // 8 * 8
    command = struct.pack("<IIIIII", 0xC, length, 24, 2, 0x10000, 0x10000) + LIBRARY
    position, first = 32, len(data)
    for _ in range(count):
        kind, n = struct.unpack_from("<II", data, position)
        if kind == 0x19:  # LC_SEGMENT_64
            for i in range(struct.unpack_from("<I", data, position + 64)[0]):
                offset = struct.unpack_from("<I", data, position + 72 + 80 * i + 48)[0]
                if offset:
                    first = min(first, offset)
        position += n
    if end + length > first:
        raise SystemExit(f"{name}: no room for a load command")
    data[end:end + length] = command.ljust(length, b"\0")
    struct.pack_into("<II", data, 16, count + 1, size + length)
    return data


def build(source):
    """What `git version --build-options` says and the SHA-256 of every program of the prefix."""
    source, digests, seen = Path(source), {}, {}
    for part in "bin", "libexec/git-core":
        for file in sorted((source / part).iterdir()):
            if file.is_file():
                status = file.stat()
                key = status.st_dev, status.st_ino
                if key not in seen:
                    seen[key] = hashlib.sha256(file.read_bytes()).hexdigest()
                digests[f"{part}/{file.name}"] = seen[key]
    version = subprocess.run([source / "bin/git", "version", "--build-options"], capture_output=True, text=True, check=True)
    return {"version": version.stdout, "programs": digests}


def observed(source, target, without=()):
    """Copies the programs of the prefix `source` except for those in `without`; hard links stay links."""
    source, target = Path(source), Path(target)
    library = target / "observe.dylib"
    target.mkdir(parents=True, exist_ok=True)
    subprocess.run(["cc", "-O2", "-Wall", "-dynamiclib", "-install_name", LIBRARY[:-1].decode(), "-o", library,
                    Path(__file__).parent / "observe.c"], check=True)
    seen = {}
    for part in "bin", "libexec/git-core":
        (target / part).mkdir(parents=True, exist_ok=True)
        os.link(library, target / part / "observe.dylib")
        for file in sorted((source / part).iterdir()):
            if file.name in without:
                continue
            copy, status = target / part / file.name, file.stat()
            if file.is_dir():
                copy.symlink_to(file)
                continue
            key = status.st_dev, status.st_ino
            if key in seen:
                os.link(seen[key], copy)
                continue
            seen[key] = copy
            data = bytearray(file.read_bytes())
            program = data[:4] == b"\xcf\xfa\xed\xfe"
            copy.write_bytes(with_library(data, file) if program else data)
            copy.chmod(status.st_mode & 0o777)
            if program:
                subprocess.run(["codesign", "-f", "-s", "-", copy], check=True, stderr=subprocess.DEVNULL)
    shutil.copytree(source / "share", target / "share", symlinks=True)
