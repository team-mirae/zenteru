<p align="center"><img src="docs/logo.png" width="140" alt="zenteru logo: ゼ on the zencode gradient"></p>

<h1 align="center">zenteru · 젠테루 · ゼンテール</h1>

<p align="center">
A macOS terminal that treats 全角 (zenkaku, full-width) text as a first-class citizen.<br>
Drawn with Metal, with Chrome-style tabs and an iTerm2-style Python API.
</p>

<p align="center"><img src="docs/screenshots/terminal.png" width="980" alt="A zenteru window: the ゼ splash, a folder with Korean and Japanese file names, and a table whose English, 한국어, 日本語 and 全角 columns line up"></p>

The name is [zencode](https://github.com/team-mirae/zencode) + テル, from the
Japanese reading of "terminal".

> [!NOTE]
> zenteru is a rolling, bleeding-edge release. We use it every day and ship
> straight from `main`, so things will break. Keep
> [iTerm2](https://iterm2.com) or Terminal.app installed just in case.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/team-mirae/zenteru/main/install.sh | sh
```

macOS 13 or later, Apple silicon or Intel, no sudo. The installer puts
`zenteru.app` in `/Applications` (or `~/Applications`), checks its SHA-256
checksum and code signature, and links the `zenteru` command into
`~/.local/bin`. `zenteru update` installs the latest release over it.
Plugins need Python 3.11 or later; the terminal itself doesn't.

Other versions and folders, and what an update does to the copy you have:
[the guide](docs/GUIDE.md#install-and-update).

## What you get

### Text that lines up

한글, 日本語 and other wide characters take exactly two cells everywhere: in
the grid, the cursor, selection, reflow, IME composition and every piece of
the interface. 全角スペース is tinted so you can see it. 漢字 are drawn in
the forms of the region you choose: Japanese 新字体, Korean or Simplified
Chinese.

⌥← and ⌥⌫ work by *letterblocks*, not by spaces: 한국어를 is 한국어 | 를,
and あなたのギター is あなたの | ギター.

### Nine themes, and glass

<p align="center"><img src="docs/screenshots/settings.png" width="980" alt="The settings tab: a card for each of the nine themes in its own colours, then window, sino characters, font size, latin font and launch splash"></p>

Every setting is on one page (⌘,), changes apply to every window at once, and
they are saved as you make them. A theme of your own is
[one JSON file](docs/THEMES.md): drop it on the page.

The window is the theme's ground over a blur of what is behind it. The tint
thickens by itself over a backdrop that would make text hard to read.

<p align="center"><img src="docs/screenshots/light.png" width="980" alt="The same terminal in usuzumi, one of the two light themes"></p>

### Every command in one place

<p align="center"><img src="docs/screenshots/commands.png" width="980" alt="The command palette: new tab, new window, close tab and others, each with its shortcut"></p>

⌘⇧P, or left ⌘ + right ⌘ held together and let go, opens the command palette.
Plugins add their commands to it. A line that matches no command goes to your
[agentic helper](docs/AGENTIC_HELPERS.md), if you have installed one:
`why did -3 fail?` asks about the third line above the cursor.

### Password fields you can't miss

<p align="center"><img src="docs/screenshots/password.png" width="980" alt="sudo asking for a password: a row of slots, one filled for each character typed"></p>

When a program turns echo off, the input becomes a row of slots that fill as
you type, in Latin letters whatever input source you were using. Type a recent
password into an ordinary command line and zenteru holds back Enter.
`zenteru sudo-auth` sets up Touch ID or a YubiKey for sudo.

### Nothing closes by accident

<p align="center"><img src="docs/screenshots/quit.png" width="980" alt="⌘Q asks under the tabs: quit zenteru? 3 tabs, top is running, with the buttons quit and keep open"></p>

⌘Q always asks. A tab's ×, right ⌘W and a window's red button ask when
something is running, and say what it is. Any other key keeps everything as it
is. (Left ⌘W closes the tab at once.)

### And also

- **⌘-click** opens URLs, links, folders and files, `src/main.rs:12:3`
  included. Scripts ask before they run.
- **Local files by name**: `deploy.sh` runs `./deploy.sh`, `photo.png` opens
  it, a folder's name goes there. Real commands always win.
- **Chrome-style tabs**: drag to reorder, detach or merge.
- **Music** from the command palette: `pause`, `volume 40`, `music next`.
- **Few dependencies**: the VT parser, grid, pty, JSON and API server are our
  own Rust. Beyond that there are Apple's frameworks, through the objc2
  bindings, and two Unicode crates.

## Plugins

Plugins are Python scripts that use only the standard library and talk to
zenteru over a Unix socket. The API mirrors iTerm2's, and
[a shim](python/iterm2/README.md) runs many iTerm2 scripts unchanged. Four
plugins are included:

| Plugin | What it does |
|---|---|
| **fileholder** | Drop or paste a screenshot and its path is typed for you. The file lives in a private folder that is removed when zenteru quits, so Claude Code can read a screenshot you never saved. |
| **holdmytext** | A scratchpad beside the terminal, with a second pad for secrets. It is kept in memory only. |
| **setenvvar** | [Environment variables for one session](plugins/setenvvar/README.md) that apply to the commands you type, and stay out of your prompt and history. |
| **complete** | A ranked Tab completion menu, with optional JIS Korean IME readings. Off by default. |

<p align="center"><img src="docs/screenshots/scratchpad.png" width="980" alt="hold my text: a plaintext pad and a secrets pad to the right of the terminal, each with buttons that append its text to the terminal"></p>

## Documentation

| For | Read |
|---|---|
| Using zenteru | [Guide](docs/GUIDE.md): every feature, setting, shortcut and file |
| | [Themes](docs/THEMES.md): the file format, and what a good theme measures |
| Extending it | [Python API](docs/PYTHON_API.md): plugins and scripts |
| | [Agentic helpers](docs/AGENTIC_HELPERS.md): build an assistant that sees the terminal |
| | [iTerm2 shim](python/iterm2/README.md): what works, and how to port |
| | [Wire protocol](docs/PROTOCOL.md): plugins in any language |
| | [IME contract](docs/IME_CONTRACT.md): completion from an input method |
| Working on it | [Development](docs/DEVELOPMENT.md): build, test, layout, releases |
| | [zvm](scripts/vm/README.md): zenteru in a disposable macOS VM |

## Build from source

```sh
cargo run -p zenteru-app     # from the source tree
scripts/bundle.sh            # dist/zenteru.app, signed
cargo test --workspace
```

If you use zenteru while you work on it, read
[running a second copy](docs/DEVELOPMENT.md#running-a-second-copy) first: two
copies share a socket unless you separate them.

## License

MIT © 2026 Mirae Research
