# Guest-side frame-loop meter for the VM harness. Reads zenteru's "perf"
# counters (debug.state) and its CPU time and wakeups twice, SECONDS apart,
# and prints what happened in between as one JSON object:
#
#     scripts/vm/zvm exec python3 - 20 < scripts/vm/perf.py
#
# Stdlib only, Python 3.9 compatible, like guest.py. zenteru must have been
# launched with ZENTERU_DEBUG (zvm launch does that).
import ctypes
import json
import os
import socket
import subprocess
import sys
import time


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


class Timebase(ctypes.Structure):
    _fields_ = [("numer", ctypes.c_uint32), ("denom", ctypes.c_uint32)]


class RusageV4(ctypes.Structure):
    _fields_ = [("uuid", ctypes.c_uint8 * 16)] + [(n, ctypes.c_uint64) for n in (
        "user_time", "system_time", "pkg_idle_wkups", "interrupt_wkups", "pageins", "wired_size",
        "resident_size", "phys_footprint", "proc_start_abstime", "proc_exit_abstime", "child_user_time",
        "child_system_time", "child_pkg_idle_wkups", "child_interrupt_wkups", "child_pageins",
        "child_elapsed_abstime", "diskio_bytesread", "diskio_byteswritten", "cpu_time_qos_default",
        "cpu_time_qos_maintenance", "cpu_time_qos_background", "cpu_time_qos_utility", "cpu_time_qos_legacy",
        "cpu_time_qos_user_initiated", "cpu_time_qos_user_interactive", "billed_system_time",
        "serviced_system_time", "logical_writes", "lifetime_max_phys_footprint", "instructions", "cycles",
        "billed_energy", "serviced_energy", "interval_max_phys_footprint", "runnable_time")]


libc = ctypes.CDLL(None, use_errno=True)
_tb = Timebase()
libc.mach_timebase_info(ctypes.byref(_tb))


def rusage(pid):
    """(cpu seconds, wakeups from idle, interrupt wakeups, footprint bytes)"""
    r = RusageV4()
    if libc.proc_pid_rusage(pid, 4, ctypes.byref(r)) != 0:
        return None
    ns = (r.user_time + r.system_time) * _tb.numer / _tb.denom
    return ns / 1e9, r.pkg_idle_wkups, r.interrupt_wkups, r.phys_footprint


def ps_cpu(name):
    """CPU seconds of a process we may not inspect (WindowServer), from ps."""
    out = subprocess.run(["ps", "-A", "-o", "time=,comm="], capture_output=True, text=True).stdout
    for line in out.splitlines():
        t, _, comm = line.strip().partition(" ")
        if os.path.basename(comm.strip()) == name:
            parts = [float(x) for x in t.split(":")]
            return sum(v * 60 ** i for i, v in enumerate(reversed(parts)))
    return None


def main():
    seconds = float(sys.argv[1]) if len(sys.argv) > 1 else 10.0
    pid = int(subprocess.run(["pgrep", "-x", "zenteru"], capture_output=True, text=True).stdout.split()[0])
    api = Api()

    def sample(reset=False):
        perf = api.call("debug.state", {"perf_reset": reset})["perf"]
        return time.monotonic(), perf, rusage(pid), ps_cpu("WindowServer")

    t0, p0, r0, w0 = sample(True)
    time.sleep(seconds)
    t1, p1, r1, w1 = sample()
    dt = t1 - t0
    d = {k: p1[k] - p0[k] for k in p1 if k != "insts" and not k.endswith("_max_ns")}
    frames = max(d["frames"], 1)
    out = {
        "seconds": round(dt, 2),
        "ticks_per_s": round(d["ticks"] / dt, 1),
        "tick_us": round(d["tick_ns"] / max(d["ticks"], 1) / 1e3, 1),
        "frames_per_s": round(d["frames"] / dt, 1),
        "presented_per_s": round(d["presented"] / dt, 1),
        "frames": d["frames"],
        "build_ms": round(d["build_ns"] / frames / 1e6, 3),
        "render_ms": round(d["render_ns"] / frames / 1e6, 3),
        "drawable_ms": round(d["drawable_ns"] / frames / 1e6, 3),
        "drawable_max_ms": round(p1["drawable_max_ns"] / 1e6, 1),
        "insts": p1["insts"],
        "upload_mib_per_s": round(d["bytes"] / dt / (1 << 20), 2),
        # From output reaching zenteru to its frame being committed, and to
        # that frame being on the glass (the drawable's presentedTime).
        "output_to_frame_ms": round(d["wait_ns"] / max(d["waits"], 1) / 1e6, 2),
        "output_to_frame_max_ms": round(p1["wait_max_ns"] / 1e6, 1),
        "output_to_glass_ms": round(d["glass_ns"] / max(d["glass"], 1) / 1e6, 2),
        "output_to_glass_max_ms": round(p1["glass_max_ns"] / 1e6, 1),
    }
    if r0 and r1:
        out["cpu_pct"] = round((r1[0] - r0[0]) / dt * 100, 2)
        out["idle_wakeups_per_s"] = round((r1[1] - r0[1]) / dt, 1)
        out["interrupt_wakeups_per_s"] = round((r1[2] - r0[2]) / dt, 1)
        out["footprint_mib"] = round(r1[3] / (1 << 20), 1)
    if w0 is not None and w1 is not None:
        out["windowserver_cpu_pct"] = round((w1 - w0) / dt * 100, 1)
    print(json.dumps(out))


main()
