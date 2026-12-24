# Developing zenteru

[Build and run](#build-and-run) ·
[Running a second copy](#running-a-second-copy) ·
[Test](#test) ·
[Layout](#layout) ·
[Environment variables](#environment-variables) ·
[Release](#release) ·
[Documentation](#documentation)

## Build and run

You need macOS and Rust 1.95 or later. Plugins and their tests need Python 3.11
or later, and nothing from PyPI.

```sh
cargo run -p zenteru-app     # unbundled, with resources from the source tree
scripts/bundle.sh            # dist/zenteru.app
```

`scripts/bundle.sh` signs with the first Apple Development identity in your
keychain, and ad hoc when there is none. `ZENTERU_SIGN_IDENTITY` names another
(`-` for ad hoc).

Run configurations are included for VS Code (`.vscode/`, with CodeLLDB) and
for IntelliJ and RustRover (`.run/`).

## Running a second copy

Two copies of zenteru share the API's socket, its cookie, the plugin logs and
the settings. A development build started beside the zenteru you work in takes
these over, and the plugins of the first one lose their connection. Give the
second one its own `HOME` and `TMPDIR`:

```sh
cargo build -p zenteru-app
mkdir -p /tmp/zt/home
HOME=/tmp/zt/home TMPDIR=/tmp/zt/ ZENTERU_DEBUG=1 target/debug/zenteru
```

Keep `TMPDIR` short: the path of a Unix socket has room for about 100 bytes.
Build first, as above, because cargo looks for its toolchain in `HOME`.

A virtual machine keeps them apart entirely. [zvm](../scripts/vm/README.md)
runs zenteru in a throwaway macOS VM, types into it and takes screenshots.
Coding agents should use it and leave the host's zenteru alone.

```sh
scripts/vm/zvm up && scripts/vm/zvm deploy && scripts/vm/zvm launch
scripts/vm/zvm screenshot /tmp/shot.png
```

## Test

```sh
cargo test --workspace                                   # Rust, with a real zsh end to end
python3 -m unittest discover -s python/tests             # the Python packages and plugins
python3 -m unittest discover -s plugins/complete/tests   # tab completion
```

CI runs the same three on every push to `main` and on every pull request.
`cargo test` also runs `scripts/test_install.sh`, which tries the installer on
a made-up release without touching the network or `/Applications`.

To measure the speed of the terminal core, without a window:

```sh
cargo run --release -p zenteru-term --example termbench   # MB/s, memory, resizing
```

[Measuring the frame loop](../scripts/vm/README.md#measuring-the-frame-loop)
covers the rest of the app: frames, wakeups, and the time from output to
screen.

## Layout

| Path | What is in it |
|---|---|
| `crates/zenteru-text` | Letterblocks, character widths, the palette, regional forms of 漢字, and recognising passwords. Letterblocks and widths are vendored from zencode @ 815657f: keep them in sync. |
| `crates/zenteru-term` | The terminal core: VT parser, grid and reflow, pty, key and mouse encoding, sessions, JSON, and the plugin API server |
| `crates/zenteru-app` | The app: windows, tabs, panels, input methods and settings, on AppKit, Metal and CoreText |
| `crates/zenteru-app/themes` | The built-in [themes](THEMES.md) |
| `python/zenteru` | The [Python API](PYTHON_API.md) |
| `python/iterm2` | The [iTerm2 shim](../python/iterm2/README.md) |
| `plugins/` | fileholder, holdmytext, setenvvar, complete |
| `shell/` | Integration for zsh and bash |
| `scripts/vm/` | [zvm](../scripts/vm/README.md) |

Dependencies are few on purpose. The core uses the standard library and
zenteru-text, which uses two crates for Unicode segmentation and width. The
app adds only the objc2 bindings to Apple's frameworks.

The **shell integration** loads by itself: zenteru starts zsh with its own
`ZDOTDIR` and bash with its own `--rcfile`, and both read your files as usual.
It marks prompts and commands (OSC 133 and 633), reports the folder (OSC 7),
applies setenvvar's variables and answers completion queries. A folder
reported by another host, at the far end of ssh, is ignored.

## Environment variables

[The guide](GUIDE.md#environment-variables) has the ones for using zenteru.
These are for working on it:

| Variable | Meaning |
|---|---|
| `ZENTERU_DEBUG` | Turns on the API's [`debug.*` methods](PROTOCOL.md#debugging) and more output on stderr. A bundled `zenteru` started from a shell also stays in the foreground, where it would otherwise have macOS open the app. |
| `ZENTERU_HEARTBEAT` | The main loop ticks all the time, not only when there is work. If this makes a stale window right, something forgot to ask for a tick. |
| `ZENTERU_RESOURCES` | Where `plugins`, `python` and `shell` are |
| `ZENTERU_PYTHON` | The Python that runs plugins |
| `ZENTERU_COMPLETE_CONFIG` | Another `complete.json` |
| `ZENTERU_BINARY` | For `bundle.sh`: a built binary to use, such as a universal one |
| `ZENTERU_SIGN_IDENTITY` | For `bundle.sh`: the identity to sign with |

## Release

1. Set `version` in `Cargo.toml`, and build once so that `Cargo.lock` follows.
2. Commit, and tag the commit with the same version: `v0.1.40` for `0.1.40`.
3. Push the commit and the tag.

The tag starts `.github/workflows/release.yml`. It checks that the two
versions agree, builds for both architectures, signs the app and publishes a
GitHub release, from which `install.sh` and `zenteru update` install. Without a
certificate in the repository's secrets the app is signed ad hoc, which is
enough for the installer.

## Documentation

- The [README](../README.md) says what zenteru is. [The guide](GUIDE.md) has
  the details of using it, so a new feature or setting goes there.
- Code refers to `PROTOCOL.md`, `THEMES.md`, `AGENTIC_HELPERS.md` and
  `IME_CONTRACT.md` by file, heading or section number. Search for a heading
  before renaming it.
- The screenshots in `docs/screenshots` come from zvm, never from someone's
  own desktop: `zvm screenshot --window`, with the window at its default size
  of 980 × 620 points.
