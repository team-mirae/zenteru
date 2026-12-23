# Guest-side check that nothing fails to redraw. It drives zenteru through a
# fixed script (typing, the palette, tabs, a background tab's title and bell,
# settings, zooming, font size, a password prompt, a selection, hovering, a
# synchronized update) and prints the name of each step with a fingerprint
# of the window's picture after it, as JSON.
#
# The main loop only runs when something says there is work. With
# ZENTERU_HEARTBEAT=1 it keeps ticking regardless, as the timer it replaced
# did. So run this once each way and compare: the same fingerprints mean no
# step depended on a tick that nothing asked for.
#
#     scripts/vm/zvm launch --no-splash
#     scripts/vm/zvm exec python3 - < scripts/vm/redraw_check.py > /tmp/quiet.json
#     scripts/vm/zvm launch --no-splash -e ZENTERU_HEARTBEAT=1
#     scripts/vm/zvm exec python3 - < scripts/vm/redraw_check.py > /tmp/ticking.json
#     cmp /tmp/quiet.json /tmp/ticking.json && echo same
#
# Leave the VM alone while it runs (the pointer is parked in a corner first:
# a tooltip would be a difference). Stdlib only, Python 3.9 compatible.
import ctypes, hashlib, json, os, socket, subprocess, sys, time


def runtime_dir():
    tmp = subprocess.run(["getconf", "DARWIN_USER_TEMP_DIR"], capture_output=True, text=True).stdout.strip()
    return os.path.join(tmp or os.environ.get("TMPDIR", "/tmp"), "zenteru-%d" % os.getuid())


class Api:
    def __init__(self):
        d = runtime_dir()
        cookie = open(os.path.join(d, "cookie")).read().strip()
        self.s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.s.settimeout(15)
        self.s.connect(os.path.join(d, "api.sock"))
        self.f = self.s.makefile("rb")
        self.next = 0
        self.call("auth.hello", {"cookie": cookie, "name": "zvm-perf"})

    def call(self, method, params=None):
        self.next += 1
        rid = self.next
        self.s.sendall((json.dumps({"id": rid, "method": method, "params": params or {}}) + "\n").encode())
        while True:
            line = self.f.readline()
            if not line:
                raise ConnectionError("zenteru closed the connection")
            m = json.loads(line)
            if m.get("id") == rid:
                if "error" in m:
                    raise RuntimeError(str(m["error"]))
                return m.get("result")


class CGPoint(ctypes.Structure):
    _fields_ = [("x", ctypes.c_double), ("y", ctypes.c_double)]
cg = ctypes.cdll.LoadLibrary("/System/Library/Frameworks/ApplicationServices.framework/ApplicationServices")
cg.CGEventCreateMouseEvent.restype = ctypes.c_void_p
cg.CGEventCreateMouseEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint32, CGPoint, ctypes.c_uint32]
cg.CGEventPost.argtypes = [ctypes.c_uint32, ctypes.c_void_p]
cg.CFRelease.argtypes = [ctypes.c_void_p]
def mouse(t, x, y):
    ev = cg.CGEventCreateMouseEvent(None, t, CGPoint(x, y), 0)
    cg.CGEventPost(0, ev)
    cg.CFRelease(ev)
cg.CGMainDisplayID.restype = ctypes.c_uint32
cg.CGDisplayPixelsHigh.restype = ctypes.c_size_t
cg.CGDisplayPixelsHigh.argtypes = [ctypes.c_uint32]
SCREEN_H = cg.CGDisplayPixelsHigh(cg.CGMainDisplayID())
api = Api()
out = []
def win():
    return api.call("app.get")["windows"][0]
def snap(name, wait=0.4):
    time.sleep(wait)
    f = win()["frame"]
    rect = "%d,%d,%d,%d" % (f["x"], SCREEN_H - f["y"] - f["h"], min(f["w"], 1400), min(f["h"] - 30, 700))
    # The status bar is left out: its clock changes by itself.
    path = "/tmp/redraw_check_%02d.png" % len(out)
    subprocess.run(["screencapture", "-x", "-R", rect, path])
    out.append((name, hashlib.md5(open(path, "rb").read()).hexdigest()))
def sid_of(tab):
    return tab["current_session_id"]
def cur():
    w = win()
    return next(t for t in w["tabs"] if t["tab_id"] == w["current_tab_id"])
def builtin(name):
    api.call("rpc.call", {"handler": "zenteru." + name})
def typ(text):
    api.call("debug.type", {"text": text})
def key(k, mods=""):
    api.call("debug.key", {"key": k, "mods": mods})

cg.CGDisplayPixelsWide.restype = ctypes.c_size_t
cg.CGDisplayPixelsWide.argtypes = [ctypes.c_uint32]
mouse(5, cg.CGDisplayPixelsWide(cg.CGMainDisplayID()) - 40, SCREEN_H - 40); time.sleep(0.5)
snap("launch", 2.5)
typ("echo one"); snap("typed")
key("Enter"); snap("ran")
typ("printf 'a\\nb\\nc\\n'"); key("Enter"); snap("three lines")
builtin("palette"); snap("palette open")
typ("font"); snap("palette typed")
key("Down"); snap("palette down")
key("Escape"); snap("palette closed")
t1 = cur()
api.call("tab.create", {}); snap("new tab", 1.2)
t2 = cur()
typ("echo two"); key("Enter"); snap("second tab ran")
api.call("tab.activate", {"tab_id": t1["tab_id"]}); snap("back to first")
api.call("session.send_text", {"session_id": sid_of(t2), "text": "echo background\n", "as_user": True}); snap("output in the other tab")
api.call("tab.activate", {"tab_id": t2["tab_id"]}); snap("other tab shows it")
api.call("session.inject", {"session_id": sid_of(t1), "data": "\x1b]0;renamed\x07"}); snap("background title")
api.call("session.inject", {"session_id": sid_of(t1), "data": "\x07"}); snap("background bell", 0.3)
snap("bell gone", 1.6)
api.call("session.inject", {"session_id": sid_of(t2), "data": "\x07"}); snap("bell flash over", 0.6)
builtin("settings"); snap("settings", 0.8)
st = cur()
api.call("tab.close", {"tab_id": st["tab_id"]}); snap("settings closed")
api.call("debug.zoom", {}); snap("zoomed", 1.5)
api.call("debug.zoom", {}); snap("unzoomed", 1.5)
builtin("bigger"); snap("bigger font", 0.8)
builtin("reset_font"); snap("font reset", 0.8)
api.call("session.send_text", {"session_id": sid_of(t2), "text": "clear; python3 -c 'import getpass; getpass.getpass()'\n", "as_user": True}); snap("password prompt", 1.5)
typ("abc"); snap("password typed")
key("Enter"); snap("password done", 0.8)
api.call("session.send_text", {"session_id": sid_of(t2), "text": "clear; seq 1 60\n", "as_user": True}); snap("sixty lines", 0.8)
f = win()["frame"]
left, top = f["x"], SCREEN_H - f["y"] - f["h"]
y = top + 38 + 6 + 18 * 5 + 9
mouse(5, left + 10, y); time.sleep(0.1)
mouse(1, left + 10, y); time.sleep(0.05)
for i in range(1, 9):
    mouse(6, left + 10 + i * 3, y + i * 18); time.sleep(0.03)
snap("selecting")
mouse(2, left + 34, y + 8 * 18); snap("selected")
mouse(5, left + 300, y + 100); time.sleep(0.05)
mouse(5, left + 500, top + 20); snap("pointer on the bar")
mouse(5, left + 150, top + 20); snap("pointer on a tab")
api.call("session.send_text", {"session_id": sid_of(t2), "text": "printf '\\033[?2026h'; echo held; sleep 0.5; printf '\\033[?2026l'; echo released\n", "as_user": True}); snap("sync update", 1.2)
api.call("tab.close", {"tab_id": t1["tab_id"]}); snap("first tab closed")
print(json.dumps(out, indent=1))
