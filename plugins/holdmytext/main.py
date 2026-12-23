"""holdmytext — a scratchpad on the right for text you want at hand.

``hold my text`` in the command palette (⌘⇧P) opens or closes a side panel
with two pads:

* **plaintext** (top) — notes, commands, snippets.
* **secrets** (bottom) — shown as ●, never copied with ⌘C/⌘X, never sent
  to plugins (this one included).

Each pad has *append all to terminal* and *append selection to terminal*.
zenteru itself appends the text to the focused tab's command line, as a
paste and without pressing Enter (into a password prompt: the first line,
typed into the hidden field).

The pads are one scratchpad shared by every window: opening it in another
window moves it there with its text. The text lives in zenteru's memory
only and is gone when zenteru quits; closing the panel (×) keeps it.
"""

from __future__ import annotations

import logging
import os
import sys
from typing import Optional

try:
    import zenteru
except ImportError:  # running from a source checkout
    sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "python"))
    import zenteru

from zenteru import Command, CommandInvocation, Connection, Panel

log = logging.getLogger("holdmytext")

PANEL_TITLE = "hold my text"
PADS = [{"label": "plaintext", "secret": False}, {"label": "secrets", "secret": True}]
STATUS = "enter: new line · ⇥: other pad · esc: terminal"


class HoldMyTextPlugin:
    def __init__(self, connection: Connection) -> None:
        self.connection = connection
        self.panel: Optional[Panel] = None
        self.commands = [
            Command("hold my text", self.cmd_open, identifier="holdmytext.open", name="holdmytext"),
        ]

    async def async_register(self) -> None:
        for c in self.commands:
            await c.async_register(self.connection)

    async def _ensure_panel(self, window_id: Optional[str]) -> tuple[Panel, bool]:
        """The scratchpad, created on first use; (panel, newly created)."""
        if self.panel is not None and not self.panel.closed:
            return self.panel, False
        self.panel = await Panel.async_create(
            self.connection, PANEL_TITLE, window_id=window_id, kind="scratchpad", pads=PADS
        )
        await self.panel.async_set_status(STATUS)
        return self.panel, True

    async def cmd_open(self, inv: CommandInvocation) -> None:
        """Show the scratchpad in the invoking window (its × hides it)."""
        panel, _new = await self._ensure_panel(inv.window_id)
        await panel.async_show()


async def main(connection: Connection) -> None:
    plugin = HoldMyTextPlugin(connection)
    await plugin.async_register()
    await connection.async_wait_closed()


if __name__ == "__main__":
    zenteru.run_forever(main)
