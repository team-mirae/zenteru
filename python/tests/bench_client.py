"""Measurements of the Python client (not a unittest: run it by hand).

    python3 python/tests/bench_client.py

* what a plugin pays at start-up to import the client, next to a bare
  interpreter (each timing is the best of several fresh processes);
* request round trips, event delivery and App refreshes against the mock
  server on one event loop (so the figures include the mock's own work).

Nothing here talks to a running zenteru: the child processes only import
modules, and the socket variables point nowhere.
"""

from __future__ import annotations

import asyncio
import os
import shutil
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
PYTHON_DIR = os.path.dirname(HERE)
REPO = os.path.dirname(PYTHON_DIR)
sys.path.insert(0, PYTHON_DIR)
sys.path.insert(0, HERE)


def _child_env(cache: str) -> dict:
    env = dict(os.environ)
    env.update({"PYTHONPATH": PYTHON_DIR, "PYTHONPYCACHEPREFIX": cache,
                "ZENTERU_API_SOCKET": "/nonexistent/zenteru-bench.sock", "ZENTERU_COOKIE": "bench"})
    return env


def _best_ms(code: str, env: dict, runs: int = 9) -> float:
    best = float("inf")
    for _ in range(runs):
        t = time.perf_counter()
        subprocess.run([sys.executable, "-c", code], env=env, check=True,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        best = min(best, (time.perf_counter() - t) * 1000)
    return best


def _import_tree(code: str, env: dict, top: int = 8) -> list[tuple[float, str]]:
    """The modules that cost most to import themselves (ms, name)."""
    err = subprocess.run([sys.executable, "-X", "importtime", "-c", code], env=env, check=True,
                         stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True).stderr
    rows = []
    for line in err.splitlines():
        if not line.startswith("import time:") or "self [us]" in line:
            continue
        self_us, _cum, name = line[len("import time:"):].split("|")
        rows.append((int(self_us) / 1000, name.strip()))
    return sorted(rows, reverse=True)[:top]


def bench_imports() -> None:
    cache = tempfile.mkdtemp(prefix="zt-bench-pyc-")
    env = _child_env(cache)
    complete_dir = os.path.join(REPO, "plugins", "complete")
    cases = [
        ("bare interpreter", "pass"),
        ("import asyncio", "import asyncio"),
        ("import zenteru (fileholder, holdmytext, setenvvar)", "import zenteru"),
        ("fileholder's imports", "import asyncio, atexit, logging, os, re, shlex, shutil, subprocess, sys, tempfile, time, dataclasses, zenteru"),
        ("complete's imports", f"import sys; sys.path.insert(0, {complete_dir!r}); import complete.app"),
    ]
    for _, code in cases:  # write the bytecode caches first
        subprocess.run([sys.executable, "-c", code], env=env, check=True)
    base = None
    for label, code in cases:
        ms = _best_ms(code, env)
        base = ms if base is None else base
        print(f"bench: python start-up: {label}: {ms:.1f} ms ({ms - base:+.1f} ms over a bare interpreter)")
    for label, code in (("import zenteru", "import zenteru"), ("import tempfile, zenteru (as it was imported before)", "import tempfile, zenteru")):
        n = subprocess.run([sys.executable, "-c", f"import sys; {code}; print(len(sys.modules))"], env=env, check=True,
                           capture_output=True, text=True).stdout.strip()
        print(f"bench: python start-up: {label}: {n} modules loaded, {_best_ms(code, env, 25):.1f} ms")
    for label, code in cases[2:]:
        tree = _import_tree(code, env)
        print(f"bench: python start-up: {label}: slowest modules: " + ", ".join(f"{n} {ms:.1f} ms" for ms, n in tree))
    shutil.rmtree(cache, ignore_errors=True)


async def bench_round_trips() -> None:
    import zenteru
    from mock_server import MockServer

    server = MockServer()
    await server.start()
    conn = await zenteru.Connection.async_create(server.socket_path, server.cookie, name="bench")
    try:
        sid = next(iter(server.sessions))
        n = 3000
        best = float("inf")
        for _ in range(3):
            t = time.perf_counter()
            for _ in range(n):
                await conn.async_call("session.get_variable", {"session_id": sid, "name": "session.id"})
            best = min(best, time.perf_counter() - t)
        print(f"bench: python client: request round trip (client + mock server, one loop): {best / n * 1e6:.0f} us")

        # Events: delivered to a plain callback.
        got = 0

        def on_event(_data: dict) -> None:
            nonlocal got
            got += 1

        await conn.async_subscribe("screen_update", on_event)
        n = 5000
        t = time.perf_counter()
        for _ in range(n):
            await server.emit("screen_update", {"session_id": sid})
        while got < n:
            await asyncio.sleep(0)
        print(f"bench: python client: event to callback (mock emit + client dispatch): {(time.perf_counter() - t) / n * 1e6:.0f} us")

        # An App kept up to date: every layout event costs an app.get.
        for _ in range(3):
            w, _tab = server._new_window()
            for _ in range(3):
                server._new_tab(w)
        app = await zenteru.async_get_app(conn)
        before = sum(1 for m, _ in server.calls if m == "app.get")
        n = 300
        t = time.perf_counter()
        for _ in range(n):
            await server.emit("layout", {})
            await asyncio.sleep(0)
        for _ in range(50):
            await asyncio.sleep(0.002)
        fetched = sum(1 for m, _ in server.calls if m == "app.get") - before
        el = time.perf_counter() - t - 0.1
        print(f"bench: python client: {n} layout events with a live App ({len(app.all_sessions)} sessions): {fetched} app.get refreshes")
        n = 300
        data = server.app_json()
        t = time.perf_counter()
        for _ in range(n):
            app._apply(data)
        print(f"bench: python client: applying one app.get answer ({len(app.all_sessions)} sessions): {(time.perf_counter() - t) / n * 1e6:.0f} us")
        del el
    finally:
        await conn.async_close()
        await server.stop()


if __name__ == "__main__":
    bench_imports()
    asyncio.run(bench_round_trips())
