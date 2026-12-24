# The wire protocol (v1)

zenteru runs an API server that plugins connect to. This page is for writing a
client in any language; in Python the [`zenteru` package](PYTHON_API.md) does
all of it for you. The shape mirrors iTerm2's Python API on purpose, so that
its scripts port with few changes.

- [Transport](#transport) ·
  [Messages](#messages) ·
  [A first connection](#a-first-connection)
- **Methods:**
  [App, windows and tabs](#app-windows-and-tabs) ·
  [Sessions](#sessions) ·
  [Subscriptions](#subscriptions) ·
  [Registrations](#registrations) ·
  [Panels](#panels) ·
  [The rest](#the-rest)
- **Behaviour:**
  [Command palette](#the-command-palette) ·
  [Password safety](#password-safety) ·
  [Tab completion and IME providers](#tab-completion-and-ime-providers)
- [Packaging a plugin](#packaging-a-plugin) ·
  [Debugging](#debugging)

## Transport

**Socket.** A Unix domain socket. Its path is in `ZENTERU_API_SOCKET`, and by
default it is `$TMPDIR/zenteru-$UID/api.sock`, in a directory of mode 0700.
Prefer the variable: when the default directory is a symlink or belongs to
someone else, zenteru makes `zenteru-$UID-<random>` beside it instead. Without
a usable `$TMPDIR` it uses the per-user temporary directory of macOS.

**Framing.** One JSON object per line, in UTF-8, ended by `\n`.

**Authentication.** The first request must be `auth.hello` with the cookie.

| Who connects | Socket | Cookie |
|---|---|---|
| A plugin that zenteru started | `ZENTERU_API_SOCKET` | `ZENTERU_COOKIE` |
| A script run by hand in a zenteru shell | `ZENTERU_API_SOCKET` | The file `cookie` beside the socket (mode 0600). The variable is left out of shells on purpose. |
| Any other process of the same user | The default path | The same file |

**Limits.**

| What | Limit |
|---|---|
| A request line | 32 MiB; 8 KiB before `auth.hello` succeeds. A longer one is answered with `bad_request`, and the connection is closed. |
| Time to authenticate | 10 s |
| Connections | 128, of which 16 not yet authenticated |
| Subscriptions, registrations | 256 of each per connection |
| Unread replies and events | 256 MiB. zenteru never waits for a client to read, and disconnects one with more than this waiting. |

A client that sends requests faster than zenteru handles them waits.

## Messages

**Request**, from the client, and its **response**:

```json
{"id": 1, "method": "session.send_text", "params": {"session_id": "s3", "text": "ls\n"}}
{"id": 1, "result": {}}
{"id": 1, "error": {"code": "not_found", "message": "no session s3"}}
```

**Event**, from the server, for a subscription:

```json
{"event": "screen_update", "subscription": 7, "data": {"session_id": "s3"}}
```

**Call**, from the server to a handler you registered. Its `id` is a string
that starts with `srv`; answer with a normal response:

```json
{"id": "srv12", "method": "rpc.invoke", "params": {"handler": "fileholder.drop", "args": {"session_id": "s3"}}}
{"id": "srv12", "result": {"text": "/path/inserted "}}
```

A handler that doesn't answer [in time](#registrations) counts as having
answered `null`.

Error codes are `bad_request`, `unauthorized`, `not_found`, `unsupported` and
`internal`. Ignore fields you don't know: new ones may appear.

IDs are `w<N>` for windows, `t<N>` for tabs, `s<N>` for sessions and `p<N>` for
panels. Treat them as opaque.

## A first connection

From a zenteru shell, with nothing but Python's standard library:

```python
import json, os, pathlib, socket

path = os.environ["ZENTERU_API_SOCKET"]
cookie = (pathlib.Path(path).parent / "cookie").read_text().strip()
sock = socket.socket(socket.AF_UNIX)
sock.connect(path)
lines = sock.makefile("rw", encoding="utf-8", newline="\n")

def call(id, method, **params):
    lines.write(json.dumps({"id": id, "method": method, "params": params}) + "\n")
    lines.flush()
    return json.loads(lines.readline())

print(call(1, "auth.hello", cookie=cookie, name="first"))
print(call(2, "session.get", session_id=os.environ["ZENTERU_SESSION_ID"]))
```

| Method | Params | Result |
|---|---|---|
| `auth.hello` | `{cookie, name}` | `{app: "zenteru", version, protocol: 1}` |

In the tables on this page `?` marks an optional field, and `a|b` one of
several.

## App, windows and tabs

| Method | Params | Result |
|---|---|---|
| `app.get` | – | `{current_window_id, windows: [Window]}` |
| `window.create` | `{command?, cwd?}` | `{window_id, tab_id, session_id}` |
| `window.activate` | `{window_id}` | `{}` |
| `tab.create` | `{window_id?, command?, cwd?, index?}` | `{tab_id, session_id}` |
| `tab.activate` | `{tab_id}` | `{}` |
| `tab.close` | `{tab_id, force?: bool = false}` | `{closed: bool}`. See [closing](#closing). |
| `tab.move` | `{tab_id, window_id?, index}` | `{}`. Without `window_id` it stays in its window; `"new"` gives it a window of its own. |
| `tab.set_title` | `{tab_id, title\|null}` | `{}`. `null` goes back to the automatic title: a [title provider](#title_provider)'s, the program's, or the name of the job. |

```
Window  = {window_id, frame: {x, y, w, h}, current_tab_id, tabs: [Tab]}
Tab     = {tab_id, kind: "terminal"|"settings", title, current_session_id|null,
           sessions: [Session]}
Session = {session_id, title, cols, rows, pid, cwd|null, tty, alt_screen: bool,
           password_mode: bool}
```

`frame` is in points, measured as AppKit does from the bottom left of the main
screen. A tab has one session. The settings tab has none (`current_session_id: null`,
`sessions: []`), and commands run while it is active get `session_id: null`.

### Closing

`tab.close` and `session.close` do what the tab's × does. An idle shell closes at
once. When something else runs there, the tab asks the user, and the response
waits for the answer: `{closed: true}`, or `{closed: false}` if they keep it. One
thing is asked at a time, and another question counts as keeping this one.

With `force: true` the tab closes at once, whatever runs in it.

## Sessions

Every method here takes `session_id`, left out of the tables.

### Reading

| Method | Params | Result |
|---|---|---|
| `session.get` | – | `Session` |
| `session.get_screen` | `first_line?, count?` | `ScreenContents`; the visible screen when `first_line` is left out |
| `session.get_line_info` | – | `{scrollback_lines, rows, cols, first_visible_line}` |
| `session.resolve_line` | `ref` | `{ambiguous, matches: [Line]}`, for a [line reference](#line-references) |
| `session.get_prompt` | – | `Prompt` |
| `session.get_selection` | – | `{text}` |
| `session.get_variable` | `name` | `{value}`; `null` for a name that isn't set |
| `session.complete_shell` | `line?, cursor?, timeout_ms?` | [Shell candidates](#shell-candidates) |

```
ScreenContents = {cols, rows, cursor: {x, y}, first_line, alt_screen,
                  lines: [Line & {hard_eol: bool, password: bool}]}
Line   = {line, rel, id|null, landed_ms|null, text}
Prompt = {state: "editing"|"running"|"finished"|"unknown",
          command|null, cwd|null, exit_status|null, prompt_line|null}
```

Line numbers are absolute: `0` is the oldest line of the scrollback, and the
screen starts at `first_visible_line`. A full-width character appears once in
`text`.

`password: true` marks the line of a password prompt that is being answered.
Don't send its text anywhere.

`Prompt` needs the shell integration. Without it, `state` is `"unknown"`.

The variables are `session.id`, `session.name`, `session.cols`,
`session.rows`, `session.pid`, `session.tty`, `session.path` (the folder),
`session.hostname`, `session.username`, `session.lastCommand`,
`session.jobName`, and any `user.*`.

### Acting

| Method | Params | Effect |
|---|---|---|
| `session.send_text` | `text, as_user?: bool = false` | Writes `text` to the pty as if typed. Refused with `unsupported` while a password is being asked for, unless `as_user` is set. With `as_user: false` the [setenvvar store](#setenvvar-store) doesn't apply to the command. |
| `session.inject` | `data` | Shows `data` as if the program had printed it |
| `session.activate` | – | Selects its tab |
| `session.close` | `force?: bool = false` | Closes its tab and returns `{closed: bool}`. See [closing](#closing). |
| `session.set_variable` | `name, value` | Sets a `user.*` variable; others are read-only |
| `session.env.set` | `name, value` | Puts a variable in the setenvvar store |
| `session.env.unset` | `name` | Removes it |
| `session.env.list` | – | Returns `{names: [str]}`. Values are never returned. |

### Line references

- **`rel`** counts from the cursor: its line is 0, the ones above are -1, -2
  and so on, into the scrollback. Agentic helpers get these from users:
  `why did -3 fail?`
- **`id`** is a UUIDv7, made when the line first got content, from that moment
  in Unix milliseconds and random bits. With it you can find the line again
  after more output. `landed_ms` is that moment.

`session.resolve_line` takes either as `ref`: `"0"`, `"-3"` or a UUID.

### setenvvar store

Each session has a private store of environment variables, in
`$ZENTERU_SESSION_DIR/env` (directory 0700, file 0600, deleted with the
session). The shell integration sources it just before each command line and
unsets the names before the next prompt. So the variables apply to every
command the *user* sends, and are never in the shell's environment at the
prompt, in its history, or in a command sent by a plugin.

To leave plugins' commands out, zenteru touches
`$ZENTERU_SESSION_DIR/skip-env-once` before it writes text with
`as_user: false`, and the shell integration consumes the file.

## Subscriptions

| Method | Params | Result |
|---|---|---|
| `notify.subscribe` | `{kind, session_id?}` | `{subscription}` |
| `notify.unsubscribe` | `{subscription}` | `{}` |

| Kind | The event's `data` |
|---|---|
| `new_session` | `{session_id, tab_id, window_id}` |
| `terminate_session` | `{session_id}` |
| `screen_update` | `{session_id}`, at most 30 times a second. Fetch the screen with `session.get_screen`. |
| `prompt` | `{session_id, state, command\|null, exit_status\|null, cwd\|null}` |
| `keystroke` | `{session_id, characters, modifiers, key_code}`. `characters` is what was sent to the program, escape sequences included. `modifiers` has any of `"control"`, `"option"`, `"command"`, `"shift"`, `"function"` and `"numpad"`. `key_code` is the macOS virtual key code, or `null` for text that no key press typed, such as a paste (`0` is the A key). Never sent while a password is being asked for. |
| `focus` | `{tab_id, session_id, active: true}` when a tab is selected; `{window_id, active}` when a window gains or loses focus |
| `layout` | `{}`: any change of windows, tabs or a session's title. Several changes may arrive as one event. |
| `variable` | `{session_id, name, value}` |
| `password_mode` | `{session_id, active: bool}` |
| `panel` | [Panel events](#panel-events) |

The response to `notify.subscribe` may arrive after the first event of its
subscription. Keep events with a number you don't know yet.

## Registrations

| Method | Params | Result |
|---|---|---|
| `rpc.register` | `{handler, kind, timeout_ms?, …}` | `{}` |
| `rpc.unregister` | `{handler}` | `{}` |
| `rpc.call` | `{handler, args}` | The handler's result |

`handler` is a name you choose. It may not start with `zenteru.`, and a second
registration of the same name replaces the first. Registrations end with their
connection.

| Kind | Called when | Time to answer |
|---|---|---|
| [`command`](#command) | The user runs it | 5 s; the answer is ignored |
| [`agent`](#agent) | The user asks an agentic helper | 5 s; the answer is ignored |
| [`drop_handler`](#drop_handler) | Files or images are dropped or pasted | `timeout_ms`, 100 to 15000, by default 5000 |
| [`completion_provider`](#tab-completion-and-ime-providers) | Tab is pressed at the prompt | `timeout_ms`, 50 to 400, by default 400 |
| `function` | Another plugin uses `rpc.call` | 30 s |
| [`title_provider`](#title_provider) | A session's title, folder or program changes | `timeout_ms`, 100 to 15000, by default 5000 |

Answer commands and agent calls at once, and do the work in the background.

### command

```
{handler, kind: "command", title, name?, keybinding?}
```

The command is listed in the palette and the plugins menu as `title`. `name`
finds it in the palette too, and what is typed after the name becomes its
arguments: `deploy staging`. Without a `name`, or with one of zenteru's own
(`new-tab`, `clear`, `settings` and the rest are reserved), it goes by its
handler. `keybinding` is written like `"cmd+shift+e"`.

It is called with `{session_id, window_id, tab_id}`, and from the palette also
`{line, argv, source: "commands"}`: the text after the name, whole and split at
spaces. (Up to 0.1.38, `source` was `"black_magic"`.)

### agent

```
{handler, kind: "agent", title?, priority?: int}
```

An agentic helper. It is called with
`{text, session_id, window_id, tab_id, source}`:

| `source` | When | `text` |
|---|---|---|
| `"commands"` | A palette line matched no command. The helper with the highest `priority` gets it. | The line |
| `"open"` | Left ⌥ + right ⌥. The user's default helper gets it, else the one used last, else the one with the highest `priority`. | `""`: show and focus your interface, ask nothing |

See [Building an agentic helper](AGENTIC_HELPERS.md).

### drop_handler

Called when files or images are dropped on a session, or pasted while the
clipboard holds them and no text:

```
args = {session_id, source: "drop"|"paste", items: [Item]}
Item = {kind: "file", path} | {kind: "data", uti, name, base64}
```

Return `{text}` to have it typed into the session, or `null` to decline. The
next handler is then asked, and after the last one zenteru types the quoted
paths.

The text is typed as keys, so quote paths in a way that leaves no control
character raw: a file can be named `a⏎rm -rf ~⏎`. zenteru and fileholder write
that as `$'a\x0arm -rf ~\x0a'`.

Dropped *text* doesn't come here. It is pasted, in brackets when the program
asked for them.

### title_provider

Gives tabs their titles. It is called for every session when it registers, and
again whenever one of these changes:

```
args = {session_id,
        title,         # the title without a provider
        cwd|null,
        command|null}  # the program in the foreground: "zsh", "vim"
```

Return `{title}`, or `null` to leave it to the next provider and at last to
zenteru. A title set with `tab.set_title` comes first.

A session has one call out at a time, and changes meanwhile are asked about
afterwards. A program counts once it has run for 50 ms. When the provider
unregisters or disconnects, its titles go too.

### rpc.call

Calls a `function` of another plugin and relays its result. It also runs
palette commands: registered ones, with the current window, tab and session
filled in, and zenteru's own as `zenteru.new_tab`, `zenteru.palette` and so on.

## Panels

A panel is a column at the right of a window. A `chat` panel has a transcript
and an input box; a [`scratchpad`](#scratchpads) has text areas.

| Method | Params besides `panel_id` | Effect |
|---|---|---|
| `panel.create` | `title, window_id?, kind?: "chat"\|"scratchpad", modes?: [str], mode?, pads?: [{label, secret?}]` (no `panel_id`) | Returns `{panel_id}`. The panel isn't shown yet. |
| `panel.show`, `panel.hide`, `panel.toggle` | – | `show` puts it in the focused window and moves the keyboard to it |
| `panel.append` | `role: "user"\|"assistant"\|"tool"\|"system", text?, actions?: [{id, label}], blocks?: [Block]` | Adds a message and returns `{message_id}`. The last 2000 are kept. |
| `panel.update` | `message_id, text?, actions?, blocks?` | Changes a message in place, for streaming. `actions: []` removes its buttons. |
| `panel.clear` | – | Empties the transcript |
| `panel.set_status` | `text` | Sets the status line |
| `panel.set_mode` | `mode` | Chooses one of `modes` |
| `panel.set_input` | `text, secret?: bool, pad?: int` | Fills the input box. `secret` shows ● until it is submitted. On a scratchpad it replaces the text of pad `pad` (by default the focused one) and focuses it. |
| `panel.set_width` | `width` | Sets the width in points and returns `{width}`. All panels share it, and it is saved. |
| `panel.destroy` | – | Removes the panel |

A panel belongs to the connection that made it. Its events go to no other, since
what is typed there can be a secret, and other connections get `not_found` for
its id. It goes away with its connection.

### Panel events

Subscribe with `{kind: "panel"}`. Every event has `panel_id` and a `type`:

| `type` | Also has | When |
|---|---|---|
| `input` | `text` | The user pressed Enter in the input box. zenteru doesn't add the text to the transcript; append it yourself if it should show. |
| `action` | `message_id, action_id` | A message's button was clicked |
| `mode` | `mode` | The user switched modes |
| `hidden` | – | The panel was hidden, by the user's × or by `panel.hide` or `panel.toggle`. It still exists: `panel.show` brings it back. |
| `closed` | – | The panel is gone. Create a new one next time. |

### Blocks

`blocks` are drawn below a message's `text`:

```
{type: "text", text, color?: "#rrggbb"|"gradient"|"muted", bold?, italic?}
{type: "code", text}
{type: "image", base64? | path? (absolute), max_width?, max_height? (cells), alt?}
{type: "progress", value: 0..1, label?}
{type: "divider"}
```

macOS decodes the images (PNG, JPEG, GIF, HEIC, TIFF, WebP, PDF and others), up
to 64 MiB and 8192 pixels a side. They are scaled to fit the panel. A block
that can't be read fails the call with `bad_request`.

### Scratchpads

A `scratchpad` has 1 to 4 `pads`, one above the other, by default
`[{label: "plaintext"}, {label: "secrets", secret: true}]`. Each is a text area
with the buttons **append all to terminal** and **append selection to
terminal**.

zenteru handles the buttons itself. The text goes to the command line of the
focused tab as a paste, without Enter. When the program asked for bracketed
paste, control characters other than tab and line breaks are left out. Into a
password field only the first line is typed.

A `secret` pad is drawn as ●, can't be copied, and is never sent to a plugin.
Pads send no events.

## The rest

| Method | Params | Result |
|---|---|---|
| `ui.notify` | `{title, body}` | `{}`: a macOS notification |
| `ui.alert` | `{title, body, buttons?: [str]}` | `{index}`, once the user has answered |
| `app.transient_dir` | – | `{path}`: a private directory (0700) that is removed when zenteru quits |
| `clipboard.get` | – | `{text\|null}` |
| `clipboard.set` | `{text}` | `{}` |

## The command palette

What a user can do with it is in [the guide](GUIDE.md#command-palette). For
plugins it matters that

- a line finds a command by its `name` first, then by its `title`, then by
  letters of the title in order;
- a line that matches nothing goes to the [`agent`](#agent), whole; with no
  agent the palette says so and stays open;
- `info`, `version` and `zenteru` print the splash above the prompt: zenteru
  writes `$ZENTERU_SESSION_DIR/info.ans` and sends `ESC [ 9236 ~`, and the shell
  integration prints the file.

## Password safety

A session is in **password mode** when the tty has echo off and reads whole
lines (sudo, ssh, `read -s`, getpass), or has echo off in raw mode with a
prompt that asks for a secret (gh, npm and similar). The second kind ends when
the cursor leaves that line.

While it is on, no `keystroke` events are sent, `session.send_text` is refused
to plugins, and no completion provider is asked.

What is typed is remembered only as salted 64-bit fingerprints, in memory, to
recognise it in a command line later.

## Packaging a plugin

A plugin is a directory with a `plugin.json`:

```json
{"name": "fileholder", "title": "file holder", "entry": "main.py", "autostart": true}
```

| Where | What |
|---|---|
| `zenteru.app/Contents/Resources/plugins/` | The bundled plugins |
| `~/Library/Application Support/zenteru/plugins/` | The user's. One with the `name` of a bundled plugin isn't started. |
| `~/Library/Application Support/zenteru/Scripts/AutoLaunch/*.py` | iTerm2-style scripts, without a `plugin.json` |

zenteru starts them at launch with Python 3.11 or later, in their own
directory. `"autostart": false` leaves one out. `PYTHONPATH` has the
`zenteru` package and the `iterm2` shim. Output goes to
`~/Library/Logs/zenteru/<name>.log`. Besides the socket and the cookie, they get
`ZENTERU_PLUGIN_DIR` and `ZENTERU_TRANSIENT_DIR`.

## Tab completion and IME providers

Completing is a plugin's business. zenteru only decides who gets the Tab.

### Routing

On Tab or ⇧Tab in a session:

1. On the alternate screen, in password mode, or when the shell integration
   doesn't say that a command line is being edited, the key goes to the program
   (`\t` or `CSI Z`).
2. Otherwise, with no `completion_provider` registered, it goes to the shell.
   This is the default.
3. Otherwise the best provider is called with a `CompletionRequest`. On an
   error, `null` or no answer in time, the key goes to the shell after all.

The best provider is one whose `input_sources` has a prefix of the current
macOS input source, such as `"me.sjun.inputmethod.JISKorean"`. Failing that,
it is one with `"*"`. Among equals the higher `priority` wins.

When a provider matches the input source and the IME is composing, Tab is
offered to the provider *before* the IME, so that one menu can hold both
the IME's suggestions and the shell's. `passthrough` then gives Tab to the IME.
In a password field the IME always keeps Tab.

### Request and response

```
rpc.register {handler, kind: "completion_provider",
              input_sources: [str], priority?: int, timeout_ms?: int}

CompletionRequest = {
  session_id, shift: bool,
  line,             # the command line being edited, without the prompt
  cursor,           # the cursor's place in it, in graphemes
  preedit,          # what the IME is composing ("" if nothing)
  input_source_id,  # such as me.sjun.inputmethod.JISKorean.2Set
  cwd|null, shell|null,
  history: [str]    # up to 50 commands entered at this session's shell, newest last
}

CompletionResponse =
  null | {action: "passthrough"}                 # Tab goes to the shell
| {action: "insert", text, delete_before: int}   # applied at once
| {action: "menu", selected?: int, items: [Item]}

Item = {text,               # what replaces the deleted span
        delete_before: int, # graphemes to delete before the cursor (at most 4096)
        display?: str,      # the label in the menu (default: text)
        annotation?: str,   # a dim note at the right: "dir", "漢字", "english reading"
        source: "shell"|"ime"|"history"|"other",
        score?: number}     # informational: the order of items is the ranking
```

`history` has only what was entered at the session's own shell, and leaves out
lines with control characters.

### Applying an item

zenteru discards what the IME is composing, sends DEL (0x7f) `delete_before`
times, then `text` as typed keys, without paste brackets.

For that reason a `text` with a control character in it is never applied. Such
an item is left out of the menu, and an `insert` of one counts as
`passthrough`. Quote such names for the shell: `$'a\nb'`.

zenteru draws the menu at the cursor. Tab and ↓ go forward, ⇧Tab and ↑ back,
Enter and → accept, and Esc or typing closes it. The typed key then goes where
it would have gone.

### Shell candidates

| Method | Params | Result |
|---|---|---|
| `session.complete_shell` | `{session_id, line?, cursor?, timeout_ms?}` | `{candidates: [{text, description\|null, kind\|null}], prefix}` |

This asks the shell what it would complete, without changing its command line.
`prefix` is the raw word before the cursor, and each `text` the shell-quoted
text that replaces it, so `delete_before` is the number of graphemes in
`prefix`. With `line` and `cursor` it completes that line instead of the one
being edited, as an IME does for another reading of a word.

It needs the shell integration, in zsh or bash 4 and later, and a shell at its
prompt. Otherwise it answers `unsupported` at once and writes nothing to the
pty, because anything but a shell's line editor would take the question as
input. After `timeout_ms` (50 to 5000, by default 800) it also answers
`unsupported`. A reply that comes later is swallowed.

Between zenteru and the shell integration it works like this:

| Direction | Bytes |
|---|---|
| zenteru asks about the shell's own line | `ESC [ 9234 ~` |
| zenteru asks about another line | `ESC [ 9235 ~` base64(before the cursor) `;` base64(after it) `LF` |
| The shell answers | `OSC 1337 ; ZenteruCompletions=` base64(JSON `{prefix, candidates}`) `BEL`, which is never drawn |

### Input methods

An input method can offer its own readings in the same menu. The rules for one
are in the [IME contract](IME_CONTRACT.md).

## Debugging

With `ZENTERU_DEBUG` set, these methods drive zenteru's own keyboard path.
Without it they don't exist. All take an optional `window_id` (by default the
first window) and answer with the window's state.

| Method | Params | Effect |
|---|---|---|
| `debug.state` | `{perf_reset?: bool}` | Nothing but the answer |
| `debug.type` | `{text}` | Types |
| `debug.key` | `{key, mods?}` | Presses a key: `Enter`, `Tab`, `Up`; `mods` like `"ctrl,shift"` |
| `debug.flags` | `{flags}` | Changes the raw modifier flags, for chords |
| `debug.zoom` | – | Zooms the window |
| `debug.pad_append` | `{pad, all?: bool}` | Clicks a scratchpad's append button |

The state has the open palette, notices, questions, the panel, the theme and
the glass. Its `perf` has counters since launch, for measuring the frame loop:

| Counters | What they count |
|---|---|
| `ticks`, `tick_ns` | Passes of the main loop, and the time in them |
| `frames`, `presented` | Frames built, and shown |
| `build_ns`, `render_ns` | Time spent building and rendering them |
| `drawable_ns`, `drawable_max_ns` | The wait for a drawable |
| `insts`, `bytes`, `buffers` | Instances drawn, and their memory |
| `waits`, `wait_ns`, `wait_max_ns` | From a program's output arriving to its frame being committed |
| `glass`, `glass_ns`, `glass_max_ns` | From the same moment to that frame being on screen |

`perf_reset: true` starts the `*_max_ns` over.
[`scripts/vm/perf.py`](../scripts/vm/README.md#measuring-the-frame-loop) turns
two readings into rates.
