# setenvvar: environment variables for one session

Set a variable for one tab, for as long as the tab is open. The commands you
type there get it, and it stays out of your prompt, your history and
everything else.

In the command palette (⌘⇧P):

| Command | What it does |
|---|---|
| `set session env var…` | Opens a side panel that asks for `NAME=value` |
| `unset session env var…` | Shows the session's names as buttons: click one, or type a name |
| `list session env vars` | Shows the names, never the values |

You can write `export NAME=value` too, and put the value in quotes:
`TOKEN="a b"` sets `a b`. A name has letters, digits and `_`, and doesn't start
with a digit or with `ZENTERU_`. An empty line cancels.

## Where a variable applies

| | Sees it |
|---|---|
| Commands you type or paste in that session | yes |
| Your prompt, its hooks, and completion functions | no |
| Shell history (the value is never part of a command line) | no |
| Commands sent by plugins, unless they ask for it with `as_user=True` | no |
| Other tabs and windows | no |

The variables are in a private file of the session, readable only by you and
deleted when the session ends. The shell integration sets them just before each
command line you run, and unsets them before the next prompt. Without the
integration, which loads by itself in zsh and bash, they have no effect.
[How it works](../../docs/PROTOCOL.md#setenvvar-store).

`env` typed at the prompt does show them, because it is a command you typed.

## Privacy

- **The value is visible while you type it**, because the panel's input box is
  an ordinary one. After Enter the panel shows only `NAME=•••`.
- The plugin doesn't log values, and can't read them back: zenteru only gives
  out names. It also removes the value from error messages before showing them.
