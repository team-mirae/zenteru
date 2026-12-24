# Using zenteru

Everything zenteru does for the person at the keyboard. To extend it, start
with the [Python API](PYTHON_API.md); to work on it, with
[Development](DEVELOPMENT.md).

- **Start:**
  [Install and update](#install-and-update) ·
  [The zenteru command](#the-zenteru-command)
- **Windows:**
  [Tabs and windows](#tabs-and-windows) ·
  [Closing and quitting](#closing-and-quitting) ·
  [Command palette](#command-palette) ·
  [Messages](#messages)
- **Text:**
  [Typing and editing](#typing-and-editing) ·
  [Full-width text and fonts](#full-width-text-and-fonts) ·
  [Clicking what's on screen](#clicking-whats-on-screen) ·
  [Local files by name](#local-files-by-name) ·
  [Tab completion](#tab-completion)
- **Security:**
  [Passwords](#passwords) ·
  [Touch ID and YubiKey for sudo](#touch-id-and-yubikey-for-sudo)
- **More:**
  [Agentic helpers](#agentic-helpers) ·
  [Music](#music) ·
  [Plugins](#plugins)
- **Reference:**
  [Settings](#settings) ·
  [Shortcuts](#shortcuts) ·
  [Files](#files) ·
  [Environment variables](#environment-variables) ·
  [When something is wrong](#when-something-is-wrong)

## Install and update

```sh
curl -fsSL https://raw.githubusercontent.com/team-mirae/zenteru/main/install.sh | sh
```

macOS 13 or later is required. The installer downloads the latest
[release](https://github.com/team-mirae/zenteru/releases), a universal build
for Apple silicon and Intel. It checks the SHA-256 checksum and the code
signature, puts `zenteru.app` in `/Applications` (or `~/Applications` when
that isn't writable) and links the `zenteru` command into `~/.local/bin`. It
never needs sudo.

Variables change what it does. Set them on the `sh` side of the pipe:

```sh
curl -fsSL https://raw.githubusercontent.com/team-mirae/zenteru/main/install.sh | ZENTERU_VERSION=v0.1.40 ZENTERU_APP_DIR=~/Applications sh
```

| Variable | Meaning |
|---|---|
| `ZENTERU_VERSION` | A release tag to install instead of the latest |
| `ZENTERU_APP_DIR` | The folder `zenteru.app` goes in |
| `ZENTERU_BIN_DIR` | The folder the `zenteru` link goes in; empty for no link |

To update, run `zenteru update`. It runs the same installer over the copy you
have. `zenteru update v0.1.28` installs a particular release, and `--force`
reinstalls the one you have. When it can't, it says why: no network, a sign-in
page in the way, a folder it can't write to.

An update can't leave you without a terminal. The new copy is unpacked beside
the old one, checked and run once before the two trade places. If anything
fails before that, the old copy stays.

## The zenteru command

| Command | What it does |
|---|---|
| `zenteru` | Opens zenteru, or brings it to the front |
| `zenteru FILE…` | Runs scripts, each in a new tab |
| `zenteru DIR…` | Opens a shell in each folder |
| `zenteru info` | Prints the ゼ splash with the version and a few system facts, in any terminal |
| `zenteru update [VERSION] [--force]` | Installs the latest release, or the one you name |
| `zenteru sudo-auth` | Sets up [Touch ID or a YubiKey for sudo](#touch-id-and-yubikey-for-sudo) |
| `zenteru --version`, `zenteru --help` | What you would expect |

Finder lists zenteru under Open With for shell scripts. Get Info → Change All
makes it the default.

## Tabs and windows

A window always shows its tabs, even when there is only one.

- **Reorder, detach, merge.** Drag a tab along the bar to move it, out of the
  bar to give it a window of its own, or onto another window's bar to put it
  there.
- **Move the window** by the stretch of bar between the last tab and the
  buttons, which is always there however many tabs are open, or by its only
  tab. A double-click on that stretch zooms the window.
- **Switch** with ⌘[ and ⌘], ⌃⇥ and ⌃⇧⇥, ⌘1 to ⌘9, or a mouse's back and
  forward buttons.
- **Right-click** a tab (or ⌃-click it) for `close`, `close all to the right`,
  `close all to the left` and `close all others`.

When there are too many tabs for a title and a × side by side, the titles
stay. The active tab keeps its ×, and the others close from their menu or with
a middle click. A narrow window leaves out the `settings` button, then
`new tab`. `commands` is always there, and has both.

The status bar shows the running program and the folder, and the date, time
and time zone. Hovering over a button, a ×, a status bar item or a setting
says what it does, and its shortcut.

## Closing and quitting

| You use | An idle shell | Something is running |
|---|---|---|
| Left ⌘W | closes | closes |
| Right ⌘W | closes | asks in the tab |
| A tab's ×, a middle click, `close` in its menu | closes | asks in the tab |
| A plugin closing a tab | closes | asks in the tab, unless the plugin forces it |
| Closing several tabs from the menu, a window's red button | closes | asks once, in a bar under the tabs |
| ⌘Q | asks in every window | asks in every window |
| Both ⌘ held, with W or Q | goes ahead | goes ahead |

The question says what is running: `quit zenteru? 5 tabs · claude and cargo
are running`. The filled button keeps everything as it is, and so do Esc, any
other key and a click elsewhere. Pressing ⌘W or ⌘Q again answers its own
question with yes. Nothing counts down.

Settings → right ⌘W → `close now` makes the right ⌘ behave like the left.

## Command palette

⌘⇧P, the `commands` button, or left ⌘ + right ⌘ opens it. Type to narrow the
list, then press Enter or click. ↑ and ↓ move the highlight. Esc, or a click
anywhere else, closes it.

Left ⌘ + right ⌘ is a chord: hold both, then let go with no other key in
between. Two taps don't count. ⌥ + ⌘ does the same, for keyboards with one ⌘.
Settings → ⌘ + ⌘, ⌥ + ⌘ open commands turns both off.

Some commands take arguments after their name: `volume 40`. ⇥ puts the
highlighted command's name in the field, ready for them. If a command needs
fixing, the palette says what is wrong and stays open.

| Name | What it does | Shortcut |
|---|---|---|
| `new-tab`, `new-window` | Open one | ⌘T, ⌘N |
| `close-tab` | Closes the tab | ⌘W |
| `next-tab`, `prev-tab` | Switch tabs | ⌘], ⌘[ |
| `clear` | Clears the scrollback | ⌘K |
| `trim` | Strips the spaces around the command you're typing in the shell | |
| `settings` | Opens the settings tab | ⌘, |
| `bigger`, `smaller`, `reset-font` | Change the text size | ⌘+, ⌘-, ⌘0 |
| `panel` | Moves between the terminal and the side panel | ⌃` |
| `command-chord on\|off` | Whether ⌘ + ⌘ and ⌥ + ⌘ open the palette | |
| `option-to-agent on\|off` | Whether ⌥ + ⌥ opens your helper or the palette | |
| `option-to-agent set-helper NAME` | Chooses that helper; without a name, the one used last | |
| `sudo-auth` | Sets up Touch ID or a YubiKey for sudo, in a new tab | |
| `info`, `version`, `zenteru` | Print the ゼ splash above your prompt | |
| `music`, `play`, `pause`, `mute`, `unmute`, `volume` | [Music](#music) | |

Plugins add their own commands, here and to the plugins menu. A line that
matches no command goes to your [agentic helper](#agentic-helpers), if one is
installed. Nothing you type in the terminal opens the palette.

## Messages

zenteru puts a message next to what it is about.

- **What went wrong** is a row above the status bar of its tab, with a button
  to retry where that makes sense. It stays until you click its × or, with
  shell integration, until the prompt after your next command.
- **What went right** (`volume 40%`) shows in the status bar for four seconds.

## Typing and editing

| Keys | What they do |
|---|---|
| ⌥←, ⌥→ | Move by a letterblock |
| ⌥⌫, ⌥⌦ | Delete a letterblock |
| ⌘←, ⌘→ | Go to the start or end of the line |
| ⌘⌫, ⌘⌦ | Delete to the start or end of the line |
| ⌘↑, ⌘↓ | Jump to the previous or next prompt |
| Double-click | Selects a letterblock |

A **letterblock** is a run of text with one meaning, as in zencode. In Latin
text it is a word. Japanese splits where the script changes, and Korean where a
particle or ending begins:

| Text | Letterblocks |
|---|---|
| `git commit` | `git` \| `commit` |
| 한국어를 | 한국어 \| 를 |
| あなたのギター | あなたの \| ギター |

⌘ shortcuts and ⌃C work under every input source, 한글 and かな included.

## Full-width text and fonts

Latin text is SF Mono at 13 pt, and CJK glyphs are centred in exactly two
cells. Anything else falls back through the macOS font cascade. 全角スペース
gets a faint tint, so a stray one doesn't hide.

The same 漢字 is drawn differently in different places. Settings → sino
characters picks the forms:

| Setting | Forms | Font |
|---|---|---|
| `ja` (the default) | Japanese 新字体 | Hiragino Sans |
| `ko` | Korean | Apple SD Gothic Neo |
| `sg` | Simplified Chinese | PingFang SC |

A tab keeps the last 10,000 lines that scrolled off its screen.

## Clicking what's on screen

⌘-click or ⌃-click opens what is under the pointer. It works while a program
tracks the mouse, too.

| On | It opens |
|---|---|
| A URL or a link | The default browser |
| A folder | A new tab there |
| A script | A new tab that runs it, after asking |
| Any other file | Its default app |

Paths are relative to the shell's folder. `file.rs:12:3` and git's `a/` and
`b/` prefixes work.

Some clicks are held back, because what is on screen can be written by anyone:

- **A script** is asked about in a bar under the tabs that shows the command
  line it would run. Only the `run` button runs it.
- **A file that launches something else** when opened (`.terminal`,
  `.inetloc`, `.fileloc`, `.webloc`, `.url`, `.jar`, a Finder alias) is shown
  in Finder instead.
- **A link whose text doesn't name its target** (OSC 8) never runs a script,
  launches an app or opens a folder. A notice says where it leads.
- **A link whose text is one web address and whose target is another** gets a
  notice that shows both, with an `open anyway` button.

## Local files by name

In a zsh or bash started by zenteru, a name that is no command can be a file in
the current folder:

| You type | What happens | Shells |
|---|---|---|
| `deploy.sh` | `./deploy.sh` runs, by its `#!` line or its extension when it isn't executable | zsh, bash 4+ |
| `Screenshot.png` | It opens with `open` | zsh |
| `projects` | The line becomes `cd -- projects`, whatever `AUTO_CD` says | zsh |
| `./notes.pdf` | `open --`, or its interpreter, is put in front | zsh |

A dim note says what was run or opened. Real commands always win, and a
command-not-found handler you already had still gets everything else. The
other side of it: a mistyped command runs a file of that name, if there is
one. In zsh, Tab in the first word offers files as well as commands.

## Tab completion

Tab goes to your shell, as in any terminal. Settings → tab completion can
change that:

| Choice | What Tab does |
|---|---|
| `shell's own` | Goes to the shell (the default) |
| `menu` | Opens a ranked menu of the shell's completions and your history |
| `menu + jis ime` | The same, with readings from the JIS Korean IME |

In the menu, Tab and ↓ go forward, ⇧Tab and ↑ back, Enter and → accept, and
Esc or typing closes it. The menu asks the shell for its candidates, which
takes zsh or bash 4 or later.

## Passwords

- **Hidden input shows its length.** When a program turns echo off (sudo, ssh,
  `read -s`), a row of slots fills as you type. After 16 characters a number
  counts the rest. The row says so when caps lock is on, and at sudo's prompt
  it offers to set up Touch ID.
- **It takes Latin letters** whatever input source you were using. That one
  comes back when the password is done.
- **A password in the wrong place is caught.** If a command line contains a
  password you typed recently, a red banner appears and Enter is held back.
  `clear line` (or Esc) removes it; `send anyway` (or Enter again) sends it.
- **A prompt that would show your password** (it asks for one while echo is
  still on) is underlined in gold: `this prompt shows what you type`.

zenteru remembers recent passwords only as salted 64-bit fingerprints, in
memory. Plugins get no keystrokes and can't type while a password is being
asked for.

## Touch ID and YubiKey for sudo

`zenteru sudo-auth` lets sudo take a fingerprint. Settings → touch id for sudo
shows whether it is on, and runs the same command in a new tab.

| Option | Effect |
|---|---|
| `--yubikey` | Sets up a YubiKey as well as Touch ID |
| `--yubikey-only` | Sets up a YubiKey and not Touch ID |
| `--no-touchid` | Leaves Touch ID out |
| `--dry-run` | Shows what would change, and changes nothing |
| `--yes` | Doesn't ask |

It edits `/etc/pam.d/sudo_local`, which survives macOS updates. It shows you
the file first, asks, and backs up the old one. Your password keeps working.
Rules that you put there yourself stay as they are, and zenteru's lines go
below any that must pass (`required`, `requisite`).

## Agentic helpers

A helper is a plugin that answers in plain language and can act on the
terminal. zenteru doesn't include one:
[build your own](AGENTIC_HELPERS.md).

- **Left ⌥ + right ⌥**, held together and let go, opens your helper. It is the
  one chosen in settings → helper, or else the one used last, or else the one
  with the highest priority. With a side panel focused, the chord goes back to
  the terminal. With no helper it opens the command palette.
- **A line in the command palette** that matches no command goes to the helper
  with the highest priority. `why did -3 fail?` refers to the third line above
  the cursor.

Settings → ⌥ + ⌥ opens → `agentic helper | commands | nothing` changes the
chord.

## Music

These work in the command palette, on their own or after `music`:

| Command | What it does |
|---|---|
| `music`, `music-focus` | Brings the window that is playing audio to the front |
| `play`, `pause`, `music next`, `music prev` | Control the player |
| `mute`, `unmute` | Mute the system's output |
| `volume up\|down\|min\|max` | `up` and `down` are steps of 10 |
| `volume 40`, `volume 0.4` | Set the volume |

`music` finds web apps such as a YouTube Music PWA as well as players, and
prefers music players to games and other noise.

## Plugins

| Plugin | How to use it |
|---|---|
| **fileholder** | Drop or paste a screenshot, an image or a file: its path is typed for you. Images, and files from temporary places, are kept in a private folder until zenteru quits. |
| **holdmytext** | `hold my text` in the palette opens a scratchpad on the right; its × hides it. The upper pad is plain text. The lower one shows ● and can't be copied. Buttons append all of a pad, or its selection, to the command line without pressing Enter. All windows share it, and it is gone when zenteru quits. |
| **setenvvar** | `set session env var…` in the palette. The variable applies to the commands you type in that session. [More](../plugins/setenvvar/README.md) |
| **complete** | [Tab completion](#tab-completion) |

Drag a side panel's left edge to resize it. The width is remembered.

To add a plugin, put its folder in
`~/Library/Application Support/zenteru/plugins/` (settings → user plugins →
`show in finder`) and restart zenteru. iTerm2-style scripts go in
`~/Library/Application Support/zenteru/Scripts/AutoLaunch/`. A plugin runs with
your account's permissions, so install only those you trust.

## Settings

⌘, or the `settings` button opens the settings tab. A change applies to every
window and is saved at once, in
`~/Library/Application Support/zenteru/settings.json`.

| Setting | Choices | Default | Key in the file |
|---|---|---|---|
| theme | A card each, or a file of your own ([format](THEMES.md)) | sakura night | `theme` |
| window | `solid`, `frosted`, `glass`, `clear` | `glass` | `window` |
| sino characters | `ja`, `ko`, `sg` | `ja` | `sino_display` |
| font size | 9 to 32 pt, whole or half | 13 | `font_size` |
| latin font | A monospaced font by name | SF Mono | `font` |
| launch splash | on, off | on | `splash` |
| time zone | Opens the macOS settings, which the status bar follows | | |
| ⌘ + ⌘, ⌥ + ⌘ open commands | on, off | on | `command_chord` |
| ⌥ + ⌥ opens | agentic helper, commands, nothing | agentic helper | `option_chord` |
| helper | last used, or one by name | last used | `default_agent` |
| right ⌘W | ask in the tab, close now | ask in the tab | `right_cmd_w` |
| tab completion | shell's own, menu, menu + jis ime | shell's own | in `complete.json` |
| touch id for sudo | Shows its state, and sets it up | | |
| user plugins | How many there are, their folder and their logs | | |

**About `window`.** `solid` is opaque. The other three are the theme's ground
over a blur of what is behind the window, from the least see-through to the
most. The tint follows what is behind: over something bright it thickens (in a
light theme, over something dark), so that text stays readable, and it thins
again afterwards.

## Shortcuts

| Keys | What they do |
|---|---|
| ⌘T, ⌘N | New tab, new window |
| ⌘W, ⌘Q | [Close the tab, quit](#closing-and-quitting) |
| ⌘[ and ⌘], ⌘⇧[ and ⌘⇧], ⌃⇧⇥ and ⌃⇥ | Previous and next tab |
| ⌘1 to ⌘9 | A tab by its place |
| ⌘⇧P, ⌘ + ⌘, ⌥ + ⌘ | Command palette |
| ⌥ + ⌥ | Agentic helper |
| ⌘, | Settings |
| ⌃` | Side panel. On a JIS keyboard use `panel` in the palette for now |
| ⌘X, ⌘C, ⌘V, ⌘A | Cut, copy, paste, select all |
| ⌘K | Clear the scrollback |
| ⌘+, ⌘-, ⌘0 | Bigger, smaller, the usual size |
| ⌘R | Draw the window again |
| ⌃⌘F, ⌘M, ⌘H | Full screen, minimize, hide |

[Typing and editing](#typing-and-editing) has the keys for the command line.

## Files

| Path | What it is |
|---|---|
| `~/Library/Application Support/zenteru/settings.json` | Settings |
| `~/Library/Application Support/zenteru/complete.json` | Tab completion's settings |
| `~/Library/Application Support/zenteru/themes/` | Your themes |
| `~/Library/Application Support/zenteru/plugins/` | Your plugins |
| `~/Library/Application Support/zenteru/Scripts/AutoLaunch/` | iTerm2-style scripts |
| `~/Library/Logs/zenteru/` | A log for each plugin, started afresh at every launch |
| `$TMPDIR/zenteru-$UID/` | The API's socket and cookie while zenteru runs |

## Environment variables

These are read when zenteru starts. A choice saved in settings wins over its
variable.

| Variable | Meaning |
|---|---|
| `SINO_DISPLAY` | `JA`, `KO` or `SG`: sino characters |
| `ZENTERU_FONT`, `ZENTERU_FONT_SIZE` | The Latin font and its size |
| `ZENTERU_CJK_FONT` | One font for all CJK text, whatever sino characters says |
| `ZENTERU_GLASS` | `solid`, `frosted`, `glass` or `clear` |
| `ZENTERU_SPLASH` | `0` for no splash at launch; this one wins over the setting |
| `ZENTERU_PYTHON` | The Python that runs plugins |

In its shells zenteru sets `TERM_PROGRAM=zenteru`, `ZENTERU_SESSION_ID`,
`ZENTERU_SESSION_DIR` and `ZENTERU_API_SOCKET`.
[Development](DEVELOPMENT.md#environment-variables) has the variables for
working on zenteru itself.

## When something is wrong

- **No plugins, no `hold my text`, tab completion greyed out.** Plugins need
  Python 3.11 or later. zenteru looks in Homebrew's folders, then on the
  `PATH`; `ZENTERU_PYTHON` names one. The Python that comes with Apple's
  command line tools may be older.
- **One plugin misbehaves.** Settings → user plugins → `open logs`.
- **Moving the mouse types codes like `35;56;23M`.** A program that wanted the
  mouse ended without letting go of it, such as one in an ssh connection that
  dropped. In zsh and bash zenteru lets go of it at the next prompt; in other
  shells, or at the far end of ssh, run `reset`.
- **Prompt jumps, local files by name or setenvvar do nothing.** They need the
  shell integration, which loads by itself in zsh and bash, though not in
  other shells or at the far end of ssh.
- **A program's colours are hard to read in a light theme.** It may bring its
  own, made for a dark ground. In Claude Code, `/theme` →
  `Auto (match terminal)`.
- **`window` is greyed out.** This macOS can't blur what is behind a window,
  so it is solid.
- **Anything else:** [open an issue](https://github.com/team-mirae/zenteru/issues)
  with the output of `zenteru info`.
