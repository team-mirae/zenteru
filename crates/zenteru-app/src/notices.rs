//! Notices: feedback shown next to its cause, a row just above the status
//! bar of the tab (or window) it is about. A notice stays until its × is
//! clicked or, in a shell with zenteru's integration, until the next
//! prompt after a command ran there. Only plain confirmations of something
//! the user just did (`opened …`) also fade out on their own, after `FADE`.

use std::time::{Duration, Instant};

use zenteru_term::term::PromptPhase;

/// How long a fading notice stays.
pub const FADE: Duration = Duration::from_secs(4);

/// A button on a notice besides ×.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoticeAction {
    /// Run the music command line again (`music next` → "next").
    RetryMusic(String),
    /// Open the settings tab.
    OpenSettings,
    /// Open this URL or file after all: a link whose text named another
    /// address (`open_click::Target::Mislabeled`).
    Open(String),
}

impl NoticeAction {
    pub fn label(&self) -> &'static str {
        match self {
            NoticeAction::RetryMusic(_) => "retry",
            NoticeAction::OpenSettings => "open settings",
            NoticeAction::Open(_) => "open anyway",
        }
    }

    pub fn tooltip(&self) -> String {
        match self {
            NoticeAction::RetryMusic(line) => format!("run music {} again", line.trim()).trim_end().to_string(),
            NoticeAction::OpenSettings => "open the settings tab · ⌘,".to_string(),
            NoticeAction::Open(what) => format!("open {what}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub id: u64,
    pub text: String,
    pub error: bool,
    pub action: Option<NoticeAction>,
    /// Where it shows: this window…
    pub window: String,
    /// …and only while this tab is active (None: any tab of the window).
    pub tab: Option<String>,
    /// A command ran in the tab since: the next prompt dismisses it.
    ran: bool,
    /// Goes away on its own at this time.
    until: Option<Instant>,
}

/// At most this many per tab; older ones give way.
pub const MAX_PER_TAB: usize = 3;

#[derive(Debug, Default)]
pub struct Board {
    pub notices: Vec<Notice>,
    next: u64,
}

impl Board {
    /// Add a notice; the same text for the same place replaces the old one.
    pub fn push(&mut self, window: &str, tab: Option<&str>, text: &str, error: bool, action: Option<NoticeAction>) -> u64 {
        self.push_until(window, tab, text, error, action, None)
    }

    /// Add a notice that goes away on its own after `FADE`.
    pub fn push_fading(&mut self, window: &str, tab: Option<&str>, text: &str) -> u64 {
        self.push_until(window, tab, text, false, None, Some(Instant::now() + FADE))
    }

    fn push_until(&mut self, window: &str, tab: Option<&str>, text: &str, error: bool, action: Option<NoticeAction>, until: Option<Instant>) -> u64 {
        self.notices.retain(|n| !(n.window == window && n.tab.as_deref() == tab && n.text == text));
        self.next += 1;
        let id = self.next;
        self.notices.push(Notice { id, text: text.to_string(), error, action, window: window.to_string(), tab: tab.map(String::from), ran: false, until });
        let same = |n: &Notice| n.window == window && n.tab.as_deref() == tab;
        while self.notices.iter().filter(|n| same(n)).count() > MAX_PER_TAB {
            let i = self.notices.iter().position(same).unwrap();
            self.notices.remove(i);
        }
        id
    }

    /// Drop the notices whose time is up at `now`; the windows they were in.
    pub fn expire(&mut self, now: Instant) -> Vec<String> {
        let mut gone = Vec::new();
        self.notices.retain(|n| {
            let keep = n.until.is_none_or(|t| t > now);
            if !keep && !gone.contains(&n.window) {
                gone.push(n.window.clone());
            }
            keep
        });
        gone
    }

    /// When the next notice goes away on its own.
    pub fn next_expiry(&self) -> Option<Instant> {
        self.notices.iter().filter_map(|n| n.until).min()
    }

    pub fn dismiss(&mut self, id: u64) -> Option<Notice> {
        let i = self.notices.iter().position(|n| n.id == id)?;
        Some(self.notices.remove(i))
    }

    /// Notices to draw in window `window` whose active tab is `tab`.
    pub fn shown<'a>(&'a self, window: &'a str, tab: Option<&'a str>) -> impl Iterator<Item = &'a Notice> + 'a {
        self.notices.iter().filter(move |n| match &n.tab {
            Some(t) => Some(t.as_str()) == tab,
            None => n.window == window,
        })
    }

    /// The shell in tab `tab` changed phase: a command starting marks its
    /// notices, and the prompt after it dismisses them.
    pub fn on_prompt(&mut self, tab: &str, phase: PromptPhase) -> bool {
        let before = self.notices.len();
        match phase {
            PromptPhase::Running => self.notices.iter_mut().filter(|n| n.tab.as_deref() == Some(tab)).for_each(|n| n.ran = true),
            PromptPhase::Editing => self.notices.retain(|n| !(n.tab.as_deref() == Some(tab) && n.ran)),
            _ => {}
        }
        self.notices.len() != before
    }

    /// A tab moved to another window.
    pub fn moved_tab(&mut self, tab: &str, window: &str) {
        self.notices.iter_mut().filter(|n| n.tab.as_deref() == Some(tab)).for_each(|n| n.window = window.to_string());
    }

    pub fn forget_tab(&mut self, tab: &str) {
        self.notices.retain(|n| n.tab.as_deref() != Some(tab));
    }

    pub fn forget_window(&mut self, window: &str) {
        self.notices.retain(|n| n.window != window);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stays_until_dismissed() {
        let mut b = Board::default();
        let id = b.push("w1", Some("t1"), "opened x", false, None);
        assert_eq!(b.shown("w1", Some("t1")).count(), 1);
        assert_eq!(b.shown("w1", Some("t2")).count(), 0);
        assert!(b.dismiss(id).is_some());
        assert!(b.dismiss(id).is_none());
        assert_eq!(b.shown("w1", Some("t1")).count(), 0);
    }

    #[test]
    fn window_notices_show_on_every_tab() {
        let mut b = Board::default();
        b.push("w1", None, "x", true, None);
        assert_eq!(b.shown("w1", Some("t9")).count(), 1);
        assert_eq!(b.shown("w2", Some("t9")).count(), 0);
        b.forget_window("w1");
        assert!(b.notices.is_empty());
    }

    #[test]
    fn next_prompt_after_a_command_dismisses() {
        let mut b = Board::default();
        b.push("w1", Some("t1"), "couldn't skip", true, Some(NoticeAction::RetryMusic("next".into())));
        b.push("w1", Some("t2"), "other tab", false, None);
        // A prompt redraw without a command in between keeps it.
        assert!(!b.on_prompt("t1", PromptPhase::Editing));
        assert_eq!(b.notices.len(), 2);
        b.on_prompt("t1", PromptPhase::Running);
        b.on_prompt("t1", PromptPhase::Finished);
        assert_eq!(b.notices.len(), 2);
        assert!(b.on_prompt("t1", PromptPhase::Editing));
        assert_eq!(b.notices.len(), 1);
        assert_eq!(b.notices[0].tab.as_deref(), Some("t2"));
    }

    #[test]
    fn same_text_replaces_and_count_is_capped() {
        let mut b = Board::default();
        b.push("w1", Some("t1"), "a", false, None);
        b.push("w1", Some("t1"), "a", false, None);
        assert_eq!(b.notices.len(), 1);
        for t in ["b", "c", "d"] {
            b.push("w1", Some("t1"), t, false, None);
        }
        let texts: Vec<&str> = b.shown("w1", Some("t1")).map(|n| n.text.as_str()).collect();
        assert_eq!(texts, ["b", "c", "d"]);
    }

    #[test]
    fn follows_its_tab() {
        let mut b = Board::default();
        b.push("w1", Some("t1"), "a", false, None);
        b.moved_tab("t1", "w2");
        assert_eq!(b.notices[0].window, "w2");
        b.forget_tab("t1");
        assert!(b.notices.is_empty());
    }

    #[test]
    fn fading_notices_expire() {
        let mut b = Board::default();
        b.push_fading("w1", Some("t1"), "opened x");
        b.push("w2", Some("t2"), "stays", false, None);
        let now = Instant::now();
        assert!(b.expire(now).is_empty());
        assert_eq!(b.expire(now + FADE + Duration::from_millis(1)), ["w1"]);
        assert_eq!(b.notices.len(), 1);
        assert_eq!(b.notices[0].text, "stays");
    }

    #[test]
    fn action_labels() {
        assert_eq!(NoticeAction::RetryMusic("next".into()).label(), "retry");
        assert_eq!(NoticeAction::RetryMusic("next".into()).tooltip(), "run music next again");
        assert_eq!(NoticeAction::Open("https://x.example/".into()).label(), "open anyway");
        assert_eq!(NoticeAction::Open("https://x.example/".into()).tooltip(), "open https://x.example/");
    }
}
