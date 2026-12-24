"""Programs of Linux that load observe.c."""
import struct

LIBRARY = "observe.so"
NAME = f"$ORIGIN/{LIBRARY}"
MAGIC = b"\x7fELF"
COMPILE = ["-shared", "-fPIC"]
LOAD, DYNAMIC = 1, 2  # types of segments
NULL, NEEDED, STRTAB = 0, 1, 5  # tags of the dynamic section


def with_library(data, name):
    """Makes the library the first one that an ELF file needs: only then its functions come before those of the C library."""
    if data[4:6] != b"\2\1":
        raise SystemExit(f"{name}: not a file of 64 bits, little endian")
    table, = struct.unpack_from("<Q", data, 32)
    size, count = struct.unpack_from("<HH", data, 54)
    # Offset in the file, address, size in the file and in memory; the place of the header.
    segments = [(*struct.unpack_from("<IIQQQQQ", data, table + i * size), table + i * size) for i in range(count)]
    dynamic = next((s for s in segments if s[0] == DYNAMIC), None)
    if not dynamic:
        raise SystemExit(f"{name}: a static program")
    _, _, start, _, _, length, _, _ = dynamic
    entries = [struct.unpack_from("<qQ", data, start + i) for i in range(0, length, 16)]
    used = next(i for i, (tag, _) in enumerate(entries) if tag == NULL)
    if used + 1 >= len(entries):
        raise SystemExit(f"{name}: no room for an entry in the dynamic section")
    strings = dict(entries)[STRTAB]
    # The name goes behind the segment that has the names of the others, into the space up to the next one.
    library = NAME.encode() + b"\0"
    loads = sorted((s for s in segments if s[0] == LOAD), key=lambda s: s[3])
    number = next(i for i, s in enumerate(loads) if s[3] <= strings < s[3] + s[5])
    _, _, offset, address, _, in_file, in_memory, header = loads[number]
    end = offset + in_file
    following = min([s[2] for s in loads if s[2] >= end] or [len(data)])
    above = loads[number + 1][3] if number + 1 < len(loads) else 1 << 64
    if in_file != in_memory or end + len(library) > following or address + in_file + len(library) > above or any(data[end:end + len(library)]):
        raise SystemExit(f"{name}: no room for the name of the library")
    data[end:end + len(library)] = library
    struct.pack_into("<QQ", data, header + 32, in_file + len(library), in_memory + len(library))
    entries[1:used + 1] = entries[:used]
    entries[0] = NEEDED, address + in_file - strings
    for i, entry in enumerate(entries):
        struct.pack_into("<qQ", data, start + 16 * i, *entry)
    return data


def finish(file):
    pass
