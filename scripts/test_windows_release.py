"""Windows build driver and import check guards; no compiler needed."""
import importlib.util
import pathlib
import struct
import unittest


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, pathlib.Path(__file__).with_name(file))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


windows = load("windows", "build-windows.py")
imports = load("imports", "check-imports.py")


def pe(plain=(), delayed=(), pe32=False):
    """A minimal PE image importing `plain` and delay-loading `delayed`."""
    rva, raw = 0x1000, 0x200
    body = bytearray()

    def put(data):
        at = len(body)
        body.extend(data)
        return rva + at

    names = {dll: put(dll.encode() + b"\0") for dll in [*plain, *delayed]}
    while len(body) % 4:
        body.append(0)
    import_rva = put(b"".join(struct.pack("<5I", 0, 0, 0, names[d], 0) for d in plain) + bytes(20))
    delay_rva = put(b"".join(struct.pack("<8I", 1, names[d], 0, 0, 0, 0, 0, 0) for d in delayed) + bytes(32))
    count = 16
    magic, fixed = (0x10B, 96) if pe32 else (0x20B, 112)
    optional = bytearray(fixed + 8 * count)
    struct.pack_into("<H", optional, 0, magic)
    struct.pack_into("<I", optional, fixed - 4, count)
    struct.pack_into("<II", optional, fixed + 8 * 1, import_rva, 20 * (len(plain) + 1))
    if delayed:
        struct.pack_into("<II", optional, fixed + 8 * 13, delay_rva, 32 * (len(delayed) + 1))
    header = bytearray(0x40)
    header[:2] = b"MZ"
    struct.pack_into("<I", header, 0x3C, 0x40)
    coff = b"PE\0\0" + struct.pack("<HHIIIHH", 0x8664, 1, 0, 0, 0, len(optional), 0x22)
    section = struct.pack("<8sIIIIIIHHI", b".idata", len(body), rva, len(body), raw, 0, 0, 0, 0, 0)
    image = header + coff + optional + section
    return bytes(image.ljust(raw, b"\0") + body)


SYSTEM = ["KERNEL32.dll", "ntdll.dll", "api-ms-win-core-synch-l1-2-0.dll", "bcryptprimitives.dll"]
UCRT = ["api-ms-win-crt-runtime-l1-1-0.dll", "ucrtbase.dll"]


class ImportCheck(unittest.TestCase):
    def test_reads_plain_and_delay_loaded_imports_of_pe32_and_pe32_plus(self):
        for pe32 in (False, True):
            self.assertEqual(imports.imports(pe(["KERNEL32.dll"], ["USER32.dll"], pe32)),
                             (["kernel32.dll"], ["user32.dll"]))

    def test_windows_own_dlls_pass_for_both_targets(self):
        for env in ("gnu", "msvc"):
            self.assertEqual(imports.check(pe(SYSTEM, ["shell32.dll"]), env), [])

    def test_ucrt_only_for_mingw(self):
        self.assertEqual(imports.check(pe(SYSTEM + UCRT), "gnu"), [])
        self.assertEqual(len(imports.check(pe(SYSTEM + UCRT), "msvc")), 2)

    def test_runtimes_and_unknown_dlls_fail_even_delay_loaded(self):
        for dll in ["VCRUNTIME140.dll", "msvcp140.dll", "libgcc_s_seh-1.dll", "libstdc++-6.dll",
                    "libwinpthread-1.dll", "msvcrt.dll", "dbghelp.dll"]:
            for env in ("gnu", "msvc"):
                with self.subTest(dll=dll, env=env):
                    self.assertEqual(len(imports.check(pe(SYSTEM, [dll]), env)), 1)
                    self.assertEqual(len(imports.check(pe(SYSTEM + [dll]), env)), 1)

    def test_not_a_pe_is_an_error(self):
        with self.assertRaises(ValueError):
            imports.imports(b"\x7fELF" + bytes(100))


class Driver(unittest.TestCase):
    def test_the_toolchain_must_be_the_pinned_one(self):
        said = {"rustc": f"rustc {windows.PINS['rust']} (abcdef 2026-01-01)", "zig": windows.PINS["zig"],
                "cargo-zigbuild": f"cargo-zigbuild {windows.PINS['cargo-zigbuild']}"}
        windows.check_toolchain(said)
        for tool, wrong in [("rustc", "rustc 1.95.0 (x y)"), ("zig", "0.15.2"),
                            ("cargo-zigbuild", "cargo-zigbuild 0.20.0"), ("zig", "")]:
            with self.subTest(tool=tool), self.assertRaises(ValueError):
                windows.check_toolchain({**said, tool: wrong})

    def test_cargo_builds_the_product_with_mingw_and_no_host_paths(self):
        command = windows.cargo_command(pathlib.Path("/cache"), pathlib.Path("/home/me/.cargo"))
        text = " ".join(command)
        self.assertIn("cargo zigbuild --locked --release --no-default-features --features nearshell "
                      "-p herdr-core --bin nhc --target x86_64-pc-windows-gnu", text)
        self.assertIn('--remap-path-prefix=/home/me/.cargo=/nearshell/cargo', text)
        self.assertNotIn("managed", text)


if __name__ == "__main__":
    unittest.main()
