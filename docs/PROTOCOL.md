# zenteru plugin API — wire protocol v1

The zenteru app (Rust) runs an API server. Plugins (Python, via the `zenteru`
package in `python/zenteru`) connect to it. The shape deliberately mirrors
iTerm2's Python API so iTerm2 scripts port with minimal changes (see
`python/iterm2`, a compatibility shim).

## Transport

* Unix domain socket. Path is in `ZENTERU_API_SOCKET`
  (default `$TMPDIR/zenteru-$UID/api.sock`, directory mode 0700). zenteru
  only ever uses a directory of its own: when that path is a symlink or
  someone else's directory it makes `zenteru-$UID-<random>` next to it
  instead (and without a usable `$TMPDIR`, in the per-user temporary
  directory of macOS), so prefer the path in `ZENTERU_API_SOCKET`.
* Framing: one JSON object per line (UTF-8, `\n` terminated, no embedded
  newlines — JSON escapes them).
* Auth: the first request **must** be `auth.hello` with the cookie from
  `ZENTERU_COOKIE`. Plugins launched by zenteru get both env vars. Shells
  inside zenteru get `ZENTERU_API_SOCKET` and `ZENTERU_SESSION_ID` but NOT
  the cookie; a script run by hand from a zenteru shell can still connect
  by reading the cookie file `$TMPDIR/zenteru-$UID/cookie` (mode 0600).
* Limits: a request line may be 32 MiB; until `auth.hello` has succeeded
  (which must happen within 10 s of connecting) only 8 KiB. A longer line
  is answered with `bad_request` and the connection is closed. One
  connection may hold 256 subscriptions and 256 registrations. A client
  that sends requests faster than zenteru handles them waits. zenteru
  never waits for a client to read: one that lets more than 256 MiB of
  replies and events pile up is disconnected.

## Message kinds

Request (client → server):
```json
{"id": 1, "method": "session.send_text", "params": {"session_id": "s3", "text": "ls\n"}}
```
Response:
```json
{"id": 1, "result": {...}}
{"id": 1, "error": {"code": "not_found", "message": "no session s3"}}
```
Event (server → client, for subscriptions):
```json
{"event": "screen_update", "subscription": 7, "data": {...}}
```
Server-initiated call (server → client, for registered handlers); the client
answers with a normal response using the same `id` (a string, prefixed `srv`):
```json
{"id": "srv12", "method": "rpc.invoke", "params": {"handler": "fileholder.drop", "args": {...}}}
{"id": "srv12", "result": {"text": "/path/inserted "}}
```
A handler that does not answer within 5 s (configurable per registration via
`timeout_ms`) is treated as returning `null`.

Error codes: `bad_request`, `unauthorized`, `not_found`, `unsupported`,
`internal`.

IDs: windows `w<N>`, tabs `t<N>`, sessions `s<N>`, panels `p<N>`.

## Methods

### auth
| method | params | result |
|---|---|---|
| `auth.hello` | `{cookie, name}` | `{app: "zenteru", version, protocol: 1}` |

### app / windows / tabs
| method | params | result |
|---|---|---|
| `app.get` | – | `{current_window_id, windows: [Window]}` |
| `window.create` | `{command?, cwd?}` | `{window_id, tab_id, session_id}` |
| `window.activate` | `{window_id}` | `{}` |
| `tab.create` | `{window_id?, command?, cwd?, index?}` | `{tab_id, session_id}` |
| `tab.activate` | `{tab_id}` | `{}` |
| `tab.close` | `{tab_id, force?}` | `{}` |
| `tab.move` | `{tab_id, window_id?, index}` | `{}` (window_id omitted = same window; `"new"` = detach into a new window) |
| `tab.set_title` | `{tab_id, title|null}` | `{}` (null = automatic title) |

```
Window  = {window_id, frame: {x,y,w,h}, current_tab_id, tabs: [Tab]}
Tab     = {tab_id, kind: "terminal"|"settings", title, current_session_id|null,
           sessions: [Session]}
Session = {session_id, title, cols, rows, pid, cwd|null, tty, alt_screen: bool,
           password_mode: bool}
```

The settings tab (⌘,) has `kind: "settings"`, no session
(`current_session_id: null`, `sessions: []`). Commands run while it is
active get `session_id: null`.

### sessions
| method | params | result |
|---|---|---|
| `session.get` | `{session_id}` | `Session` |
| `session.send_text` | `{session_id, text, as_user?: bool=false}` | `{}` — bytes to the pty as if typed. `as_user:false` (default for plugins) marks the next command as *not* user-sent, so setenvvar variables are not applied to it. |
| `session.inject` | `{session_id, data}` | `{}` — as if the program printed `data` |
| `session.get_screen` | `{session_id, first_line?, count?}` | `ScreenContents` |
| `session.resolve_line` | `{session_id, ref}` | `{ambiguous, matches: [Line]}` — `ref` is `0`, `-N` or a line UUID (see [Line references](#line-references)) |
| `session.get_line_info` | `{session_id}` | `{scrollback_lines, rows, cols, first_visible_line}` |
| `session.get_prompt` | `{session_id}` | `Prompt` (needs shell integration, else `{state:"unknown"}`) |
| `session.get_selection` | `{session_id}` | `{text}` |
| `session.activate` | `{session_id}` | `{}` (selects its tab & window) |
| `session.close` | `{session_id, force?}` | `{}` |
| `session.set_variable` | `{session_id, name, value}` | `{}` — only `user.*` names are writable |
| `session.get_variable` | `{session_id, name}` | `{value}` — built-ins: `session.id`, `session.name`, `session.cols`, `session.rows`, `session.pid`, `session.tty`, `session.path` (cwd), `session.hostname`, `session.username`, `session.lastCommand`, `session.jobName`, plus any `user.*` |
| `session.env.set` | `{session_id, name, value}` | `{}` — setenvvar store (see below) |
| `session.env.unset` | `{session_id, name}` | `{}` |
| `session.env.list` | `{session_id}` | `{names: [str]}` (values are never returned) |

```
ScreenContents = {cols, rows, cursor: {x, y}, first_line, alt_screen,
                  lines: [Line & {hard_eol: bool, password: bool}]}
Line = {line, rel, id|null, landed_ms|null, text}
```
`password` marks the line holding a password prompt that is currently
being answered (echo off): plugins must not send its text anywhere.
Line numbers are absolute: `0` is the oldest scrollback line; the visible
screen starts at `first_visible_line`. Without `first_line`, the visible
screen is returned. Wide (zenkaku) characters appear once in `text`.

```
Prompt = {state: "editing"|"running"|"finished"|"unknown",
          command|null, cwd|null, exit_status|null, prompt_line|null}
```

### Line references
* `rel` — relative index: 0 is the cursor's line, then -1, -2, … upward,
  into scrollback. Agentic helpers get these from lines like
  `why did -3 fail?`.
* `id` — the line's UUIDv7, minted when the line first got content (48-bit
  Unix ms landing time + random salt; times are never adjusted), so a line
  can be found again after more output has arrived. `landed_ms` is its
  timestamp.

### setenvvar store
Each session has a private env store. Its file lives at
`$ZENTERU_SESSION_DIR/env` (dir 0700, file 0600, deleted when the session
ends). zenteru's shell integration (`shell/zenteru.zsh`, `shell/zenteru.bash`)
sources it in `preexec` and unsets those names again in `precmd`, so the
variables apply to every *user-sent* command line but are never in the
shell's own environment at the prompt, never in history and never in
plugin-sent commands. Before writing plugin text with `as_user:false`,
zenteru touches `$ZENTERU_SESSION_DIR/skip-env-once`; the hook consumes it.

### subscriptions (notifications)
| method | params | result |
|---|---|---|
| `notify.subscribe` | `{kind, session_id?}` | `{subscription}` |
| `notify.unsubscribe` | `{subscription}` | `{}` |

| kind | event `data` |
|---|---|
| `new_session` | `{session_id, tab_id, window_id}` |
| `terminate_session` | `{session_id}` |
| `screen_update` | `{session_id}` (coalesced, at most 30/s; fetch with `session.get_screen`) |
| `prompt` | `{session_id, state, command|null, exit_status|null, cwd|null}` |
| `keystroke` | `{session_id, characters, modifiers: [..], key_code}` (never delivered while `password_mode` is on) |
| `focus` | `{window_id?, tab_id?, session_id?, active: bool}` |
| `layout` | `{}` (any window/tab change, a session's title included; several changes at once may arrive as one event) |
| `variable` | `{session_id, name, value}` |
| `password_mode` | `{session_id, active: bool}` |

### registrations (server calls you back)
| method | params | result |
|---|---|---|
| `rpc.register` | `{handler, kind, title?, keybinding?, timeout_ms?}` | `{}` |
| `rpc.unregister` | `{handler}` | `{}` |

Kinds:
* `command` — appears in the command palette (⌘⇧P) as `title`, with its
  `keybinding` beside it. Its `name` param (default: the handler) finds it
  there too, and what is typed after the name is its arguments (`deploy
  staging`). The names of zenteru's own commands (`new-tab`, `clear`,
  `settings`, …) are all reserved: a command registered with one goes by
  its handler instead. Handlers may not start with `zenteru.`
  (`rpc.register` answers `bad_request`). `keybinding` like `"cmd+shift+e"` optionally binds it. Invoked
  with `args: {session_id, window_id, tab_id}` plus, from the palette,
  `{line, argv, source: "commands"}` (the text after the name; up to
  0.1.38 `source` is `"black_magic"`). Return value ignored.
* `agent` — an **agentic helper** (Consumer<String>): palette lines that
  match no command go to the registered helper with the highest `priority`,
  as `args: {text, session_id, window_id, tab_id, source: "commands"}`.
  Left ⌥ + right ⌥ calls one helper (the default from settings → helper
  or `option-to-agent set-helper NAME`, else the most recently used, else
  the one with the highest `priority`) with `text: ""` and
  `source: "open"`: show and focus your UI, ask nothing. Answer at once and work in the background. Guide:
  [AGENTIC_HELPERS.md](AGENTIC_HELPERS.md).
* `drop_handler` — called when files or image data are dropped onto a
  session, or pasted when the clipboard holds an image or files but no
  text. `args: {session_id, source: "drop"|"paste", items: [Item]}`.
  Return `{text}` to type that text into the session, or `null` to decline
  (the next handler, then the built-in "insert quoted paths" runs). The
  text is typed as keys, so quote paths in a way that leaves no control
  character raw: a file can be named `a⏎rm -rf ~⏎`. The built-in and
  fileholder write such names as `$'a\x0arm -rf ~\x0a'`. Dropped *text*
  (no files) is pasted, bracketed when the program asked for it.
  ```
  Item = {kind: "file", path} | {kind: "data", uti, name, base64}
  ```
* `title_provider` — `args: {session_id, title, cwd, command}` → `{title}`.
* Generic `function` — callable from other plugins via `rpc.call`
  (`{handler, args}` → the handler's result, relayed; 30 s timeout), like
  iTerm2 RPCs. `rpc.call` also runs palette commands (registered ones get
  `window_id`/`tab_id`/`session_id` filled in) and built-ins named
  `zenteru.<name>` (`zenteru.new_tab`, `zenteru.palette`, …).

### panels (side UI)
Panels are a column docked to the right of a window, rendered by zenteru in
the same Metal grid as the terminal. Two kinds: `chat` (a transcript with
an input box, the default) and `scratchpad` (see below).

| method | params | result |
|---|---|---|
| `panel.create` | `{title, window_id?, modes?: [str], mode?, kind?: "chat"\|"scratchpad", pads?: [{label, secret?}]}` | `{panel_id}` |
| `panel.show` / `panel.hide` / `panel.toggle` | `{panel_id}` | `{}` |
| `panel.append` | `{panel_id, role: "user"|"assistant"|"tool"|"system", text?, actions?: [{id, label}], blocks?: [Block]}` | `{message_id}` |
| `panel.update` | `{panel_id, message_id, text?, actions?, blocks?}` | `{}` (streaming, in-place previews) |
| `panel.set_width` | `{panel_id, width}` | `{width}` — side-panel width in points (shared by all panels, saved; users can also drag the panel's left edge) |
| `panel.clear` | `{panel_id}` | `{}` |
| `panel.set_status` | `{panel_id, text}` | `{}` |
| `panel.set_mode` | `{panel_id, mode}` | `{}` |
| `panel.set_input` | `{panel_id, text, secret?: bool, pad?: int}` | `{}` — prefill the input box; `secret` masks it as gradient ● until submitted (setenvvar values, tokens). On a scratchpad: replace pad `pad`'s text (default the focused pad) and focus it |
| `panel.destroy` | `{panel_id}` | `{}` |

Rich content: `blocks` (after `text`) may hold
```
{type: "text", text, color?: "#rrggbb"|"gradient"|"muted", bold?, italic?}
{type: "code", text}
{type: "image", base64? | path? (absolute), max_width?, max_height? (cells), alt?}
{type: "progress", value: 0..1, label?}
{type: "divider"}
```
Images are decoded by macOS (PNG, JPEG, GIF, HEIC, TIFF, WebP, PDF …, up to
64 MiB / 8192 px a side), scaled to fit the panel and drawn by the GPU. A
block that can't be read or decoded fails the call with `bad_request`.

**Scratchpads** (`kind: "scratchpad"`) show no transcript or input box:
`pads` (1–4, default `[{label:"plaintext"}, {label:"secrets", secret:true}]`)
are stacked multi-line text areas, each with **append all to terminal** and
**append selection to terminal** buttons. zenteru handles those itself: the
text goes to the focused tab's command line as a paste (bracketed when the
program asked for it, so nothing runs: inside the brackets, control
characters other than tab and line breaks are left out), without Enter; into a password
field, only the first line is typed. Enter in a pad is a newline, ⇥ / ⇧⇥
move between pads, ↑/↓ move by line. A `secret` pad is drawn as ●, ⌘C / ⌘X
never copy it, and its text is never sent to plugins. Pads emit no events.

Panel events arrive on subscription kind `panel` (`notify.subscribe {kind:"panel"}`):
`{panel_id, type: "input", text}` · `{panel_id, type: "mode", mode}` ·
`{panel_id, type: "action", message_id, action_id}` · `{panel_id, type: "hidden"}`
(user closed the column; the panel still exists) · `{panel_id, type: "closed"}`
(destroyed). The core never echoes input into the transcript — the plugin
decides what to show. `panel.update` with `actions: []` removes buttons.

A panel belongs to the connection that created it: its events go to that
connection's `panel` subscriptions only (what is typed into a panel can be
a secret meant for one plugin), and `panel.*` calls from any other
connection answer `not_found`.

### The command palette (core behaviour)
⌘⇧P, the header's `commands` button, the plugins menu, or left ⌘ + right ⌘
(and ⌥ + ⌘) open the **command palette**: a field, and under it the
commands that match what is typed, each with its shortcut. Typing narrows
the list by a command's `name`, then by its title. Enter (or a click) runs
the highlighted command, ↑/↓ move the highlight, ⇥ puts the command's name
in the field, ready for arguments, and Esc, ⌫ on an empty field or a click
anywhere else closes it. Text after a command's name is passed to it as
arguments (`volume 40`). When nothing matches, Enter hands the whole line
to the `agent`; with no agent the palette says `no command matches …` and
stays open. Nothing typed in the terminal opens it: `@` is an ordinary
character there.

`music [focus|play|pause|mute|unmute|volume …|next|prev]` plus
`music-focus`, `play`, `pause`, `mute`, `unmute`, `volume …` are built
in (reserved). `info`, `version` and `zenteru` (reserved: no plugin may
claim them) print the ゼ splash above the prompt (zenteru writes
`$ZENTERU_SESSION_DIR/info.ans` and sends `ESC [ 9236 ~` to the shell
integration, which prints it with `zle -I`).

With `ZENTERU_DEBUG` set, `debug.type {text}`, `debug.key {key}` and
`debug.flags {flags}` (raw modifier flags, for the chords) drive zenteru's
own keyboard path (for tests); they don't exist otherwise. Each answers
with the window's state, as `debug.state` does alone. Its `perf` holds
counters since launch for measuring the frame loop: `ticks` and
`tick_ns` (passes of the main loop and the time in them), `frames` and
`presented`, `build_ns`, `render_ns`, `drawable_ns` and
`drawable_max_ns` (the wait in nextDrawable), `insts`, `bytes` and
`buffers`, and `waits` / `wait_ns` / `wait_max_ns` (a program's output
arriving to its frame being committed; `glass*`: to that frame being on
screen). `debug.state {perf_reset: true}` starts the `*_max_ns` over.
`scripts/vm/perf.py` turns two readings into rates.

### Password safety (core behaviour)
* **Password fields** (tty echo off + canonical mode: sudo, ssh, `read -s`,
  getpass; or echo off in raw mode with a prompt asking for a secret, as
  gh, npm and inquirer-style TUIs do — until the cursor leaves that line)
  are drawn as a row of slots, one filled per character typed.
  Keystroke events are not delivered and `session.send_text` from plugins
  is refused while it is active.
* What you type there is remembered only as salted 64-bit fingerprints, in
  memory. If a command line in a **normal** field contains one, zenteru
  shows a red banner and holds back Enter (Enter again sends it anyway,
  Esc clears the line).
* A prompt that asks for a secret ("password:", "비밀번호:", "パスワード：")
  while the tty still echoes is underlined in gold, with the warning that
  what you type shows.

### ui / misc
| method | params | result |
|---|---|---|
| `ui.notify` | `{title, body}` | `{}` (macOS notification) |
| `ui.alert` | `{title, body, buttons?: [str]}` | `{index}` (blocks until answered) |
| `app.transient_dir` | – | `{path}` — per-launch 0700 dir under `$TMPDIR`, removed at quit |
| `clipboard.get` | – | `{text|null}` |
| `clipboard.set` | `{text}` | `{}` |

## Plugin packaging

A plugin is a directory with `plugin.json`:
```json
{"name": "fileholder", "title": "file holder", "entry": "main.py", "autostart": true}
```
Bundled plugins live in `zenteru.app/Contents/Resources/plugins/`; user
plugins in `~/Library/Application Support/zenteru/plugins/`. iTerm2-style
scripts dropped into `~/Library/Application Support/zenteru/Scripts/AutoLaunch/*.py`
also autostart. zenteru runs them with `python3`, with `PYTHONPATH` set to
the bundled `python/` dir (which provides `zenteru` and the `iterm2` shim).

## Tab completion and IME providers

Tab completion is a plugin concern. The core only routes Tab.

### Routing (core)
On Tab / ⇧Tab in a session, the core:
1. If the session is in the alternate screen, in password mode, or shell
   integration says the prompt is **not** `editing` → sends `\t` / `CSI Z`
   to the pty. Always.
2. Else, if no `completion_provider` is registered and enabled → sends `\t`
   (zenteru behaves like any other terminal; this is the default).
3. Else invokes the best provider (see selection) with `CompletionRequest`,
   timeout 400 ms (provider's `timeout_ms` may lower it). Timeout / error /
   `null` → behaves as 2.

Provider selection: providers registered with `input_sources` (list of
TIS input-source-ID prefixes, e.g. `"me.sjun.inputmethod.JISKorean"`) win
when the current macOS keyboard input source matches a prefix; otherwise a
provider registered with `input_sources: ["*"]`; ties → higher `priority`.

```
rpc.register {handler, kind: "completion_provider",
              input_sources: [str], priority?: int, timeout_ms?: int}

CompletionRequest (rpc.invoke args) = {
  session_id, shift: bool,
  line,             # the command line being edited (text after the prompt)
  cursor,           # grapheme index of the cursor within `line`
  preedit,          # IME marked text not yet committed ("" if none)
  input_source_id,  # current TIS input source, e.g. me.sjun.inputmethod.JISKorean.2Set
  cwd|null, shell|null,
  history: [str]    # up to 50 recent commands entered at this session's own shell, newest last
                    # (not what a program, a file or a remote host wrapped in prompt marks;
                    #  lines with control characters are left out)
}

CompletionResponse =
  null | {action: "passthrough"}                 # send \t to the shell
| {action: "insert", text, delete_before: int}   # apply directly
| {action: "menu", selected?: int, items: [Item]}

Item = {text,               # what replaces the deleted span
        delete_before: int, # graphemes before the cursor to remove (after the preedit is discarded)
        display?: str,      # menu label (default: text)
        annotation?: str,   # dim right-hand note, e.g. "dir", "漢字", "english reading"
        source: "shell"|"ime"|"history"|"other",
        score?: number}     # informational; order of `items` is the ranking
```

Applying an item: the core discards the IME preedit (`discardMarkedText`),
sends `delete_before` × DEL (0x7f), then the text (bracketed-paste is NOT
used, so the shell sees typed keys). Because it is typed as keys, an item
whose `text` holds a control character (a newline, ⌃C, ESC …) is never
applied: it is left out of a menu, and an `insert` of one is a
passthrough. Quote such names for the shell (`$'a\nb'`). `delete_before`
is capped at 4096. The menu is drawn by the core at the
cursor in the zencode gradient; Tab/↓ next, ⇧Tab/↑ previous, Enter/→ accept,
Esc/typing dismisses (typed key then goes to the shell/IME as usual).

When the provider has an `input_sources` match and the IME has preedit,
Tab is offered to the provider **before** the IME sees it (so one menu can
merge IME suggestions with shell candidates). `passthrough` then hands
Tab back to the IME (via `interpretKeyEvents`), not to the shell. In a
password field no provider is asked, with or without preedit: the IME
keeps Tab.

### Shell candidates
| method | params | result |
|---|---|---|
| `session.complete_shell` | `{session_id, line?, cursor?, timeout_ms?}` | `{candidates: [{text, description|null, kind|null}], prefix}` |

Needs zenteru shell integration (zsh, bash), and the shell at its prompt:
unless the integration has marked the prompt as being edited, with nothing
else in the foreground, no password field and no alternate screen, the call
answers `unsupported` at once and nothing is written to the pty (anything
but the shell's line editor would take the query as typed input, Enter
included). Without `line`, the core
writes the private key sequence `ESC [ 9234 ~` to the pty (complete the
shell's own buffer). With `line`/`cursor` (graphemes) it writes
`ESC [ 9235 ~ base64(line before cursor) ; base64(line after cursor) \n`
(complete a rewritten line, e.g. after an IME reading). In both cases the shell's bound widget computes
completions for the current buffer **without changing it** and replies with
`OSC 1337 ; ZenteruCompletions=<base64(JSON {prefix, candidates})> BEL`,
which the core intercepts (never rendered). Timeout `timeout_ms` (default
800) → error `unsupported`. Replies that arrive after the caller gave up
are swallowed, never rendered. `prefix` is the raw current word before the
cursor; each candidate `text` is the raw, shell-quoted replacement, so
`delete_before = graphemes(prefix)`.

### IME contract (for language IMEs: JIS Korean now, Japanese / SG Chinese later)
See `docs/IME_CONTRACT.md`. In short, an IME integration is a
`completion_provider` (any process that speaks this protocol — a Python
plugin adapter, or the IME itself in Swift/Rust) that:
* declares the TIS input-source prefixes it serves,
* produces its own suggestions for the word at the cursor (+ preedit),
* fetches shell candidates with `session.complete_shell` when relevant,
* returns ONE ranked list, its own ranking deciding how IME suggestions and
  shell candidates interleave,
* must answer within its timeout, must never send text itself, and must not
  persist the line contents unless the user opted into learning.
