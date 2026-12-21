#!/usr/bin/env python3
"""Puts Microsoft's ConPTY in <dest>: conpty/conpty.dll and conpty/x64/OpenConsole.exe.

The same pinned package and files as fetch-conpty.ps1, for hosts without
PowerShell (the Windows build driver runs on Linux). Every hash is checked.
"""
from __future__ import annotations

import argparse
import hashlib
import io
import os
import sys
import urllib.request
import zipfile

VERSION = "1.24.260710001"
URL = (
    "https://github.com/microsoft/terminal/releases/download/v1.24.11911.0/"
    f"Microsoft.Windows.Console.ConPTY.{VERSION}.nupkg"
)
NUPKG_SHA256 = "9382ad7becb7e4d84e300578d8e4f4df28f43d979d9055d978c42913c47e0e9d"
FILES = {
    "runtimes/win-x64/native/conpty.dll": (
        "conpty/conpty.dll",
        "39fba2713e2495117b1591ae8c32a3b904bea7aa66069cf7815e2844c76d75d8",
    ),
    "build/native/runtimes/x64/OpenConsole.exe": (
        "conpty/x64/OpenConsole.exe",
        "b7fd936c2668b87b9ecf7b3366dc6568afc1c6f981874cba3e955a1c35cf8160",
    ),
}


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def fetch(dest: str, package: str | None) -> None:
    if package:
        with open(package, "rb") as f:
            data = f.read()
    else:
        with urllib.request.urlopen(URL, timeout=120) as response:
            data = response.read()
    if sha256(data) != NUPKG_SHA256:
        sys.exit(f"fetch-conpty: the package's sha256 is {sha256(data)}, expected {NUPKG_SHA256}")
    with zipfile.ZipFile(io.BytesIO(data)) as package_zip:
        for member, (target, want) in FILES.items():
            body = package_zip.read(member)
            if sha256(body) != want:
                sys.exit(f"fetch-conpty: {member}: sha256 {sha256(body)}, expected {want}")
            path = os.path.join(dest, *target.split("/"))
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "wb") as out:
                out.write(body)
    print(f"ConPTY {VERSION} in {os.path.join(dest, 'conpty')}")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dest", required=True, help="the folder nhc.exe or herdr-core.exe sits in")
    parser.add_argument("--package", help="a nupkg already downloaded (checked the same way)")
    args = parser.parse_args()
    fetch(args.dest, args.package)


if __name__ == "__main__":
    main()
