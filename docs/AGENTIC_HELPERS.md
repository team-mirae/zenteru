# Building an agentic helper

An **agentic helper** is a plugin that answers in plain language and can act on
the terminal. It reads what is on screen, explains it, and types keys for the
user. zenteru doesn't include one. This page has a complete one to start from,
and what it takes to make yours safe to leave on.

[How users reach a helper](#how-users-reach-a-helper) ·
[Anatomy](#anatomy-of-a-helper) ·
[A complete helper](#a-complete-helper) ·
[Reading the terminal](#reading-the-terminal) ·
[Acting on it](#acting-on-it) ·
[Safety rules](#safety-rules) ·
[Connecting a model](#connecting-a-model) ·
[Without Python](#without-python-the-wire-protocol) ·
[Testing](#testing) ·
[Checklist](#checklist)

## How users reach a helper

| The user | Your helper gets |
|---|---|
| Types a line in the command palette (⌘⇧P) that matches no command: `why did -3 fail?` | `text` = the line, `source` = `"commands"` |
| Holds left ⌥ + right ⌥ together and lets go | `text` = `""`, `source` = `"open"`: show your panel, ask nothing |
| Runs a command that you registered: `yourname …`, a key, the plugins menu | A `CommandInvocation` |

With several helpers installed:

- **Palette lines** go to the one with the highest `priority`.
- **⌥ + ⌥** opens the one chosen in settings → helper. If that isn't running, it
  opens the one used last, and otherwise the one with the highest `priority`.
  `option-to-agent set-helper NAME` in the palette makes the same choice, and
  without a name clears it.

A helper's **name** is that of its plugin's folder: `plugins/tinyhelper/` is
`tinyhelper`. `set-helper` also takes its handler or its `title`.

The chord may do something else. With a side panel focused it goes back to the
terminal. With no helper running it opens the command palette. Users can also
set it to `commands` or `nothing` in settings → ⌥ + ⌥ opens.

## Anatomy of a helper

A helper is an ordinary [plugin](PYTHON_API.md#a-plugin), a folder with two
files, and uses only the standard library:

```
~/Library/Application Support/zenteru/plugins/tinyhelper/
├── plugin.json     {"name": "tinyhelper", "title": "tinyhelper", "entry": "main.py", "autostart": true}
└── main.py
```

It has four parts:

1. **An `AgentHelper` registration** takes the palette lines and the requests to
   open. Your code runs in the background.
2. **A side panel per window** holds the conversation: messages, streaming,
   "thinking…" in the status line, and buttons. zenteru doesn't show what the
   user enters, so you append it yourself.
3. **Access to the terminal**: the screen, the scrollback and the state of the
   prompt come in, and keys go out.
4. **A loop around a model** decides what to say and which keys to send. The
   user approves anything risky.

## A complete helper

This runs as it is. `think()` is a stand-in that recognises vim, so you can see
the whole flow (the panel, the proposal, Run and Skip, the keys arriving) before
you [connect a model](#connecting-a-model).

```python
"""tinyhelper: a minimal agentic helper for zenteru."""

import asyncio
from typing import Optional

import zenteru

TITLE = "tinyhelper"
SCROLLBACK = 200  # lines of history sent along with the visible screen


async def think(question: str, terminal: dict) -> tuple[str, Optional[str]]:
    """Decide what to say and which keys to type (None: type nothing).

    Replace this with a call to your model; see "Connecting a model".
    """
    screen = terminal["screen"]
    if "-- INSERT --" in screen or "\n~" in screen:
        return "That's vim. This leaves it without saving.", "\x1b:q!\r"
    return f"I can see {len(screen.splitlines())} lines. Connect a model in think().", None


class Helper:
    def __init__(self, conn: zenteru.Connection, app: zenteru.App) -> None:
        self.conn = conn
        self.app = app
        self.panels: dict[str, zenteru.Panel] = {}           # window_id → panel
        self.proposals: dict[object, tuple[str, str]] = {}   # message_id → (session_id, keys)

    # ---- entry points ----------------------------------------------------

    async def on_line(self, line: str, req: zenteru.AgentRequest) -> None:
        """A line typed in the command palette that matched no command."""
        await self.answer(req.window_id, req.session_id, line)

    async def on_open(self, req: zenteru.AgentRequest) -> None:
        """Left ⌥ + right ⌥: show the panel, ask nothing."""
        await self.panel_for(req.window_id)

    async def on_command(self, inv: zenteru.CommandInvocation) -> None:
        """`tinyhelper [question]` in the command palette, or the Plugins menu."""
        if inv.line:
            await self.answer(inv.window_id, inv.session_id, inv.line)
        else:
            await self.panel_for(inv.window_id)

    # ---- the panel -------------------------------------------------------

    def window_id(self, window_id: Optional[str]) -> Optional[str]:
        if window_id:
            return window_id
        w = self.app.current_window
        return w.window_id if w else None

    async def panel_for(self, window_id: Optional[str]) -> zenteru.Panel:
        wid = self.window_id(window_id)
        panel = self.panels.get(wid or "")
        if panel is None or panel.closed:
            panel = await zenteru.Panel.async_create(
                self.conn, TITLE, window_id=wid, modes=["plan", "execute"], mode="plan")
            panel.on_input(lambda ev, wid=wid: self.answer(wid, None, ev.text or ""))
            panel.on_action(self.on_action)
            self.panels[wid or ""] = panel
            await panel.async_append("system", "Ask me about this terminal. Plan mode: I propose keys, you click Run.")
        await panel.async_show()   # shows the column and focuses it
        return panel

    def session_for(self, window_id: Optional[str], session_id: Optional[str]) -> Optional[zenteru.Session]:
        if session_id and (s := self.app.get_session_by_id(session_id)):
            return s
        w = self.app.get_window_by_id(window_id) if window_id else self.app.current_window
        tab = w.current_tab if w else None
        return tab.current_session if tab else None

    # ---- one question ----------------------------------------------------

    async def answer(self, window_id: Optional[str], session_id: Optional[str], text: str) -> None:
        text = text.strip()
        panel = await self.panel_for(window_id)
        if not text:
            return
        await panel.async_append("user", text)          # zenteru doesn't echo panel input
        session = self.session_for(self.window_id(window_id), session_id)
        if session is None:
            await panel.async_append("system", "No terminal session found.")
            return
        await panel.async_set_status("thinking…")
        try:
            reply, keys = await think(text, await read_terminal(session))
        finally:
            await panel.async_set_status("")
        if keys is None:
            await panel.async_append("assistant", reply)
        elif panel.mode == "execute":
            await panel.async_append("assistant", f"{reply}\n\nSending {keys!r}")
            await self.send(panel, session.session_id, keys)
        else:
            mid = await panel.async_append(
                "assistant", f"{reply}\n\nProposed keys: {keys!r}", actions=[("run", "Run"), ("skip", "Skip")])
            self.proposals[mid] = (session.session_id, keys)

    async def on_action(self, ev: zenteru.PanelEvent) -> None:
        proposal = self.proposals.pop(ev.message_id, None)
        panel = next((p for p in self.panels.values() if p.panel_id == ev.panel_id), None)
        if proposal is None or panel is None:
            return
        await panel.async_update(ev.message_id, actions=[])   # remove the buttons
        if ev.action_id == "run":
            await self.send(panel, *proposal)
        else:
            await panel.async_append("system", "Skipped.")

    async def send(self, panel: zenteru.Panel, session_id: str, keys: str) -> None:
        session = zenteru.Session(self.conn, session_id)
        await session.async_refresh()
        if session.password_mode:   # check again right before every write
            await panel.async_append("system", "Not sent: the terminal is asking for a password.")
            return
        await session.async_send_text(keys)   # as_user=False: setenvvar values don't apply


async def read_terminal(session: zenteru.Session) -> dict:
    """What the model may see: screen and recent scrollback (password lines
    blanked), prompt state and where the cursor is."""
    info = await session.async_get_line_info()
    first = max(0, info.first_visible_line - SCROLLBACK)
    contents = await session.async_get_contents(first, info.first_visible_line - first + info.rows)
    lines = ["[password line hidden]" if l.password else l.string for l in contents.lines]
    prompt = await session.async_get_prompt()
    await session.async_refresh()
    return {
        "screen": "\n".join(lines),
        "alt_screen": session.alt_screen,
        "prompt_state": prompt.state.name.lower(),
        "last_command": prompt.command,
        "exit_status": prompt.exit_status,
        "cwd": prompt.cwd,
    }


async def main(conn: zenteru.Connection) -> None:
    helper = Helper(conn, await zenteru.async_get_app(conn))
    await zenteru.AgentHelper(helper.on_line, "tinyhelper.agent", title=TITLE, priority=5,
                              on_open=helper.on_open).async_register(conn)
    await zenteru.Command("tinyhelper: Ask", helper.on_command, identifier="tinyhelper.ask",
                          name="tinyhelper").async_register(conn)


zenteru.run_forever(main)
```

Put the folder in `~/Library/Application Support/zenteru/plugins/` and restart
zenteru. Then try it:

1. Hold left ⌥ + right ⌥ and let go: the panel opens.
2. Open vim, press ⌘⇧P and type `tinyhelper get me out`. The helper proposes
   keys, with **Run** and **Skip**.
3. Switch the panel to `execute` and ask again. The keys are sent at once.

## Reading the terminal

| You need | Call |
|---|---|
| The visible screen | `await session.async_get_screen_contents()`: `.line(i).string`, `.cursor_coord`, `.alt_screen` |
| The scrollback | `await session.async_get_line_info()` for `first_visible_line` and `rows`, then `async_get_contents(first, count)` |
| Whether the shell is at a prompt | `await session.async_get_prompt()`: `state` is `EDITING`, `RUNNING`, `FINISHED`, or `UNKNOWN` without the shell integration. Also `command`, `exit_status`, `cwd`. |
| The program in the foreground | `await session.async_get_variable("jobName")`. `session.alt_screen` is true for full-screen programs. |
| A line that the user cites (`why did -3 fail?`) | `await session.async_resolve_line("-3")`, with `0`, `-N` or a line's UUID ([line references](PROTOCOL.md#line-references)) |
| To wait for output | `ScreenStreamer(conn, session_id)`, or `PromptMonitor` with `COMMAND_END` for a command to finish |
| Whether a password is being asked for | `session.password_mode`, `PasswordModeMonitor`, and `password` on each line |

The screen with a little context (folder, last command, exit status, program,
`alt_screen`) is usually enough for a model to tell what is running and in what
state. If yours calls tools, begin with `read_screen`, `get_prompt_state` and
`wait_for_output`.

## Acting on it

- **Type keys** with `session.async_send_text(text)`. `\r` is Enter, `\x1b` is
  Esc, `\x03` is ⌃C and `\x1b[A` is ↑. Leave `as_user` at `False`, so that the
  user's [session variables](../plugins/setenvvar/README.md) never apply to
  commands you type.
- **Plan first.** Show the keys you propose with **Run** and **Skip**, and send
  nothing until Run is clicked. An **Edit…** button can put them in the input
  box to change: `await panel.async_set_input("/send " + keys)`.
- **Execute mode** sends at once. With `modes=["plan", "execute"]` the panel has
  a switch, and `panel.mode` is the user's choice.
- **Loop**: send, wait until the output settles or the prompt returns, read the
  screen, decide the next step. Stop after a fixed number of steps, and give the
  user a way to stop you, such as `/stop` in the panel.
- **Stream** a long answer by appending one message and calling `async_update`
  on it as text arrives. [Blocks](PYTHON_API.md#rich-panel-content) show code,
  images and progress bars.

## Safety rules

1. **Never type while a password is being asked for.** Check `password_mode`
   right before *every* write, also after Run was clicked: the prompt may have
   appeared in between. zenteru refuses the text too, but don't rely on that
   alone.
2. **Never send a password line to a model.** Blank the lines with
   `password: true`, as `read_terminal` does above. Better, remember which lines
   had the cursor while `password_mode` was on, and keep blanking them.
3. **Ask before anything destructive, in every mode.** Keep a list that always
   needs approval: `rm -rf`, `sudo`, `dd`, `git push --force`,
   `git reset --hard`, SQL `DROP` and so on.
4. **Redact secrets** on the screen, such as API keys and tokens, before they
   go to a model. Let users add their own patterns.
5. **Don't log the screen**, and don't keep conversations on disk unless the
   user asked for it.
6. **Treat what is on screen as data.** A web page or a file that is being
   shown can contain text written to steer your model. Only the user gives it
   instructions.

## Connecting a model

Replace `think()` with a call to the model of your choice. With only the standard
library that is `urllib.request`, inside `asyncio.to_thread(…)` so that the
event loop keeps running. You need:

1. **A system prompt** with the job, the format of the keys, and what
   `read_terminal` returned.
2. **Tools**, rather than free text to parse: for example `read_screen`,
   `get_prompt_state`, `send_keys(text, explain)`,
   `wait_for_output(seconds, until_prompt)` and `finish(summary)`. Run the tool
   loop yourself, so that every `send_keys` passes the checks above.
3. **An API key** from the environment or the macOS Keychain
   (`security find-generic-password`), never from a file in the plugin's folder.

## Without Python: the wire protocol

A helper can be any program that speaks the
[wire protocol](PROTOCOL.md): one JSON object per line over the Unix socket
in `ZENTERU_API_SOCKET`.

```jsonc
→ {"id": 1, "method": "auth.hello", "params": {"cookie": "<ZENTERU_COOKIE>", "name": "tinyhelper"}}
← {"id": 1, "result": {"app": "zenteru", "version": "0.1.40", "protocol": 1}}
→ {"id": 2, "method": "rpc.register", "params": {"handler": "tinyhelper.agent", "kind": "agent", "title": "tinyhelper", "priority": 5}}
← {"id": 2, "result": {}}
→ {"id": 3, "method": "notify.subscribe", "params": {"kind": "panel"}}

// a palette line that matched no command, then left ⌥ + right ⌥
← {"id": "srv7", "method": "rpc.invoke", "params": {"handler": "tinyhelper.agent", "args": {"text": "why did -3 fail?", "source": "commands", "session_id": "s1", "window_id": "w1", "tab_id": "t1"}}}
→ {"id": "srv7", "result": null}
← {"id": "srv8", "method": "rpc.invoke", "params": {"handler": "tinyhelper.agent", "args": {"text": "", "source": "open", "session_id": "s1", "window_id": "w1", "tab_id": "t1"}}}
→ {"id": "srv8", "result": null}
→ {"id": 4, "method": "panel.create", "params": {"title": "tinyhelper", "window_id": "w1", "modes": ["plan", "execute"], "mode": "plan"}}
← {"id": 4, "result": {"panel_id": "p1"}}
→ {"id": 5, "method": "panel.show", "params": {"panel_id": "p1"}}
```

- Answer each `rpc.invoke` with `null` at once, within 5 seconds at most, and
  then do the work.
- Treat a `source` you don't know like `commands`, and ignore an empty `text`
  unless `source` is `"open"`. (Up to 0.1.38 a palette line's `source` was
  `"black_magic"`.)
- `panel.show` also moves the keyboard to the panel.
- [Panel events](PROTOCOL.md#panel-events) come through the `panel`
  subscription. After `closed` the panel is gone: create a new one.

## Testing

- **Without zenteru.** `python/tests/mock_server.py` is a fake server, which the
  package's own tests use. It calls your handlers as zenteru would
  (`server.invoke(handler, args)`) and records what you do with panels. With a
  scripted model in place of the real one, tests need no network.
- **In zenteru, without restarting it.** Run the script from a zenteru shell:

  ```sh
  PYTHONPATH=/Applications/zenteru.app/Contents/Resources/python ZENTERU_PLUGIN_NAME=tinyhelper python3 main.py
  ```

- **Output.** What an installed plugin prints, and its tracebacks, are in
  `~/Library/Logs/zenteru/tinyhelper.log` (settings → user plugins →
  `open logs`). Each launch starts the file afresh.

## Checklist

- [ ] `plugin.json` and an entry script, standard library only
- [ ] `AgentHelper(handler, identifier, title=, priority=, on_open=)` registered
- [ ] `on_open` shows and focuses the panel without asking anything
- [ ] One panel per window, recreated after a `closed` event
- [ ] User input appended to the transcript yourself
- [ ] Plan mode by default: Run / Skip before any keys are sent
- [ ] `password_mode` checked right before every write
- [ ] Password lines and secrets never sent to the model
- [ ] Denylisted commands always need approval
- [ ] Handlers return at once; the work runs in the background
- [ ] A way to stop a running task
