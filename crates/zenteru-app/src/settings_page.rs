//! The settings tab: one page with every setting visible. The themes come
//! first, a card each, across the page; under them are two columns of
//! grouped rows (appearance, date and time, keys, plugins). Every option of
//! a choice is on screen (a segmented control, the chosen one filled);
//! changes apply to every window at once and are saved right away, with
//! "saved hh:mm" at the top.
//!
//! `sections` builds the rows from a `Snap` of the app (pure, tested);
//! `draw` lays them out; the `impl App` part applies clicks and keys.

use std::path::PathBuf;
use std::rc::Rc;

use zenteru_term::input::{Key, Mods};
use zenteru_text::palette::{self as pal, Rgb};
use zenteru_text::sino::SinoDisplay;

use crate::app::{App, Layout, Tab, TabKind};
use crate::close_guard::RightW;
use crate::font::UiWeight;
use crate::render::{Frame, Renderer, Rgba, rgba};
use crate::settings::{self, Glass, OptChord};
use crate::themes::{self, Theme, Themes};

/// The settings that are a choice between named values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Theme,
    Glass,
    Sino,
    Splash,
    CmdChord,
    OptChord,
    Helper,
    RightW,
    Completion,
}

/// Text fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    FontSize,
    LatinFont,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Btn {
    /// Choose theme files to import.
    ImportTheme,
    ShowThemes,
    /// Show every theme, or only the first rows of them again.
    AllThemes,
    TimeZone,
    TouchId,
    ShowPlugins,
    OpenLogs,
}

/// What a click on the page does.
#[derive(Clone, Debug, PartialEq)]
pub enum SetAction {
    Choose(Choice, String),
    Focus(Field),
    /// − / + next to the font size.
    Step(i32),
    Button(Btn),
}

/// A keyboard stop (Tab moves between them).
#[derive(Clone, Debug, PartialEq)]
pub enum Stop {
    Seg { choice: Choice, values: Vec<String>, selected: Option<usize> },
    /// The theme cards, `across` of them in a row: their ids and where they are.
    Themes { ids: Vec<String>, cards: Vec<[f32; 4]>, selected: usize, across: usize },
    Field(Field),
    Button(SetAction),
}

/// Tab completion, as the complete plugin's providers are switched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Completion {
    /// No provider: Tab goes to the shell.
    Shell,
    /// The ranked menu (`shell` provider).
    Menu,
    /// The menu plus JIS Korean IME readings (`jiskorean` too).
    MenuJis,
}

impl Completion {
    pub fn as_str(self) -> &'static str {
        match self {
            Completion::Shell => "shell",
            Completion::Menu => "menu",
            Completion::MenuJis => "menu-jis",
        }
    }

    /// The complete plugin's commands that switch to this.
    pub fn commands(self) -> [&'static str; 2] {
        match self {
            Completion::Shell => ["complete.disable.jiskorean", "complete.disable.shell"],
            Completion::Menu => ["complete.enable.shell", "complete.disable.jiskorean"],
            Completion::MenuJis => ["complete.enable.shell", "complete.enable.jiskorean"],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SudoAuth {
    None,
    TouchId,
    YubiKey,
    Both,
}

/// The tooltip of what starts `zenteru sudo-auth`.
pub const SUDO_AUTH_TIP: &str = "runs zenteru sudo-auth in a new tab; it shows the change and asks first";

/// Everything the page shows, read from the app.
#[derive(Clone, Debug)]
pub struct Snap {
    pub themes: Rc<Themes>,
    /// The chosen theme, by id.
    pub theme: String,
    pub glass: Glass,
    /// The blur behind a see-through window can be had on this macOS.
    pub glass_ok: bool,
    pub sino: SinoDisplay,
    pub font_size: f64,
    pub latin: String,
    pub splash: bool,
    pub zone: String,
    pub cmd_chord: bool,
    pub opt_chord: OptChord,
    /// Installed (running) agentic helpers, by name.
    pub helpers: Vec<String>,
    pub default_agent: Option<String>,
    pub right_w: RightW,
    /// None: the complete plugin isn't running.
    pub completion: Option<Completion>,
    pub sudo: SudoAuth,
    pub user_plugins: usize,
    /// The field being edited and its text.
    pub editing: Option<(Field, String)>,
}

#[derive(Clone, Debug)]
pub struct Opt {
    pub value: String,
    pub label: String,
    pub tip: String,
}

fn opt(value: &str, label: &str, tip: &str) -> Opt {
    Opt { value: value.into(), label: label.into(), tip: tip.into() }
}

#[derive(Clone, Debug)]
pub enum RowKind {
    /// The themes, a card each, and where to import one.
    Themes { themes: Rc<Themes>, selected: usize },
    Seg { choice: Choice, opts: Vec<Opt>, selected: Option<usize>, enabled: bool },
    /// A text field, with its rule (passes?, text) beside it.
    Field { field: Field, text: String, placeholder: String, ok: bool, rule: String, tip: String },
    /// A value (or what is wrong, when not `ok`) with buttons: (action,
    /// label, tooltip).
    Status { text: String, ok: bool, buttons: Vec<(SetAction, String, String)> },
}

#[derive(Clone, Debug)]
pub struct Row {
    pub label: String,
    pub kind: RowKind,
    /// Dim text after the control.
    pub note: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Section {
    pub title: &'static str,
    pub rows: Vec<Row>,
    pub place: Place,
}

/// Where a section goes on a page wide enough for two columns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// Over both, before them.
    Across,
    Left,
    Right,
}

fn seg(label: &str, choice: Choice, opts: Vec<Opt>, current: &str) -> Row {
    let selected = opts.iter().position(|o| o.value == current);
    Row { label: label.into(), kind: RowKind::Seg { choice, opts, selected, enabled: true }, note: None }
}

/// The rule under the font size field, for what's typed.
pub fn font_size_rule(text: &str) -> (bool, String) {
    match settings::parse_font_size(text) {
        Some(_) => (true, "✓ 9–32 pt".into()),
        None => (false, "✗ 9–32 pt, whole or half points".into()),
    }
}

pub fn latin_rule(text: &str) -> (bool, String) {
    let t = text.trim();
    if t.is_empty() {
        (true, "✓ SF Mono (the default)".into())
    } else if crate::font::font_exists(t) {
        (true, "✓ installed · enter applies".into())
    } else {
        (false, format!("✗ {t} isn't installed · using the last font"))
    }
}

/// The page's rows, by section.
pub fn sections(s: &Snap) -> Vec<Section> {
    let editing = |f: Field| s.editing.as_ref().filter(|(g, _)| *g == f).map(|(_, t)| t.clone());
    let size_text = editing(Field::FontSize).unwrap_or_else(|| settings::font_size_text(s.font_size));
    let (size_ok, size_rule) = font_size_rule(&size_text);
    let latin_text = editing(Field::LatinFont).unwrap_or_else(|| s.latin.clone());
    let (latin_ok, latin_rule) = if editing(Field::LatinFont).is_some() || !s.latin.is_empty() { latin_rule(&latin_text) } else { (true, "✓ SF Mono (the default)".into()) };
    let on_off = |tip_on: &str, tip_off: &str| vec![opt("on", "on", tip_on), opt("off", "off", tip_off)];

    let (files_text, files_ok) = match s.themes.unread.as_slice() {
        [why] => (why.clone(), false),
        [why, rest @ ..] => (format!("{why} · {} more can't be used", rest.len()), false),
        [] => match s.themes.imported() {
            0 => ("none of your own yet".into(), true),
            1 => ("1 of your own".into(), true),
            n => (format!("{n} of your own"), true),
        },
    };
    let theme = vec![
        Row { label: String::new(), kind: RowKind::Themes { themes: s.themes.clone(), selected: s.themes.all.iter().position(|t| t.id == s.theme).unwrap_or(0) }, note: None },
        Row {
            label: "theme files".into(),
            kind: RowKind::Status {
                text: files_text,
                ok: files_ok,
                buttons: vec![(SetAction::Button(Btn::ShowThemes), "show in finder".into(), "~/Library/Application Support/zenteru/themes: one JSON file a theme, as docs/THEMES.md describes them".into())],
            },
            note: None,
        },
    ];

    // What makes the window's text hard to read when it shows through.
    let harder = if s.themes.chosen(&s.theme).colors.light { "dark" } else { "bright" };
    let mut window = seg(
        "window",
        Choice::Glass,
        vec![
            opt("solid", "solid", "opaque: nothing shows through"),
            opt("frosted", "frosted", &format!("nearly opaque, with a hint of what is behind the window; thicker over something {harder}")),
            opt("glass", "glass", &format!("see-through, over a blur of what is behind the window; thicker over something {harder}; the default")),
            opt("clear", "clear", &format!("the most see-through: what is behind the window shows plainly, blurred; thicker over something {harder}")),
        ],
        if s.glass_ok { s.glass.as_str() } else { "solid" },
    );
    if !s.glass_ok {
        if let RowKind::Seg { enabled, .. } = &mut window.kind {
            *enabled = false;
        }
        window.note = Some("this macOS can't blur what is behind a window".into());
    }
    let appearance = vec![
        window,
        seg(
            "sino characters",
            Choice::Sino,
            vec![
                opt("ja", "ja 新字体", "japanese forms (hiragino), the default"),
                opt("ko", "ko 漢字", "korean forms (apple sd gothic neo)"),
                opt("sg", "sg 简体", "simplified chinese forms (pingfang sc)"),
            ],
            s.sino.as_str(),
        ),
        Row {
            label: "font size".into(),
            kind: RowKind::Field {
                field: Field::FontSize,
                text: size_text,
                placeholder: "13".into(),
                ok: size_ok,
                rule: size_rule,
                tip: "terminal font size in points · ⌘+ / ⌘- / ⌘0".into(),
            },
            note: None,
        },
        Row {
            label: "latin font".into(),
            kind: RowKind::Field {
                field: Field::LatinFont,
                text: latin_text,
                placeholder: "SF Mono".into(),
                ok: latin_ok,
                rule: latin_rule,
                tip: "a monospaced font by name; empty: SF Mono".into(),
            },
            note: None,
        },
        seg("launch splash", Choice::Splash, on_off("ゼ splash in the first tab at launch", "no splash at launch"), if s.splash { "on" } else { "off" }),
    ];
    let date = vec![Row {
        label: "time zone".into(),
        kind: RowKind::Status {
            text: s.zone.clone(),
            ok: true,
            buttons: vec![(SetAction::Button(Btn::TimeZone), "change…".into(), "macOS date & time settings: the status bar follows them".into())],
        },
        note: None,
    }];

    let mut helper_opts = vec![opt("", "last used", "the helper you used last, else the highest priority")];
    for h in &s.helpers {
        helper_opts.push(opt(h, h, &format!("always open {h}")));
    }
    if let Some(d) = s.default_agent.as_ref().filter(|d| !s.helpers.iter().any(|h| h.eq_ignore_ascii_case(d))) {
        helper_opts.push(opt(d, &format!("{d} (not running)"), &format!("{d} is chosen but isn't running now")));
    }
    let helper_current = s.default_agent.clone().map(|d| s.helpers.iter().find(|h| h.eq_ignore_ascii_case(&d)).cloned().unwrap_or(d)).unwrap_or_default();
    let mut helper = seg("helper", Choice::Helper, helper_opts, &helper_current);
    if s.helpers.is_empty() {
        helper.note = Some("none installed · see docs/AGENTIC_HELPERS.md".into());
    }
    let keys = vec![
        seg("⌘ + ⌘, ⌥ + ⌘ open commands", Choice::CmdChord, on_off("both ⌘ (or ⌥ + ⌘) held and let go open the command palette", "these chords do nothing"), if s.cmd_chord { "on" } else { "off" }),
        seg(
            "⌥ + ⌥ opens",
            Choice::OptChord,
            vec![
                opt("agent", "agentic helper", "your agentic helper; the command palette when none is installed"),
                opt("commands", "commands", "the command palette, like ⌘ + ⌘"),
                opt("nothing", "nothing", "left ⌥ + right ⌥ does nothing"),
            ],
            s.opt_chord.as_str(),
        ),
        helper,
        seg(
            "right ⌘W",
            Choice::RightW,
            vec![
                opt("ask", "ask in the tab", "a tab running something asks close? first; an idle shell closes at once"),
                opt("close", "close now", "close at once, like left ⌘W"),
            ],
            s.right_w.as_str(),
        ),
    ];

    let comp_opts = vec![
        opt("shell", "shell's own", "tab goes straight to your shell"),
        opt("menu", "menu", "a ranked menu of shell completions and history"),
        opt("menu-jis", "menu + jis ime", "the menu, plus readings from the jis korean ime"),
    ];
    let mut completion = seg("tab completion", Choice::Completion, comp_opts, s.completion.map(Completion::as_str).unwrap_or(""));
    if s.completion.is_none() {
        if let RowKind::Seg { enabled, .. } = &mut completion.kind {
            *enabled = false;
        }
        completion.note = Some("the complete plugin isn't running · open logs to see why".into());
    }
    let sudo_text = match s.sudo {
        SudoAuth::None => "not set up",
        SudoAuth::TouchId => "touch id is on",
        SudoAuth::YubiKey => "yubikey is on",
        SudoAuth::Both => "touch id and yubikey are on",
    };
    let sudo_btn = if s.sudo == SudoAuth::None { "set up touch id" } else { "set up again" };
    let plugins = vec![
        completion,
        Row {
            label: "touch id for sudo".into(),
            kind: RowKind::Status {
                text: sudo_text.into(),
                ok: true,
                buttons: vec![(SetAction::Button(Btn::TouchId), sudo_btn.into(), SUDO_AUTH_TIP.into())],
            },
            note: None,
        },
        Row {
            label: "user plugins".into(),
            kind: RowKind::Status {
                text: if s.user_plugins == 1 { "1 installed".into() } else { format!("{} installed", s.user_plugins) },
                ok: true,
                buttons: vec![
                    (SetAction::Button(Btn::ShowPlugins), "show in finder".into(), "~/Library/Application Support/zenteru/plugins".into()),
                    (SetAction::Button(Btn::OpenLogs), "open logs".into(), "~/Library/Logs/zenteru: one log per plugin".into()),
                ],
            },
            note: None,
        },
    ];
    vec![
        Section { title: "theme", rows: theme, place: Place::Across },
        Section { title: "appearance", rows: appearance, place: Place::Left },
        Section { title: "date and time", rows: date, place: Place::Left },
        Section { title: "keys", rows: keys, place: Place::Right },
        Section { title: "plugins", rows: plugins, place: Place::Right },
    ]
}

/// The settings tab's own state (one per app).
#[derive(Debug, Default)]
pub struct SettingsUi {
    /// The field being edited and its text.
    pub editing: Option<(Field, String)>,
    /// Keyboard focus: an index into the last drawn stops.
    pub focus: Option<usize>,
    /// Scrolled down by this many pixels.
    pub scroll: f32,
    /// Content height at the last draw (pixels), for scrolling.
    pub content_h: f32,
    pub view_h: f32,
    /// "saved 14:05", or why it couldn't be saved.
    pub saved: Option<Result<String, String>>,
    /// What came of the last import, until something else is done.
    pub imported: Option<Result<String, String>>,
    /// Every theme is shown, however many there are.
    pub all_themes: bool,
    /// A file is being dragged over the page.
    pub drag: bool,
}

/// Status line at the top of the page.
pub fn status_line(ui: &SettingsUi) -> (String, bool) {
    if let Some(done) = &ui.imported {
        return done.clone().map_or_else(|why| (why, true), |what| (what, false));
    }
    match &ui.saved {
        None => ("changes save as you make them · they apply to every window".into(), false),
        Some(Ok(t)) => (format!("saved {t} · changes apply to every window"), false),
        Some(Err(e)) => (e.clone(), true),
    }
}

// ---- drawing ----------------------------------------------------------

/// What the page leaves for clicks, keys and tooltips. The stops are all
/// there, those of what is scrolled out of view too.
#[derive(Clone, Debug, Default)]
pub struct PageHits {
    pub actions: Vec<(SetAction, [f32; 4])>,
    pub stops: Vec<(Stop, [f32; 4])>,
    pub tips: Vec<([f32; 4], String)>,
}

fn c(rgb: Rgb) -> Rgba {
    rgba(rgb, 1.0)
}

fn hairline_box(f: &mut Frame, r: [f32; 4], radius: f32, s: f32, color: Rgb) {
    f.gradient_border(r[0], r[1], r[2], r[3], radius, (1.0 * s).max(1.0), c(color), c(color));
}

fn focus_ring(f: &mut Frame, r: [f32; 4], s: f32) {
    let o = 3.0 * s;
    let fg = c(pal::current().foreground);
    f.gradient_border(r[0] - o, r[1] - o, r[2] + 2.0 * o, r[3] + 2.0 * o, 5.0 * s, 2.0 * s, fg, fg);
}

fn button_w(r: &mut Renderer, label: &str, scale: f64) -> f32 {
    (r.ui_width(label, UiWeight::Regular, scale) + 20.0 * scale as f32).ceil()
}

/// An outlined button; returns its rect.
#[allow(clippy::too_many_arguments)]
pub fn outline_button(r: &mut Renderer, f: &mut Frame, label: &str, x: f32, y: f32, h: f32, scale: f64, fg: Rgb, border: Rgb) -> [f32; 4] {
    let s = scale as f32;
    let w = button_w(r, label, scale);
    hairline_box(f, [x, y, w, h], 4.0 * s, s, border);
    r.ui_text(f, label, x + 10.0 * s, y, h, w, c(fg), UiWeight::Regular, scale);
    [x, y, w, h]
}

/// A filled button, for the answer that is safe: the text's colour, with
/// the ground's on it, which any theme that can be read has far apart.
pub fn filled_button(r: &mut Renderer, f: &mut Frame, label: &str, x: f32, y: f32, h: f32, scale: f64) -> [f32; 4] {
    let pal = pal::current();
    let s = scale as f32;
    let w = (r.ui_width(label, UiWeight::Semibold, scale) + 20.0 * s).ceil();
    f.round_rect(x, y, w, h, 4.0 * s, c(pal.foreground));
    r.ui_text(f, label, x + 10.0 * s, y, h, w, c(pal.background), UiWeight::Semibold, scale);
    [x, y, w, h]
}

/// The theme cards, in points: at least this wide (they share the width
/// there is), and this far apart.
const CARD_W: f32 = 140.0;
const CARD_H: f32 = 78.0;
const CARD_GAP: f32 = 10.0;
/// Past this many rows of cards the rest are a click away, so that the
/// other settings stay near the top of the page.
const CARD_ROWS: usize = 2;

/// Which of `n` themes have a card when there are `across` in a row, and
/// whether that leaves some out. The chosen one always has one: past the
/// rows shown it takes the last place.
fn cards(n: usize, chosen: usize, across: usize, all: bool) -> (Vec<usize>, bool) {
    // One place is for importing a theme, and one for the rest of them.
    let places = (across * CARD_ROWS).max(3);
    if all || n < places {
        return ((0..n).collect(), false);
    }
    let mut shown: Vec<usize> = (0..places - 2).collect();
    if !shown.contains(&chosen) {
        *shown.last_mut().unwrap() = chosen;
    }
    (shown, true)
}

/// The part of the band `y..y + h` that is in `view`.
fn seen((top, bottom): (f32, f32), y: f32, h: f32) -> Option<(f32, f32)> {
    let (a, b) = (y.max(top), (y + h).min(bottom));
    (b > a).then_some((a, b - a))
}

/// The edge of a tile, as much of it as is in view.
fn tile_edge(f: &mut Frame, view: (f32, f32), [x, y, w, h]: [f32; 4], t: f32, radius: f32, color: Rgb) {
    let color = c(color);
    if y >= view.0 && y + h <= view.1 {
        f.gradient_border(x, y, w, h, radius, t, color, color);
        return;
    }
    for (x, y, w, h) in [(x, y, w, t), (x, y + h - t, w, t), (x, y + t, t, h - 2.0 * t), (x + w - t, y + t, t, h - 2.0 * t)] {
        if let Some((y, h)) = seen(view, y, h) {
            f.rect(x, y, w, h, color);
        }
    }
}

/// A theme in its own colours: its ground and bar, some text, its first
/// six hues, and its name.
fn theme_card(r: &mut Renderer, f: &mut Frame, view: (f32, f32), b: [f32; 4], t: &Theme, chosen: bool, scale: f64) {
    let (pal, me, s) = (pal::current(), &t.colors, scale as f32);
    let [x, y, w, h] = b;
    let edge = if chosen { 2.0 * s } else { s.max(1.0) };
    let (x, y, w, h) = (x + edge, y + edge, w - 2.0 * edge, h - 2.0 * edge);
    let name_h = 26.0 * s - edge;
    let (strip_h, line_h) = (9.0 * s, 18.0 * s);
    if let Some((y, h)) = seen(view, y, h - name_h) {
        f.rect(x, y, w, h, c(me.background));
    }
    if let Some((y, h)) = seen(view, y, strip_h) {
        let stain = |i: usize| c(me.background.lerp(me.accent[i], 0.42));
        f.gradient_rect(x, y, w, h, 0.0, stain(0), stain(1));
    }
    let whole = |y: f32, h: f32| y >= view.0 && y + h <= view.1;
    let (tx, room) = (x + 8.0 * s, w - 16.0 * s);
    let line = y + strip_h + 3.0 * s;
    if whole(line, line_h) {
        let end = r.ui_text_pt(f, "❯ 가 あ 永", tx, line, line_h, room, c(me.foreground), UiWeight::Regular, 12.0, scale);
        f.rect((tx + end + 4.0 * s).round(), line + 3.0 * s, 6.0 * s, 12.0 * s, c(me.cursor));
    }
    for (i, hue) in me.ansi[1..7].iter().enumerate() {
        if let Some((y, h)) = seen(view, line + line_h + 5.0 * s, 6.0 * s) {
            f.rect(tx + i as f32 * 16.0 * s, y, 12.0 * s, h, c(*hue));
        }
    }
    let name_y = y + h - name_h;
    if let Some((y, h)) = seen(view, name_y, name_h).filter(|_| chosen) {
        f.rect(x, y, w, h, rgba(pal.selection, 0.72));
    }
    if whole(name_y, name_h) {
        let (name, weight) = if chosen { (format!("✓ {}", t.name), UiWeight::Semibold) } else { (t.name.clone(), UiWeight::Regular) };
        r.ui_text(f, &name, tx, name_y, name_h, room, c(pal.foreground), weight, scale);
    }
    tile_edge(f, view, b, edge, 4.0 * s, if chosen { pal.foreground } else { pal.border });
}

/// A tile that isn't a theme: a line or two of text in the middle.
fn word_tile(r: &mut Renderer, f: &mut Frame, view: (f32, f32), b: [f32; 4], lines: &[&str], scale: f64) {
    let (pal, s) = (pal::current(), scale as f32);
    let [x, y, w, h] = b;
    let line_h = 20.0 * s;
    let top = y + (h - line_h * lines.len() as f32) / 2.0;
    for (i, text) in lines.iter().enumerate() {
        let ly = top + i as f32 * line_h;
        if ly >= view.0 && ly + line_h <= view.1 {
            let tw = r.ui_width(text, UiWeight::Regular, scale).min(w - 8.0 * s);
            r.ui_text(f, text, (x + (w - tw) / 2.0).round(), ly, line_h, w - 8.0 * s, c(if i == 0 { pal.foreground } else { pal.label }), UiWeight::Regular, scale);
        }
    }
}

/// The edge of the place to drop a file on.
fn dashes(f: &mut Frame, view: (f32, f32), [x, y, w, h]: [f32; 4], s: f32, color: Rgb) {
    let (t, dash, step) = (s.max(1.0), 4.0 * s, 7.0 * s);
    let along = |len: f32| (0..(len / step).ceil() as usize).map(move |i| (i as f32 * step, dash.min(len - i as f32 * step)));
    let mut put = |x: f32, y: f32, w: f32, h: f32| {
        if let Some((y, h)) = seen(view, y, h) {
            f.rect(x, y, w, h, c(color));
        }
    };
    for (at, len) in along(w) {
        put(x + at, y, len, t);
        put(x + at, y + h - t, len, t);
    }
    for (at, len) in along(h) {
        put(x, y + at, t, len);
        put(x + w - t, y + at, t, len);
    }
}

/// Draw the page under the tab bar, above the status bar.
pub fn draw(r: &mut Renderer, f: &mut Frame, l: &Layout, snap: &Snap, ui: &mut SettingsUi, focused_window: bool) -> PageHits {
    let pal = pal::current();
    let scale = l.scale;
    let s = scale as f32;
    let mut hits = PageHits::default();
    let view = (l.tabbar_h, l.h - l.status_h);
    let right = l.panel_x;
    ui.view_h = view.1 - view.0;
    let max_scroll = (ui.content_h - ui.view_h).max(0.0);
    ui.scroll = ui.scroll.clamp(0.0, max_scroll);
    let pad_x = 32.0 * s;
    let x0 = pad_x;
    let y0 = view.0 + 24.0 * s - ui.scroll;
    let visible = |y: f32, h: f32| y >= view.0 && y + h <= view.1;

    // Header: "settings" and the save status.
    let head_h = 28.0 * s;
    if visible(y0, head_h) {
        let w = r.ui_text_pt(f, "settings", x0, y0, head_h, right - x0, c(pal.foreground), UiWeight::Semibold, 20.0, scale);
        let (status, err) = status_line(ui);
        let sx = x0 + w + 16.0 * s;
        r.ui_text_pt(f, &status, sx, y0 + 2.0 * s, head_h, (right - sx - pad_x).max(0.0), c(if err { pal.error } else { pal.label }), UiWeight::Regular, 12.0, scale);
    }

    let avail = right - 2.0 * pad_x;
    let gap = 48.0 * s;
    // Two columns when both fit whole (the widest rows need about 530 pt).
    let two = avail >= 2.0 * 530.0 * s + gap;
    let half = if two { (avail - gap) / 2.0 } else { avail };
    let row_h = 28.0 * s;
    let row_gap = 12.0 * s;
    let first = y0 + head_h + 24.0 * s;
    let mut col_y = [first; 2];
    let editing_field = ui.editing.as_ref().map(|(f, _)| *f);

    for sec in sections(snap) {
        let col = (two && sec.place == Place::Right) as usize;
        let cx = x0 + if col == 1 { half + gap } else { 0.0 };
        let col_w = if sec.place == Place::Across { avail } else { half };
        // In a narrow window the labels make room for the widest choice.
        let label_w = if two && sec.place != Place::Right { 150.0 * s } else { (col_w - 252.0 * s).clamp(104.0 * s, 220.0 * s) };
        let mut y = if sec.place == Place::Across { col_y[0].max(col_y[1]) } else { col_y[col] };
        if (y - first).abs() > 0.5 {
            y += 12.0 * s; // a section after another
        }
        let h2 = 16.0 * s;
        if visible(y, h2) {
            r.ui_text_pt(f, sec.title, cx, y, h2, col_w, c(pal.label), UiWeight::Regular, 12.0, scale);
        }
        y += h2 + row_gap;
        for row in &sec.rows {
            let show = visible(y, row_h);
            if show {
                r.ui_text(f, &row.label, cx, y, row_h, label_w - 8.0 * s, c(pal.foreground), UiWeight::Regular, scale);
            }
            let mut x = cx + label_w + 12.0 * s;
            let ctl_right = cx + col_w;
            match &row.kind {
                RowKind::Themes { themes, selected } => {
                    let (n, gap) = (themes.all.len(), CARD_GAP * s);
                    let across = (((col_w + gap) / (CARD_W * s + gap)) as usize).max(1);
                    let (w, h) = (((col_w + gap) / across as f32 - gap).floor(), CARD_H * s);
                    let place = |i: usize| [cx + (i % across) as f32 * (w + gap), y + (i / across) as f32 * (h + gap), w, h];
                    let (shown, _) = cards(n, *selected, across, ui.all_themes);
                    let boxes: Vec<[f32; 4]> = (0..shown.len()).map(place).collect();
                    for (b, i) in boxes.iter().zip(&shown) {
                        let t = &themes.all[*i];
                        if let Some((y, h)) = seen(view, b[1], b[3]) {
                            theme_card(r, f, view, *b, t, i == selected, scale);
                            let part = [b[0], y, b[2], h];
                            hits.actions.push((SetAction::Choose(Choice::Theme, t.id.clone()), part));
                            hits.tips.push((part, theme_tip(t, i == selected)));
                        }
                    }
                    let at = shown.iter().position(|i| i == selected).unwrap_or(0);
                    let ids = shown.iter().map(|i| themes.all[*i].id.clone()).collect();
                    let mut tiles = boxes.len();
                    hits.stops.push((Stop::Themes { ids, selected: at, across, cards: boxes.clone() }, boxes[at]));
                    if cards(n, *selected, across, false).1 {
                        let (words, tip) = if ui.all_themes { ("fewer themes".to_string(), "back to the first of them") } else { (format!("all {n} themes"), "show every theme") };
                        let b = place(tiles);
                        tiles += 1;
                        tile_edge(f, view, b, s.max(1.0), 4.0 * s, pal.border);
                        word_tile(r, f, view, b, &[&words], scale);
                        tile(&mut hits, view, b, Btn::AllThemes, tip);
                    }
                    let b = place(tiles);
                    tiles += 1;
                    if ui.drag {
                        if let Some((y, h)) = seen(view, b[1], b[3]) {
                            f.rect(b[0], y, b[2], h, rgba(pal.selection, 0.72));
                        }
                        tile_edge(f, view, b, 2.0 * s, 4.0 * s, pal.foreground);
                        word_tile(r, f, view, b, &["drop it to import"], scale);
                    } else {
                        dashes(f, view, b, s, pal.border);
                        word_tile(r, f, view, b, &["import a file…", "or drop it here"], scale);
                    }
                    tile(&mut hits, view, b, Btn::ImportTheme, "choose theme files (.json): each is copied to the themes folder");
                    y += tiles.div_ceil(across) as f32 * (h + gap) - gap - row_h;
                }
                RowKind::Seg { choice, opts, selected, enabled } => {
                    let inner: Vec<f32> = opts.iter().map(|o| (r.ui_width(&o.label, UiWeight::Semibold, scale) + 20.0 * s).ceil()).collect();
                    let w = inner.iter().sum::<f32>() + 2.0 * s * (opts.len() + 1) as f32;
                    let rect = [x, y, w, row_h];
                    if show {
                        f.round_rect(x, y, w, row_h, 4.0 * s, c(pal.surface));
                        hairline_box(f, rect, 4.0 * s, s, pal.border);
                    }
                    let mut bx = x + 2.0 * s;
                    for (i, o) in opts.iter().enumerate() {
                        let on = *selected == Some(i);
                        let b = [bx, y + 2.0 * s, inner[i], row_h - 4.0 * s];
                        if show {
                            if on {
                                f.round_rect(b[0], b[1], b[2], b[3], 2.0 * s, rgba(pal.selection, 0.72));
                            }
                            let fg = if !*enabled { pal.border } else { pal.foreground };
                            r.ui_text(f, &o.label, bx + 10.0 * s, b[1], b[3], inner[i], c(fg), if on { UiWeight::Semibold } else { UiWeight::Regular }, scale);
                            if *enabled {
                                hits.actions.push((SetAction::Choose(*choice, o.value.clone()), b));
                            }
                            let tip = if on { format!("{} · chosen", o.tip) } else { o.tip.clone() };
                            hits.tips.push((b, tip));
                        }
                        bx += inner[i] + 2.0 * s;
                    }
                    if *enabled {
                        hits.stops.push((Stop::Seg { choice: *choice, values: opts.iter().map(|o| o.value.clone()).collect(), selected: *selected }, rect));
                    }
                    x += w + 12.0 * s;
                }
                RowKind::Field { field, text, placeholder, ok, rule, tip } => {
                    let fw = if *field == Field::FontSize { 64.0 * s } else { 200.0 * s };
                    let rect = [x, y, fw, row_h];
                    let active = editing_field == Some(*field);
                    if show {
                        f.round_rect(x, y, fw, row_h, 4.0 * s, c(pal.surface));
                        hairline_box(f, rect, 4.0 * s, s, if active { pal.foreground } else { pal.border });
                        let tx = x + 8.0 * s;
                        let tw = if text.is_empty() && !active {
                            r.ui_text(f, placeholder, tx, y, row_h, fw - 16.0 * s, c(pal.hint), UiWeight::Regular, scale);
                            0.0
                        } else {
                            r.ui_text(f, text, tx, y, row_h, fw - 16.0 * s, c(pal.foreground), UiWeight::Regular, scale)
                        };
                        if active && focused_window {
                            f.rect((tx + tw + 1.0 * s).min(x + fw - 4.0 * s), y + 6.0 * s, 2.0 * s, row_h - 12.0 * s, c(pal.cursor));
                        }
                        hits.actions.push((SetAction::Focus(*field), rect));
                        hits.tips.push((rect, tip.clone()));
                    }
                    hits.stops.push((Stop::Field(*field), rect));
                    x += fw + 8.0 * s;
                    if *field == Field::FontSize {
                        for (d, label, t) in [(-1, "−", "smaller · ⌘-"), (1, "+", "bigger · ⌘+")] {
                            let b = [x, y, row_h, row_h];
                            if show {
                                hairline_box(f, b, 4.0 * s, s, pal.border);
                                let lw = r.ui_width(label, UiWeight::Regular, scale);
                                r.ui_text(f, label, x + (row_h - lw) / 2.0, y, row_h, row_h, c(pal.foreground), UiWeight::Regular, scale);
                                hits.actions.push((SetAction::Step(d), b));
                                hits.tips.push((b, t.into()));
                            }
                            hits.stops.push((Stop::Button(SetAction::Step(d)), b));
                            x += row_h + 4.0 * s;
                        }
                        x += 4.0 * s;
                    }
                    if show {
                        r.ui_text_pt(f, rule, x, y, row_h, (ctl_right - x).max(0.0), c(if *ok { pal.label } else { pal.error }), UiWeight::Regular, 12.0, scale);
                    }
                }
                RowKind::Status { text, ok, buttons } => {
                    // The buttons keep their place; the text gives way.
                    let widths: Vec<f32> = buttons.iter().map(|(_, label, _)| button_w(r, label, scale)).collect();
                    let room = (ctl_right - x - widths.iter().map(|w| w + 8.0 * s).sum::<f32>() - 4.0 * s).max(0.0);
                    let full = r.ui_width(text, UiWeight::Regular, scale);
                    let w = full.min(room);
                    if show {
                        if room > 24.0 * s {
                            r.ui_text(f, text, x, y, row_h, room, c(if *ok { pal.label } else { pal.error }), UiWeight::Regular, scale);
                        }
                        if full > room {
                            hits.tips.push(([x, y, w, row_h], text.clone()));
                        }
                    }
                    x += w + 12.0 * s;
                    for ((a, label, tip), w) in buttons.iter().zip(widths) {
                        let b = [x, y + 2.0 * s, w, row_h - 4.0 * s];
                        if show {
                            outline_button(r, f, label, b[0], b[1], b[3], scale, pal.foreground, pal.border);
                            hits.actions.push((a.clone(), b));
                            hits.tips.push((b, tip.clone()));
                        }
                        hits.stops.push((Stop::Button(a.clone()), b));
                        x += w + 8.0 * s;
                    }
                }
            }
            if let Some(note) = &row.note {
                if show && x < ctl_right {
                    r.ui_text_pt(f, note, x, y, row_h, ctl_right - x, c(pal.label), UiWeight::Regular, 12.0, scale);
                }
            }
            y += row_h + row_gap;
        }
        if sec.place == Place::Across {
            col_y = [y; 2];
        } else {
            col_y[col] = y;
        }
    }
    ui.content_h = col_y[0].max(col_y[1]) - y0 + 24.0 * s;
    // A thin scroll indicator when the page is taller than the view.
    if ui.content_h > ui.view_h + 1.0 {
        let track = ui.view_h - 8.0 * s;
        let th = (track * ui.view_h / ui.content_h).max(24.0 * s);
        let ty = view.0 + 4.0 * s + (track - th) * (ui.scroll / (ui.content_h - ui.view_h).max(1.0));
        f.round_rect(right - 6.0 * s, ty, 3.0 * s, th, 1.5 * s, c(pal.border));
    }
    if let Some(i) = ui.focus {
        match hits.stops.get(i) {
            Some((_, rect)) if editing_field.is_none() && visible(rect[1], rect[3]) => focus_ring(f, *rect, s),
            None => ui.focus = None,
            _ => {}
        }
    }
    hits
}

/// A tile that is a button, where it can be seen.
fn tile(hits: &mut PageHits, view: (f32, f32), b: [f32; 4], what: Btn, tip: &str) {
    if let Some((y, h)) = seen(view, b[1], b[3]) {
        let part = [b[0], y, b[2], h];
        hits.actions.push((SetAction::Button(what), part));
        hits.tips.push((part, tip.into()));
    }
    hits.stops.push((Stop::Button(SetAction::Button(what)), b));
}

/// "ink by sennai · ink.json · chosen".
fn theme_tip(t: &Theme, chosen: bool) -> String {
    let by = if t.author.is_empty() { String::new() } else { format!(" by {}", t.author) };
    let from = if t.built_in { "comes with zenteru" } else { &t.id };
    format!("{}{by} · {from}{}", t.name, if chosen { " · chosen" } else { "" })
}

// ---- behaviour --------------------------------------------------------

pub fn sudo_auth_state() -> SudoAuth {
    let text = std::fs::read_to_string("/etc/pam.d/sudo_local").unwrap_or_default();
    let on = |m: &str| text.lines().any(|l| !l.trim_start().starts_with('#') && l.contains(m));
    match (on("pam_tid"), on("pam_u2f")) {
        (true, true) => SudoAuth::Both,
        (true, false) => SudoAuth::TouchId,
        (false, true) => SudoAuth::YubiKey,
        _ => SudoAuth::None,
    }
}

/// "Asia/Seoul (KST) · from macOS".
fn zone_text() -> String {
    let name = std::fs::read_link("/etc/localtime")
        .ok()
        .and_then(|p| p.to_string_lossy().split("zoneinfo/").nth(1).map(String::from))
        .unwrap_or_else(|| "local time".into());
    let (clock, _) = crate::clock::now();
    let abbr = clock.rsplit(' ').next().filter(|a| a.chars().all(|c| c.is_ascii_alphabetic() || c == '+' || c == '-' || c.is_ascii_digit()) && !a.contains(':')).unwrap_or("");
    if abbr.is_empty() { format!("{name} · from macOS") } else { format!("{name} ({abbr}) · from macOS") }
}

fn user_plugin_count() -> usize {
    let dir = crate::platform::support_dir().join("plugins");
    std::fs::read_dir(dir).map(|rd| rd.flatten().filter(|e| e.path().join("plugin.json").is_file()).count()).unwrap_or(0)
}

impl App {
    pub fn settings_snap(&self) -> Snap {
        let regs = |kind: &str| self.api.as_ref().map(|a| a.registrations(kind)).unwrap_or_default();
        let mut helpers: Vec<String> = regs("agent").iter().map(|r| self.agent_name(r)).collect();
        helpers.dedup();
        let commands = regs("command");
        let running = commands.iter().any(|r| r.handler == "complete.enable.shell");
        let providers = regs("completion_provider");
        let has = |h: &str| providers.iter().any(|r| r.handler == h);
        let completion = running.then(|| {
            if has("complete.provider.jiskorean") {
                Completion::MenuJis
            } else if has("complete.provider.shell") {
                Completion::Menu
            } else {
                Completion::Shell
            }
        });
        Snap {
            themes: self.themes.clone(),
            theme: self.theme.clone(),
            glass: self.glass,
            glass_ok: crate::view::blur_available(),
            sino: SinoDisplay::current(),
            font_size: self.renderer.font_size,
            latin: self.renderer.latin_font.clone().unwrap_or_default(),
            splash: self.splash_on,
            zone: zone_text(),
            cmd_chord: self.cmd_chord_on,
            opt_chord: self.opt_chord_to,
            helpers,
            default_agent: self.default_agent.clone(),
            right_w: self.right_w,
            completion,
            sudo: sudo_auth_state(),
            user_plugins: user_plugin_count(),
            editing: self.settings_ui.editing.clone(),
        }
    }

    /// ⌘, and the header's `settings` button: focus the settings tab, or
    /// open one next to the current tab of `wid`.
    pub fn open_settings(&mut self, wid: &str) {
        if let Some(tid) = self.windows.iter().flat_map(|w| w.tabs.iter()).find(|t| t.is_settings()).map(|t| t.id.clone()) {
            self.activate_tab(&tid);
            return;
        }
        let Some(wi) = self.win_index(wid) else { return };
        let tid = self.new_id('t');
        let w = &mut self.windows[wi];
        let at = if w.tabs.is_empty() { 0 } else { (w.active + 1).min(w.tabs.len()) };
        w.tabs.insert(at, Tab { id: tid.clone(), kind: TabKind::Settings, title: None });
        w.active = at;
        w.palette = None;
        w.dirty = true;
        self.settings_ui = SettingsUi::default();
        self.emit_layout();
    }

    /// Save one setting and note it at the top of the page.
    pub fn save_setting(&mut self, key: &str, value: impl Into<zenteru_term::json::Json>) {
        self.settings_ui.saved = Some(match settings::set(key, value) {
            Ok(()) => Ok(crate::clock::hhmm()),
            Err(e) => Err(format!("couldn't save settings.json: {e} · check that ~/Library/Application Support/zenteru is writable")),
        });
        self.windows.iter_mut().for_each(|w| w.dirty = true);
    }

    /// Draw every window in the chosen theme from now on.
    fn apply_theme(&mut self) {
        let colors = self.themes.chosen(&self.theme).colors;
        let was = pal::current();
        if *was == colors {
            return;
        }
        let turned = was.light != colors.light;
        pal::set(colors);
        let here = self.glass_here();
        for w in &mut self.windows {
            w.handle.set_theme(self.glass);
            if turned {
                w.shade.set(here, colors.light, std::time::Instant::now());
            }
            w.dirty = true;
        }
    }

    /// Choose a theme, by id, and save the choice.
    pub fn set_theme(&mut self, id: &str) {
        if self.themes.get(id).is_some() {
            self.theme = id.to_string();
            self.apply_theme();
            self.mind_theme("");
            self.save_setting("theme", id);
        }
    }

    /// Window `wid` has come to the front: files of the themes folder may
    /// have been edited, added or taken away meanwhile.
    pub fn themes_stirred(&mut self, wid: &str) {
        let dir = themes::dir();
        if self.themes.stale(&dir) {
            self.themes = Rc::new(Themes::read(&dir));
            self.apply_theme();
            self.windows.iter_mut().for_each(|w| w.dirty = true);
        }
        self.mind_theme(wid);
    }

    /// Say in window `wid` why the chosen theme isn't the one in use, once
    /// for each reason, and take that back when it is again.
    fn mind_theme(&mut self, wid: &str) {
        let why = self.themes.missing(&self.theme);
        if why == self.theme_missed {
            return;
        }
        if let Some(old) = self.theme_missed.take() {
            self.notices.notices.retain(|n| n.text != old);
        }
        if let Some(why) = &why {
            self.notice(wid, why, Some(crate::notices::NoticeAction::OpenSettings));
        }
        self.theme_missed = why;
    }

    /// Copy theme files into the themes folder; the theme of a single one
    /// is chosen too. The top of the page says what came of it.
    pub fn import_themes(&mut self, paths: &[PathBuf]) {
        let dir = themes::dir();
        let (mut done, mut failed) = (Vec::new(), Vec::new());
        for path in paths {
            match themes::import(path, &dir, &self.themes) {
                Ok(i) => {
                    if !i.known {
                        self.themes = Rc::new(Themes::read(&dir));
                    }
                    done.push(i);
                }
                Err(why) => failed.push(why),
            }
        }
        if let ([one], []) = (done.as_slice(), failed.as_slice()) {
            self.set_theme(&one.id);
        } else if done.iter().any(|i| !i.known) {
            // Where the new ones are is up to their names.
            self.settings_ui.all_themes = true;
        }
        self.settings_ui.imported = import_said(&done, &failed);
        self.settings_ui.scroll = 0.0;
        self.windows.iter_mut().for_each(|w| w.dirty = true);
    }

    /// Files dropped on the page.
    pub fn drop_on_settings(&mut self, paths: &[PathBuf]) {
        let files: Vec<PathBuf> = paths.iter().filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("json"))).cloned().collect();
        if files.is_empty() {
            self.settings_ui.imported = Some(Err("only theme files can be dropped here: their names end in .json".into()));
            self.settings_ui.scroll = 0.0;
            self.windows.iter_mut().for_each(|w| w.dirty = true);
        } else {
            self.import_themes(&files);
        }
    }

    /// Fonts changed (size, Latin font, Sino forms): rebuild them and fit
    /// every window's grid again.
    pub fn refont(&mut self) {
        self.renderer.reset();
        let ids: Vec<String> = self.windows.iter().map(|w| w.id.clone()).collect();
        for id in ids {
            if let Some(w) = self.win(&id) {
                w.layout.cols = 0;
            }
            self.relayout(&id);
        }
        let sids: Vec<String> = self.sessions.keys().cloned().collect();
        for sid in sids {
            self.mark_dirty(&sid);
        }
    }

    pub fn choose(&mut self, wid: &str, choice: Choice, value: &str) {
        match choice {
            Choice::Theme => self.set_theme(value),
            Choice::Glass => {
                if let Some(g) = Glass::parse(value) {
                    self.set_glass(g);
                }
            }
            Choice::Sino => {
                let v = SinoDisplay::parse(value);
                SinoDisplay::set(v);
                self.save_setting("sino_display", v.as_str());
                self.refont();
            }
            Choice::Splash => {
                self.splash_on = value == "on";
                self.save_setting("splash", self.splash_on);
            }
            Choice::CmdChord => {
                self.cmd_chord_on = value == "on";
                self.save_setting("command_chord", self.cmd_chord_on);
            }
            Choice::OptChord => {
                if let Some(v) = OptChord::parse(value) {
                    self.opt_chord_to = v;
                    self.save_setting("option_chord", v.as_str());
                }
            }
            Choice::Helper => {
                self.default_agent = (!value.is_empty()).then(|| value.to_string());
                let v = self.default_agent.clone();
                self.save_setting("default_agent", v.map(zenteru_term::json::Json::from).unwrap_or(zenteru_term::json::Json::Null));
            }
            Choice::RightW => {
                self.right_w = RightW::parse(value);
                self.save_setting("right_cmd_w", self.right_w.as_str());
            }
            Choice::Completion => {
                let c = match value {
                    "menu" => Completion::Menu,
                    "menu-jis" => Completion::MenuJis,
                    _ => Completion::Shell,
                };
                // The complete plugin keeps its own settings (complete.json);
                // the page shows its state once it has switched.
                for h in c.commands() {
                    self.invoke_command_args(wid, h, zenteru_term::json::Json::obj().with("source", "settings"));
                }
                self.settings_ui.saved = Some(Ok(crate::clock::hhmm()));
            }
        }
        if let Some(w) = self.win(wid) {
            w.dirty = true;
        }
    }

    pub fn set_font_size_saved(&mut self, pt: f64) {
        let pt = pt.clamp(settings::FONT_MIN, settings::FONT_MAX);
        if (pt - self.renderer.font_size).abs() > f64::EPSILON {
            self.set_font_size(pt);
        }
        self.save_setting("font_size", pt);
    }

    fn settings_button(&mut self, wid: &str, b: Btn) {
        let open = |what: &std::path::Path| {
            let _ = std::fs::create_dir_all(what);
            let mut cmd = std::process::Command::new("/usr/bin/open");
            cmd.arg(what);
            crate::platform::run_detached(cmd);
        };
        match b {
            Btn::ImportTheme => self.import_asked = true,
            Btn::ShowThemes => open(&themes::dir()),
            Btn::AllThemes => self.settings_ui.all_themes = !self.settings_ui.all_themes,
            Btn::TimeZone => {
                let mut cmd = std::process::Command::new("/usr/bin/open");
                cmd.arg("x-apple.systempreferences:com.apple.Date-Time-Settings.extension");
                crate::platform::run_detached(cmd);
            }
            Btn::ShowPlugins => open(&crate::platform::support_dir().join("plugins")),
            Btn::OpenLogs => open(&crate::platform::log_dir()),
            Btn::TouchId => self.set_up_touch_id(wid),
        }
    }

    /// `zenteru sudo-auth` in a new tab.
    pub fn set_up_touch_id(&mut self, wid: &str) {
        let exe = std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| "zenteru".into());
        if let Some((_, sid)) = self.new_tab(wid, None, None, None) {
            self.enter_first(&sid, format!("{} sudo-auth", zenteru_term::input::shell_quote(&exe)));
        }
    }

    pub fn settings_act(&mut self, wid: &str, a: SetAction) {
        if !matches!(a, SetAction::Focus(_)) {
            self.commit_field(wid);
        }
        self.settings_ui.imported = None;
        match a {
            SetAction::Choose(ch, v) => self.choose(wid, ch, &v),
            SetAction::Focus(f) => {
                if self.settings_ui.editing.as_ref().is_some_and(|(g, _)| *g == f) {
                    return;
                }
                self.commit_field(wid);
                let text = match f {
                    Field::FontSize => settings::font_size_text(self.renderer.font_size),
                    Field::LatinFont => self.renderer.latin_font.clone().unwrap_or_default(),
                };
                self.settings_ui.editing = Some((f, text));
            }
            SetAction::Step(d) => {
                let v = (self.renderer.font_size.round() + d as f64).clamp(settings::FONT_MIN, settings::FONT_MAX);
                self.set_font_size_saved(v);
            }
            SetAction::Button(b) => self.settings_button(wid, b),
        }
        if let Some(w) = self.win(wid) {
            w.dirty = true;
        }
    }

    /// Leave the field being edited, applying what's in it when it passes
    /// its rule (else the old value stays).
    pub fn commit_field(&mut self, wid: &str) {
        let Some((f, text)) = self.settings_ui.editing.take() else { return };
        match f {
            Field::FontSize => {
                if let Some(v) = settings::parse_font_size(&text) {
                    self.set_font_size_saved(v);
                }
            }
            Field::LatinFont => {
                let t = text.trim().to_string();
                if t.is_empty() || crate::font::font_exists(&t) {
                    let v = (!t.is_empty()).then_some(t.clone());
                    if v != self.renderer.latin_font {
                        self.renderer.latin_font = v;
                        self.refont();
                    }
                    self.save_setting("font", t);
                }
            }
        }
        if let Some(w) = self.win(wid) {
            w.dirty = true;
        }
    }

    /// A click on the settings page.
    pub fn settings_mouse(&mut self, wid: &str, x: f32, y: f32) {
        let Some(wi) = self.win_index(wid) else { return };
        let hit = self.windows[wi].hits.page.actions.iter().find(|(_, r)| inside(*r, x, y)).map(|(a, _)| a.clone());
        self.settings_ui.focus = None;
        match hit {
            Some(a) => self.settings_act(wid, a),
            None => self.commit_field(wid),
        }
        if let Some(w) = self.win(wid) {
            w.dirty = true;
        }
    }

    /// Scroll so that this part of the page, where it was last drawn, can be
    /// seen.
    fn reveal(&mut self, wi: usize, rect: [f32; 4]) {
        let l = &self.windows[wi].layout;
        let margin = 12.0 * l.scale as f32;
        let over = rect[1] - margin - l.tabbar_h;
        let under = rect[1] + rect[3] + margin - (l.h - l.status_h);
        if over < 0.0 {
            self.settings_ui.scroll += over;
        } else if under > 0.0 {
            self.settings_ui.scroll += under;
        }
    }

    pub fn settings_scroll(&mut self, wid: &str, dy_px: f64) {
        self.settings_ui.scroll -= dy_px as f32;
        if let Some(w) = self.win(wid) {
            w.dirty = true;
        }
    }

    /// Text typed while the settings tab is up (into the field being edited).
    pub fn settings_text(&mut self, wid: &str, text: &str) {
        let Some((f, buf)) = self.settings_ui.editing.as_mut() else { return };
        buf.push_str(&text.replace(['\n', '\r'], ""));
        let (f, buf) = (*f, buf.clone());
        if f == Field::FontSize {
            // The rule ticks as you type; a size that passes applies at once.
            if let Some(v) = settings::parse_font_size(&buf) {
                self.set_font_size_saved(v);
            }
        }
        if let Some(w) = self.win(wid) {
            w.dirty = true;
        }
    }

    /// Keys on the settings page. False: let the IME have it (text for a
    /// field comes back through `settings_text`).
    pub fn settings_key(&mut self, wid: &str, key: &Key, mods: Mods) -> bool {
        let Some(wi) = self.win_index(wid) else { return true };
        self.windows[wi].dirty = true;
        let places = self.windows[wi].hits.page.stops.clone();
        let stops: Vec<Stop> = places.iter().map(|(s, _)| s.clone()).collect();
        if let Some((f, buf)) = self.settings_ui.editing.as_mut() {
            let f = *f;
            match key {
                Key::Backspace if mods.cmd => buf.clear(),
                Key::Backspace => {
                    buf.pop();
                }
                Key::Enter => {
                    self.commit_field(wid);
                    self.settings_ui.focus = stops.iter().position(|s| *s == Stop::Field(f));
                }
                Key::Escape => {
                    self.settings_ui.editing = None;
                    self.settings_ui.focus = stops.iter().position(|s| *s == Stop::Field(f));
                }
                Key::Tab => {
                    self.commit_field(wid);
                    let at = stops.iter().position(|s| *s == Stop::Field(f)).unwrap_or(0);
                    let to = step(at, stops.len(), mods.shift);
                    self.settings_ui.focus = Some(to);
                    if let Some((_, rect)) = places.get(to) {
                        self.reveal(wi, *rect);
                    }
                }
                Key::Up | Key::Down if f == Field::FontSize => {
                    self.settings_ui.editing = None;
                    self.settings_act(wid, SetAction::Step(if *key == Key::Up { 1 } else { -1 }));
                    self.settings_ui.editing = Some((f, settings::font_size_text(self.renderer.font_size)));
                }
                Key::Text(_) if mods.ctrl || mods.cmd => {}
                Key::Text(_) => return false,
                _ => {}
            }
            if let Some((Field::FontSize, buf)) = &self.settings_ui.editing {
                if let Some(v) = settings::parse_font_size(buf) {
                    self.set_font_size_saved(v);
                }
            }
            return true;
        }
        let n = stops.len();
        let focused = self.settings_ui.focus.and_then(|i| stops.get(i)).cloned();
        if let Some(Stop::Themes { ids, cards, selected, across }) = &focused {
            if let Some(next) = card_step(key, *selected, ids.len(), *across) {
                if next != *selected {
                    self.settings_act(wid, SetAction::Choose(Choice::Theme, ids[next].clone()));
                    self.reveal(wi, cards[next]);
                }
                return true;
            }
        }
        match key {
            Key::Tab if n > 0 => {
                // From the top (or the bottom) of what is in view.
                let l = &self.windows[wi].layout;
                let (top, bottom) = (l.tabbar_h, l.h - l.status_h);
                let in_view = |(_, r): &(Stop, [f32; 4])| r[1] >= top && r[1] + r[3] <= bottom;
                let to = match self.settings_ui.focus {
                    Some(i) => step(i, n, mods.shift),
                    None if mods.shift => places.iter().rposition(in_view).unwrap_or(n - 1),
                    None => places.iter().position(in_view).unwrap_or(0),
                };
                self.settings_ui.focus = Some(to);
                self.reveal(wi, places[to].1);
            }
            Key::Escape => self.settings_ui.focus = None,
            Key::Left | Key::Right => {
                if let Some(Stop::Seg { choice, values, selected }) = focused {
                    let k = values.len();
                    let cur = selected.unwrap_or(0);
                    let next = if *key == Key::Left { (cur + k - 1) % k } else { (cur + 1) % k };
                    if Some(next) != selected {
                        self.settings_act(wid, SetAction::Choose(choice, values[next].clone()));
                    }
                }
            }
            Key::Enter | Key::Text(_) if matches!(key, Key::Enter) || *key == Key::Text(" ".into()) => match focused {
                Some(Stop::Button(a)) => self.settings_act(wid, a),
                Some(Stop::Field(f)) => self.settings_act(wid, SetAction::Focus(f)),
                _ => {}
            },
            Key::Up | Key::PageUp => self.settings_ui.scroll -= if *key == Key::Up { 40.0 } else { self.settings_ui.view_h * 0.9 },
            Key::Down | Key::PageDown => self.settings_ui.scroll += if *key == Key::Down { 40.0 } else { self.settings_ui.view_h * 0.9 },
            Key::Home => self.settings_ui.scroll = 0.0,
            Key::End => self.settings_ui.scroll = f32::MAX,
            _ => {}
        }
        true
    }
}

/// The card that ←, →, ↑ or ↓ leads to from the one at `i`: ← and → go
/// round, ↑ and ↓ stop at the first and the last row (None: the key is for
/// the page, which scrolls).
fn card_step(key: &Key, i: usize, n: usize, across: usize) -> Option<usize> {
    match key {
        Key::Left => Some(step(i, n, true)),
        Key::Right => Some(step(i, n, false)),
        Key::Up => i.checked_sub(across),
        Key::Down => Some(i + across).filter(|to| *to < n),
        _ => None,
    }
}

/// What the top of the page says of an import.
fn import_said(done: &[themes::Import], failed: &[String]) -> Option<Result<String, String>> {
    let new: Vec<&str> = done.iter().filter(|i| !i.known).map(|i| i.name.as_str()).collect();
    let good = match done {
        [] => None,
        [one] if one.known => Some(format!("{} is already here", one.name)),
        [one] if one.unknown.is_empty() => Some(format!("imported {}", one.name)),
        [one] => Some(format!("imported {} · it also names {}, which zenteru doesn't know", one.name, one.unknown.join(", "))),
        _ => Some(match new.as_slice() {
            [] => "those themes are already here".into(),
            [one] => format!("imported {one}"),
            [some @ .., last] if some.len() < 3 => format!("imported {} and {last}", some.join(", ")),
            more => format!("imported {} themes", more.len()),
        }),
    };
    match failed {
        [] => good.map(Ok),
        [why, rest @ ..] => {
            let more = if rest.is_empty() { String::new() } else { format!(" · {} more can't be used", rest.len()) };
            Some(Err(format!("{why}{more}{}", good.map(|g| format!(" · {g}")).unwrap_or_default())))
        }
    }
}

fn step(i: usize, n: usize, back: bool) -> usize {
    if n == 0 {
        0
    } else if back {
        (i + n - 1) % n
    } else {
        (i + 1) % n
    }
}

fn inside(r: [f32; 4], x: f32, y: f32) -> bool {
    x >= r[0] && x < r[0] + r[2] && y >= r[1] && y < r[1] + r[3]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap() -> Snap {
        Snap {
            themes: Rc::new(Themes::built_in()),
            theme: "sakura-night".into(),
            glass: Glass::Glass,
            glass_ok: true,
            sino: SinoDisplay::Ja,
            font_size: 13.0,
            latin: String::new(),
            splash: true,
            zone: "Asia/Seoul (KST) · from macOS".into(),
            cmd_chord: true,
            opt_chord: OptChord::Agent,
            helpers: vec!["claude".into(), "codex".into()],
            default_agent: None,
            right_w: RightW::Ask,
            completion: Some(Completion::Shell),
            sudo: SudoAuth::None,
            user_plugins: 2,
            editing: None,
        }
    }

    fn row<'a>(secs: &'a [Section], label: &str) -> &'a Row {
        secs.iter().flat_map(|s| s.rows.iter()).find(|r| r.label == label).unwrap()
    }

    fn seg_of(r: &Row) -> (Vec<String>, Option<usize>, bool) {
        match &r.kind {
            RowKind::Seg { opts, selected, enabled, .. } => (opts.iter().map(|o| o.label.clone()).collect(), *selected, *enabled),
            _ => panic!("not a choice"),
        }
    }

    #[test]
    fn groups_and_columns() {
        let secs = sections(&snap());
        let titles: Vec<(&str, Place)> = secs.iter().map(|s| (s.title, s.place)).collect();
        assert_eq!(titles, [("theme", Place::Across), ("appearance", Place::Left), ("date and time", Place::Left), ("keys", Place::Right), ("plugins", Place::Right)]);
    }

    #[test]
    fn every_option_is_named() {
        let secs = sections(&snap());
        assert_eq!(seg_of(row(&secs, "⌥ + ⌥ opens")), (vec!["agentic helper".into(), "commands".into(), "nothing".into()], Some(0), true));
        assert_eq!(seg_of(row(&secs, "⌘ + ⌘, ⌥ + ⌘ open commands")), (vec!["on".into(), "off".into()], Some(0), true));
        assert_eq!(seg_of(row(&secs, "window")), (vec!["solid".into(), "frosted".into(), "glass".into(), "clear".into()], Some(2), true));
        assert_eq!(seg_of(row(&secs, "helper")).0, ["last used", "claude", "codex"]);
        assert_eq!(seg_of(row(&secs, "helper")).1, Some(0));
        assert_eq!(seg_of(row(&secs, "right ⌘W")).0, ["ask in the tab", "close now"]);
        assert_eq!(seg_of(row(&secs, "launch splash")), (vec!["on".into(), "off".into()], Some(0), true));
        assert_eq!(seg_of(row(&secs, "sino characters")).0, ["ja 新字体", "ko 漢字", "sg 简体"]);
        // Every label is lowercase apart from data and key glyphs.
        for r in secs.iter().flat_map(|s| s.rows.iter()) {
            assert_eq!(r.label, r.label.to_lowercase().replace("⌘w", "⌘W"), "{}", r.label);
        }
    }

    /// A theme more or less, for how many there are.
    fn with_themes(n: usize, chosen: usize) -> Snap {
        let mut s = snap();
        let mut t = Themes::built_in();
        let first = t.all[0].clone();
        t.all = (0..n).map(|i| Theme { id: format!("{i}.json"), name: format!("theme {i}"), built_in: false, ..first.clone() }).collect();
        (s.themes, s.theme) = (Rc::new(t), format!("{chosen}.json"));
        s
    }

    #[test]
    fn themes_have_a_card_each() {
        let secs = sections(&with_themes(3, 2));
        let RowKind::Themes { themes, selected } = &secs[0].rows[0].kind else { panic!("no themes") };
        assert_eq!((themes.all.len(), *selected), (3, 2));
        // A theme that went missing leaves the first one chosen: it is drawn.
        let mut s = with_themes(3, 2);
        s.theme = "gone.json".into();
        let RowKind::Themes { selected: 0, .. } = sections(&s)[0].rows[0].kind else { panic!("not the first") };
        let files = |s: &Snap| match &row(&sections(s), "theme files").kind {
            RowKind::Status { text, ok, .. } => (text.clone(), *ok),
            _ => panic!(),
        };
        assert_eq!(files(&s), ("3 of your own".into(), true));
        assert_eq!(files(&snap()), ("none of your own yet".into(), true));
        let mut t = Themes::built_in();
        t.unread = vec!["a.json isn't JSON".into(), "b.json has no \"name\"".into()];
        s.themes = Rc::new(t);
        assert_eq!(files(&s), ("a.json isn't JSON · 1 more can't be used".into(), false));
    }

    #[test]
    fn many_themes_fold_but_never_the_chosen_one() {
        // Twelve places in two rows of six: one is for importing.
        assert_eq!(cards(1, 0, 6, false), (vec![0], false));
        assert_eq!(cards(11, 10, 6, false), ((0..11).collect(), false));
        // Another is for the rest, once they don't all fit.
        assert_eq!(cards(12, 3, 6, false), ((0..10).collect(), true));
        assert_eq!(cards(400, 399, 6, false), ((0..9).chain([399]).collect(), true));
        assert_eq!(cards(400, 399, 6, true), ((0..400).collect(), false));
        // However narrow the page.
        assert_eq!(cards(400, 7, 1, false), (vec![7], true));
        for (n, chosen, across) in [(1, 0, 1), (2, 1, 1), (3, 2, 2), (30, 29, 3), (30, 0, 9)] {
            let (shown, folded) = cards(n, chosen, across, false);
            assert!(shown.contains(&chosen) && shown.is_sorted(), "{n} {chosen} {across}: {shown:?}");
            assert!(folded == (shown.len() < n) && shown.len() + usize::from(folded) < (across * CARD_ROWS).max(3));
        }
    }

    #[test]
    fn arrows_go_through_the_cards() {
        let go = |k: Key, i: usize| card_step(&k, i, 11, 6);
        assert_eq!((go(Key::Right, 0), go(Key::Left, 0), go(Key::Right, 10)), (Some(1), Some(10), Some(0)));
        assert_eq!((go(Key::Down, 1), go(Key::Up, 7)), (Some(7), Some(1)));
        // No card there: the page scrolls.
        assert_eq!((go(Key::Up, 1), go(Key::Down, 7), go(Key::Down, 5), go(Key::Enter, 0)), (None, None, None, None));
    }

    #[test]
    fn what_an_import_says() {
        let i = |name: &str, known: bool, unknown: &[&str]| themes::Import { id: format!("{name}.json"), name: name.into(), known, unknown: unknown.iter().map(|u| u.to_string()).collect() };
        let said = |done: &[themes::Import], failed: &[&str]| import_said(done, &failed.iter().map(|f| f.to_string()).collect::<Vec<_>>());
        let ok = |t: &str| Some(Ok(t.to_string()));
        assert_eq!(said(&[], &[]), None);
        assert_eq!(said(&[i("ink", false, &[])], &[]), ok("imported ink"));
        assert_eq!(said(&[i("ink", true, &[])], &[]), ok("ink is already here"));
        assert_eq!(said(&[i("ink", false, &["lable"])], &[]), ok("imported ink · it also names lable, which zenteru doesn't know"));
        assert_eq!(said(&[i("ink", false, &[]), i("ash", false, &[]), i("x", true, &[])], &[]), ok("imported ink and ash"));
        let many: Vec<_> = ["a", "b", "c", "d", "e"].iter().map(|n| i(n, false, &[])).collect();
        assert_eq!((said(&many[..3], &[]), said(&many, &[])), (ok("imported a, b and c"), ok("imported 5 themes")));
        assert_eq!(said(&[i("ink", true, &[]), i("ash", false, &[])], &[]), ok("imported ash"));
        assert_eq!(said(&[i("ink", true, &[]), i("ash", true, &[])], &[]), ok("those themes are already here"));
        assert_eq!(said(&[], &["a.json isn't JSON", "b.json isn't JSON"]), Some(Err("a.json isn't JSON · 1 more can't be used".into())));
        assert_eq!(said(&[i("ink", false, &[])], &["a.json isn't JSON"]), Some(Err("a.json isn't JSON · imported ink".into())));
    }

    #[test]
    fn helper_not_running_and_none_installed() {
        let mut s = snap();
        s.default_agent = Some("gemini".into());
        let secs = sections(&s);
        let (labels, sel, _) = seg_of(row(&secs, "helper"));
        assert_eq!(labels.last().unwrap(), "gemini (not running)");
        assert_eq!(sel, Some(3));
        s.helpers.clear();
        s.default_agent = None;
        let secs = sections(&s);
        assert!(row(&secs, "helper").note.as_deref().unwrap().starts_with("none installed"));
        // Case-insensitive match picks the running helper.
        let mut s = snap();
        s.default_agent = Some("Claude".into());
        assert_eq!(seg_of(row(&sections(&s), "helper")).1, Some(1));
    }

    #[test]
    fn window_is_solid_where_nothing_can_be_blurred() {
        let tip = |s: &Snap| match &row(&sections(s), "window").kind {
            RowKind::Seg { opts, .. } => opts[2].tip.clone(),
            _ => panic!(),
        };
        let mut s = snap();
        assert!(tip(&s).contains("thicker over something bright"));
        let mut t = Themes::built_in();
        t.all[0].colors.light = true;
        s.themes = Rc::new(t);
        assert!(tip(&s).contains("thicker over something dark"), "dark text is lost in the dark");
        let mut s = snap();
        s.glass = Glass::Clear;
        assert_eq!(seg_of(row(&sections(&s), "window")).1, Some(3));
        s.glass_ok = false;
        let secs = sections(&s);
        assert_eq!(seg_of(row(&secs, "window")), (vec!["solid".into(), "frosted".into(), "glass".into(), "clear".into()], Some(0), false));
        assert!(row(&secs, "window").note.is_some());
    }

    #[test]
    fn no_setting_names_black_magic() {
        for sec in sections(&snap()) {
            for r in &sec.rows {
                let mut text = r.label.clone();
                if let RowKind::Seg { opts, .. } = &r.kind {
                    for o in opts {
                        text.push_str(&format!(" {} {}", o.label, o.tip));
                    }
                }
                assert!(!text.to_lowercase().contains("magic") && !text.contains('@'), "{text}");
            }
        }
    }

    #[test]
    fn completion_disabled_without_the_plugin() {
        let mut s = snap();
        s.completion = Some(Completion::MenuJis);
        assert_eq!(seg_of(row(&sections(&s), "tab completion")).1, Some(2));
        s.completion = None;
        let secs = sections(&s);
        let (_, sel, enabled) = seg_of(row(&secs, "tab completion"));
        assert_eq!((sel, enabled), (None, false));
        assert!(row(&secs, "tab completion").note.is_some());
    }

    #[test]
    fn font_size_rule_ticks_while_typing() {
        let mut s = snap();
        s.editing = Some((Field::FontSize, "4".into()));
        match &row(&sections(&s), "font size").kind {
            RowKind::Field { text, ok, rule, .. } => {
                assert_eq!(text, "4");
                assert!(!ok);
                assert!(rule.starts_with('✗'));
            }
            _ => panic!(),
        }
        s.editing = Some((Field::FontSize, "14".into()));
        match &row(&sections(&s), "font size").kind {
            RowKind::Field { ok, rule, .. } => assert!(*ok && rule == "✓ 9–32 pt"),
            _ => panic!(),
        }
    }

    #[test]
    fn completion_commands() {
        assert_eq!(Completion::Shell.commands(), ["complete.disable.jiskorean", "complete.disable.shell"]);
        assert_eq!(Completion::MenuJis.commands(), ["complete.enable.shell", "complete.enable.jiskorean"]);
    }

    #[test]
    fn status_line_says_when_it_saved() {
        let mut ui = SettingsUi::default();
        assert!(!status_line(&ui).1);
        ui.saved = Some(Ok("14:05".into()));
        assert_eq!(status_line(&ui).0, "saved 14:05 · changes apply to every window");
        // An import saves too, but what came of it is the news.
        ui.imported = Some(Ok("imported ink".into()));
        assert_eq!(status_line(&ui), ("imported ink".into(), false));
        ui.imported = None;
        ui.saved = Some(Err("couldn't save".into()));
        assert!(status_line(&ui).1);
    }

    #[test]
    fn sudo_and_plugins_rows() {
        let secs = sections(&snap());
        match &row(&secs, "touch id for sudo").kind {
            RowKind::Status { text, buttons, .. } => {
                assert_eq!(text, "not set up");
                assert_eq!(buttons[0].1, "set up touch id");
            }
            _ => panic!(),
        }
        match &row(&secs, "user plugins").kind {
            RowKind::Status { text, buttons, .. } => {
                assert_eq!(text, "2 installed");
                assert_eq!(buttons.iter().map(|b| b.1.as_str()).collect::<Vec<_>>(), ["show in finder", "open logs"]);
            }
            _ => panic!(),
        }
    }

    #[test]
    fn tab_steps_wrap() {
        assert_eq!(step(0, 3, true), 2);
        assert_eq!(step(2, 3, false), 0);
        assert_eq!(step(0, 0, false), 0);
    }
}
