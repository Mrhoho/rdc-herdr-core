"""A Windows console program for tests/windows_resize.rs: ConPTY's own screen.

  DIR
      Follows orders DIR/1, DIR/2, ...: JSON {"write": text, "size": [cols,
      rows]}. Waits until the console has that size, writes the text, and
      answers in DIR/N.done: {"cursor": [x, y], "rows": [text, ...]}, rows
      without trailing spaces. An empty order ends it.
"""
import ctypes
import ctypes.wintypes as wt
import json
import os
import sys
import time

k32 = ctypes.WinDLL("kernel32", use_last_error=True)


class INFO(ctypes.Structure):
    _fields_ = [
        ("size", wt._COORD),
        ("cursor", wt._COORD),
        ("attributes", wt.WORD),
        ("window", wt.SMALL_RECT),
        ("largest", wt._COORD),
    ]


class CELL(ctypes.Structure):
    _fields_ = [("text", wt.WCHAR), ("attributes", wt.WORD)]


k32.GetStdHandle.restype = wt.HANDLE
k32.ReadConsoleOutputW.argtypes = [wt.HANDLE, ctypes.c_void_p, wt._COORD, wt._COORD, ctypes.c_void_p]
k32.GetConsoleScreenBufferInfo.argtypes = [wt.HANDLE, ctypes.c_void_p]
k32.WriteConsoleW.argtypes = [wt.HANDLE, wt.LPCWSTR, wt.DWORD, ctypes.c_void_p, ctypes.c_void_p]
k32.GetConsoleMode.argtypes = [wt.HANDLE, ctypes.c_void_p]
k32.SetConsoleMode.argtypes = [wt.HANDLE, wt.DWORD]
OUT = k32.GetStdHandle(-11)


def check(ok):
    if not ok:
        raise ctypes.WinError(ctypes.get_last_error())


def info():
    out = INFO()
    check(k32.GetConsoleScreenBufferInfo(OUT, ctypes.byref(out)))
    return out


def write(text):
    done = wt.DWORD()
    while text:
        check(k32.WriteConsoleW(OUT, text, len(text), ctypes.byref(done), None))
        text = text[done.value :]


def screen():
    at = info()
    cols, rows = at.size.X, at.size.Y
    out = []
    for y in range(rows):
        cells = (CELL * cols)()
        part = wt.SMALL_RECT(0, y, cols - 1, y)
        check(k32.ReadConsoleOutputW(OUT, cells, wt._COORD(cols, 1), wt._COORD(0, 0), ctypes.byref(part)))
        # 0x200: the second half of a wide character, which repeats it.
        out.append("".join(c.text for c in cells if not c.attributes & 0x200).replace("\0", " ").rstrip(" "))
    return {"cursor": [at.cursor.X, at.cursor.Y], "rows": out}


def main():
    mode = wt.DWORD()
    check(k32.GetConsoleMode(OUT, ctypes.byref(mode)))
    # Processed output, wrapping, VT processing.
    check(k32.SetConsoleMode(OUT, mode.value | 0x1 | 0x2 | 0x4))
    n = 0
    while True:
        n += 1
        order = os.path.join(sys.argv[1], str(n))
        while True:
            try:
                with open(order, encoding="utf-8") as f:
                    order_text = f.read()
                break
            except OSError:  # Not there yet, or being renamed.
                time.sleep(0.002)
        if not order_text:
            return
        what = json.loads(order_text)
        while [info().size.X, info().size.Y] != what["size"]:
            time.sleep(0.002)
        write(what["write"])
        with open(order + ".part", "w", encoding="utf-8") as f:
            json.dump(screen(), f)
        os.replace(order + ".part", order + ".done")


main()
