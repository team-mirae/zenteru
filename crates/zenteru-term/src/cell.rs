//! Cells and rows.

use std::hash::{Hash, Hasher};
use std::ops::{Deref, DerefMut, Index, IndexMut, Range, RangeFrom, RangeFull, RangeInclusive, RangeTo, RangeToInclusive};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum Color {
    #[default]
    Default,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

pub mod flags {
    pub const BOLD: u16 = 1;
    pub const DIM: u16 = 1 << 1;
    pub const ITALIC: u16 = 1 << 2;
    pub const UNDERLINE: u16 = 1 << 3;
    pub const DOUBLE_UNDERLINE: u16 = 1 << 4;
    pub const CURLY_UNDERLINE: u16 = 1 << 5;
    pub const INVERSE: u16 = 1 << 6;
    pub const HIDDEN: u16 = 1 << 7;
    pub const STRIKE: u16 = 1 << 8;
    pub const BLINK: u16 = 1 << 9;
    /// First half of a two-column (zenkaku) character.
    pub const WIDE: u16 = 1 << 10;
    /// Second half of a zenkaku character; holds no text.
    pub const SPACER: u16 = 1 << 11;
    pub const ANY_UNDERLINE: u16 = UNDERLINE | DOUBLE_UNDERLINE | CURLY_UNDERLINE;
}

/// Text attributes applied to newly written cells.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Attrs {
    pub fg: Color,
    pub bg: Color,
    pub ul: Color,
    pub flags: u16,
    pub link: u16,
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Cell {
    pub c: char,
    /// Further code points of the grapheme cluster (combining marks, ZWJ sequences).
    pub extra: Option<Box<str>>,
    pub fg: Color,
    pub bg: Color,
    pub ul: Color,
    pub flags: u16,
    /// Hyperlink id (OSC 8), 0 = none.
    pub link: u16,
}

impl Default for Cell {
    fn default() -> Self {
        Self::blank(&Attrs::default())
    }
}

/// A blank cell with default colours: what a row holds past its end.
static BLANK: Cell = Cell { c: ' ', extra: None, fg: Color::Default, bg: Color::Default, ul: Color::Default, flags: 0, link: 0 };

impl Cell {
    /// An empty cell with the background of `a` (erase uses the current bg).
    pub fn blank(a: &Attrs) -> Self {
        Self { c: ' ', extra: None, fg: a.fg, bg: a.bg, ul: Color::Default, flags: 0, link: 0 }
    }

    /// Blank with default colours and nothing else set: `Cell::default()`.
    pub fn is_default(&self) -> bool {
        *self == BLANK
    }

    pub fn is_blank(&self) -> bool {
        self.c == ' ' && self.extra.is_none() && self.bg == Color::Default && self.flags & !flags::SPACER == 0
    }

    pub fn is_spacer(&self) -> bool {
        self.flags & flags::SPACER != 0
    }

    pub fn is_wide(&self) -> bool {
        self.flags & flags::WIDE != 0
    }

    /// The grapheme cluster text.
    pub fn text(&self) -> String {
        let mut s = String::new();
        self.push_text(&mut s);
        s
    }

    pub fn push_text(&self, s: &mut String) {
        s.push(self.c);
        if let Some(e) = &self.extra {
            s.push_str(e);
        }
    }

    pub fn append(&mut self, c: char) {
        let old = self.extra.as_deref().unwrap_or("");
        if old.len() < 64 {
            // One buffer of the right size, not a String grown and cut back.
            let mut e = String::with_capacity(old.len() + c.len_utf8());
            e.push_str(old);
            e.push(c);
            self.extra = Some(e.into_boxed_str());
        }
    }
}

/// The cells of a row, from the left, as far as the row has been written.
/// A row is blank past its end and is not stored at the width of the
/// screen: an empty line holds no cells, and a full scrollback costs what
/// its text takes instead of 10,000 times the window's width.
///
/// A column always works as an index: `cells[x]` past the end reads as a
/// blank cell with default colours, and writing through `cells[x]` there
/// stores the blanks up to `x` first. `len()`, `iter()`, `get()`, slices and
/// the rest of `Vec` see the stored cells only. Two rows that read the
/// same are equal, however far each is stored.
#[derive(Clone, Debug, Default)]
pub struct Cells(Vec<Cell>);

impl Cells {
    /// Store blanks up to (not including) column `len` if the row ends before it.
    pub fn pad_to(&mut self, len: usize) {
        if self.0.len() < len {
            self.0.resize_with(len, Cell::default);
        }
    }

    /// Drop the blank cells at the end; they read the same unstored.
    pub fn trim(&mut self) {
        let len = self.trimmed().len();
        self.0.truncate(len);
    }

    /// The stored cells without the blank ones at the end.
    pub fn trimmed(&self) -> &[Cell] {
        let len = self.0.iter().rposition(|c| !c.is_default()).map_or(0, |i| i + 1);
        &self.0[..len]
    }

    pub fn into_vec(self) -> Vec<Cell> {
        self.0
    }
}

impl From<Vec<Cell>> for Cells {
    fn from(v: Vec<Cell>) -> Self {
        Cells(v)
    }
}

impl Deref for Cells {
    type Target = Vec<Cell>;

    fn deref(&self) -> &Vec<Cell> {
        &self.0
    }
}

impl DerefMut for Cells {
    fn deref_mut(&mut self) -> &mut Vec<Cell> {
        &mut self.0
    }
}

impl Index<usize> for Cells {
    type Output = Cell;

    fn index(&self, x: usize) -> &Cell {
        self.0.get(x).unwrap_or(&BLANK)
    }
}

impl IndexMut<usize> for Cells {
    fn index_mut(&mut self, x: usize) -> &mut Cell {
        self.pad_to(x + 1);
        &mut self.0[x]
    }
}

// Ranges are slices of the stored cells, as on a Vec.
macro_rules! slice_index {
    ($($range:ty),*) => {$(
        impl Index<$range> for Cells {
            type Output = [Cell];

            fn index(&self, r: $range) -> &[Cell] {
                &self.0[r]
            }
        }

        impl IndexMut<$range> for Cells {
            fn index_mut(&mut self, r: $range) -> &mut [Cell] {
                &mut self.0[r]
            }
        }
    )*};
}
slice_index!(Range<usize>, RangeFrom<usize>, RangeFull, RangeInclusive<usize>, RangeTo<usize>, RangeToInclusive<usize>);

impl PartialEq for Cells {
    fn eq(&self, other: &Self) -> bool {
        self.trimmed() == other.trimmed()
    }
}

impl Eq for Cells {}

impl Hash for Cells {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.trimmed().hash(h);
    }
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Row {
    /// What is written on the row; blank from there to the right margin.
    pub cells: Cells,
    /// The line continues on the next row (soft wrap).
    pub wrapped: bool,
    /// UUIDv7 minted when the row first got content: the landing time in
    /// Unix milliseconds plus random salt (0 = never written). See `lineref`.
    pub id: u128,
}

impl Row {
    /// A blank row for a screen `cols` wide, erased with the background of
    /// `a`. With the default background that is a row with no cells.
    pub fn new(cols: usize, a: &Attrs) -> Self {
        let mut row = Self { cells: Cells::default(), wrapped: false, id: 0 };
        row.clear(cols, a);
        row
    }

    /// Make the row blank again as `new` would, keeping its buffer.
    pub fn clear(&mut self, cols: usize, a: &Attrs) {
        self.cells.clear();
        let blank = Cell::blank(a);
        if !blank.is_default() {
            self.cells.resize(cols, blank);
        }
        self.wrapped = false;
        self.id = 0;
    }

    /// Text of the row with zenkaku spacers skipped. Trailing blanks trimmed.
    pub fn text(&self) -> String {
        let mut s = String::new();
        for c in self.cells.iter() {
            if !c.is_spacer() {
                c.push_text(&mut s);
            }
        }
        s.truncate(s.trim_end_matches(' ').len());
        s
    }

    /// Number of columns used, ignoring trailing default blanks.
    pub fn used(&self) -> usize {
        self.cells.iter().rposition(|c| !c.is_blank()).map_or(0, |i| i + 1)
    }

    /// Cut the row to `cols` columns if it is longer.
    pub fn resize(&mut self, cols: usize) {
        if cols < self.cells.len() {
            self.cells.truncate(cols);
            // Don't leave half a zenkaku character at the edge.
            if let Some(last) = self.cells.last_mut() {
                if last.is_wide() {
                    *last = Cell::default();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_is_blank_past_its_end() {
        let mut row = Row::new(80, &Attrs::default());
        assert_eq!((row.cells.len(), row.cells.capacity()), (0, 0));
        assert_eq!(row.cells[79], Cell::default());
        assert!(row.cells.get(0).is_none());
        // Writing past the end stores the blanks in between.
        row.cells[2].c = 'x';
        assert_eq!((row.cells.len(), row.text(), row.used()), (3, "  x".to_string(), 3));
        assert_eq!(row.cells[1..3].len(), 2);
        // Blanks at the end are the same stored or not.
        let mut padded = row.clone();
        padded.cells.pad_to(10);
        assert_eq!(padded.cells.len(), 10);
        assert_eq!(padded, row);
        padded.cells.trim();
        assert_eq!(padded.cells.len(), 3);
        // A background colour is content: the row is stored in full.
        let red = Attrs { bg: Color::Indexed(1), ..Attrs::default() };
        row.clear(4, &red);
        assert_eq!(row.cells.len(), 4);
        assert_ne!(row, Row::new(4, &Attrs::default()));
        assert_eq!(row.cells.trimmed().len(), 4);
    }
}
