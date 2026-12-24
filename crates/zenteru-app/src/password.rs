//! The password field: a row of slots in the terminal's own line, where
//! the program shows nothing of what is typed (or draws asterisks). One
//! slot fills per character; what doesn't fit is a number after them.
//!
//! What is typed is followed here as well: its length for the slots, and
//! the text itself until Enter, to recognise it in a command line later
//! (`zenteru_text::secret`).

use zenteru_term::term::Terminal;
use zenteru_text::palette::{self as pal};
use zenteru_text::text::{grapheme_count, str_width};

use crate::font::Style;
use crate::render::{Frame, Renderer, rgba};

/// Slots of a field that has room for them.
const SLOTS: usize = 16;
/// Columns a field takes at least: where the prompt leaves fewer, it
/// covers the prompt's end.
const LEAST: usize = 12;
/// Columns kept free after the slots for how many more were typed.
const MORE: usize = 4;

/// A session's password field.
#[derive(Default)]
pub struct Field {
    pub active: bool,
    /// Characters typed.
    pub count: usize,
    /// sudo is asking and could take a fingerprint instead: offer to set
    /// that up.
    pub offer_touch_id: bool,
    /// Where the cursor was (line, column) before the first of them: a
    /// program that draws asterisks moves it.
    at: Option<(u64, usize)>,
    /// What was typed, kept only until Enter to fingerprint it.
    buf: String,
}

impl Field {
    /// Follow what is sent to the field, the way the tty edits its line.
    /// `cursor` is where the terminal's cursor is. Some: the line was
    /// entered, and this was on it.
    pub fn sent(&mut self, bytes: &[u8], cursor: (u64, usize)) -> Option<String> {
        let text = String::from_utf8_lossy(bytes);
        let empty = self.count == 0;
        let mut chars = text.chars();
        while let Some(c) = chars.next() {
            match c {
                '\r' | '\n' => {
                    let line = std::mem::take(&mut self.buf);
                    self.wipe();
                    return Some(line);
                }
                // ⌫
                '\x7f' | '\x08' => {
                    self.buf.pop();
                }
                // ⌃U, ⌃C
                '\x15' | '\x03' => self.wipe(),
                // ⌃W: the last word, and the spaces after it.
                '\x17' => {
                    let rest = self.buf.trim_end().trim_end_matches(|c: char| !c.is_whitespace()).len();
                    self.buf.truncate(rest);
                }
                // An arrow key or the brackets of a paste.
                '\x1b' => {
                    if chars.next().is_some_and(|c| c == '[' || c == 'O') {
                        chars.by_ref().find(|c| ('@'..='~').contains(c));
                    }
                }
                '\t' => self.buf.push(c),
                c if c.is_control() => {}
                c => self.buf.push(c),
            }
        }
        self.count = grapheme_count(&self.buf);
        if empty && self.count > 0 {
            self.at = Some(cursor);
        }
        None
    }

    /// Forget what was typed.
    pub fn wipe(&mut self) {
        overwrite(&mut self.buf);
        self.count = 0;
        self.at = None;
    }

    /// Where the field goes in the row of the cursor, beside the prompt.
    /// `drawn`: the program draws something for what is typed.
    pub fn place(&self, t: &Terminal, cols: usize, drawn: bool) -> Option<Place> {
        let row = t.screen().get(t.cursor.y)?;
        let line = t.cursor_abs().0;
        let cursor = t.cursor.x.min(cols);
        let from = match self.at {
            Some((l, col)) if drawn && l == line && col <= cursor => col,
            _ => cursor,
        };
        // A space after the prompt, if it has none.
        let touching = from > 0 && (!row.cells[from - 1].is_blank() || row.cells[from - 1].is_spacer());
        // The rest of the row is the field's, up to the side of a box that
        // the program drew around it.
        let end = (cursor..cols).find(|x| matches!(row.cells[*x].c, '|' | '\u{2500}'..='\u{259f}')).unwrap_or(cols);
        let mut place = Place::new(from + touching as usize, end, self.count);
        // Not half of a wide character.
        place.col -= (place.col < cols && row.cells[place.col].is_spacer()) as usize;
        Some(place)
    }
}

/// Empty `s`, and leave nothing of it in memory.
pub fn overwrite(s: &mut String) {
    unsafe { s.as_bytes_mut().iter_mut().for_each(|b| std::ptr::write_volatile(b, 0)) };
    s.clear();
}

/// The columns of a field, and how it fills them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub col: usize,
    pub end: usize,
    pub slots: usize,
    /// Characters typed that have no slot.
    pub more: usize,
}

impl Place {
    fn new(col: usize, end: usize, count: usize) -> Place {
        let col = if col + LEAST <= end { col } else { end.saturating_sub(LEAST) };
        let slots = (end.saturating_sub(col + MORE) / 2).clamp(1, SLOTS);
        Place { col, end, slots, more: count.saturating_sub(slots) }
    }
}

/// What stands after the slots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Label {
    CapsLock,
    TouchId,
    Hidden,
    None,
}

impl Label {
    pub fn of(field: &Field, caps_lock: bool) -> Label {
        match field.count {
            _ if caps_lock => Label::CapsLock,
            0 if field.offer_touch_id => Label::TouchId,
            0 => Label::Hidden,
            _ => Label::None,
        }
    }

    fn text(self) -> &'static str {
        match self {
            Label::CapsLock => "caps lock is on",
            Label::TouchId => "set up touch id for sudo",
            Label::Hidden => "hidden input",
            Label::None => "",
        }
    }
}

/// Draw a field in the row at `y` of a grid that starts at `x0`. Returns
/// the rect of the offer to set Touch ID up, if that is its label.
#[allow(clippy::too_many_arguments)]
pub fn draw(r: &mut Renderer, f: &mut Frame, place: Place, count: usize, label: Label, focused: bool, x0: f32, y: f32, (cw, ch): (f32, f32), scale: f64) -> Option<[f32; 4]> {
    let pal = pal::current();
    let s = scale as f32;
    let line = s.max(1.0).round();
    let side = (2.0 * cw - 4.0 * s).min(ch - 6.0 * s).max(4.0 * line).floor();
    let top = (y + (ch - side) / 2.0).floor();
    let left = x0 + place.col as f32 * cw;
    let mut end = left;
    for i in 0..place.slots {
        let x = (left + i as f32 * 2.0 * cw).floor();
        if i < count {
            let fill = pal.gradient(i as f32 / (SLOTS - 1) as f32);
            f.rect(x, top, side, side, rgba(fill, 1.0));
        } else {
            let next = i == count;
            let (border, fill) = if next { (rgba(pal.cursor, 1.0), rgba(pal.cursor, 0.24)) } else { (rgba(pal.foreground, 0.5), rgba(pal.background, 0.35)) };
            // Like the cursor, it is hollow in a window that isn't typed in.
            if !next || focused {
                f.rect(x + line, top + line, side - 2.0 * line, side - 2.0 * line, fill);
            }
            f.rect(x, top, side, line, border);
            f.rect(x, top + side - line, side, line, border);
            f.rect(x, top + line, line, side - 2.0 * line, border);
            f.rect(x + side - line, top + line, line, side - 2.0 * line, border);
        }
        end = x + side;
    }
    if place.more > 0 {
        let text = format!("+{}", place.more);
        end += 6.0 * s;
        end += cw * r.text(f, &text, end, y, rgba(pal.foreground, 1.0), Style::Regular, MORE + 2, None, scale) as f32;
    }
    let text = label.text();
    let (x, w) = (end + 12.0 * s, str_width(text) as f32 * cw);
    if text.is_empty() || x + w > x0 + place.end as f32 * cw {
        return None;
    }
    let colour = if label == Label::CapsLock { pal.warning } else { pal.foreground };
    r.text(f, text, x, y, rgba(colour, 1.0), Style::Regular, text.len(), None, scale);
    (label == Label::TouchId).then(|| {
        f.rect(x, y + ch - 2.0 * line, w, line, rgba(colour, 1.0));
        [x, y, w, ch]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(f: &mut Field, s: &str) -> Option<String> {
        f.sent(s.as_bytes(), (7, 10))
    }

    #[test]
    fn counts_what_the_tty_keeps() {
        let mut f = Field::default();
        assert_eq!(typed(&mut f, "hunter2"), None);
        assert_eq!(f.count, 7);
        typed(&mut f, "\x7f\x7f");
        assert_eq!(f.count, 5);
        // ⌃W, over the spaces too; ⌃U.
        typed(&mut f, " two words  ");
        typed(&mut f, "\x17");
        assert_eq!(f.buf, "hunte two ");
        typed(&mut f, "\x15");
        assert_eq!((f.count, f.buf.as_str()), (0, ""));
        // ⌫ on nothing, an arrow key, a paste in brackets, a tab.
        typed(&mut f, "\x7f\x1b[A\x1bOB");
        assert_eq!(f.count, 0);
        typed(&mut f, "\x1b[200~pa ss\x1b[201~\t");
        assert_eq!((f.count, f.buf.as_str()), (6, "pa ss\t"));
        // Combining marks and 한글 are a character each.
        typed(&mut f, "\x15e\u{301}한");
        assert_eq!(f.count, 2);
        assert_eq!(typed(&mut f, "x\rnext"), Some("e\u{301}한x".into()));
        assert_eq!((f.count, f.buf.as_str(), f.at), (0, "", None));
    }

    #[test]
    fn stays_where_typing_began() {
        let mut t = Terminal::new(80, 5);
        t.feed(b"Password: ");
        let mut f = Field::default();
        let col = |f: &Field, t: &Terminal, drawn: bool| f.place(t, 80, drawn).unwrap().col;
        assert_eq!(col(&f, &t, true), 10);
        f.sent(b"a", t.cursor_abs());
        t.feed(b"*");
        f.sent(b"b", t.cursor_abs());
        t.feed(b"*");
        assert_eq!(f.place(&t, 80, true), Some(Place { col: 10, end: 80, slots: 16, more: 0 }));
        // Nothing is drawn by the program: the field follows the cursor (a
        // job printed something meanwhile).
        assert_eq!(col(&f, &t, false), 13);
        // Emptied, it begins anew.
        f.sent(b"\x7f\x7f", t.cursor_abs());
        t.feed(b"\r\nAgain:");
        assert_eq!(col(&f, &t, true), 7);
        // Right after a wide character.
        t.feed("\r\n암호：".as_bytes());
        assert_eq!(col(&f, &t, true), 7);
    }

    #[test]
    fn keeps_to_the_box_around_it() {
        let mut t = Terminal::new(80, 5);
        t.feed("│ Password:                         │\x1b[1;13H".as_bytes());
        let p = Field::default().place(&t, 80, true).unwrap();
        assert_eq!((p.col, p.end), (12, 36));
        // Where the prompt leaves no room, its end is covered, whole
        // characters of it.
        t.feed("\x1b[2;1H".as_bytes());
        t.feed(format!("{}a비밀번호:", " ".repeat(69)).as_bytes());
        assert_eq!(t.cursor.x, 79);
        let p = Field::default().place(&t, 80, false).unwrap();
        assert_eq!((p.col, p.end), (68, 80));
        t.feed("\x1b[2;1H".as_bytes());
        t.feed(format!("{}암호를 입력하세요:", " ".repeat(61)).as_bytes());
        let p = Field::default().place(&t, 80, false).unwrap();
        assert!(!t.screen()[1].cells[p.col].is_spacer(), "{p:?}");
    }

    #[test]
    fn fits_beside_any_prompt() {
        for cols in 1..200 {
            for col in 0..=cols {
                for count in [0, 1, 9, 16, 17, 30, 300] {
                    let p = Place::new(col, cols, count);
                    assert!((1..=SLOTS).contains(&p.slots));
                    assert_eq!(p.more, count.saturating_sub(p.slots));
                    assert!(p.col <= col);
                    if cols >= LEAST {
                        assert!(p.slots >= 4 && p.col + p.slots * 2 + MORE <= cols, "{col} of {cols}: {p:?}");
                    }
                }
            }
        }
        assert_eq!(Place::new(10, 120, 30), Place { col: 10, end: 120, slots: 16, more: 14 });
        // The slots are as many however much was typed.
        assert_eq!(Place::new(60, 80, 0).slots, Place::new(60, 80, 99).slots);
    }

    #[test]
    fn one_label_at_a_time() {
        let mut f = Field { offer_touch_id: true, ..Field::default() };
        assert_eq!(Label::of(&f, true), Label::CapsLock);
        assert_eq!(Label::of(&f, false), Label::TouchId);
        typed(&mut f, "a");
        assert_eq!(Label::of(&f, false), Label::None);
        assert_eq!(Label::of(&f, true), Label::CapsLock);
        assert_eq!(Label::of(&Field::default(), false), Label::Hidden);
    }
}
