"""A Windows console program for tests/windows_keys.rs: what reaches it.

  keys LOG MODE [kitty] [report]
      Logs every console input record as a JSON line to LOG. MODE "console":
      classic records (no line, echo or processed input: Ctrl+C is a key);
      "vt": VT input mode, as Node's raw mode sets it. "kitty": asks for
      kitty keys first (CSI > 1 u); "report": reports status (OSC 7501).
  push [alt] [back]
      Asks for kitty keys and stays, never taking them back; "alt": on the
      alternate screen too; "back": then back on the primary screen. Prints
      "pushed PID".
  orphan
      Prints "parent PID", starts "push" (which shares its console) and stays.
"""
import ctypes
import ctypes.wintypes as wt
import json
import os
import subprocess
import sys
import time

k32 = ctypes.WinDLL("kernel32", use_last_error=True)


class KEY_EVENT_RECORD(ctypes.Structure):
    _fields_ = [
        ("bKeyDown", wt.BOOL),
        ("wRepeatCount", wt.WORD),
        ("wVirtualKeyCode", wt.WORD),
        ("wVirtualScanCode", wt.WORD),
        ("uChar", wt.WORD),
        ("dwControlKeyState", wt.DWORD),
    ]


class _EVENT(ctypes.Union):
    _fields_ = [("KeyEvent", KEY_EVENT_RECORD), ("raw", ctypes.c_ubyte * 16)]


class INPUT_RECORD(ctypes.Structure):
    _fields_ = [("EventType", wt.WORD), ("Event", _EVENT)]


HIN = k32.GetStdHandle(-10)
HOUT = k32.GetStdHandle(-11)


def write(text):
    sys.stdout.write(text)
    sys.stdout.flush()


def main():
    mode = wt.DWORD()
    k32.GetConsoleMode(HOUT, ctypes.byref(mode))
    # Processed output and VT processing: sequences pass to the terminal.
    k32.SetConsoleMode(HOUT, mode.value | 0x1 | 0x4)
    what = sys.argv[1]
    if what == "push":
        write("\x1b[>1u")
        if "alt" in sys.argv[2:]:
            write("\x1b[?1049h\x1b[>3u")
        if "back" in sys.argv[2:]:
            write("\x1b[?1049l")
        write(f"pushed {os.getpid()}\r\n")
        while True:
            time.sleep(3600)
    if what == "orphan":
        write(f"parent {os.getpid()}\r\n")
        subprocess.Popen([sys.executable, "-u", __file__, "push"])
        while True:
            time.sleep(3600)
    log, kind, extra = sys.argv[2], sys.argv[3], sys.argv[4:]
    # Extended flags (no quick edit) and window input; VT input on request.
    if not k32.SetConsoleMode(HIN, 0x80 | 0x8 | (0x200 if kind == "vt" else 0)):
        raise OSError(ctypes.get_last_error(), "SetConsoleMode")
    if "kitty" in extra:
        write("\x1b[>1u")
    if "report" in extra:
        write("\x1b]7501;state=working\x1b\\")
    write("ready\r\n")
    with open(log, "a") as f:
        while True:
            if k32.WaitForSingleObject(HIN, 1000) != 0:
                continue
            n = wt.DWORD()
            k32.GetNumberOfConsoleInputEvents(HIN, ctypes.byref(n))
            if n.value == 0:
                continue
            buf = (INPUT_RECORD * n.value)()
            got = wt.DWORD()
            k32.ReadConsoleInputW(HIN, buf, n.value, ctypes.byref(got))
            for r in buf[: got.value]:
                if r.EventType != 1:
                    continue
                k = r.Event.KeyEvent
                row = {
                    "down": bool(k.bKeyDown),
                    "vk": k.wVirtualKeyCode,
                    "sc": k.wVirtualScanCode,
                    "ch": k.uChar,
                    "cs": k.dwControlKeyState,
                }
                f.write(json.dumps(row) + "\n")
                f.flush()


if __name__ == "__main__":
    main()
