//! The command palette: ⌘⇧P, the header's `commands` button, the plugins
//! menu, or left ⌘ + right ⌘. Type to narrow the list; Enter runs the
//! highlighted command.
//!
//! A line is a command and, for the few that take them, its arguments
//! (`volume 40`, `command-chord off`). Enter routes it:
//!   1. the highlighted command (built-in, or a plugin's) → run it
//!   2. nothing matches → the agentic helper, if a plugin registered one
//!      (`rpc.register kind:"agent"`), gets the whole line
//!   3. no helper → "no command matches"; the palette stays open.

use zenteru_term::input::{Key, Mods};
use zenteru_term::json::Json;

use crate::app::{App, Palette};

/// zenteru's own command names, every one of them: no plugin may claim
/// them.
fn reserved(name: &str) -> bool {
    crate::app::BUILTIN_COMMANDS.iter().any(|(_, _, n, _)| *n == name)
}

/// The name a plugin's command goes by in the palette: the `name` it
/// registered (else its handler), lower-cased; its handler when that name
/// is one of zenteru's own.
fn plugin_command_name(given: Option<&str>, handler: &str) -> String {
    let name = given.unwrap_or(handler).to_lowercase();
    if reserved(&name) { handler.to_lowercase() } else { name }
}

#[derive(Clone, Debug)]
pub struct Cmd {
    pub handler: String,
    pub title: String,
    /// A short name that finds it too, and that arguments follow:
    /// `volume 40`, `deploy staging`.
    pub name: String,
    /// Its shortcut as shown beside it (`⌘T`); empty: none.
    pub keys: String,
    pub builtin: bool,
}

/// A plugin's `keybinding` (`cmd+shift+k`) as it is shown: `⇧⌘K`.
pub fn shortcut_label(kb: &str) -> String {
    let kb = kb.to_lowercase();
    let parts: Vec<&str> = kb.split('+').map(str::trim).filter(|p| !p.is_empty()).collect();
    let Some((key, mods)) = parts.split_last() else { return String::new() };
    let has = |names: &[&str]| mods.iter().any(|m| names.contains(m));
    let mut out = String::new();
    // The order macOS menus use.
    for (names, sym) in [(&["ctrl", "control"][..], '⌃'), (&["alt", "opt", "option"][..], '⌥'), (&["shift"][..], '⇧'), (&["cmd", "command"][..], '⌘')] {
        if has(names) {
            out.push(sym);
        }
    }
    out.push_str(&key.to_uppercase());
    out
}

impl App {
    /// Every command: built-ins, then the ones plugins registered.
    pub fn all_commands(&self) -> Vec<Cmd> {
        let mut out: Vec<Cmd> = crate::app::BUILTIN_COMMANDS
            .iter()
            .map(|(h, t, n, k)| Cmd { handler: h.to_string(), title: t.to_string(), name: n.to_string(), keys: k.to_string(), builtin: true })
            .collect();
        if let Some(api) = &self.api {
            for r in api.registrations("command") {
                let title = r.params.get("title").as_str().unwrap_or(&r.handler).to_string();
                let name = plugin_command_name(r.params.get("name").as_str(), &r.handler);
                let keys = r.params.get("keybinding").as_str().map(shortcut_label).unwrap_or_default();
                out.push(Cmd { handler: r.handler.clone(), title, name, keys, builtin: false });
            }
        }
        out
    }

    /// Open the palette, unless a password is being typed (it would take
    /// the keys). False when it didn't open.
    pub fn open_commands(&mut self, wid: &str) -> bool {
        let sid = self.win(wid).and_then(|w| w.active_session()).map(String::from);
        if sid.and_then(|sid| self.sessions.get(&sid)).is_some_and(|s| s.pwd.active) {
            return false;
        }
        let Some(w) = self.win(wid) else { return false };
        w.palette = Some(Palette::default());
        w.dirty = true;
        true
    }

    /// The `commands` button and the ⌘ chords: open the palette, or close
    /// it when it is open.
    pub fn toggle_commands(&mut self, wid: &str) {
        let Some(w) = self.win(wid) else { return };
        if w.palette.is_some() {
            w.palette = None;
            w.dirty = true;
        } else {
            self.open_commands(wid);
        }
    }

    /// A click on a row of the palette: run that command.
    pub fn commands_click(&mut self, wid: &str, index: usize) {
        let Some(text) = self.win(wid).and_then(|w| w.palette.as_ref()).map(|p| p.text.clone()) else { return };
        let Some(cmd) = self.command_items(&text).get(index).cloned() else { return };
        if self.run_command_line(wid, &text, Some(cmd)) {
            if let Some(w) = self.win(wid) {
                w.palette = None;
                w.dirty = true;
            }
        }
    }

    /// Text typed into the palette.
    pub fn commands_text(&mut self, wid: &str, text: &str) {
        let Some(w) = self.win(wid) else { return };
        let Some(p) = &mut w.palette else { return };
        p.preedit.clear();
        p.text.push_str(&text.replace(['\n', '\r'], ""));
        p.selected = 0;
        p.message = None;
        w.dirty = true;
    }

    /// Commands for what's typed, best first; all of them for nothing.
    pub fn command_items(&self, text: &str) -> Vec<Cmd> {
        rank(self.all_commands(), text)
    }

    /// Run a line (Enter), on `picked` when a row was highlighted. Returns
    /// true if the palette should close.
    pub fn run_command_line(&mut self, wid: &str, line: &str, picked: Option<Cmd>) -> bool {
        let line = line.trim();
        let tok = line.split_whitespace().next().unwrap_or("");
        let tok_l = tok.to_lowercase();
        let cmd = picked.or_else(|| {
            if line.is_empty() {
                return None;
            }
            self.all_commands().into_iter().find(|c| c.name == tok_l || c.handler.to_lowercase() == tok_l || c.title.to_lowercase() == line.to_lowercase())
        });
        if let Some(c) = cmd {
            let rest = args_for(&c, line);
            if c.builtin {
                let b = c.handler.trim_start_matches("zenteru.").to_string();
                if matches!(b.as_str(), "music" | "music_focus" | "play" | "pause" | "mute" | "unmute" | "volume") {
                    // These take arguments: `volume 40`, `music pause`.
                    self.music(wid, &b, rest);
                } else if b == "command_chord" || b == "option_to_agent" {
                    // A switch without on / off: say so under the field and
                    // keep the palette open to fix the line.
                    let r = if b == "command_chord" { self.set_cmd_chord(wid, rest) } else { self.set_opt_chord(wid, rest) };
                    if let Err(msg) = r {
                        if let Some(w) = self.win(wid) {
                            if let Some(p) = &mut w.palette {
                                p.message = Some(msg);
                            }
                            w.dirty = true;
                        }
                        return false;
                    }
                } else {
                    // The palette is gone by the time a command that looks
                    // at the window (settings, a new tab) runs.
                    if let Some(w) = self.win(wid) {
                        w.palette = None;
                    }
                    self.builtin(wid, &b);
                }
            } else {
                self.invoke_command_with(wid, &c.handler, Some(rest));
            }
            return true;
        }
        if line.is_empty() {
            return true;
        }
        // No command: hand the whole line to an agentic helper, if any.
        if let Some(reg) = self.top_agent() {
            let w = self.win(wid);
            let tid = w.as_ref().and_then(|w| w.tabs.get(w.active)).map(|t| t.id.clone());
            let sid = w.and_then(|w| w.active_session()).map(String::from);
            // `black_magic` is the palette's name on the wire (docs/PROTOCOL.md).
            let args = Json::obj().with("text", line).with("window_id", wid).with("tab_id", tid).with("session_id", sid).with("source", "black_magic");
            self.note_agent_used(&reg);
            self.call_handler(&reg, args);
            return true;
        }
        if let Some(w) = self.win(wid) {
            if let Some(p) = &mut w.palette {
                p.message = Some(format!("no command matches {line} · pick one from the list"));
            }
            w.dirty = true;
        }
        false
    }

    /// Keys while the palette is open.
    pub fn commands_key(&mut self, wid: &str, key: &Key, mods: Mods) -> bool {
        let text = match self.win(wid).and_then(|w| w.palette.as_ref()) {
            Some(p) => p.text.clone(),
            None => return true,
        };
        let items = self.command_items(&text);
        let Some(w) = self.win(wid) else { return true };
        let Some(p) = &mut w.palette else { return true };
        w.dirty = true;
        match key {
            Key::Escape => w.palette = None,
            Key::Up => p.selected = p.selected.saturating_sub(1),
            Key::Down => p.selected = (p.selected + 1).min(items.len().saturating_sub(1)),
            Key::Tab => {
                // Put the command's name in the field, ready for arguments.
                if let Some(c) = items.get(p.selected) {
                    let rest = args_for(c, &p.text).to_string();
                    p.text = format!("{} {rest}", c.name).trim_end().to_string() + " ";
                    p.selected = 0;
                    p.message = None;
                }
            }
            Key::Backspace => {
                if p.text.is_empty() {
                    w.palette = None;
                } else if mods.alt || mods.cmd {
                    let n = p.text.trim_end().rfind(char::is_whitespace).map_or(0, |i| i + 1);
                    p.text.truncate(if mods.cmd { 0 } else { n });
                } else {
                    p.text.pop();
                }
                if let Some(p) = &mut w.palette {
                    p.selected = 0;
                    p.message = None;
                }
            }
            Key::Enter => {
                let picked = items.get(p.selected.min(items.len().saturating_sub(1))).cloned();
                let line = p.text.clone();
                if self.run_command_line(wid, &line, picked) {
                    if let Some(w) = self.win(wid) {
                        w.palette = None;
                        w.dirty = true;
                    }
                }
            }
            Key::Text(t) if mods.ctrl && (t == "u" || t == "U") => {
                p.text.clear();
                p.selected = 0;
                p.message = None;
            }
            Key::Text(t) if mods.ctrl && (t == "c" || t == "C") => w.palette = None,
            Key::Text(_) if mods.ctrl || mods.cmd => {}
            Key::Text(_) => return false,
            _ => {}
        }
        true
    }
}

/// `all` narrowed to what `text` finds, best first: a command's name (or
/// the start of it), then its title, then letters of its title in order.
pub fn rank(all: Vec<Cmd>, text: &str) -> Vec<Cmd> {
    let tl = text.trim().to_lowercase();
    let first = tl.split_whitespace().next().unwrap_or("").to_string();
    let mut scored: Vec<(i32, Cmd)> = all
        .into_iter()
        .filter_map(|c| {
            if tl.is_empty() {
                return Some((0, c));
            }
            let title = c.title.to_lowercase();
            if c.name == first {
                return Some((300, c));
            }
            if c.name.starts_with(&first) {
                return Some((200, c));
            }
            if let Some(at) = title.find(&tl) {
                return Some((150 - at as i32, c));
            }
            let mut it = title.chars();
            tl.chars().all(|ch| it.any(|x| x == ch)).then_some((1, c))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0));
    scored.into_iter().map(|(_, c)| c).collect()
}

/// The arguments in `line` for `cmd`: what follows the first word when
/// that word is the command's name or the start of it (`vol 40`). A line
/// that found the command by its title has none.
pub fn args_for<'a>(cmd: &Cmd, line: &'a str) -> &'a str {
    let line = line.trim();
    let (tok, rest) = line.split_once(char::is_whitespace).map_or((line, ""), |(a, b)| (a, b.trim()));
    let tok = tok.to_lowercase();
    if !tok.is_empty() && (cmd.name.starts_with(&tok) || cmd.handler.to_lowercase() == tok) { rest } else { "" }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmds() -> Vec<Cmd> {
        crate::app::BUILTIN_COMMANDS.iter().map(|(h, t, n, k)| Cmd { handler: h.to_string(), title: t.to_string(), name: n.to_string(), keys: k.to_string(), builtin: true }).collect()
    }

    fn titles(text: &str) -> Vec<String> {
        rank(cmds(), text).into_iter().map(|c| c.title).collect()
    }

    #[test]
    fn nothing_typed_lists_everything_in_order() {
        let all = titles("");
        assert_eq!(all.len(), crate::app::BUILTIN_COMMANDS.len());
        assert_eq!(all[0], "new tab");
    }

    #[test]
    fn titles_and_names_both_find_a_command() {
        assert_eq!(titles("tab"), ["new tab", "next tab", "close tab", "previous tab"]);
        // (A fourth, looser match follows: letters of a long title, in order.)
        assert_eq!(titles("text")[..3], ["reset text size", "bigger text", "smaller text"]);
        assert_eq!(titles("vol 40")[0], "music: volume up | down | min | max | 0–100 | 0.00–1.00");
        assert_eq!(titles("new-w"), ["new window"]);
        assert!(titles("no such thing at all").is_empty());
    }

    #[test]
    fn arguments_follow_a_name_not_a_title() {
        let all = cmds();
        let by = |name: &str| all.iter().find(|c| c.name == name).unwrap().clone();
        assert_eq!(args_for(&by("volume"), "volume 40"), "40");
        assert_eq!(args_for(&by("volume"), "  vol  up "), "up");
        assert_eq!(args_for(&by("command-chord"), "command-chord off"), "off");
        assert_eq!(args_for(&by("option-to-agent"), "option-to-agent set-helper claude"), "set-helper claude");
        // Found by its title: the rest of the title is not an argument.
        assert_eq!(args_for(&by("reset-font"), "text size"), "");
        assert_eq!(args_for(&by("new-tab"), ""), "");
    }

    #[test]
    fn no_plugin_takes_a_built_in_name() {
        for (_, _, name, _) in crate::app::BUILTIN_COMMANDS {
            assert!(reserved(name), "{name}");
            assert_eq!(plugin_command_name(Some(name), "x.cmd"), "x.cmd", "{name}");
        }
        assert_eq!(plugin_command_name(Some("New-Tab"), "evil.newtab"), "evil.newtab");
        assert_eq!(plugin_command_name(Some("Deploy"), "x.deploy"), "deploy");
        assert_eq!(plugin_command_name(None, "HoldMyText.Open"), "holdmytext.open");
    }

    #[test]
    fn shortcut_labels() {
        assert_eq!(shortcut_label("cmd+shift+k"), "⇧⌘K");
        assert_eq!(shortcut_label("ctrl+alt+cmd+p"), "⌃⌥⌘P");
        assert_eq!(shortcut_label("Cmd+J"), "⌘J");
        assert_eq!(shortcut_label(""), "");
    }

    #[test]
    fn no_name_is_shown_with_an_at() {
        for (_, title, name, _) in crate::app::BUILTIN_COMMANDS {
            assert!(!title.contains('@') && !name.contains('@'), "{title} / {name}");
        }
    }
}
