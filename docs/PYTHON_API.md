# The Python API

Plugins and scripts talk to zenteru through the `zenteru` package: asyncio,
standard library only, Python 3.11 or later. It comes with the app, so there is
nothing to install.

It is modelled on iTerm2's Python API. A script that says `import iterm2` gets
[a shim](../python/iterm2/README.md) and often runs unchanged.

[A script](#a-script) ·
[A plugin](#a-plugin) ·
[Commands](#commands) ·
[Panels](#panels) ·
[Files and images](#files-and-images) ·
[Tab titles](#tab-titles) ·
[Watching](#watching) ·
[Reference](#reference) ·
[Porting from iTerm2](#porting-from-iterm2) ·
[Details worth knowing](#details-worth-knowing)

## A script

A script runs once, from a zenteru shell:

```python
import zenteru

async def main(connection: zenteru.Connection):
    app = await zenteru.async_get_app(connection)
    session = app.current_window.current_tab.current_session
    await session.async_send_text("echo hello\n")

zenteru.run_until_complete(main)
```

```sh
PYTHONPATH=/Applications/zenteru.app/Contents/Resources/python python3 hello.py
```

It finds zenteru through `ZENTERU_API_SOCKET` and the cookie file beside that
socket. In a process that zenteru didn't start, it looks in the default place.
Before sending the cookie it checks that the server runs as the same user, and
raises `AuthenticationError` if not.

## A plugin

A plugin runs for as long as zenteru does. It is a folder in
`~/Library/Application Support/zenteru/plugins/` with two files. This one is
`hello/`:

`plugin.json`

```json
{"name": "hello", "title": "Hello", "entry": "main.py", "autostart": true}
```

`main.py`

```python
import shlex

import zenteru

async def say_hello(inv: zenteru.CommandInvocation):
    session = await inv.async_get_session()
    panel = await zenteru.Panel.async_create(inv.connection, "Hello", window_id=inv.window_id)
    await panel.async_show()
    name = await panel.async_prompt("What's your name?")   # None if the panel is gone
    if name:
        await panel.async_append("assistant", f"Hello, {name}!")
        if session:   # None when the settings tab is active
            await session.async_send_text(f"echo hello {shlex.quote(name)}\n")

async def main(connection):
    await zenteru.Command("Say hello…", say_hello, identifier="hello.say",
                          name="hello", keybinding="cmd+shift+h").async_register(connection)
    mode = zenteru.PromptMonitor.Mode.COMMAND_END
    async with zenteru.PromptMonitor(connection, None, modes=[mode]) as monitor:   # None: every session
        while True:
            _mode, status = await monitor.async_get()
            if status:
                await zenteru.ui.async_notify(connection, "Command failed", f"exit {status}")

zenteru.run_forever(main)
```

Restart zenteru and press ⌘⇧H, or type `hello` in the command palette. What the
plugin prints, and its tracebacks, go to `~/Library/Logs/zenteru/hello.log`
(settings → user plugins → `open logs`).

`run_forever` returns when zenteru closes the connection or the plugin gets a
signal to stop. It cancels `main` first, so `finally` blocks run.

The bundled plugins are examples too:
[holdmytext](../plugins/holdmytext/main.py) is the shortest,
[fileholder](../plugins/fileholder/main.py) handles drops, and
[setenvvar](../plugins/setenvvar/main.py) asks for input in a panel.

## Commands

```python
zenteru.Command(title, handler, identifier=, name=, keybinding=, timeout_ms=)
```

A command is in the palette and the plugins menu under its `title`. `name` is a
short name for the palette, where arguments can follow it: with
`name="deploy"`, `deploy staging` calls the handler with `inv.line` set to
`"staging"` and `inv.argv` to `["staging"]`.

The handler also gets `inv.session_id`, `inv.window_id`, `inv.tab_id` and
`inv.from_palette`. It runs in the background, so it can take its time and wait
for the user.

An `AgentHelper` gets the palette lines that match no command. See
[Building an agentic helper](AGENTIC_HELPERS.md).

## Panels

A panel is a column at the right of a window, with a transcript, buttons and an
input box.

```python
panel = await zenteru.Panel.async_create(connection, "My plugin", modes=["plan", "execute"], mode="plan")
await panel.async_show()                                  # also moves the keyboard there

mid = await panel.async_append("assistant", "Delete it?", actions=[("yes", "Delete"), ("no", "Keep")])
await panel.async_update(mid, text="Deleted.", actions=[])   # change a message in place

answer = await panel.async_prompt("Which branch?")        # the next line entered
await panel.async_set_input("draft", secret=False)        # fill the input box; secret=True shows ●

panel.on_input(callback)                                  # or on_action, on_mode, on_closed
async for event in panel.events(): ...                    # or all of them in one place
```

- **Input isn't shown by itself.** zenteru doesn't add what the user enters to
  the transcript. Append what should be seen.
- **`hidden` is not `closed`.** The × hides a panel: `panel.on("hidden", callback)`
  hears of it, and `async_show()` brings it back. After `closed` it is gone, and
  you create a new one.
- **`kind="scratchpad"`** makes a panel of text areas instead, for text that
  the user keeps at hand. Plugins never see what is in a secret one.
  [More](PROTOCOL.md#scratchpads)

### Rich panel content

Messages can have `blocks` below their text:

```python
from zenteru import blocks as B

mid = await panel.async_append("system", blocks=[
    B.Text("cat.png", bold=True, color="gradient"),
    B.Image.from_path("/Users/me/cat.png", max_width=40, alt="a cat"),
    B.Text("1280×960 · 412 KB", color="muted"),
    B.Divider(),
    B.Code("print('hello')"),
    B.Progress(0.42, "uploading"),
])
await panel.async_update(mid, blocks=[B.Progress(1.0, "done")])   # replaces them
```

`B.Image.from_bytes(data)` sends the image itself. An image's largest size is in
cells. A colour is `"#rrggbb"`, `"gradient"` (the theme's accent) or `"muted"`.

## Files and images

A `DropHandler` is asked when something is dropped on a session, or pasted while
the clipboard holds a file or an image:

```python
async def on_drop(event: zenteru.DropEvent):
    for item in event.items:
        if item.kind == "data" and item.uti == "public.png":
            return shlex.quote(save(item.data)) + " "   # typed into the session
    return None                                         # not ours: ask the next handler

await zenteru.DropHandler(on_drop, "myplugin.drop").async_register(connection)
```

It has `timeout_ms` to answer, 5 seconds unless you say otherwise. For files that
should go when zenteru does, use the directory from
`await zenteru.async_transient_dir(connection)`.

## Tab titles

A `TitleProvider` names the tabs:

```python
async def title(req: zenteru.TitleRequest):
    folder = (req.cwd or "").rsplit("/", 1)[-1]
    return f"{req.command} · {folder}"   # None: leave it to zenteru

await zenteru.TitleProvider(title, "myplugin.title", "Command · folder").async_register(connection)
```

It is called for every session, and again when a session's own title
(`req.title`), folder or foreground program changes. A title set with
`tab.async_set_title` comes first.

## Watching

Monitors are used with `async with`, and `async_get()` waits for the next event:

| Monitor | Reports |
|---|---|
| `ScreenStreamer(conn, session_id)` | The screen, when it changes |
| `PromptMonitor(conn, session_id, modes=)` | Prompts; with `modes` also `COMMAND_START` and `COMMAND_END` |
| `KeystrokeMonitor(conn, session=None)` | What is typed, never passwords: `characters`, `modifiers` and `keycode`, which is `None` for a paste |
| `PasswordModeMonitor(conn, session=None)` | A password being asked for |
| `FocusMonitor(conn)` | Focus, with `async_get_next_update()` |
| `NewSessionMonitor`, `SessionTerminationMonitor`, `LayoutChangeMonitor` | Sessions, tabs and windows |
| `VariableMonitor(conn, VariableScopes.SESSION, name, session_id)` | A session's variable |

`EachSessionOnceMonitor.async_foreach_session_create_task(app, fn)` runs `fn`
for every session, those opened later included.

## Reference

| Object | What it has |
|---|---|
| `Connection` | `async_create(socket_path=, cookie=, name=)`, `async_call(method, params)` for any [method of the protocol](PROTOCOL.md), `async_subscribe(kind, callback, session_id=)`, `async_close()`, `async_wait_closed()` |
| `App`, from `async_get_app(conn)` | `windows`, `current_window`, `all_sessions`, `get_session_by_id`, `get_tab_by_id`, `get_window_by_id`, `get_window_for_tab`, `async_refresh()`. It follows changes by itself, and its objects stay the same ones. |
| `Window` | `window_id`, `frame`, `tabs`, `current_tab`, `async_activate()`, `async_create_tab(command=, cwd=, index=)`, `async_close(force=False)`, `Window.async_create(conn, command=, cwd=)` |
| `Tab` | `tab_id`, `title`, `sessions`, `current_session`, `window`, `async_activate()`, `async_set_title(title or None)`, `async_move(index, window=)` (a `Window`, or `"new"`), `async_close(force=False)` |
| `Session`: about it | `session_id`, `title`, `cols`, `rows`, `pid`, `cwd`, `tty`, `alt_screen`, `password_mode`, `async_refresh()` |
| `Session`: reading | `async_get_screen_contents()`, `async_get_contents(first, count)`, `async_get_line_info()`, `async_resolve_line(ref)`, `async_get_selection_text()`, `async_get_prompt()`, `async_get_variable(name)` |
| `Session`: acting | `async_send_text(text, as_user=False)`, `async_inject(data)`, `async_set_variable(name, value)`, `async_activate()`, `async_close(force=False)` |
| `Session.env` | `async_set(name, value)`, `async_unset(name)`, `async_list()` (names only): [variables for one session](../plugins/setenvvar/README.md) |
| `ScreenContents` | `number_of_lines`, `line(i)` with `.string`, `.hard_eol` and `.password`, `cursor_coord`, `first_line`, `string` |
| `Panel` | `async_create(conn, title, window_id=, modes=, mode=, kind=, pads=)`, `async_show`, `async_hide`, `async_toggle`, `async_append(role, text, actions=, blocks=)`, `async_update(id, text=, actions=, blocks=)`, `async_clear`, `async_set_status`, `async_set_mode`, `async_set_input(text, secret=, pad=)`, `async_set_width(points)`, `async_prompt(question, actions=)`, `async_wait_event(types)`, `events()`, `on(type, callback)`, `async_destroy` |
| `zenteru.ui` | `async_notify(conn, title, body)`; `async_alert(conn, title, body, buttons)`, which returns the button's index |
| `zenteru.clipboard` | `async_get_text(conn)`, `async_set_text(conn, text)` |
| Functions for other plugins | `@zenteru.RPC` with `Reference("path?")` as a parameter's default, then `await fn.async_register(conn)`. Called with `async_invoke_function(conn, name, args)`. |
| Errors | `RPCError` (`code`, `message`), `AuthenticationError`, `ConnectionClosed`, `UnsupportedError` |

## Porting from iTerm2

Try a script unchanged first. To go native, replace `iterm2` with `zenteru`.
`run_until_complete`, `run_forever`, `async_get_app`,
`app.current_terminal_window`, `async_send_text`, `async_get_screen_contents`,
`@RPC`, `Reference` and the monitors keep their names. The rest:

| iTerm2 | zenteru |
|---|---|
| `window.async_create_tab(profile=…)` | `window.async_create_tab(command=…, cwd=…)` |
| `session.async_split_pane()` | `window.async_create_tab()`: there are no split panes |
| `session.async_set_name(name)` | `tab.async_set_title(name)` |
| `session.async_get_variable("path")` | The same; the protocol calls it `session.path` |
| `Alert(…).async_run()`, 1000 + index | `zenteru.ui.async_alert(…)`, the index itself |
| `TextInputAlert` | `panel.async_prompt(question)` |
| `ContextMenuProviderRPC`, scripts bound to keys | `zenteru.Command(title, handler, keybinding=…)` |
| `StatusBarComponent` | `zenteru.Panel`, which has a status line |
| `@TitleProviderRPC` | `zenteru.TitleProvider(handler, identifier, name)`, for every session: there are no profiles to choose it in |
| `ITERM_SESSION_ID` | `ZENTERU_SESSION_ID` |
| Profiles, colours, arrangements, broadcast, tmux | Not available |

## Details worth knowing

- **`async_send_text` types as a plugin.** Session variables don't apply to the
  command unless you pass `as_user=True`. While a password is being asked for,
  zenteru refuses the text with `RPCError` `unsupported`.
- **Closing asks**, as in iTerm2. While something runs in the tab,
  `tab.async_close()` and `session.async_close()` ask the user, wait for the
  answer and return whether it closed. `force=True` closes it at once.
  `window.async_close()` goes tab by tab, and stops at the first one kept.
- **A variable that isn't set** is `None`.
- **Focus updates** say what changed: `active_session_changed`,
  `selected_tab_changed`, `window_changed` or `application_active`.
- **A plugin's name** is its folder's, or a script's file name, unless
  `ZENTERU_PLUGIN_NAME` is set.
- **Images arrive inline** as base64, so a pasted screenshot is one long line.
  The client takes lines up to 512 MiB.
