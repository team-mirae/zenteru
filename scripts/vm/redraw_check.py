# Guest-side check that nothing fails to redraw. It drives zenteru through a
# fixed script (typing, the palette, tabs, a background tab's title and bell,
# settings, zooming, font size, a password prompt, a selection, hovering, a
# synchronized update, a multi-line paste, a notice with a button, a burst
# of notifications, a clicked script's question, side panels of its own and
# of a plugin) and prints the name of each step with a fingerprint of the
# window's picture after it, as JSON.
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
cg.CGEventSetFlags.argtypes = [ctypes.c_void_p, ctypes.c_uint64]
COMMAND = 0x100000
def mouse(t, x, y, flags=0):
    ev = cg.CGEventCreateMouseEvent(None, t, CGPoint(x, y), 0)
    if flags:
        cg.CGEventSetFlags(ev, flags)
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
def run(tab, line):
    api.call("session.send_text", {"session_id": sid_of(tab), "text": line + "\n", "as_user": True})
def row_of(tab, text):
    lines = [l["text"].rstrip() for l in api.call("session.get_screen", {"session_id": sid_of(tab)})["lines"]]
    return lines.index(text)
def command_click(col, row):
    # ⌘-click on a cell of the terminal (13 pt at 1x: cells of 8 x 18 px
    # under a 38 px tab bar), then the pointer goes back to its corner.
    f = win()["frame"]
    x, y = f["x"] + 6 + 8 * col + 4, SCREEN_H - f["y"] - f["h"] + 38 + 6 + 18 * row + 9
    mouse(5, x, y); time.sleep(0.1)
    mouse(1, x, y, COMMAND); time.sleep(0.03); mouse(2, x, y, COMMAND)
    park()

cg.CGDisplayPixelsWide.restype = ctypes.c_size_t
cg.CGDisplayPixelsWide.argtypes = [ctypes.c_uint32]
def park():
    mouse(5, cg.CGDisplayPixelsWide(cg.CGMainDisplayID()) - 40, SCREEN_H - 40)
park(); time.sleep(0.5)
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
key("Tab"); snap("settings: the first control has the focus")
key("Tab"); snap("settings: the next one")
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
park(); time.sleep(0.2)
# A title set by the program in a tab that isn't showing (through its pty,
# so the reader thread is what tells the main loop).
run(t1, "printf '\\033]0;from the shell\\007'"); snap("background title, from its shell", 1.0)
# Several lines pasted at the prompt: held in brackets, not run.
subprocess.run(["pbcopy"], input=b"echo pasted one\necho pasted two")
run(t2, "clear"); time.sleep(0.6)
builtin("paste"); snap("multi-line paste", 0.6)
key("c", "ctrl"); snap("paste given up", 0.6)
# A link whose text names one host and which leads to another: a notice
# with a button. The next command's prompt takes it away.
run(t2, "clear; printf '\\033]8;;https://other.example/x\\007https://example.com\\033]8;;\\007\\n'"); time.sleep(0.8)
command_click(4, row_of(t2, "https://example.com")); snap("notice with a button", 0.6)
run(t2, "echo next"); snap("notice gone at the next prompt", 1.0)
# More notifications than a tab may send at once, then a line of text. macOS
# shows its banners over the window for some seconds, one or another of them.
run(t2, "clear; for i in 1 2 3 4 5 6 7 8 9 10; do printf '\\033]9;burst %s\\007' $i; done; echo after the burst"); snap("notification burst", 9)
# A clicked script is asked about, with the line that would run it. A key
# answers no; the button runs it in a new tab.
with open("/tmp/redraw_check.sh", "w") as script:
    script.write("#!/bin/sh\necho hello from the script\n")
os.chmod("/tmp/redraw_check.sh", 0o755)
run(t2, "clear; ls /tmp/redraw_check.sh"); time.sleep(0.8)
command_click(5, row_of(t2, "/tmp/redraw_check.sh")); snap("a clicked script asks")
key("Escape"); snap("and isn't run")
command_click(5, row_of(t2, "/tmp/redraw_check.sh")); time.sleep(0.4)
f = win()["frame"]
x, y, w, h = api.call("debug.state")["asking_go"]
x, y = f["x"] + x + w / 2, SCREEN_H - f["y"] - f["h"] + y + h / 2
mouse(5, x, y); time.sleep(0.1)
mouse(1, x, y); time.sleep(0.03); mouse(2, x, y)
park(); snap("the script ran", 2.0)
api.call("tab.close", {"tab_id": cur()["tab_id"]})
api.call("tab.activate", {"tab_id": t2["tab_id"]}); snap("script tab closed")
api.call("tab.close", {"tab_id": t1["tab_id"]}); snap("first tab closed")
# A side panel of this connection's, filled past its height, and gone again.
pid = api.call("panel.create", {"title": "redraw check", "kind": "chat"})["panel_id"]
api.call("panel.show", {"panel_id": pid}); snap("panel shown")
for i in range(40):
    api.call("panel.append", {"panel_id": pid, "role": "user" if i % 2 else "assistant", "text": "message %d of the transcript" % i})
snap("panel transcript")
api.call("panel.destroy", {"panel_id": pid}); snap("panel gone")
# A plugin's panel: zenteru asks the plugin, the plugin asks for the panel.
api.call("rpc.call", {"handler": "holdmytext.open"}); snap("plugin panel", 0.8)
typ("held"); snap("typed into the plugin's pad")
key("Escape"); typ("echo beside the panel"); snap("back in the terminal")
print(json.dumps(out, indent=1))
