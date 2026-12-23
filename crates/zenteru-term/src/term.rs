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

#[derive(Clone, Debug)]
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
    links: Vec<Arc<str>>,
    /// The id of each link in `links`, to find one again without a search.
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
}

const DEFAULT_SCROLLBACK: usize = 10_000;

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
    /// plus the cursor's grapheme index in it.
    pub fn edit_line(&self) -> (String, usize) {
        self.edit_line_over(u64::MAX).unwrap_or_default()
    }

    /// `edit_line`, or `None` when the rows the line runs over hold more
    /// than `max_cells` cells. For callers that ask after every burst of
    /// output: megabytes printed without a line break are one logical line
    /// under the cursor, no command line, and gathering them takes tens of
    /// milliseconds.
    pub fn edit_line_up_to(&self, max_cells: usize) -> Option<(String, usize)> {
        self.edit_line_over((max_cells / self.cols) as u64)
    }

    /// `edit_line` if the line runs over at most `max_rows` rows.
    fn edit_line_over(&self, max_rows: u64) -> Option<(String, usize)> {
        let (cy, cx) = self.cursor_abs();
        let start = match self.prompt.input_start {
            Some(s) if self.prompt.phase == PromptPhase::Editing && s <= (cy, cx) => s,
            _ => {
                let mut l = cy;
                while l > self.dropped && self.line(l - 1).is_some_and(|r| r.wrapped) {
                    l -= 1;
                    if cy - l >= max_rows {
                        return None;
                    }
                }
                (l, 0)
            }
        };
        let mut end_line = cy;
        while self.line(end_line).is_some_and(|r| r.wrapped) {
            end_line += 1;
        }
        if end_line - start.0 >= max_rows {
            return None;
        }
        let before = self.text_range(start, (cy, cx));
        let mut all = self.text_range(start, (end_line, self.cols));
        all.truncate(all.trim_end_matches(' ').len());
        let cursor = zenteru_text::text::grapheme_count(&before);
        Some((all, cursor))
    }

    /// The text of `edit_line` without the cursor's place in it: counting
    /// graphemes up to the cursor is most of what `edit_line` costs, and
    /// who only reads the line (the remembered-password check, on every
    /// change of the screen) has no use for it.
    pub fn edit_text(&self) -> String {
        self.edit_text_up_to(usize::MAX).unwrap_or_default()
    }

    /// `edit_text`, or `None` when the rows the line runs over hold more
    /// than `max_cells` cells (as `edit_line_up_to`).
    pub fn edit_text_up_to(&self, max_cells: usize) -> Option<String> {
        let max_rows = (max_cells / self.cols) as u64;
        let (cy, cx) = self.cursor_abs();
        let start = match self.prompt.input_start {
            Some(s) if self.prompt.phase == PromptPhase::Editing && s <= (cy, cx) => s,
            _ => {
                let mut l = cy;
                while l > self.dropped && self.line(l - 1).is_some_and(|r| r.wrapped) {
                    l -= 1;
                    if cy - l >= max_rows {
                        return None;
                    }
                }
                (l, 0)
            }
        };
        let mut end_line = cy;
        while self.line(end_line).is_some_and(|r| r.wrapped) {
            end_line += 1;
        }
        if end_line - start.0 >= max_rows {
            return None;
        }
        let mut all = self.text_range(start, (end_line, self.cols));
        all.truncate(all.trim_end_matches(' ').len());
        Some(all)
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
        if x > 0 && x < row.cells.len() && row.cells[x].is_spacer() {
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
        }
    }

    fn reset(&mut self) {
        let (c, r, px) = (self.cols, self.rows, self.cell_px);
        let sb = std::mem::take(&mut self.scrollback);
        let dropped = self.dropped;
        // Answers and events from earlier in the same read are still owed.
        let (responses, events) = (std::mem::take(&mut self.responses), std::mem::take(&mut self.events));
        // The salt generator carries on: no need to read /dev/urandom again.
        *self = Terminal::seeded(c, r, self.rng);
        self.scrollback = sb;
        self.dropped = dropped;
        self.cell_px = px;
        self.responses = responses;
        self.events = events;
    }

    fn respond(&mut self, s: &str) {
        self.responses.extend_from_slice(s.as_bytes());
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
                self.title = rest.chars().take(256).collect();
                self.events.push(Event::Title(self.title.clone()));
            }
            "1" => {}
            "4" => {
                let parts: Vec<&str> = rest.split(';').collect();
                for pair in parts.chunks(2) {
                    let (Some(i), Some(spec)) = (pair.first().and_then(|i| i.parse::<u8>().ok()), pair.get(1)) else { continue };
                    if *spec == "?" {
                        let c = self.palette[i as usize].unwrap_or_else(|| {
                            let p = zenteru_text::palette::ansi256(i);
                            (p.0, p.1, p.2)
                        });
                        let r = format!("\x1b]4;{i};{}\x1b\\", rgb_spec(c));
                        self.respond(&r);
                    } else if let Some(c) = parse_color(spec) {
                        self.palette[i as usize] = Some(c);
                    }
                }
            }
            "7" => {
                // file://host/path, percent-encoded.
                let path = rest.strip_prefix("file://").map(|r| r.find('/').map_or("", |i| &r[i..])).unwrap_or(rest);
                let path = percent_decode(path);
                self.prompt.cwd = Some(path.clone());
                self.events.push(Event::Cwd(path));
            }
            "8" => {
                // OSC 8 ; params ; uri
                let uri = rest.split_once(';').map_or("", |(_, u)| u);
                if uri.is_empty() {
                    self.cursor.attrs.link = 0;
                } else {
                    let id = match self.link_ids.get(uri) {
                        Some(&id) => id,
                        None => {
                            if self.links.len() >= u16::MAX as usize - 1 {
                                self.links.clear();
                                self.link_ids.clear();
                            }
                            let uri: Arc<str> = uri.into();
                            self.links.push(uri.clone());
                            self.link_ids.insert(uri, self.links.len() as u16);
                            self.links.len() as u16
                        }
                    };
                    self.cursor.attrs.link = id;
                }
            }
            "9" => self.events.push(Event::Notify(String::new(), rest.to_string())),
            "777" => {
                let mut it = rest.splitn(3, ';');
                if it.next() == Some("notify") {
                    let t = it.next().unwrap_or("").to_string();
                    let b = it.next().unwrap_or("").to_string();
                    self.events.push(Event::Notify(t, b));
                }
            }
            "10" | "11" | "12" => {
                let which = num.parse::<u8>().unwrap();
                if rest == "?" {
                    let c = match which {
                        10 => self.fg_override.unwrap_or(rgb3(zenteru_text::palette::FG)),
                        11 => self.bg_override.unwrap_or(rgb3(zenteru_text::palette::BG)),
                        _ => self.cursor_color.unwrap_or(rgb3(zenteru_text::palette::CURSOR)),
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
                            self.events.push(Event::Clipboard(String::from_utf8_lossy(&bytes).into_owned()));
                        }
                    }
                }
            }
            "133" => self.shell_mark(rest),
            "633" => {
                // VS Code shell integration: E;<commandline>
                if let Some(cmd) = rest.strip_prefix("E;") {
                    let cmd = cmd.split(';').next().unwrap_or("");
                    self.prompt.command = Some(unescape_633(cmd));
                    self.prompt.command_fresh = true;
                } else {
                    self.shell_mark(rest);
                }
            }
            "1337" => {
                if let Some(v) = rest.strip_prefix("SetUserVar=") {
                    if let Some((name, b64)) = v.split_once('=') {
                        let value = base64::decode(b64).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
                        self.user_vars.retain(|(n, _)| n != name);
                        self.user_vars.push((name.to_string(), value.clone()));
                        self.events.push(Event::UserVar(name.to_string(), value));
                    }
                } else if let Some(p) = rest.strip_prefix("CurrentDir=") {
                    self.prompt.cwd = Some(p.to_string());
                    self.events.push(Event::Cwd(p.to_string()));
                } else if let Some(b64) = rest.strip_prefix("ZenteruCompletions=") {
                    if let Some(bytes) = base64::decode(b64) {
                        self.events.push(Event::Completions(String::from_utf8_lossy(&bytes).into_owned()));
                    }
                }
            }
            _ => {}
        }
    }

    fn shell_mark(&mut self, rest: &str) {
        let mut parts = rest.split(';');
        let kind = parts.next().unwrap_or("");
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
                self.events.push(Event::Prompt(PromptPhase::Editing));
            }
            "C" => {
                self.prompt.exit_status = None;
                if !self.prompt.command_fresh {
                    self.prompt.command = None;
                    if let Some(start) = self.prompt.input_start {
                        // The cursor has moved past the command line; take
                        // the logical line(s) from the input start.
                        let mut end = start.0;
                        while self.line(end).is_some_and(|r| r.wrapped) {
                            end += 1;
                        }
                        let t = self.text_range(start, (end, self.cols));
                        self.prompt.command = Some(t.trim_end().to_string());
                    }
                }
                self.prompt.phase = PromptPhase::Running;
                self.events.push(Event::Prompt(PromptPhase::Running));
            }
            "D" => {
                self.prompt.exit_status = parts.next().and_then(|s| s.parse().ok());
                self.prompt.phase = PromptPhase::Finished;
                self.events.push(Event::Prompt(PromptPhase::Finished));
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
        self.print_char(c);
    }

    fn print_ascii(&mut self, run: &[u8]) {
        self.print_run(run);
    }

    fn execute(&mut self, b: u8) {
        match b {
            0x07 => self.events.push(Event::Bell),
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
                    let mut left = n(0).min(65535);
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
                        self.events.push(Event::Title(t));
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
                let mut out = String::new();
                for name in data.split(|&b| b == b';') {
                    let n = hex_decode(name).unwrap_or_default();
                    let v = match n.as_str() {
                        "TN" | "name" => Some("xterm-256color".to_string()),
                        "Co" | "colors" => Some("256".to_string()),
                        "RGB" => Some("8".to_string()),
                        _ => None,
                    };
                    match v {
                        Some(v) => out.push_str(&format!(
                            "\x1bP1+r{}={}\x1b\\",
                            String::from_utf8_lossy(name),
                            hex_encode(&v)
                        )),
                        // The refusal names what was asked for, and it goes
                        // to whatever reads the tty next, as if typed. A
                        // name is hex digits; one that isn't (a newline and
                        // a command line, say) is not sent back.
                        None => {
                            let name = if name.iter().all(u8::is_ascii_hexdigit) { String::from_utf8_lossy(name) } else { "".into() };
                            out.push_str(&format!("\x1bP0+r{name}\x1b\\"));
                        }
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
    if let Some(h) = s.strip_prefix('#') {
        if h.len() == 6 {
            let v = u32::from_str_radix(h, 16).ok()?;
            return Some(((v >> 16) as u8, (v >> 8) as u8, v as u8));
        }
        return None;
    }
    let body = s.strip_prefix("rgb:")?;
    let mut it = body.split('/').map(|c| {
        let v = u32::from_str_radix(c, 16).ok()?;
        let max = (1u32 << (4 * c.len().clamp(1, 4))) - 1;
        Some((v * 255 / max) as u8)
    });
    Some((it.next()??, it.next()??, it.next()??))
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
        let t = term(20, 2, "\x1b]7;file://host/tmp/100%한글\x07");
        assert_eq!(t.prompt.cwd.as_deref(), Some("/tmp/100%한글"));
        let t = term(20, 2, "\x1b]7;file://host/a%20b%25c%2\x07");
        assert_eq!(t.prompt.cwd.as_deref(), Some("/a b%c%2"));
        // A sign is not a hex digit.
        let t = term(20, 2, "\x1b]7;file://host/a%+5b\x07");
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
        let t = term(20, 2, "\x1b]7;file://host/tmp/100%완료\x07");
        assert_eq!(t.prompt.cwd.as_deref(), Some("/tmp/100%완료"));
        let t = term(20, 2, "\x1b]7;file://host/a%20b%2F%a한%+f%4\x07");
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
}
