//! ⌘W / ⌘Q, decided by which ⌘ is held (issue #1). Nothing runs on a
//! timer: a close that needs asking asks in place and waits.
//!
//! - left ⌘W: closes the tab at once
//! - right ⌘W: with the setting `right ⌘W: ask in the tab` and a tab
//!   running something other than an idle shell, the tab turns into
//!   `close <title>? [close] [keep]`; an idle shell (or `close now`)
//!   closes at once
//! - ⌘Q (either ⌘): a bar under the tabs in every window asks
//!   `quit zenteru? … [quit] [keep open]`
//! - both ⌘ held: closes / quits at once
//!
//! While asking, the same key again goes ahead; any other key keeps (and is
//! spent on it), and so does a click anywhere but the buttons. Key repeat
//! from holding ⌘W / ⌘Q does nothing.

/// Device-dependent bits of NSEvent.modifierFlags (see src/chord.rs).
const LEFT_CMD: u64 = 0x08;
const RIGHT_CMD: u64 = 0x10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// ⌘W: close the tab.
    Tab,
    /// ⌘Q: quit.
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
    Both,
}

impl Side {
    /// From raw modifierFlags. Neither bit set (a synthetic event): left.
    pub fn of(flags: u64) -> Side {
        match (flags & LEFT_CMD != 0, flags & RIGHT_CMD != 0) {
            (true, true) => Side::Both,
            (false, true) => Side::Right,
            _ => Side::Left,
        }
    }
}

/// What right ⌘W does (settings: `right ⌘W`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RightW {
    /// Ask in the tab when something runs there.
    #[default]
    Ask,
    /// Close at once, like left ⌘W.
    Close,
}

impl RightW {
    pub fn parse(s: &str) -> RightW {
        if s == "close" { RightW::Close } else { RightW::Ask }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            RightW::Ask => "ask",
            RightW::Close => "close",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Close / quit now.
    Now,
    /// Ask in place (the guard now holds the question).
    Ask,
    /// Key repeat: nothing.
    Ignore,
}

#[derive(Debug, Default)]
pub struct Guard {
    /// The tab that asks `close <title>?`.
    pub tab: Option<String>,
    /// The quit bar is up in every window.
    pub quit: bool,
}

impl Guard {
    /// ⌘W / ⌘Q pressed on tab `tab`; `busy`: something other than an idle
    /// shell runs in it.
    pub fn press(&mut self, kind: Kind, side: Side, repeat: bool, tab: Option<&str>, busy: bool, right_w: RightW) -> Action {
        if repeat {
            return Action::Ignore;
        }
        // The same key again goes ahead; the other close key drops the
        // question and is judged afresh.
        match kind {
            Kind::Quit if self.quit => {
                self.quit = false;
                return Action::Now;
            }
            Kind::Tab if self.tab.is_some() => {
                self.tab = None;
                return Action::Now;
            }
            _ => {}
        }
        self.tab = None;
        self.quit = false;
        match (kind, side) {
            (_, Side::Both) | (Kind::Tab, Side::Left) => Action::Now,
            (Kind::Tab, _) if right_w == RightW::Close || !busy || tab.is_none() => Action::Now,
            (Kind::Tab, _) => {
                self.tab = tab.map(String::from);
                Action::Ask
            }
            (Kind::Quit, _) => {
                self.quit = true;
                Action::Ask
            }
        }
    }

    /// Keep: any other key or click, Esc, or a `keep` button. True when
    /// something was being asked.
    pub fn keep(&mut self) -> bool {
        let was = self.asking();
        self.tab = None;
        self.quit = false;
        was
    }

    pub fn asking(&self) -> bool {
        self.tab.is_some() || self.quit
    }

    /// The tab went away (closed by other means).
    pub fn forget_tab(&mut self, tid: &str) {
        if self.tab.as_deref() == Some(tid) {
            self.tab = None;
        }
    }
}

/// "claude and cargo are running", from the jobs of busy tabs (in tab
/// order, each name once).
pub fn running_summary(jobs: &[String]) -> String {
    let mut names: Vec<&str> = Vec::new();
    for j in jobs {
        if !j.is_empty() && !names.contains(&j.as_str()) {
            names.push(j);
        }
    }
    match names.as_slice() {
        [] => "nothing is running".to_string(),
        [one] => format!("{one} is running"),
        [rest @ .., last] => format!("{} and {last} are running", rest.join(", ")),
    }
}

/// The quit bar's detail: "5 tabs · claude and cargo are running".
pub fn quit_detail(tabs: usize, jobs: &[String]) -> String {
    let n = if tabs == 1 { "1 tab".to_string() } else { format!("{tabs} tabs") };
    format!("{n} · {}", running_summary(jobs))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CMD: u64 = 1 << 20;
    const L: u64 = CMD | LEFT_CMD;
    const R: u64 = CMD | RIGHT_CMD;
    const B: u64 = CMD | LEFT_CMD | RIGHT_CMD;

    #[test]
    fn sides() {
        assert_eq!(Side::of(L), Side::Left);
        assert_eq!(Side::of(R), Side::Right);
        assert_eq!(Side::of(B), Side::Both);
        assert_eq!(Side::of(CMD), Side::Left);
    }

    #[test]
    fn left_w_closes_at_once_even_when_busy() {
        let mut g = Guard::default();
        assert_eq!(g.press(Kind::Tab, Side::Left, false, Some("t1"), true, RightW::Ask), Action::Now);
        assert!(!g.asking());
    }

    #[test]
    fn right_w_asks_only_for_a_busy_tab() {
        let mut g = Guard::default();
        assert_eq!(g.press(Kind::Tab, Side::Right, false, Some("t1"), false, RightW::Ask), Action::Now);
        assert_eq!(g.press(Kind::Tab, Side::Right, false, Some("t1"), true, RightW::Close), Action::Now);
        assert_eq!(g.press(Kind::Tab, Side::Right, false, Some("t1"), true, RightW::Ask), Action::Ask);
        assert_eq!(g.tab.as_deref(), Some("t1"));
    }

    #[test]
    fn w_again_closes_from_either_side() {
        for again in [Side::Left, Side::Right, Side::Both] {
            let mut g = Guard::default();
            g.press(Kind::Tab, Side::Right, false, Some("t1"), true, RightW::Ask);
            assert_eq!(g.press(Kind::Tab, again, false, Some("t1"), true, RightW::Ask), Action::Now);
            assert!(!g.asking());
        }
    }

    #[test]
    fn q_asks_and_q_again_quits() {
        for side in [Side::Left, Side::Right] {
            let mut g = Guard::default();
            assert_eq!(g.press(Kind::Quit, side, false, None, false, RightW::Ask), Action::Ask);
            assert!(g.quit);
            assert_eq!(g.press(Kind::Quit, Side::Left, false, None, false, RightW::Ask), Action::Now);
            assert!(!g.asking());
        }
    }

    #[test]
    fn both_cmds_act_at_once() {
        let mut g = Guard::default();
        assert_eq!(g.press(Kind::Tab, Side::Both, false, Some("t1"), true, RightW::Ask), Action::Now);
        assert_eq!(g.press(Kind::Quit, Side::Both, false, None, true, RightW::Ask), Action::Now);
        assert!(!g.asking());
    }

    #[test]
    fn repeat_does_nothing() {
        let mut g = Guard::default();
        assert_eq!(g.press(Kind::Tab, Side::Right, true, Some("t1"), true, RightW::Ask), Action::Ignore);
        assert!(!g.asking());
        g.press(Kind::Quit, Side::Right, false, None, false, RightW::Ask);
        assert_eq!(g.press(Kind::Quit, Side::Right, true, None, false, RightW::Ask), Action::Ignore);
        assert!(g.quit);
    }

    #[test]
    fn other_close_key_replaces_the_question() {
        let mut g = Guard::default();
        g.press(Kind::Quit, Side::Left, false, None, false, RightW::Ask);
        assert_eq!(g.press(Kind::Tab, Side::Left, false, Some("t1"), true, RightW::Ask), Action::Now);
        assert!(!g.asking());
        g.press(Kind::Tab, Side::Right, false, Some("t1"), true, RightW::Ask);
        assert_eq!(g.press(Kind::Quit, Side::Right, false, None, false, RightW::Ask), Action::Ask);
        assert!(g.quit && g.tab.is_none());
    }

    #[test]
    fn keep_and_forget() {
        let mut g = Guard::default();
        assert!(!g.keep());
        g.press(Kind::Tab, Side::Right, false, Some("t1"), true, RightW::Ask);
        assert!(g.keep());
        assert!(!g.asking());
        // After keep, right ⌘W asks afresh rather than closing.
        assert_eq!(g.press(Kind::Tab, Side::Right, false, Some("t1"), true, RightW::Ask), Action::Ask);
        g.forget_tab("t2");
        assert!(g.asking());
        g.forget_tab("t1");
        assert!(!g.asking());
    }

    #[test]
    fn summaries() {
        assert_eq!(running_summary(&[]), "nothing is running");
        assert_eq!(running_summary(&["claude".into()]), "claude is running");
        assert_eq!(running_summary(&["claude".into(), "cargo".into(), "claude".into()]), "claude and cargo are running");
        assert_eq!(running_summary(&["a".into(), "b".into(), "c".into()]), "a, b and c are running");
        assert_eq!(quit_detail(5, &["claude".into(), "cargo".into()]), "5 tabs · claude and cargo are running");
        assert_eq!(quit_detail(1, &[]), "1 tab · nothing is running");
    }
}
