<p align="center"><img src="docs/logo.png" width="160" alt="zenteru logo: ゼ on the zencode gradient"></p>

# zenteru · 젠테루 · ゼンテール

A macOS terminal with first-class 全角 (zenkaku / full-width) support,
rendered with Metal, with Chrome-style tabs and an iTerm2-style Python
plugin API. The name is [zencode](https://github.com/team-mirae/zencode) +
テル, the Japanese reading of "terminal".

> [!NOTE]
> zenteru is a dogfooded, rolling, bleeding-edge release: we use it every
> day and ship straight from `main`. Things will break, so keep
> [iTerm2](https://iterm2.com) (or Terminal.app) installed just in case.

- **Zenkaku from day one.** 한글, 日本語 and other wide characters take
  two cells everywhere: in the grid, the cursor, reflow on resize,
  selection, IME preedit and every piece of UI chrome. 全角スペース is
  tinted so you can see it.
- **Sino characters in your region's forms.** Settings → sino characters:
  `ja` (the default, 新字体) picks Hiragino; `ko` picks Apple SD Gothic
  Neo; `sg` picks PingFang SC. Everything else falls back through the
  macOS font cascade. Without a saved choice, `SINO_DISPLAY=JA|KO|SG`
  decides.
- **A monospaced font that covers CJK.** SF Mono for Latin, with CJK
  glyphs centred in exactly two cells. Settings → font size and latin
  font change them live; `ZENTERU_FONT`, `ZENTERU_FONT_SIZE` (used until
  you save one) and `ZENTERU_CJK_FONT` set them from the environment.
- **Themes.** Nine come with zenteru, two of them light. Settings → theme
  has a card for each, in its own colours; a click changes every window at
  once. A theme is one JSON file: `import a file…`, or drop it on the
  settings page. A ground, a text colour, an accent and the 16 ANSI colours
  are enough, and the rest is worked out from them.
  [docs/THEMES.md](docs/THEMES.md) has the format.
- **See-through windows.** The window is the theme's ground over a blur of
  whatever is behind it, like Terminal's translucent profiles, and the
  status bar, side panel and top bar are the same glass, a little denser.
  Settings → window → `solid | frosted | glass | clear` chooses how much
  shows through (`glass` is the default; `solid` is opaque, with no blur
  for the window server to do). The tint follows what is behind the
  window: over something bright it thickens (in a light theme, over
  something dark), so that text stays readable, and then thins again,
  always gradually. `ZENTERU_GLASS` sets it until you save one.
- **Settings on one page.** ⌘, (or the header's `settings` button, or
  `settings` in the command palette) opens a settings tab: every setting
  is on screen with all its values named, changes apply to every window
  at once, and they are
  saved as you make them (`saved 14:05` at the top) to
  `~/Library/Application Support/zenteru/settings.json`. It's a normal
  tab: drag it, move it to another window, close it. There is one at most.
- **Feedback next to its cause.** What went wrong (a `music` command that
  found nothing playing, a file that wouldn't open) appears as a row just
  above the status bar of the tab it's about, with a button to retry where
  that makes sense. It stays until you click × or, in a shell with
  zenteru's integration, until the prompt after your next command. What
  went right (`volume 40%`) shows in the status bar for 4 seconds. A
  command that needs fixing (`command-chord` without `on` or `off`) is
  explained right in the command palette, which stays open.
- **Natural text editing.**
  - ⌥←/⌥→/⌥⌫/⌥⌦ move and delete by zencode **letterblocks**:
    한국어를 is 한국어 | 를, and あなたのギター is あなたの | ギター.
  - ⌘←/⌘→/⌘⌫ work on the whole line.
  - ⌘↑/⌘↓ jump between prompts.
  - Double-click selects a letterblock.
- **⌘-click or ⌃-click to open** a URL, OSC 8 link, or path on screen
  (relative to the shell's folder; `file.rs:12:3` and git's `a/`, `b/`
  work). Links open in the default browser, folders in a new tab, files in
  their default app. A script is asked about first, in a bar under the
  tabs that shows the command line it would run: `run demo.sh? sh
  /tmp/demo.sh [run] [don't run]`. Only `run` runs it, in a new tab in its
  folder; any key, or a click anywhere else, doesn't. A file that would
  launch something else when opened
  (`.terminal`, `.inetloc`, `.fileloc`, `.webloc`, `.url`, `.jar`, a
  Finder alias) is shown in Finder instead. An OSC 8 link runs a script,
  launches an app or opens a folder only when its text is that file's
  name or path, as with `ls --hyperlink`; under other text a notice says
  where it leads and nothing is opened. A link whose text is a web
  address on another host than the one it leads to gets a notice with
  both and an `open anyway` button. It works while a program tracks the
  mouse, too.
- **Tabs, Chrome-style.**
  - A single session still shows a tab.
  - Drag a tab to reorder it, drag it out to make a new window, or drop it
    on another window's tab bar to merge.
  - Dragging the only tab moves the window. So does the stretch of the
    bar between the last tab and the header buttons: no tab ever sits
    there, however many are open, so there is always somewhere to drag
    the window by (double-click it to zoom).
  - Right-click (or ⌃-click) a tab for its menu: `close`, `close all to
    the right`, `close all to the left`, `close all others`.
  - Closing asks before it ends something. A tab with an idle shell closes
    at once by its ×, a middle click or its menu; one that is running
    something turns into `close <title>? claude is running [close]
    [keep]`. Closing several from the menu, or a whole window with its
    red button, asks once, in a bar under the tabs. ⌘Q asks in every
    window: `quit zenteru? 5 tabs · claude and cargo are running [quit]
    [keep open]`. The filled button is the one that keeps everything as
    it is, and so does Esc, any other key or a click elsewhere. Nothing
    counts down.
  - With so many tabs that a title and a × no longer fit side by side,
    the tabs keep their titles: the active tab still has its ×, and the
    others close from their menu or with a middle click.
  - ⌘[ / ⌘] (or ⌘⇧[ / ⌘⇧], ⌃⇧⇥ / ⌃⇥) and a mouse's back / forward side
    buttons switch to the previous / next tab.
  - ⌘W depends on which ⌘ you hold. Left ⌘W closes the tab at once,
    whatever runs in it. Right ⌘W asks like the × does (settings → right
    ⌘W → `close now` makes it behave like left). ⌘W or ⌘Q again answers its
    own question with `close` or `quit`, and both ⌘ held never ask.
  - Every header button, tab ×, status-bar item and setting has a tooltip
    with its shortcut. A narrow window leaves out the `settings` button,
    then `new tab`, so that its tabs have room; `commands` always stays,
    and has both.
  - The top bar is the window's glass stained with the theme's accent;
    the active tab is a gap in the stain, one sheet with the terminal
    under it. The window corners are square.
- **Command palette.** ⌘⇧P or the header's `commands` button opens it
  under the tab bar: a field, and the commands that match what you type,
  each with its shortcut. Enter (or a click) runs the highlighted one;
  ↑/↓ move the highlight; Esc, or a click anywhere else, closes it. A few
  commands take arguments after their name: `volume 40`, `command-chord
  off` (⇥ puts the highlighted command's name in the field). `trim` strips
  the spaces around the command you're typing in the shell. Holding left
  ⌘ and right ⌘ together, then letting go with no other key in between,
  opens or closes the palette anywhere (not a double tap: both keys have
  to be down at once). ⌥ + ⌘ held and released the same way does it too,
  for keyboards with one ⌘. These chords are on by default; settings →
  ⌘ + ⌘, ⌥ + ⌘ open commands → `on | off`, or `command-chord on` / `off`.
  Nothing typed in the terminal opens it: `@` is an ordinary character.
- **Agentic helpers.** Left ⌥ + right ⌥ (held together, then released)
  opens your agentic helper: the one chosen in settings → helper (or with
  `option-to-agent set-helper NAME` in the command palette), else the one
  you used last, else the one with the highest priority. Pressed with a
  side panel focused, it goes back to the terminal. With no helper
  installed it opens the command palette. Settings → ⌥ + ⌥ opens →
  `agentic helper | commands | nothing` changes that; `option-to-agent
  on` / `off` picks the first two. A line typed in the palette that
  matches no command goes to the helper, if one is installed: `why did -3
  fail?` (-3 is the third line above the cursor). zenteru doesn't bundle
  a helper: build your own with
  [docs/AGENTIC_HELPERS.md](docs/AGENTIC_HELPERS.md).
- **ゼ splash.** At launch, and on the `info`, `version` or `zenteru`
  commands, zenteru prints ゼ in the gradient as half-block art, with its version and
  a few system facts beside it (fastfetch style). The shell integration
  prints it above your prompt without touching your history. `zenteru info`
  prints it from any terminal. Settings → launch splash → `off` (or
  `ZENTERU_SPLASH=0`) leaves it out at launch.
- **Music from the command palette.** `music` (or `music-focus`) brings
  whatever is playing audio to the front, such as a YouTube Music PWA or a
  Spotify window. Music players outrank games and other noise, and it fails
  when nothing is playing. `play`, `pause`, `mute`, `unmute` and
  `volume up|down|min|max|0–100|0.00–1.00` work on their own or as
  subcommands of `music`, along with `music next` and `music prev`.
- **Local files by name.** In a zenteru shell, `deploy.sh` runs
  `./deploy.sh` when no command of that name exists, any other file
  (`Screenshot.png`) opens with `open`, each with a dim note saying so,
  and a folder alone on the line becomes `cd -- folder` whatever
  `AUTO_CD` says. Real commands always win, and an existing
  command-not-found handler still gets everything else. A path that
  can't run as is (`./notes.pdf`) gets `open --` or its interpreter put
  in front when you press Enter, and Tab in the first word offers files
  as well as commands (zsh).
- **Password fields you can't miss.**
  - When the tty turns echo off (sudo, ssh, `read -s`), the input is a
    row of slots: one fills with every character, and after 16 a number
    counts the rest. It says so when caps lock is on, and at `sudo`'s
    prompt it offers to set up Touch ID.
  - It takes Latin letters whatever input source you were using (한글,
    かな): that one comes back when the password is done.
  - If you type a password you used recently into a normal field, a red
    banner appears and Enter is held back. Its buttons are the ways out:
    `clear line` (or Esc) and `send anyway` (or Enter again).
  - A prompt that asks for a password while echo is still on is
    underlined in gold: `this prompt shows what you type`.
- **Touch ID / YubiKey for sudo.** `zenteru sudo-auth [--yubikey]` sets up
  `/etc/pam.d/sudo_local` (`pam_tid`, `pam_u2f`) after showing the file
  and asking first. Rules you put there yourself stay as they are, and
  its own lines go below any that must pass (`required`, `requisite`).
  Settings → touch id for sudo shows whether it's on and runs it in a
  new tab.
- **Minimal dependencies.**
  - The core (`crates/zenteru-term`) is self-engineered Rust: VT parser,
    grid, pty, JSON and the API server.
  - Text logic (`crates/zenteru-text`) is shared with zencode.
  - The app itself depends only on the objc2 bindings for AppKit, Metal,
    CoreText and CoreGraphics.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/team-mirae/zenteru/main/install.sh | sh
```

This installs the latest release's universal `zenteru.app` into
`/Applications` (or `~/Applications` when `/Applications` isn't writable),
verifies its SHA-256 checksum and code signature, and links the `zenteru`
command into `~/.local/bin`. No sudo is needed. Over an older copy, the
new one is unpacked beside it, checked and run once (`--version`) before
the two trade places, so an install that fails or is interrupted leaves
the copy you had. Set the variables on the `sh` side of the pipe to change
where things go:

```sh
curl -fsSL https://raw.githubusercontent.com/team-mirae/zenteru/main/install.sh | ZENTERU_VERSION=v0.1.0 ZENTERU_APP_DIR=~/Applications sh
```

`zenteru` opens the app (or focuses it), `zenteru FILE|DIR…` runs scripts
in new tabs and opens shells in folders, and `zenteru sudo-auth` turns on
Touch ID or YubiKey for sudo. `zenteru update` runs the installer again
over the copy you have (`zenteru update v0.1.28` for a particular release,
`--force` to reinstall), and says what's wrong when it can't: no network, a
proxy or sign-in page in the way, a folder it can't write to. zenteru is listed under Finder's Open With
for shell scripts; Get Info → Change All makes it the default. Builds are on the
[releases page](https://github.com/team-mirae/zenteru/releases). macOS 13
or later is required.

## Plugins

Plugins are Python 3.11+, use only the standard library, and talk to
zenteru over a Unix socket. The protocol is in
[docs/PROTOCOL.md](docs/PROTOCOL.md) and the Python API in
[docs/PYTHON_API.md](docs/PYTHON_API.md). The API mirrors iTerm2's, and a
shim at `python/iterm2` lets most iTerm2 scripts run as they are. See
[python/iterm2/README.md](python/iterm2/README.md).

Bundled plugins:

| Plugin | What it does |
|---|---|
| **fileholder** | Holds dropped or pasted screenshots and files in a per-launch 0700 directory that is removed when zenteru quits, and types their paths. Claude Code can use a screenshot without it ever being saved. |
| **setenvvar** | Session environment variables that apply to every command you type, but never to the prompt's own environment, your shell history, or commands sent by plugins. |
| **holdmytext** | A scratchpad on the right (`hold my text` in the command palette opens it, its × hides it): plaintext on top, secrets (shown as ●, never copied) below, each with *append all to terminal* and *append selection to terminal*. Text is kept in memory only, shared by all windows, and gone when zenteru quits. |
| **complete** | Tab completion. Off by default: Tab goes to your shell as usual. Settings → tab completion → `shell's own | menu | menu + jis ime` turns on a ranked menu, and the JIS Korean IME integration, which merges IME readings with shell candidates. See [docs/IME_CONTRACT.md](docs/IME_CONTRACT.md). |

Side panels can show images (any format macOS decodes), styled text, code,
progress bars and dividers, not only plain text. Drag a panel's left edge
to resize it; the width is remembered.

User plugins go in `~/Library/Application Support/zenteru/plugins/<name>/`
(settings → user plugins → `show in finder`)
(with a `plugin.json`). iTerm2-style scripts go in `…/zenteru/Scripts/AutoLaunch/`.
Plugin logs are written to `~/Library/Logs/zenteru/`.

## Build and run

```sh
cargo run -p zenteru-app          # straight from the source tree
scripts/bundle.sh                 # dist/zenteru.app, signed with your Apple Development identity
scripts/vm/zvm up && scripts/vm/zvm deploy && scripts/vm/zvm launch   # zenteru in a throwaway macOS VM (Tart)
scripts/vm/zvm screenshot /tmp/shot.png                               # real pixels; see scripts/vm/README.md
cargo test --workspace            # Rust tests (including a real zsh end-to-end test)
cargo run --release -p zenteru-term --example termbench   # terminal core: MB/s, memory, resize (headless)
python3 -m unittest discover -s python/tests
python3 -m unittest discover -s plugins/complete/tests
```

Ready-made run configurations are included for VS Code (`.vscode/`, using
CodeLLDB) and IntelliJ / RustRover (`.run/`). Running unbundled works
because resources are found in the source tree.
`ZENTERU_RESOURCES` overrides that location, and `ZENTERU_PYTHON` picks
the Python used for plugins.

Shell integration loads automatically for zsh and bash. It is in
[shell/](shell/) and adds OSC 133/633/7 marks, the setenvvar hooks and
completion capture. A working directory reported for another host (OSC 7
from a shell at the far end of ssh) is ignored: new tabs and paths on
screen go by this machine's folders.

## Layout

```
crates/zenteru-text   letterblocks, widths (vendored from zencode @ 815657f), palette, Sino display, secret heuristics
crates/zenteru-term   VT parser, grid + reflow, pty, key/mouse encoding, sessions, JSON, plugin API server
crates/zenteru-app    AppKit + Metal + CoreText app (tabs, panels, IME, overlays)
python/zenteru        plugin client package       python/iterm2   iTerm2 compatibility shim
plugins/              fileholder, setenvvar, holdmytext, complete
shell/                zsh / bash integration
docs/                 THEMES, PROTOCOL, PYTHON_API, AGENTIC_HELPERS, IME_CONTRACT
scripts/vm/           zvm: test zenteru end to end in a disposable macOS VM (agents use this, never the host)
```

## License

MIT © 2026 Mirae Research
