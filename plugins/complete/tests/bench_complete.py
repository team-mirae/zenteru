"""Measurements of Tab completion (not a unittest: run it by hand).

    python3 plugins/complete/tests/bench_complete.py

* the plugin's own work for one Tab: parsing the request, merging 200 shell
  candidates with history, shaping the answer;
* the JIS Korean provider's file matching over a large directory (with a
  stand-in engine, so it runs without the engine library);
* the shell's side on a real zsh: from the request sequence to the answer,
  in a directory of 200 files.
"""

from __future__ import annotations

import os
import shutil
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.abspath(os.path.join(HERE, "..")))
sys.path.insert(0, HERE)

from complete.merge import run_sync  # noqa: E402
from complete.model import Request  # noqa: E402
from complete.providers import jk_engine  # noqa: E402
from complete.providers.jiskorean import JisKoreanProvider  # noqa: E402
from complete.providers.shell import ShellProvider  # noqa: E402
from complete.text import glen  # noqa: E402

KO = "me.sjun.inputmethod.JISKorean.2Set"


def best_ms(f, runs: int = 30) -> float:
    best = float("inf")
    for _ in range(runs):
        t = time.perf_counter()
        f()
        best = min(best, (time.perf_counter() - t) * 1000)
    return best


def args(line: str, cwd: str | None = None, src: str = "com.apple.keylayout.ABC") -> dict:
    history = [f"git commit -m 'change {i}'" for i in range(50)]
    return {"session_id": "s1", "shift": False, "line": line, "cursor": glen(line), "preedit": "",
            "input_source_id": src, "cwd": cwd, "shell": "zsh", "history": history}


class StandInEngine:
    """Reads any Hangul as one English word, like the engine does for 인 -> ls."""

    path = "stand-in"
    notes: list = []

    def mode_for_source(self, _src):
        return 0, "2Set"

    def set_mode(self, _mode):
        pass

    def ascii_to_presses(self, text, _layout=None):
        return jk_engine.JisKoreanEngine.ascii_to_presses(text)

    def read(self, _presses):
        return jk_engine.Reading("", "", [jk_engine.Prediction("file", jk_engine.ENGLISH)])

    def hanja(self, *_a):
        return []

    def close(self):
        pass


def bench_plugin() -> None:
    shell = ShellProvider({})
    cands = {"prefix": "re", "candidates": [{"text": f"report-{i:03d}.txt", "kind": "file", "description": None}
                                              for i in range(200)]}
    line = "git add --all && cat re"
    print(f"bench: complete: Request.from_args: {best_ms(lambda: Request.from_args(args(line))):.3f} ms")
    print(f"bench: complete: one Tab in the plugin (200 shell candidates + history): "
          f"{best_ms(lambda: run_sync(shell, args(line), cands)):.3f} ms")

    d = tempfile.mkdtemp(prefix="zt-bench-dir-")
    try:
        for i in range(2000):
            open(os.path.join(d, f"file-{i:04d}.txt"), "w").close()
        jis = JisKoreanProvider({}, engine=StandInEngine())
        req = Request.from_args(args("cat 랴ㅣㄷ", cwd=d, src=KO))
        print(f"bench: complete: jis korean suggest, 2000 files in the folder: {best_ms(lambda: jis.suggest(req), 10):.2f} ms")
    finally:
        shutil.rmtree(d, ignore_errors=True)


ENCODE_ZSH = r"""
zmodload zsh/datetime
json=$(printf '{"text":"report-%03d.txt","description":null,"kind":"file"},' {1..100})
best() {  # $1: the code to time; prints the best of 40 runs in ms
  local i t b=999
  for i in {1..40}; do
    t=$EPOCHREALTIME
    eval $1
    (( t = (EPOCHREALTIME - t) * 1000, t < b )) && b=$t
  done
  printf '%.2f' $b
}
with_tr='b64=$(print -rn -- "$json" | command base64 | command tr -d "\n")'
alone='b64=$(print -rn -- "$json" | command base64); b64=${b64//$'\''\n'\''/}'
print -r -- "$(best $with_tr) $(best $alone)"
"""


def bench_encode() -> None:
    """The base64 step of the shell's answer on its own, with and without tr."""
    import subprocess
    out = subprocess.run(["zsh", "-f", "-c", ENCODE_ZSH], capture_output=True, text=True, timeout=60).stdout.split()
    if len(out) == 2:
        print(f"bench: complete: encoding a 6 KB answer in zsh: {out[0]} ms through base64 and tr, {out[1]} ms through base64 alone")


def bench_zsh() -> None:
    if not shutil.which("zsh"):
        print("bench: complete: zsh not installed, skipped")
        return
    from shellpty import OSC, Shell

    bench_encode()

    d = tempfile.mkdtemp(prefix="zt-bench-zsh-")
    sh = None
    try:
        for i in range(200):
            open(os.path.join(d, f"report-{i:03d}.txt"), "w").close()
        sh = Shell("zsh", workdir=d)
        sh.complete("")  # the first request runs compinit
        sh.clear_line()
        for typed, label in (("cat re", "200 candidates"), ("cat report-00", "10 candidates")):
            sh.send(typed)
            sh.drain(0.3)
            best = float("inf")
            for _ in range(15):
                t = time.perf_counter()
                sh.send(b"\x1b[9234~")
                sh.read_until(OSC, 8)
                best = min(best, (time.perf_counter() - t) * 1000)
                sh.drain(0.1)
            sh.clear_line()
            print(f"bench: complete: zsh answers the request sequence ({label}): {best:.1f} ms")
    finally:
        if sh is not None:
            sh.close()
        shutil.rmtree(d, ignore_errors=True)


if __name__ == "__main__":
    bench_plugin()
    bench_zsh()
