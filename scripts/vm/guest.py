# Guest-side helper for scripts/vm/zvm. Runs inside the VM with whatever
# python3 is on PATH there (keep it Python 3.9 compatible, stdlib only).
# zvm pipes this file into `tart exec -i VM python3 - SUBCOMMAND ...`, so the
# VM never holds a stale copy.
import ctypes
import ctypes.util
import json
import os
import socket
import subprocess
import sys
import time


def die(msg, code=1):
    sys.stderr.write("%s\n" % msg)
    sys.exit(code)


# ---------------------------------------------------------------- plugin API

def runtime_dir():
    tmp = subprocess.run(["getconf", "DARWIN_USER_TEMP_DIR"], capture_output=True, text=True).stdout.strip()
    return os.path.join(tmp or os.environ.get("TMPDIR", "/tmp"), "zenteru-%d" % os.getuid())


class Api:
    def __init__(self):
        d = runtime_dir()
        sock_path = os.path.join(d, "api.sock")
        try:
            cookie = open(os.path.join(d, "cookie")).read().strip()
        except OSError:
            raise ConnectionError("no cookie in %s (is zenteru running?)" % d)
        self.s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.s.settimeout(15)
        self.s.connect(sock_path)
        self.f = self.s.makefile("rb")
        self.next = 0
        self.call("auth.hello", {"cookie": cookie, "name": "zvm"})

    def call(self, method, params=None):
        self.next += 1
        rid = self.next
        msg = {"id": rid, "method": method, "params": params or {}}
        self.s.sendall((json.dumps(msg, ensure_ascii=False) + "\n").encode())
        while True:
            line = self.f.readline()
            if not line:
                raise ConnectionError("zenteru closed the connection")
            m = json.loads(line)
            if m.get("id") != rid:
                continue  # events / server calls: not ours
            if "error" in m:
                e = m["error"]
                raise RuntimeError("%s: %s" % (e.get("code"), e.get("message")))
            return m.get("result")


def current_session(api):
    app = api.call("app.get")
    wins = app.get("windows") or []
    if not wins:
        raise RuntimeError("not_found: zenteru has no windows")
    w = next((w for w in wins if w["window_id"] == app.get("current_window_id")), wins[0])
    t = next((t for t in w["tabs"] if t["tab_id"] == w.get("current_tab_id")), w["tabs"][0])
    return t.get("current_session_id") or t["sessions"][0]["session_id"]


def cmd_api(args):
    method = args[0]
    params = json.loads(args[1]) if len(args) > 1 and args[1] else {}
    try:
        api = Api()
        if method.startswith("session.") and "session_id" not in params:
            params["session_id"] = current_session(api)
        res = api.call(method, params)
    except (OSError, ConnectionError, RuntimeError) as e:
        die(str(e))
    print(json.dumps(res, ensure_ascii=False))


def cmd_wait(args):
    """Wait until zenteru answers app.get with at least one window."""
    timeout = float(args[0]) if args else 30
    end = time.time() + timeout
    last = ""
    while time.time() < end:
        try:
            app = Api().call("app.get")
            if app.get("windows"):
                print(json.dumps(app, ensure_ascii=False))
                return
            last = "no windows yet"
        except Exception as e:  # noqa: BLE001 - any failure means "not yet"
            last = str(e)
        time.sleep(0.3)
    die("zenteru did not come up within %ss (%s)" % (timeout, last))


def cmd_screen(args):
    try:
        api = Api()
        sid = args[0] if args else current_session(api)
        scr = api.call("session.get_screen", {"session_id": sid})
    except (OSError, ConnectionError, RuntimeError) as e:
        die(str(e))
    for ln in scr.get("lines", []):
        print(ln.get("text", "").rstrip())


# ---------------------------------------------------------- HID (CGEvent)
# Real OS input, posted at the HID tap. Needs Accessibility/PostEvent for the
# responsible process (tart-guest-agent has both in the Cirrus images).

class CGPoint(ctypes.Structure):
    _fields_ = [("x", ctypes.c_double), ("y", ctypes.c_double)]


_cg = None


def cg():
    global _cg
    if _cg is None:
        _cg = ctypes.cdll.LoadLibrary("/System/Library/Frameworks/ApplicationServices.framework/ApplicationServices")
        _cg.CGEventCreateMouseEvent.restype = ctypes.c_void_p
        _cg.CGEventCreateMouseEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint32, CGPoint, ctypes.c_uint32]
        _cg.CGEventCreateKeyboardEvent.restype = ctypes.c_void_p
        _cg.CGEventCreateKeyboardEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint16, ctypes.c_bool]
        _cg.CGEventSetFlags.argtypes = [ctypes.c_void_p, ctypes.c_uint64]
        _cg.CGEventSetIntegerValueField.argtypes = [ctypes.c_void_p, ctypes.c_uint32, ctypes.c_int64]
        _cg.CGEventKeyboardSetUnicodeString.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.POINTER(ctypes.c_uint16)]
        _cg.CGEventPost.argtypes = [ctypes.c_uint32, ctypes.c_void_p]
        _cg.CFRelease.argtypes = [ctypes.c_void_p]
    return _cg


def post(ev):
    cg().CGEventPost(0, ev)  # kCGHIDEventTap
    cg().CFRelease(ev)


KEYCODES = {
    "a": 0, "s": 1, "d": 2, "f": 3, "h": 4, "g": 5, "z": 6, "x": 7, "c": 8, "v": 9, "b": 11, "q": 12,
    "w": 13, "e": 14, "r": 15, "y": 16, "t": 17, "1": 18, "2": 19, "3": 20, "4": 21, "6": 22, "5": 23,
    "=": 24, "9": 25, "7": 26, "-": 27, "8": 28, "0": 29, "]": 30, "o": 31, "u": 32, "[": 33, "i": 34,
    "p": 35, "enter": 36, "return": 36, "l": 37, "j": 38, "'": 39, "k": 40, ";": 41, "\\": 42, ",": 43,
    "/": 44, "n": 45, "m": 46, ".": 47, "tab": 48, "space": 49, "`": 50, "backspace": 51, "escape": 53,
    "esc": 53, "rcmd": 54, "cmd": 55, "shift": 56, "capslock": 57, "alt": 58, "option": 58, "ctrl": 59,
    "rshift": 60, "ralt": 61, "roption": 61, "rctrl": 62, "fn": 63, "f5": 96, "f6": 97, "f7": 98, "f3": 99,
    "f8": 100, "f9": 101, "f11": 103, "f10": 109, "f12": 111, "home": 115, "pageup": 116, "delete": 117,
    "f4": 118, "end": 119, "f2": 120, "pagedown": 121, "f1": 122, "left": 123, "right": 124, "down": 125,
    "up": 126, "eisu": 102, "kana": 104,
}
FLAGS = {"shift": 0x20000, "ctrl": 0x40000, "alt": 0x80000, "option": 0x80000, "cmd": 0x100000}


def parse_mods(s):
    f = 0
    for m in filter(None, (s or "").replace("+", ",").split(",")):
        if m not in FLAGS:
            die("unknown modifier %r (use %s)" % (m, ",".join(FLAGS)))
        f |= FLAGS[m]
    return f


def hid_key(name, mods=""):
    code = KEYCODES.get(name.lower())
    if code is None:
        die("unknown key %r" % name)
    flags = parse_mods(mods)
    for down in (True, False):
        ev = cg().CGEventCreateKeyboardEvent(None, code, down)
        if flags:
            cg().CGEventSetFlags(ev, flags)
        post(ev)
        time.sleep(0.01)


def hid_type(text, delay=0.01):
    for ch in text:
        if ch == "\n":
            hid_key("enter")
            continue
        units = ch.encode("utf-16-le")
        arr = (ctypes.c_uint16 * (len(units) // 2)).from_buffer_copy(units)
        for down in (True, False):
            ev = cg().CGEventCreateKeyboardEvent(None, 0, down)
            cg().CGEventKeyboardSetUnicodeString(ev, len(arr), arr)
            post(ev)
        time.sleep(delay)


def hid_click(x, y, button="left", count=1):
    btn, down_t, up_t = {"left": (0, 1, 2), "right": (1, 3, 4)}[button]
    p = CGPoint(x, y)
    post(cg().CGEventCreateMouseEvent(None, 5, p, 0))  # move first
    time.sleep(0.05)
    for n in range(1, count + 1):
        for t in (down_t, up_t):
            ev = cg().CGEventCreateMouseEvent(None, t, p, btn)
            cg().CGEventSetIntegerValueField(ev, 1, n)  # kCGMouseEventClickState
            post(ev)
        time.sleep(0.02)


def hid_move(x, y):
    post(cg().CGEventCreateMouseEvent(None, 5, CGPoint(x, y), 0))


# ------------------------------------------------------------- screenshots

class CGRect(ctypes.Structure):
    _fields_ = [("x", ctypes.c_double), ("y", ctypes.c_double), ("w", ctypes.c_double), ("h", ctypes.c_double)]


def main_display_bounds():
    lib = cg()
    lib.CGMainDisplayID.restype = ctypes.c_uint32
    lib.CGDisplayBounds.restype = CGRect
    lib.CGDisplayBounds.argtypes = [ctypes.c_uint32]
    return lib.CGDisplayBounds(lib.CGMainDisplayID())


def cmd_shot(args):
    """shot OUT [--window|--rect x,y,w,h] [--cursor]: screencapture to OUT."""
    out, rest = args[0], args[1:]
    cmd = ["screencapture", "-x", "-t", "png"]
    if "--cursor" in rest:
        cmd.append("-C")
    if "--window" in rest:
        try:
            api = Api()
            app = api.call("app.get")
        except Exception as e:  # noqa: BLE001
            die("--window needs a running zenteru: %s" % e)
        wins = app.get("windows") or []
        if not wins:
            die("zenteru has no windows")
        w = next((w for w in wins if w["window_id"] == app.get("current_window_id")), wins[0])
        f = w["frame"]
        b = main_display_bounds()
        # AppKit frames are bottom-left based; screencapture -R is top-left.
        top = b.h - (f["y"] + f["h"])
        cmd.append("-R%d,%d,%d,%d" % (round(f["x"]), round(top), round(f["w"]), round(f["h"])))
    for a in rest:
        if a.startswith("--rect="):
            cmd.append("-R" + a.split("=", 1)[1])
    cmd.append(out)
    r = subprocess.run(cmd, capture_output=True, text=True)
    if r.returncode != 0 or not os.path.exists(out):
        die("screencapture failed (%d): %s" % (r.returncode, r.stderr.strip()))


# --------------------------------------------------------------- dispatch

def main():
    if len(sys.argv) < 2:
        die("usage: guest.py api|wait|screen|hid-type|hid-key|click|move ...")
    cmd, args = sys.argv[1], sys.argv[2:]
    if cmd == "api":
        cmd_api(args)
    elif cmd == "wait":
        cmd_wait(args)
    elif cmd == "screen":
        cmd_screen(args)
    elif cmd == "hid-type":
        hid_type(args[0])
    elif cmd == "hid-key":
        hid_key(args[0], args[1] if len(args) > 1 else "")
    elif cmd == "click":
        hid_click(float(args[0]), float(args[1]), args[2] if len(args) > 2 else "left", int(args[3]) if len(args) > 3 else 1)
    elif cmd == "move":
        hid_move(float(args[0]), float(args[1]))
    elif cmd == "shot":
        cmd_shot(args)
    else:
        die("unknown guest command %r" % cmd)


if __name__ == "__main__":
    main()
