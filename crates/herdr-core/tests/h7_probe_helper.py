"""Experiment helper for tests/h7_probe.rs (a probe branch, not a test suite).

Runs inside a core terminal and reports what reached the program.

  emit HEX            print "ready", wait for a line, write the bytes, stay
  query HEX LOG       raw input; "ready"; wait for a key; write the bytes;
                      collect input for 1.5 s; write its hex to LOG
  keys LOG MODE       Windows: log every console input record as JSON lines
                      (MODE "console": classic records, "vt": VT input mode)
  echo                raw input; write every character straight back
  lines N WIDTH       N numbered lines WIDTH wide, then "LINES-DONE", stay
"""
import json
import os
import sys
import time

WINDOWS = os.name == "nt"

if WINDOWS:
    import ctypes
    import ctypes.wintypes as wt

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

    def set_out_vt():
        mode = wt.DWORD()
        k32.GetConsoleMode(HOUT, ctypes.byref(mode))
        k32.SetConsoleMode(HOUT, mode.value | 0x1 | 0x4)

    def set_in(vt):
        # Extended flags (no quick edit), window input; no processed (Ctrl+C
        # arrives as a key), no line, no echo. VT input mode on request.
        mode = 0x80 | 0x8 | (0x200 if vt else 0)
        if not k32.SetConsoleMode(HIN, mode):
            raise OSError(ctypes.get_last_error(), "SetConsoleMode")

    def records(timeout_ms):
        """Input records available within timeout_ms (may be empty)."""
        if k32.WaitForSingleObject(HIN, timeout_ms) != 0:
            return []
        n = wt.DWORD()
        k32.GetNumberOfConsoleInputEvents(HIN, ctypes.byref(n))
        if n.value == 0:
            return []
        buf = (INPUT_RECORD * n.value)()
        got = wt.DWORD()
        k32.ReadConsoleInputW(HIN, buf, n.value, ctypes.byref(got))
        return list(buf[: got.value])

    def raw_on():
        set_in(True)

    def read_chars(timeout_ms):
        out = []
        for r in records(timeout_ms):
            if r.EventType == 1 and r.Event.KeyEvent.bKeyDown and r.Event.KeyEvent.uChar:
                out.append(r.Event.KeyEvent.uChar)
        # UTF-16 code units to text (surrogates paired by decoding).
        return b"".join(c.to_bytes(2, "little") for c in out).decode("utf-16-le", "replace")

else:
    import select
    import termios
    import tty

    def set_out_vt():
        pass

    def raw_on():
        tty.setraw(0)

    def read_chars(timeout_ms):
        r, _, _ = select.select([0], [], [], timeout_ms / 1000)
        if not r:
            return ""
        return os.read(0, 4096).decode("utf-8", "replace")


def write(text):
    sys.stdout.write(text)
    sys.stdout.flush()


def wait_line():
    sys.stdin.readline()


def stay():
    while True:
        time.sleep(3600)


def main():
    mode = sys.argv[1]
    set_out_vt()
    if mode == "emit":
        data = bytes.fromhex(sys.argv[2]).decode("utf-8")
        write("ready\r\n")
        wait_line()
        write("BEGIN\r\n")
        time.sleep(0.3)
        write(data)
        time.sleep(0.3)
        write("\r\nEND\r\n")
        stay()
    elif mode == "query":
        data = bytes.fromhex(sys.argv[2]).decode("utf-8")
        log = sys.argv[3]
        raw_on()
        write("ready\r\n")
        while not read_chars(1000):
            pass
        write(data)
        got = ""
        end = time.time() + 1.5
        while time.time() < end:
            got += read_chars(100)
        with open(log, "w") as f:
            f.write(got.encode("utf-8").hex())
        write("\r\nDONE\r\n")
        stay()
    elif mode == "keys":
        log, kind = sys.argv[2], sys.argv[3]
        set_in(kind == "vt")
        write("ready\r\n")
        with open(log, "a") as f:
            while True:
                for r in records(1000):
                    if r.EventType == 1:
                        k = r.Event.KeyEvent
                        row = {
                            "down": int(bool(k.bKeyDown)),
                            "vk": k.wVirtualKeyCode,
                            "sc": k.wVirtualScanCode,
                            "ch": k.uChar,
                            "cs": k.dwControlKeyState,
                            "rep": k.wRepeatCount,
                        }
                    else:
                        row = {"type": r.EventType}
                    f.write(json.dumps(row) + "\n")
                    f.flush()
    elif mode == "echo":
        raw_on()
        write("ready\r\n")
        while True:
            text = read_chars(1000)
            if text:
                write(text)
    elif mode == "lines":
        n, width = int(sys.argv[2]), int(sys.argv[3])
        for i in range(1, n + 1):
            head = "line-%04d " % i
            write(head + "." * (width - len(head)) + "\r\n")
        write("LINES-DONE\r\n")
        stay()
    else:
        raise SystemExit("unknown mode " + mode)


if __name__ == "__main__":
    main()
