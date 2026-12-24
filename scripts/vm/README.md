# zvm: zenteru in a disposable macOS VM

`scripts/vm/zvm` runs zenteru in a throwaway macOS VM
([Tart](https://github.com/cirruslabs/tart)), types into it, and takes
screenshots of the result. It is made for coding agents, and works as well by
hand.

Use it instead of starting a second zenteru on your Mac. That one would
[take over](../../docs/DEVELOPMENT.md#running-a-second-copy) the socket, the
cookie and the logs of the one you work in, and an agent's shell may not be
allowed to capture your screen anyway. zvm touches none of them.

You need Apple silicon, Rust, `brew install cirruslabs/cli/tart`, and about
40 GB of disk for the base image. Clones are copy-on-write and cost almost
nothing until they change.

## The loop

```sh
Z=scripts/vm/zvm
$Z golden                       # once per machine (about a minute after the image is pulled)

$Z up                           # clone the golden image to VM "zvm", boot headless, wait for the desktop
$Z deploy                       # cargo build --release, bundle + ad hoc sign, install /Applications/zenteru.app in the VM
$Z launch                       # (re)start zenteru with ZENTERU_DEBUG=1, wait until its API answers
$Z type 'echo hello 한국어'      # type through zenteru's own keyboard path (debug.type)
$Z key Enter
$Z screen                       # the visible text of the current session
$Z screenshot /tmp/shot.png     # the VM's whole screen, as a PNG on the host
#   ...now Read /tmp/shot.png to look at it...
$Z destroy                      # throw the VM away
```

After changing code, `deploy` and `launch` again: the VM can stay.
`up --fresh` starts over with a new one.

On an M6 Mac mini `up` takes 25 s, `deploy` 10 s with a warm cargo cache,
`launch` and `screenshot` 3 s each, and `destroy` 2 s: about 50 s from nothing
to the first screenshot.

- **Output.** A command is quiet when it succeeds. When it fails it prints
  `zvm: …` on stderr and exits with 1. `--json`, before the command, prints a
  JSON object for `up`, `deploy`, `launch`, `screenshot`, `status`, `api` and
  `golden`.
- **Several VMs.** `--vm NAME` or `$ZVM_NAME` picks one, so that agents can each
  have their own. macOS runs at most **two macOS VMs at once** on a host.

## Commands

| command | what it does |
|---|---|
| `golden [--force] [--display 1280x800] [--cpu 4] [--memory 8192] [--base IMAGE]` | Build `zenteru-golden` from `ghcr.io/cirruslabs/macos-golden-gate-base:latest` (macOS 27): ssh key, Screen Recording without prompts, no sleep, screensaver, window restoration, desktop widgets, Spotlight indexing or update checks. Checks Python 3.11+ (the image has Homebrew Python 3.15). Leaves a check screenshot at `~/.local/state/zvm/golden-check.png`. Does nothing if it already exists. |
| `up [--fresh] [--display WxH]` | Clone golden → VM if missing, boot it headless (`tart run --no-graphics`, detached), wait for the Dock and Finder. Idempotent: a running VM is left alone. |
| `deploy [--app PATH]` | Build and install. The bundle is assembled like `scripts/bundle.sh` but in `target/zvm/zenteru.app`, ad hoc signed (`dist/` is left alone). `--app` installs a prebuilt bundle instead. A running zenteru in the VM is quit first. |
| `launch [--no-debug] [--splash/--no-splash] [-e K=V]… [--timeout 30] [PATH…]` | Quit zenteru in the VM, start it with `open -a` in the GUI session (so it is a normal LaunchServices app), wait until `app.get` shows a window, then 1 s for the first frame. `ZENTERU_DEBUG=1` is on by default because `type`/`key` need it. Its stdout/stderr go to `/tmp/zenteru.log` in the VM. |
| `api METHOD [JSON]` | Call any method in [docs/PROTOCOL.md](../../docs/PROTOCOL.md). `session.*` methods get the current session's `session_id` when you leave it out. Prints the result as JSON; API errors exit 1 with `code: message`. |
| `type TEXT [--hid] [--send] [-E]` | Default: `debug.type`, zenteru's own text-input path (IME-free insertText). `--hid` posts real OS key events (CGEvent, Unicode payload) to the frontmost app. `--send` is `session.send_text` (bytes straight to the pty). `-E` interprets `\n`, `\t`, `\x1b`. |
| `key KEY… [--hid]` | Keys such as `Enter`, `Escape`, `Backspace`, `Tab`, `Up`, `Left`, `ctrl+c`, `shift+Tab`. Default: `debug.key`, which reaches the terminal but **not** the menu bar, so menu shortcuts (`cmd+t`, `cmd+w`, `cmd+shift+p`) need `--hid`. Modifier names: `cmd shift ctrl alt`. |
| `click X Y [--right] [--count 2]` | A real mouse click at screen point X,Y (top-left origin, same coordinates as the full screenshot at the default 1x display). |
| `screen [SESSION]` | Print the session's visible lines (`session.get_screen`). Cheaper than a screenshot when only the text matters. |
| `screenshot OUT.png [--window] [--rect x,y,w,h] [--cursor] [--delay S]` | `screencapture` in the VM, copied back. `--window` crops to zenteru's current window. Prints `{path,width,height}` with `--json`. |
| `exec CMD…` / `exec 'a \| b'` | Run a command in the VM as `admin` (a single string with shell syntax runs under `zsh -c`). Stdin is passed through when it isn't a terminal. |
| `ssh [CMD]` | ssh as `admin` with the key `zvm golden` installed (`~/.local/state/zvm/id_ed25519`). The password is `admin` too. |
| `logs [-n 40]` | `/tmp/zenteru.log` and the plugin logs from `~/Library/Logs/zenteru/` in the VM. |
| `status`, `ip`, `down`, `destroy` | List zvm VMs (and whether zenteru runs in them), print the IP, stop (keeps the disk), stop and delete. `destroy` refuses the golden image without `--force`. |

## Recipes

```sh
$Z api session.send_text '{"text":"ls\n"}'
$Z api session.get_screen | jq -r '.lines[].text'
$Z api tab.create '{}'
$Z --json api app.get | jq '.windows[0].frame'
$Z key --hid cmd+t                       # menu shortcut: a real ⌘T
$Z launch -e ZENTERU_FONT_SIZE=18 -e SINO_DISPLAY=KO
$Z screenshot --window /tmp/w.png        # just zenteru's window: fewer pixels to read
$Z exec 'cat /tmp/zenteru.log'
$Z deploy --app dist/zenteru.app         # test a bundle built elsewhere (e.g. a universal release)
```

## Measuring the frame loop

`perf.py` runs in the VM: it reads zenteru's frame counters (`debug.state`
→ `perf`) and the process's CPU time and wakeups twice, some seconds apart,
and prints the rates in between as JSON. `tui.py` is a stand-in for a
full-screen program: it repaints the alternate screen (ASCII, 한글, かな)
at a given rate, wholly or in part.

```sh
$Z exec python3 - 20 < scripts/vm/perf.py          # what 20 idle seconds cost
$Z exec /bin/sh -c 'cat > /tmp/tui.py' < scripts/vm/tui.py
$Z type --send 'python3 /tmp/tui.py 30 0.05'$'\n'  # 30 repaints a second, 5% of the rows each
$Z exec python3 - 10 < scripts/vm/perf.py
```

| Rate | What it means |
|---|---|
| `ticks_per_s` | How often the main loop ran |
| `frames_per_s` | How many frames it built |
| `build_ms`, `render_ms` | The main thread's time per frame: queueing it, and the renderer |
| `drawable_ms` | The part of `render_ms` spent waiting for a drawable |
| `idle_wakeups_per_s` | The kernel's count for the process |
| `output_to_frame_ms` | From a program's output arriving to its frame being committed |
| `output_to_glass_ms` | The same, to that frame being on screen (the drawable's presentedTime) |

The VM's GPU is paravirtualised: trust the counts and the CPU times, not GPU
timings. For a 4K screen at 1x use `up --display 3840x2160`, and switch the mode
inside the VM if it comes up smaller.

`redraw_check.py` finds missing redraws. It walks zenteru through typing, the
palette, tabs, settings, a password prompt, a selection, notices, side panels
and more, and prints a fingerprint of the window after each step. Run it once
as it is and once with `ZENTERU_HEARTBEAT=1`, which makes the main loop tick all
the time instead of only when something asks. If the outputs are equal, no step
was waiting for a tick that nobody asked for. The commands are at the top of
the file.

## How it works

- **Commands run through the Tart Guest Agent** (`tart exec`), which every
  Cirrus image ships with: no ssh keys, no IP lookups. `guest.py` is piped
  into the VM's `python3` on every call (so it is never stale) and does the
  API, input and capture work there.
- **The plugin API** is reached the same way a hand-run script would: the
  cookie and socket in `$(getconf DARWIN_USER_TEMP_DIR)zenteru-501/`.
- **Screen Recording.** The Cirrus images run with SIP off and already grant
  `kTCCServiceScreenCapture`, Accessibility and PostEvent to
  `tart-guest-agent` and `sshd-keygen-wrapper` in the system TCC database.
  What remained was macOS 15+'s "*is requesting to bypass the system private
  window picker*" alert, which pops up over the screen on the first capture.
  `golden` pre-approves those clients in
  `~/Library/Group Containers/group.com.apple.replayd/ScreenCaptureApprovals.plist`
  (dates set to 2100), so captures are silent. It also clicks away the
  first-boot "App Background Activity" notification once, in the golden
  image, so clones boot to a clean desktop.
- **Display.** 1280×800 at 1x by default (`golden --display`, or
  `up --display` for one clone). Screenshot pixels equal screen points.
- **Don't run `tart list` or `zvm status` while a VM is booting** (tart 2.41).
  It makes the boot fail with "Internal Virtualization error". zvm itself polls
  with `tart exec`.
- **Logs** of `tart run` itself are in `~/.local/state/zvm/<vm>.log`.
