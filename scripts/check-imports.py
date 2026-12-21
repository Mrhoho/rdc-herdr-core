#!/usr/bin/env python3
"""Checks what a Windows exe needs to start: every DLL it imports, plain and
delay-loaded, must be one Windows ships (a fixed list, never "whatever
System32 has"): no Visual C++ or MinGW runtime a user would have to install.

`--env msvc` (the exe links its C runtime statically: .cargo/config.toml's
+crt-static) also refuses the Universal C Runtime; `--env gnu` (MinGW, built
on Linux) may use it, as it is part of Windows since Windows 10.

    check-imports.py --env gnu nhc.exe
"""
from __future__ import annotations

import argparse
import struct
import sys

# Windows' own DLLs our exes import. Extend only with DLLs every supported
# Windows ships; a redistributable runtime never belongs here.
SYSTEM = {
    "kernel32.dll", "advapi32.dll", "user32.dll", "shell32.dll", "userenv.dll", "wtsapi32.dll",
    "bcrypt.dll", "bcryptprimitives.dll", "ntdll.dll", "ws2_32.dll",
}
SYSTEM_PREFIXES = ("api-ms-win-core-",)
# The Universal C Runtime: a Windows component since Windows 10.
UCRT_PREFIXES = ("api-ms-win-crt-",)
UCRT = {"ucrtbase.dll"}
# Named so a failure says why, though no list above would let them in anyway.
RUNTIMES = ("vcruntime", "msvcp", "libgcc", "libstdc++", "libwinpthread")


def imports(data: bytes) -> tuple[list[str], list[str]]:
    """(plain, delay-loaded) DLL names of a PE32 or PE32+ image."""
    if data[:2] != b"MZ":
        raise ValueError("not a PE image (no MZ header)")
    pe = struct.unpack_from("<I", data, 0x3C)[0]
    if data[pe:pe + 4] != b"PE\0\0":
        raise ValueError("not a PE image (no PE signature)")
    sections, optional_size = struct.unpack_from("<HH", data, pe + 6)[0], struct.unpack_from("<H", data, pe + 20)[0]
    optional = pe + 24
    magic = struct.unpack_from("<H", data, optional)[0]
    if magic == 0x20B:
        image_base, directories = struct.unpack_from("<Q", data, optional + 24)[0], optional + 112
    elif magic == 0x10B:
        image_base, directories = struct.unpack_from("<I", data, optional + 28)[0], optional + 96
    else:
        raise ValueError(f"unknown optional header magic {magic:#x}")
    count = struct.unpack_from("<I", data, directories - 4)[0]
    table = optional + optional_size
    spans = []
    for i in range(sections):
        _, virtual_size, rva, raw_size, raw_at = struct.unpack_from("<8sIIII", data, table + 40 * i)
        spans.append((rva, max(virtual_size, raw_size), raw_at))

    def at(rva: int) -> int:
        for start, size, raw in spans:
            if start <= rva < start + size:
                return raw + rva - start
        raise ValueError(f"RVA {rva:#x} is in no section")

    def name(rva: int) -> str:
        offset = at(rva)
        return data[offset:data.index(b"\0", offset)].decode("ascii").lower()

    def directory(index: int) -> tuple[int, int]:
        return struct.unpack_from("<II", data, directories + 8 * index) if index < count else (0, 0)

    plain, delayed = [], []
    rva, size = directory(1)
    if rva and size:
        offset = at(rva)
        while True:
            entry = struct.unpack_from("<5I", data, offset)
            if not any(entry):
                break
            plain.append(name(entry[3]))
            offset += 20
    rva, size = directory(13)
    if rva and size:
        offset = at(rva)
        while True:
            entry = struct.unpack_from("<8I", data, offset)
            if not any(entry):
                break
            # Attributes bit 0: RVAs; otherwise (old linkers) virtual addresses.
            dll = entry[1] if entry[0] & 1 else entry[1] - image_base
            delayed.append(name(dll))
            offset += 32
    return plain, delayed


def refused(dll: str, env: str) -> str | None:
    """Why `dll` must not be imported, or None."""
    if dll.startswith(RUNTIMES):
        return "a C/C++ runtime users would have to install"
    ucrt = dll in UCRT or dll.startswith(UCRT_PREFIXES)
    if ucrt:
        return None if env == "gnu" else "the Universal C Runtime: an msvc build links its C runtime statically"
    if dll in SYSTEM or dll.startswith(SYSTEM_PREFIXES):
        return None
    return "not on the list of DLLs Windows ships"


def check(data: bytes, env: str) -> list[str]:
    plain, delayed = imports(data)
    problems = []
    for kind, dlls in (("imports", plain), ("delay-loads", delayed)):
        for dll in dlls:
            why = refused(dll, env)
            if why:
                problems.append(f"{kind} {dll}: {why}")
    return problems


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--env", required=True, choices=["gnu", "msvc"], help="the Rust target_env it was built for")
    parser.add_argument("exe", nargs="+")
    args = parser.parse_args()
    failed = False
    for exe in args.exe:
        with open(exe, "rb") as f:
            data = f.read()
        plain, delayed = imports(data)
        problems = check(data, args.env)
        print(f"{exe}: {len(plain)} imported, {len(delayed)} delay-loaded: {', '.join(sorted(set(plain + delayed)))}")
        for problem in problems:
            print(f"{exe}: {problem}", file=sys.stderr)
        failed |= bool(problems)
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
