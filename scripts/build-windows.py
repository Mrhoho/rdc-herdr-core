#!/usr/bin/env python3
"""Build the locked Windows nhc (see docs/nearshell-build.md): `nhc.exe`
cross-compiled with MinGW (UCRT) through cargo-zigbuild and Zig, Microsoft's
ConPTY beside it, and a manifest of what was built from what. The toolchain
is pinned here and checked before building; the exe must pass
check-imports.py (no runtime a user would have to install).

    build-windows.py --pins     # the versions, as JSON, for CI to install
"""
import argparse
import hashlib
import importlib.util
import json
import os
import pathlib
import platform
import shutil
import subprocess
import sys
import tempfile

HERE = pathlib.Path(__file__).resolve().parent


def _load(name, file):
    spec = importlib.util.spec_from_file_location(name, HERE / file)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


# Same clean-snapshot discipline and identity rules as the other drivers.
managed = _load("build_managed", "build-managed.py")
remote = _load("build_remote", "build-remote.py")
imports = _load("check_imports", "check-imports.py")

TARGET = "x86_64-pc-windows-gnu"
# The only place these versions are written: CI installs what --pins says.
PINS = {"rust": "1.99.1", "zig": "0.16.0", "cargo-zigbuild": "0.25.1"}
CONPTY = ["conpty/conpty.dll", "conpty/x64/OpenConsole.exe"]
# The manifest format; nothing reads it back yet but people and CI.
SCHEMA = 1


def check_toolchain(versions):
    """`versions`: what rustc, zig and cargo-zigbuild said they are."""
    said = {"rust": versions["rustc"].split()[1:2], "zig": versions["zig"].split()[:1],
            "cargo-zigbuild": versions["cargo-zigbuild"].split()[1:2]}
    for tool, pin in PINS.items():
        if said[tool] != [pin]:
            raise ValueError(f"{tool} is {' '.join(said[tool]) or 'unknown'}; this driver builds with {pin} (see --pins)")


def cargo_command(target_dir, cargo_home, feature="nearshell", binary="nhc"):
    """Cargo's home remapped, so the bytes don't name the machine's folders."""
    flags = [f"--remap-path-prefix={cargo_home}={remote.CARGO}"]
    return ["cargo", "zigbuild", "--locked", "--release", "--no-default-features", "--features", feature,
            "-p", "herdr-core", "--bin", binary, "--target", TARGET, "--target-dir", str(target_dir),
            "--config", f"target.{TARGET}.rustflags={json.dumps(flags)}"]


def file_entry(root, name):
    data = (root / name).read_bytes()
    return {"file": name, "bytes": len(data), "sha256": hashlib.sha256(data).hexdigest()}


def main():
    drivers = {name: hashlib.sha256((HERE / name).read_bytes()).hexdigest()
               for name in ("build-windows.py", "build-remote.py", "build-managed.py", "check-imports.py",
                            "fetch-conpty.py")}
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--pins", action="store_true", help="print the pinned tool versions and exit")
    parser.add_argument("--source", type=pathlib.Path, default=HERE.parent)
    parser.add_argument("--commit")
    parser.add_argument("--patchset")
    parser.add_argument("--release-seq", type=int)
    parser.add_argument("--config", choices=["release", "dev"])
    parser.add_argument("--bundle-id")
    parser.add_argument("--output", type=pathlib.Path)
    parser.add_argument("--target-dir", type=pathlib.Path, help="optional reusable Cargo cache (not a source tree)")
    parser.add_argument("--conpty-package", type=pathlib.Path, help="the ConPTY nupkg, already downloaded")
    args = parser.parse_args()
    if args.pins:
        print(json.dumps(PINS))
        return
    for name in ("commit", "patchset", "release_seq", "config", "bundle_id", "output"):
        if getattr(args, name) is None:
            parser.error(f"--{name.replace('_', '-')} is required")
    managed.validate_build(args.commit, args.patchset, args.release_seq, args.config, args.bundle_id)
    if platform.system() not in ("Darwin", "Linux"):
        raise ValueError("the Windows build is cross-compiled on Linux or macOS")
    source, dest = args.source.resolve(), args.output.absolute()
    if dest.exists() or dest.is_symlink():
        raise ValueError("output must not already exist")
    dest = dest.resolve()
    if source == dest or source in dest.parents:
        raise ValueError("output must be outside the source checkout")
    trees = managed.source_trees(source, args.commit)
    dest.parent.mkdir(parents=True, exist_ok=True)
    expected = remote.expected_build(args.commit, args.patchset, args.release_seq, args.config, args.bundle_id)
    # Do not inherit RUSTFLAGS, alternate linkers, feature flags or build identity.
    keep = ("PATH", "HOME", "TMPDIR", "CARGO_HOME", "RUSTUP_HOME", "ZIG")
    env = {k: os.environ[k] for k in keep if k in os.environ}
    env.update(RUSTUP_TOOLCHAIN=PINS["rust"], NEARSHELL_CORE_COMMIT=args.commit,
               NEARSHELL_CORE_PATCHSET=args.patchset, NEARSHELL_CORE_RELEASE_SEQ=str(args.release_seq),
               NEARSHELL_CORE_CONFIG=args.config, NEARSHELL_CORE_BUNDLE_ID=args.bundle_id)
    # One Zig both builds Ghostty (ZIG) and links (cargo-zigbuild): the checked one.
    zig = shutil.which(env.get("ZIG", "zig"), path=env.get("PATH"))
    if not zig:
        raise ValueError("zig not found (set ZIG or put it on PATH; see --pins)")
    env.update(ZIG=zig, CARGO_ZIGBUILD_ZIG_PATH=zig)
    toolchain = {"rustc": managed.output(["rustc", "--version"], env=env),
                 "cargo": managed.output(["cargo", "--version"], env=env),
                 "zig": managed.output([zig, "version"], env=env),
                 "cargo-zigbuild": managed.output(["cargo", "zigbuild", "--version"], env=env),
                 "host": f"{platform.system()} {platform.machine()}"}
    check_toolchain(toolchain)
    cargo_home = pathlib.Path(env.get("CARGO_HOME") or pathlib.Path.home() / ".cargo").resolve()
    with tempfile.TemporaryDirectory(prefix=".windows-build-", dir=dest.parent) as temp:
        work = pathlib.Path(temp)
        src, product = work / "source", work / "product"
        managed.snapshot(trees, src)
        product.mkdir()
        target = args.target_dir.resolve() if args.target_dir else work / "target"
        if target == source or source in target.parents or target == dest or dest in target.parents:
            raise ValueError("target-dir must be outside source and output")
        with managed.cache_lock(target):
            managed.run(cargo_command(target, cargo_home), cwd=src, env=env)
            exe = product / "nhc.exe"
            exe.write_bytes((target / TARGET / "release/nhc.exe").read_bytes())
        problems = imports.check(exe.read_bytes(), "gnu")
        if problems:
            raise ValueError("nhc.exe: " + "; ".join(problems))
        fetch = [sys.executable, "-I", HERE / "fetch-conpty.py", "--dest", product]
        managed.run(fetch + (["--package", args.conpty_package.resolve()] if args.conpty_package else []))
        for repo, commit, _ in trees:
            managed.check_tree(repo, commit)
        plain, delayed = imports.imports(exe.read_bytes())
        result = {"schemaVersion": SCHEMA, "os": "windows", "target": TARGET, "build": expected,
                  # Cross-built: it did not run here; the installing side checks
                  # what the exe itself reports.
                  "executed": False,
                  "files": [file_entry(product, name) for name in ["nhc.exe", *CONPTY]],
                  "imports": sorted(set(plain + delayed)),
                  "source": {"commit": args.commit,
                             "submodules": {str(rel): commit for _, commit, rel in trees[1:]}},
                  "buildDriverSha256": drivers, "toolchain": toolchain,
                  "profile": {"name": "release", "strip": "symbols", "features": ["nearshell"],
                              "linker": "zig (cargo-zigbuild)", "crt": "ucrt", "remap": [remote.CARGO]}}
        (product / "manifest.json").write_text(json.dumps(result, indent=2) + "\n")
        product.rename(dest)
    print(dest / "manifest.json")


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, subprocess.CalledProcessError) as error:
        sys.exit("build-windows: " + str(error))
