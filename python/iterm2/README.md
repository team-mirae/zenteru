# The iTerm2 shim

In a script that zenteru runs, `import iterm2` gives you this package: iTerm2's
Python API on top of zenteru's [own](../../docs/PYTHON_API.md). Many scripts
run unchanged.

- **To start a script with zenteru**, put it in
  `~/Library/Application Support/zenteru/Scripts/AutoLaunch/`.
- **To run it by hand**, in a zenteru shell:

  ```sh
  PYTHONPATH=/Applications/zenteru.app/Contents/Resources/python python3 script.py
  ```

## What works

**The same as in iTerm2**

| Area | API |
|---|---|
| Running | `run_until_complete`, `run_forever`, `Connection.async_create` |
| App | `async_get_app`; `App.windows`, `terminal_windows`, `current_terminal_window`, `get_session_by_id`, `get_tab_by_id`, `get_window_by_id`, `get_window_for_tab`. It updates itself. |
| Window | `Window.async_create`, `async_create_tab` (profiles are ignored), `async_activate`, `tabs`, `current_tab` |
| Tab | `sessions`, `current_session`, `async_activate`, `async_select`, `async_close`, `async_set_title`, `async_move` |
| Session | `async_send_text`, `async_inject`, `async_get_screen_contents`, `async_get_contents`, `async_get_line_info`, `async_get_selection_text`, `async_get_variable`, `async_set_variable`, `async_activate`, `async_close`, `grid_size`, `name` |
| Prompt | `async_get_last_prompt`, `Prompt` (with zenteru's shell integration) |
| Monitors | `ScreenStreamer`, `KeystrokeMonitor`, `PromptMonitor`, `NewSessionMonitor`, `SessionTerminationMonitor`, `LayoutChangeMonitor`, `FocusMonitor`, `VariableMonitor` (session scope), `EachSessionOnceMonitor` |
| Functions | `@iterm2.RPC` and `Reference`, which other plugins call with `rpc.call` |
| Dialogs | `Alert` (returns 1000 + the button's index) |

**Different**

| API | What happens in zenteru |
|---|---|
| `Session.async_split_pane` | There are no split panes: it opens a new tab in the same window and returns its session |
| `Session.async_set_name` | Sets the tab's title, since a tab has one session |
| `Tab.async_close`, `Session.async_close` | Without `force`, ask only while something runs there. If the user keeps the tab they return `False` instead of raising. |
| `Window.async_close` | Closes the window's tabs one by one, and stops at the first one the user keeps |
| `TitleProviderRPC` | Names every tab as soon as it registers: there are no profiles to choose it in |
| `TextInputAlert` | Asks in a temporary side panel |
| `PolyModalAlert` | Shows the buttons only, without checkboxes, combo boxes or text fields |
| `Transaction` | Does nothing |

**Accepted, without effect.** Each is logged once as unsupported.

| API | Instead |
|---|---|
| `StatusBarComponent`, `StatusBarRPC`, knobs | `zenteru.Panel`, or `zenteru.ui.async_notify` |
| `ContextMenuProviderRPC` | `zenteru.Command` |
| `Profile`, `LocalWriteOnlyProfile`, `async_set_profile_properties`, `async_get_profile`, `Color` | – |
| `KeystrokeFilter` (keys still reach the session) | – |
| `CustomControlSequenceMonitor` | – |
| Variables of the app, a window or a tab; `App.async_get_theme`; `Window.async_set_title`, `async_set_frame`; `Session.async_set_grid_size`, `async_restart` (all return `None` or `[]`) | – |

**Missing.** `async_run_tmux_command` raises `UnsupportedError`. Arrangements,
broadcast domains, hotkey windows, preferences, colour presets, `MainMenu`,
`Selection` objects and the legacy `Registration` API raise `AttributeError`.

## Porting a script

1. **Run it unchanged**, and look for "unsupported" in its output. For a script
   in AutoLaunch that is in `~/Library/Logs/zenteru/`.
2. **Session ids.** `ITERM_SESSION_ID` doesn't exist. Use `ZENTERU_SESSION_ID`
   (such as `s3`), which `app.get_session_by_id` takes as it is.
3. **Prompts.** `PromptMonitor` reports only `PROMPT` unless you pass `modes`,
   as in iTerm2.
4. **Variables.** iTerm2's names (`path`, `jobName`, `columns`, `autoName`,
   `user.*`) are translated. Only `user.*` can be set, and a missing one is
   `None`.
5. **Sending text.** `async_send_text` types as a plugin, so
   [session variables](../../plugins/setenvvar/README.md) don't apply to the
   command. Pass `as_user=True` if they should.

Then change `import iterm2` to `import zenteru`. Most names are the same, and
you gain `Panel`, `Command`, `DropHandler`, `TitleProvider`,
`PasswordModeMonitor` and `session.env`. The [table of equivalents](../../docs/PYTHON_API.md#porting-from-iterm2)
has the rest.
