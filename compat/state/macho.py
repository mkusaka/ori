"""Programs of macOS that load observe.c."""
import struct, subprocess

LIBRARY = "observe.dylib"
NAME = f"@loader_path/{LIBRARY}"
MAGIC = b"\xcf\xfa\xed\xfe"
COMPILE = ["-dynamiclib", "-install_name", NAME]


def with_library(data, name):
    """Adds a load command for the library to a Mach-O file."""
    count, size = struct.unpack_from("<II", data, 16)
    end, library = 32 + size, NAME.encode() + b"\0"
    length = (24 + len(library) + 7) // 8 * 8
    command = struct.pack("<IIIIII", 0xC, length, 24, 2, 0x10000, 0x10000) + library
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


def finish(file):
    subprocess.run(["codesign", "-f", "-s", "-", file], check=True, stderr=subprocess.DEVNULL)
