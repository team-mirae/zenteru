//! Questions asked in place before something is closed, quit or run.
//! Nothing here runs on a timer: a question waits for its answer.
//!
//! What asks, and what doesn't:
//! - left ⌘W closes the tab at once
//! - right ⌘W (with the setting `right ⌘W: ask in the tab`), a tab's ×, a
//!   middle click on it and `close` in its menu close it at once while only
//!   an idle shell is in it. When something runs there, the tab turns into
//!   `close <title>? [close] [keep]`
//! - a tab's menu closing other tabs: when something runs in any of them,
//!   a bar under the tabs asks `close 3 tabs? … [close] [keep]`
//! - a window's red button: the same, `close this window? … [close] [keep]`
//! - ⌘Q (either ⌘): a bar under the tabs in every window asks
//!   `quit zenteru? … [quit] [keep open]`
//! - a plugin closing a tab: like its ×, or at once with `force`. The plugin
//!   hears whether it closed
//! - both ⌘ held with W or Q: at once
//! - ⌘-click on a script: a bar under the tabs asks
//!   `run <script>? <what will be typed> [run] [don't run]`
//!
//! The filled button is the one that keeps things as they are, and so does
//! any key or click elsewhere (the key is spent on it). ⌘W on a tab that
//! asks and ⌘Q on the question about quitting go ahead with it; what the
//! mouse asked under the tabs only its button does. Key repeat from holding
//! ⌘W / ⌘Q does nothing.

use crate::app::OpenPlan;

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

/// What is being asked. One thing at a time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Question {
    /// Close this tab? In the tab itself.
    Tab(String),
    /// Close these tabs? Under the tabs of their window.
    Tabs { window: String, tabs: Vec<String> },
    /// Close this window? Under its tabs.
    Window(String),
    /// Quit? Under the tabs of every window.
    Quit,
    /// Run this script? Under the tabs of the window it was clicked in.
    Script { window: String, name: String, plan: OpenPlan },
}

impl Question {
    /// Was a button drawn for `self` drawn for what is asked now? Tabs may
    /// have closed by themselves since.
    pub fn same(&self, now: &Question) -> bool {
        match (self, now) {
            (Question::Tabs { window: a, .. }, Question::Tabs { window: b, .. }) => a == b,
            _ => self == now,
        }
    }
}

/// Text for a question about a file: a character that would only move the
/// others around, or hide, is spelled out.
pub fn plain(s: &str) -> String {
    s.chars()
        .flat_map(|c| {
            let hides = c.is_control() || matches!(c, '\u{ad}' | '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}');
            let spelled: Vec<char> = if hides { c.escape_unicode().collect() } else { vec![c] };
            spelled
        })
        .collect()
}

/// The words of a question under the tabs.
pub struct Words {
    pub question: String,
    pub detail: String,
    /// What the buttons say, and their tooltips.
    pub go: &'static str,
    pub go_tip: String,
    pub keep: &'static str,
    pub keep_tip: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Close this tab now.
    Close(String),
    Quit,
    /// Ask in place (the guard now holds the question).
    Ask,
    /// Key repeat, no tab to close, or spent on a question: nothing.
    Ignore,
}

#[derive(Debug, Default)]
pub struct Guard {
    asked: Option<Question>,
}

impl Guard {
    /// ⌘W / ⌘Q pressed; `tab` is the active tab and `busy`: something other
    /// than an idle shell runs in it.
    pub fn press(&mut self, kind: Kind, side: Side, repeat: bool, tab: Option<&str>, busy: bool, right_w: RightW) -> Action {
        if repeat {
            return Action::Ignore;
        }
        // The same key again goes ahead; the other close key drops the
        // question and is judged afresh. ⌘W is no answer to what the mouse
        // asked under the tabs: like any other key, it is spent on it.
        match (kind, self.asked.take()) {
            (Kind::Quit, Some(Question::Quit)) => return Action::Quit,
            (Kind::Tab, Some(Question::Tab(t))) => return Action::Close(t),
            (Kind::Tab, Some(Question::Tabs { .. } | Question::Window(_) | Question::Script { .. })) => return Action::Ignore,
            _ => {}
        }
        match kind {
            Kind::Quit if side == Side::Both => Action::Quit,
            Kind::Quit => {
                self.ask(Question::Quit);
                Action::Ask
            }
            Kind::Tab => {
                let Some(tab) = tab.map(String::from) else { return Action::Ignore };
                if side == Side::Right && right_w == RightW::Ask && busy {
                    self.ask(Question::Tab(tab));
                    return Action::Ask;
                }
                Action::Close(tab)
            }
        }
    }

    /// Ask; a question that was up is dropped.
    pub fn ask(&mut self, q: Question) {
        self.asked = Some(q);
    }

    pub fn asking(&self) -> Option<&Question> {
        self.asked.as_ref()
    }

    /// The question is answered, one way or the other. What it was.
    pub fn take(&mut self) -> Option<Question> {
        self.asked.take()
    }

    /// The tab that asks `close <title>?`.
    pub fn tab(&self) -> Option<&str> {
        match &self.asked {
            Some(Question::Tab(t)) => Some(t),
            _ => None,
        }
    }

    /// The tab went away (closed by other means).
    pub fn forget_tab(&mut self, tid: &str) {
        match &mut self.asked {
            Some(Question::Tab(t)) if t == tid => self.asked = None,
            Some(Question::Tabs { tabs, .. }) => {
                tabs.retain(|t| t != tid);
                if tabs.is_empty() {
                    self.asked = None;
                }
            }
            _ => {}
        }
    }

    /// The window went away, and a question that only it showed.
    pub fn forget_window(&mut self, wid: &str) {
        if let Some(Question::Tabs { window: w, .. } | Question::Window(w) | Question::Script { window: w, .. }) = &self.asked {
            if w == wid {
                self.asked = None;
            }
        }
    }
}

/// "close 3 tabs?" (the bar a tab's menu puts up).
pub fn tabs_question(n: usize) -> String {
    if n == 1 { "close 1 tab?".to_string() } else { format!("close {n} tabs?") }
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

    fn close(t: &str) -> Action {
        Action::Close(t.into())
    }

    fn quitting(g: &Guard) -> bool {
        g.asking() == Some(&Question::Quit)
    }

    #[test]
    fn left_w_closes_at_once_even_when_busy() {
        let mut g = Guard::default();
        assert_eq!(g.press(Kind::Tab, Side::Left, false, Some("t1"), true, RightW::Ask), close("t1"));
        assert!(g.asking().is_none());
        assert_eq!(g.press(Kind::Tab, Side::Left, false, None, false, RightW::Ask), Action::Ignore);
    }

    #[test]
    fn right_w_asks_only_for_a_busy_tab() {
        let mut g = Guard::default();
        assert_eq!(g.press(Kind::Tab, Side::Right, false, Some("t1"), false, RightW::Ask), close("t1"));
        assert_eq!(g.press(Kind::Tab, Side::Right, false, Some("t1"), true, RightW::Close), close("t1"));
        assert_eq!(g.press(Kind::Tab, Side::Right, false, Some("t1"), true, RightW::Ask), Action::Ask);
        assert_eq!(g.tab(), Some("t1"));
    }

    #[test]
    fn w_again_closes_from_either_side() {
        for again in [Side::Left, Side::Right, Side::Both] {
            let mut g = Guard::default();
            g.press(Kind::Tab, Side::Right, false, Some("t1"), true, RightW::Ask);
            assert_eq!(g.press(Kind::Tab, again, false, Some("t1"), true, RightW::Ask), close("t1"));
            assert!(g.asking().is_none());
        }
    }

    #[test]
    fn w_answers_the_tab_that_asks_not_the_active_one() {
        let mut g = Guard::default();
        // The × of a tab in the background.
        g.ask(Question::Tab("t2".into()));
        assert_eq!(g.press(Kind::Tab, Side::Left, false, Some("t1"), false, RightW::Ask), close("t2"));
        assert_eq!(g.press(Kind::Tab, Side::Left, false, Some("t1"), false, RightW::Ask), close("t1"));
    }

    #[test]
    fn q_asks_and_q_again_quits() {
        for side in [Side::Left, Side::Right] {
            let mut g = Guard::default();
            assert_eq!(g.press(Kind::Quit, side, false, None, false, RightW::Ask), Action::Ask);
            assert!(quitting(&g));
            assert_eq!(g.press(Kind::Quit, Side::Left, false, None, false, RightW::Ask), Action::Quit);
            assert!(g.asking().is_none());
        }
    }

    #[test]
    fn both_cmds_act_at_once() {
        let mut g = Guard::default();
        assert_eq!(g.press(Kind::Tab, Side::Both, false, Some("t1"), true, RightW::Ask), close("t1"));
        assert_eq!(g.press(Kind::Quit, Side::Both, false, None, true, RightW::Ask), Action::Quit);
        assert!(g.asking().is_none());
    }

    #[test]
    fn repeat_does_nothing() {
        let mut g = Guard::default();
        assert_eq!(g.press(Kind::Tab, Side::Right, true, Some("t1"), true, RightW::Ask), Action::Ignore);
        assert!(g.asking().is_none());
        g.press(Kind::Quit, Side::Right, false, None, false, RightW::Ask);
        assert_eq!(g.press(Kind::Quit, Side::Right, true, None, false, RightW::Ask), Action::Ignore);
        assert!(quitting(&g));
    }

    #[test]
    fn other_close_key_replaces_the_question() {
        let mut g = Guard::default();
        g.press(Kind::Quit, Side::Left, false, None, false, RightW::Ask);
        assert_eq!(g.press(Kind::Tab, Side::Left, false, Some("t1"), true, RightW::Ask), close("t1"));
        assert!(g.asking().is_none());
        g.press(Kind::Tab, Side::Right, false, Some("t1"), true, RightW::Ask);
        assert_eq!(g.press(Kind::Quit, Side::Right, false, None, false, RightW::Ask), Action::Ask);
        assert!(quitting(&g));
        // Neither key answers what the mouse asked, and ⌘W doesn't close the
        // tab under the question either.
        let script = Question::Script { window: "w1".into(), name: "x.sh".into(), plan: OpenPlan { cwd: "/tmp".into(), line: Some("sh /tmp/x.sh".into()) } };
        for asked in [script, Question::Window("w1".into()), Question::Tabs { window: "w1".into(), tabs: vec!["t2".into()] }] {
            g.ask(asked.clone());
            assert_eq!(g.press(Kind::Tab, Side::Left, false, Some("t1"), false, RightW::Ask), Action::Ignore);
            assert!(g.asking().is_none());
            g.ask(asked.clone());
            assert_eq!(g.press(Kind::Quit, Side::Left, false, Some("t1"), false, RightW::Ask), Action::Ask);
            assert!(quitting(&g));
            // It goes with the window that shows it, not with another.
            g.ask(asked);
            g.forget_window("w2");
            assert!(g.asking().is_some());
            g.forget_window("w1");
            assert!(g.asking().is_none());
        }
    }

    #[test]
    fn keep_and_forget() {
        let mut g = Guard::default();
        assert!(g.take().is_none());
        g.press(Kind::Tab, Side::Right, false, Some("t1"), true, RightW::Ask);
        assert_eq!(g.take(), Some(Question::Tab("t1".into())));
        assert!(g.asking().is_none());
        // After keep, right ⌘W asks afresh rather than closing.
        assert_eq!(g.press(Kind::Tab, Side::Right, false, Some("t1"), true, RightW::Ask), Action::Ask);
        g.forget_tab("t2");
        assert!(g.asking().is_some());
        g.forget_tab("t1");
        assert!(g.asking().is_none());
    }

    #[test]
    fn several_tabs_ask_until_answered_or_gone() {
        let several = |tabs: &[&str]| Question::Tabs { window: "w1".into(), tabs: tabs.iter().map(|t| t.to_string()).collect() };
        let mut g = Guard::default();
        g.ask(several(&["t2", "t3"]));
        // One of them closes by other means: the question shrinks, and the
        // button drawn before still answers it. Then it goes.
        g.forget_tab("t2");
        assert_eq!(g.asking(), Some(&several(&["t3"])));
        assert!(several(&["t2", "t3"]).same(g.asking().unwrap()));
        assert!(!Question::Quit.same(g.asking().unwrap()));
        assert!(!Question::Tab("t2".into()).same(&Question::Tab("t3".into())));
        g.forget_tab("t3");
        assert!(g.asking().is_none());
        // ⌘Q replaces the question.
        g.ask(several(&["t2"]));
        assert_eq!(g.press(Kind::Quit, Side::Left, false, None, false, RightW::Ask), Action::Ask);
        assert!(quitting(&g));
        assert_eq!(tabs_question(1), "close 1 tab?");
        assert_eq!(tabs_question(4), "close 4 tabs?");
    }

    #[test]
    fn a_name_is_shown_as_it_is() {
        assert_eq!(plain("sh '/tmp/실행 스크립트.sh'"), "sh '/tmp/실행 스크립트.sh'");
        // With the override in it, this one would read `xhs.gpj`.
        assert_eq!(plain("x\u{202e}jpg.sh"), "x\\u{202e}jpg.sh");
        assert_eq!(plain("a\u{200b}b\n"), "a\\u{200b}b\\u{a}");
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
