//! VT500-series escape sequence parser (after Paul Williams' state machine),
//! with UTF-8 decoding in the ground state and colon sub-parameters for
//! SGR (`38:2::r:g:b`, `4:3`).

pub const MAX_PARAMS: usize = 32;
const MAX_OSC: usize = 1 << 20;
/// Intermediate bytes kept for one sequence (a real one has a private
/// marker and one or two). With more, the sequence is dropped whole.
const MAX_INTER: usize = 4;

/// CSI parameters. Each entry is a group: a value followed by its
/// colon-separated sub-parameters.
#[derive(Default, Clone, Debug)]
pub struct Params {
    vals: [u16; MAX_PARAMS],
    /// `sub[i]` is true when `vals[i]` was introduced by ':' (a sub-parameter).
    sub: [bool; MAX_PARAMS],
    len: usize,
    cur: u32,
    has_cur: bool,
    next_is_sub: bool,
}

impl Params {
    fn clear(&mut self) {
        self.len = 0;
        self.cur = 0;
        self.has_cur = false;
        self.next_is_sub = false;
    }

    fn digit(&mut self, d: u8) {
        self.cur = (self.cur * 10 + (d - b'0') as u32).min(65535);
        self.has_cur = true;
    }

    fn push(&mut self, sub_next: bool) {
        if self.len < MAX_PARAMS {
            self.vals[self.len] = self.cur as u16;
            self.sub[self.len] = self.next_is_sub;
            self.len += 1;
        }
        self.cur = 0;
        self.has_cur = false;
        self.next_is_sub = sub_next;
    }

    fn finish(&mut self) {
        if self.has_cur || self.len > 0 || self.next_is_sub {
            self.push(false);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Groups of `[value, sub...]`, in order. Nothing is allocated: this
    /// runs for every SGR and cursor move a program sends.
    pub fn groups(&self) -> Groups<'_> {
        Groups { params: self, at: 0 }
    }

    /// The `i`-th top-level parameter, with `default` used for 0 / missing.
    pub fn get(&self, i: usize, default: u16) -> u16 {
        match self.raw(i) {
            Some(0) | None => default,
            Some(v) => v,
        }
    }

    /// Like `get` but returns 0 when given as 0.
    pub fn raw(&self, i: usize) -> Option<u16> {
        // The first entry is never a sub-parameter, so the top-level
        // parameters are the entries not marked as one.
        (0..self.len).filter(|&k| !self.sub[k]).nth(i).map(|k| self.vals[k])
    }
}

/// Iterator over the parameter groups of a `Params`.
#[derive(Clone)]
pub struct Groups<'a> {
    params: &'a Params,
    at: usize,
}

impl<'a> Iterator for Groups<'a> {
    type Item = &'a [u16];

    fn next(&mut self) -> Option<&'a [u16]> {
        let p = self.params;
        let i = self.at;
        if i >= p.len {
            return None;
        }
        let mut j = i + 1;
        while j < p.len && p.sub[j] {
            j += 1;
        }
        self.at = j;
        Some(&p.vals[i..j])
    }
}

pub trait Perform {
    fn print(&mut self, c: char);
    /// A run of printable ASCII (0x20..=0x7E), which `print` would get a
    /// byte at a time. Implement it to take the run in one go.
    fn print_ascii(&mut self, run: &[u8]) {
        for &b in run {
            self.print(b as char);
        }
    }
    fn execute(&mut self, b: u8);
    fn csi(&mut self, params: &Params, inter: &[u8], action: char);
    fn esc(&mut self, inter: &[u8], b: u8);
    fn osc(&mut self, data: &[u8]);
    fn dcs(&mut self, params: &Params, inter: &[u8], action: char, data: &[u8]);
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Ground,
    Escape,
    EscInter,
    CsiEntry,
    CsiParam,
    CsiInter,
    CsiIgnore,
    DcsEntry,
    DcsParam,
    DcsInter,
    DcsPass,
    DcsIgnore,
    Osc,
    Sos,
}

pub struct Parser {
    state: State,
    params: Params,
    inter: Vec<u8>,
    /// More intermediates came than are kept: don't dispatch the sequence.
    inter_over: bool,
    /// CSI private marker like '?' or '>' goes in `inter` too.
    osc: Vec<u8>,
    dcs_action: char,
    dcs: Vec<u8>,
    utf8: [u8; 4],
    utf8_len: usize,
    utf8_need: usize,
    /// ESC seen inside a string state (possible ST).
    str_esc: bool,
}

impl Default for Parser {
    fn default() -> Self {
        Self::new()
    }
}

impl Parser {
    pub fn new() -> Self {
        Self {
            state: State::Ground,
            params: Params::default(),
            inter: Vec::new(),
            inter_over: false,
            osc: Vec::new(),
            dcs_action: '\0',
            dcs: Vec::new(),
            utf8: [0; 4],
            utf8_len: 0,
            utf8_need: 0,
            str_esc: false,
        }
    }

    pub fn advance<P: Perform>(&mut self, p: &mut P, bytes: &[u8]) {
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            // Most of what a terminal reads is text and plain CSI sequences
            // (ESC [ digits ; digits final). Both are taken here without a
            // trip through the state machine for every byte; `byte` does
            // everything else, and gives the same result for these when it
            // gets them (a sequence cut short by the end of a read, say).
            if self.utf8_need == 0 {
                match self.state {
                    State::Ground if (0x20..0x7F).contains(&b) => {
                        let start = i;
                        i += 1;
                        while i < bytes.len() && (0x20..0x7F).contains(&bytes[i]) {
                            i += 1;
                        }
                        p.print_ascii(&bytes[start..i]);
                        continue;
                    }
                    State::Ground if b >= 0xC2 => {
                        if let Some((c, len)) = decode_utf8(&bytes[i..]) {
                            p.print(c);
                            i += len;
                            continue;
                        }
                    }
                    State::Ground if b == 0x1B && bytes.get(i + 1) == Some(&b'[') => {
                        self.clear();
                        self.state = State::CsiEntry;
                        i += 2;
                        continue;
                    }
                    State::CsiEntry | State::CsiParam if b.is_ascii_digit() || b == b';' => {
                        self.state = State::CsiParam;
                        while i < bytes.len() {
                            match bytes[i] {
                                d @ b'0'..=b'9' => self.params.digit(d),
                                b';' => self.params.push(false),
                                _ => break,
                            }
                            i += 1;
                        }
                        continue;
                    }
                    State::CsiEntry | State::CsiParam if (0x40..=0x7E).contains(&b) => {
                        self.params.finish();
                        p.csi(&self.params, &self.inter, b as char);
                        self.state = State::Ground;
                        i += 1;
                        continue;
                    }
                    _ => {}
                }
            }
            self.byte(p, b);
            i += 1;
        }
    }

    fn clear(&mut self) {
        self.params.clear();
        self.inter.clear();
        self.inter_over = false;
    }

    /// Keep an intermediate byte, up to `MAX_INTER` of them.
    fn collect(&mut self, b: u8) {
        if self.inter.len() < MAX_INTER {
            self.inter.push(b);
        } else {
            self.inter_over = true;
        }
    }

    fn utf8_byte<P: Perform>(&mut self, p: &mut P, b: u8) {
        if self.utf8_need == 0 {
            let need = match b {
                0xC2..=0xDF => 1,
                0xE0..=0xEF => 2,
                0xF0..=0xF4 => 3,
                _ => {
                    p.print('\u{FFFD}');
                    return;
                }
            };
            self.utf8[0] = b;
            self.utf8_len = 1;
            self.utf8_need = need;
            return;
        }
        if b & 0xC0 != 0x80 {
            // Broken sequence: replace and reprocess this byte.
            self.utf8_need = 0;
            p.print('\u{FFFD}');
            self.byte(p, b);
            return;
        }
        self.utf8[self.utf8_len] = b;
        self.utf8_len += 1;
        self.utf8_need -= 1;
        if self.utf8_need == 0 {
            let c = std::str::from_utf8(&self.utf8[..self.utf8_len])
                .ok()
                .and_then(|s| s.chars().next())
                .unwrap_or('\u{FFFD}');
            p.print(c);
        }
    }

    fn byte<P: Perform>(&mut self, p: &mut P, b: u8) {
        use State::*;
        // String states consume nearly everything.
        match self.state {
            Osc | DcsPass | DcsIgnore | Sos => {
                if self.str_esc {
                    self.str_esc = false;
                    if b == b'\\' {
                        self.end_string(p);
                        self.state = Ground;
                        return;
                    }
                    // ESC + something else: terminate the string, then treat as escape.
                    self.end_string(p);
                    self.state = Escape;
                    self.clear();
                    self.byte(p, b);
                    return;
                }
                match b {
                    0x1B => self.str_esc = true,
                    0x07 if self.state == Osc => {
                        self.end_string(p);
                        self.state = Ground;
                    }
                    0x18 | 0x1A => self.state = Ground,
                    // 0x9C (C1 ST) is not honoured: it is a UTF-8 continuation
                    // byte (한 is ED 95 9C), and titles are UTF-8.
                    _ => match self.state {
                        Osc if self.osc.len() < MAX_OSC => self.osc.push(b),
                        DcsPass if self.dcs.len() < MAX_OSC => self.dcs.push(b),
                        _ => {}
                    },
                }
                return;
            }
            _ => {}
        }

        if self.utf8_need > 0 {
            self.utf8_byte(p, b);
            return;
        }

        // "Anywhere" transitions.
        match b {
            0x18 | 0x1A => {
                self.state = Ground;
                return;
            }
            0x1B => {
                self.state = Escape;
                self.clear();
                return;
            }
            _ => {}
        }

        match self.state {
            Ground => match b {
                0x00..=0x1F => p.execute(b),
                0x7F => {}
                0x20..=0x7E => p.print(b as char),
                _ => self.utf8_byte(p, b),
            },
            Escape => match b {
                0x00..=0x1F => p.execute(b),
                0x20..=0x2F => {
                    self.collect(b);
                    self.state = EscInter;
                }
                b'[' => {
                    self.clear();
                    self.state = CsiEntry;
                }
                b']' => {
                    self.osc.clear();
                    self.state = Osc;
                }
                b'P' => {
                    self.clear();
                    self.state = DcsEntry;
                }
                b'X' | b'^' | b'_' => self.state = Sos,
                0x30..=0x7E => {
                    p.esc(&self.inter, b);
                    self.state = Ground;
                }
                _ => self.state = Ground,
            },
            EscInter => match b {
                0x00..=0x1F => p.execute(b),
                0x20..=0x2F => self.collect(b),
                0x30..=0x7E => {
                    if !self.inter_over {
                        p.esc(&self.inter, b);
                    }
                    self.state = Ground;
                }
                _ => self.state = Ground,
            },
            CsiEntry | CsiParam => match b {
                0x00..=0x1F => p.execute(b),
                b'0'..=b'9' => {
                    self.params.digit(b);
                    self.state = CsiParam;
                }
                b';' => {
                    self.params.push(false);
                    self.state = CsiParam;
                }
                b':' => {
                    self.params.push(true);
                    self.state = CsiParam;
                }
                b'<'..=b'?' if self.state == CsiEntry => {
                    self.collect(b);
                    self.state = CsiParam;
                }
                b'<'..=b'?' => self.state = CsiIgnore,
                0x20..=0x2F => {
                    self.collect(b);
                    self.state = CsiInter;
                }
                0x40..=0x7E => {
                    self.params.finish();
                    p.csi(&self.params, &self.inter, b as char);
                    self.state = Ground;
                }
                _ => {}
            },
            CsiInter => match b {
                0x00..=0x1F => p.execute(b),
                0x20..=0x2F => self.collect(b),
                0x40..=0x7E => {
                    self.params.finish();
                    if !self.inter_over {
                        p.csi(&self.params, &self.inter, b as char);
                    }
                    self.state = Ground;
                }
                _ => self.state = CsiIgnore,
            },
            CsiIgnore => {
                if (0x40..=0x7E).contains(&b) {
                    self.state = Ground;
                }
            }
            DcsEntry | DcsParam => match b {
                b'0'..=b'9' => {
                    self.params.digit(b);
                    self.state = DcsParam;
                }
                b';' => {
                    self.params.push(false);
                    self.state = DcsParam;
                }
                b':' => {
                    self.params.push(true);
                    self.state = DcsParam;
                }
                b'<'..=b'?' if self.state == DcsEntry => {
                    self.collect(b);
                    self.state = DcsParam;
                }
                0x20..=0x2F => {
                    self.collect(b);
                    self.state = DcsInter;
                }
                0x40..=0x7E => self.dcs_start(b),
                0x00..=0x1F => {}
                _ => self.state = DcsIgnore,
            },
            DcsInter => match b {
                0x20..=0x2F => self.collect(b),
                0x40..=0x7E => self.dcs_start(b),
                0x00..=0x1F => {}
                _ => self.state = DcsIgnore,
            },
            Osc | DcsPass | DcsIgnore | Sos => unreachable!(),
        }
    }

    fn dcs_start(&mut self, b: u8) {
        self.params.finish();
        self.dcs_action = b as char;
        self.dcs.clear();
        self.state = if self.inter_over { State::DcsIgnore } else { State::DcsPass };
    }

    fn end_string<P: Perform>(&mut self, p: &mut P) {
        match self.state {
            State::Osc => {
                let data = std::mem::take(&mut self.osc);
                p.osc(&data);
                self.osc = data;
                self.osc.clear();
            }
            State::DcsPass => {
                let data = std::mem::take(&mut self.dcs);
                p.dcs(&self.params, &self.inter, self.dcs_action, &data);
                self.dcs = data;
                self.dcs.clear();
            }
            _ => {}
        }
    }
}

/// The character at the start of `s` and its length in bytes, when the
/// whole sequence is there: a lead byte followed by all the continuation
/// bytes it asks for. Like the state machine fed the same bytes one at a
/// time, a sequence that is complete but not valid UTF-8 (overlong, a
/// surrogate, past U+10FFFF) is one U+FFFD. `None` leaves the bytes to the
/// state machine: a sequence cut short or broken off by another byte.
fn decode_utf8(s: &[u8]) -> Option<(char, usize)> {
    let cont = |i: usize| s.get(i).filter(|&&b| b & 0xC0 == 0x80).map(|&b| (b & 0x3F) as u32);
    let b0 = s[0];
    let (cp, len, valid) = match b0 {
        0xC2..=0xDF => ((b0 as u32 & 0x1F) << 6 | cont(1)?, 2, true),
        0xE0..=0xEF => {
            let (b1, b2) = (cont(1)?, cont(2)?);
            ((b0 as u32 & 0x0F) << 12 | b1 << 6 | b2, 3, !(b0 == 0xE0 && b1 < 0x20) && !(b0 == 0xED && b1 >= 0x20))
        }
        0xF0..=0xF4 => {
            let (b1, b2, b3) = (cont(1)?, cont(2)?, cont(3)?);
            ((b0 as u32 & 0x07) << 18 | b1 << 12 | b2 << 6 | b3, 4, !(b0 == 0xF0 && b1 < 0x10) && !(b0 == 0xF4 && b1 >= 0x10))
        }
        _ => return None,
    };
    Some((if valid { char::from_u32(cp).unwrap_or('\u{FFFD}') } else { '\u{FFFD}' }, len))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Log(Vec<String>);

    impl Perform for Log {
        fn print(&mut self, c: char) {
            self.0.push(format!("p{c}"));
        }
        fn execute(&mut self, b: u8) {
            self.0.push(format!("x{b}"));
        }
        fn csi(&mut self, params: &Params, inter: &[u8], action: char) {
            self.0.push(format!(
                "csi{}{:?}{action}",
                String::from_utf8_lossy(inter),
                params.groups().collect::<Vec<_>>()
            ));
        }
        fn esc(&mut self, inter: &[u8], b: u8) {
            self.0.push(format!("esc{}{}", String::from_utf8_lossy(inter), b as char));
        }
        fn osc(&mut self, data: &[u8]) {
            self.0.push(format!("osc{}", String::from_utf8_lossy(data)));
        }
        fn dcs(&mut self, _: &Params, inter: &[u8], a: char, data: &[u8]) {
            self.0.push(format!("dcs{}{a}{}", String::from_utf8_lossy(inter), String::from_utf8_lossy(data)));
        }
    }

    fn run(bytes: &[u8]) -> Vec<String> {
        let mut l = Log::default();
        Parser::new().advance(&mut l, bytes);
        l.0
    }

    #[test]
    fn utf8_and_controls() {
        assert_eq!(run("a한\n".as_bytes()), ["pa", "p한", "x10"]);
        assert_eq!(run(b"\xff"), ["p\u{FFFD}"]);
    }

    #[test]
    fn csi_params() {
        assert_eq!(run(b"\x1b[1;2H"), ["csi[[1], [2]]H"]);
        assert_eq!(run(b"\x1b[?1049h"), ["csi?[[1049]]h"]);
        assert_eq!(run(b"\x1b[38:2::10:20:30m"), ["csi[[38, 2, 0, 10, 20, 30]]m"]);
        assert_eq!(run(b"\x1b[m"), ["csi[]m"]);
        assert_eq!(run(b"\x1b[;5H"), ["csi[[0], [5]]H"]);
        assert_eq!(run(b"\x1b[2 q"), ["csi [[2]]q"]);
    }

    #[test]
    fn whole_utf8_sequences_decode_as_std_does() {
        let check = |seq: &[u8]| {
            let want = std::str::from_utf8(seq).ok().and_then(|s| s.chars().next()).unwrap_or('\u{FFFD}');
            assert_eq!(decode_utf8(seq), Some((want, seq.len())), "{seq:02x?}");
            // Followed by more input, cut short, and broken off.
            let mut longer = seq.to_vec();
            longer.push(b'x');
            assert_eq!(decode_utf8(&longer), Some((want, seq.len())));
            assert_eq!(decode_utf8(&seq[..seq.len() - 1]), None);
            *longer.last_mut().unwrap() = 0x1B;
            longer.swap(seq.len() - 1, seq.len());
            assert_eq!(decode_utf8(&longer[..seq.len()]), None);
        };
        for b0 in 0xC2..=0xDFu8 {
            for b1 in 0x80..=0xBFu8 {
                check(&[b0, b1]);
            }
        }
        for b0 in 0xE0..=0xEFu8 {
            for b1 in 0x80..=0xBFu8 {
                for b2 in [0x80, 0x81, 0x9F, 0xA0, 0xBE, 0xBF] {
                    check(&[b0, b1, b2]);
                }
            }
        }
        for b0 in 0xF0..=0xF4u8 {
            for b1 in 0x80..=0xBFu8 {
                for b2 in [0x80, 0x8F, 0x90, 0xBF] {
                    for b3 in [0x80, 0xA5, 0xBF] {
                        check(&[b0, b1, b2, b3]);
                    }
                }
            }
        }
        for lead in (0x00..0xC2u8).chain(0xF5..=0xFF) {
            assert_eq!(decode_utf8(&[lead, 0x80, 0x80, 0x80]), None);
        }
    }

    #[test]
    fn looking_ahead_changes_nothing() {
        // The same bytes whole (runs of text, whole UTF-8 sequences and CSI
        // parameters are taken at once) and one at a time (the state
        // machine sees every byte): the same calls, in the same order.
        const PIECES: &[&[u8]] = &[
            b"plain text", b" ", b"~", b"\x7f", b"\r\n", b"\t", b"\x1b", b"\x1b[", b"\x1b[1;2H", b"\x1b[38:2::1:2:3;4m", b"\x1b[?1049h", b"\x1b[;;5", b"12;", b"9999999",
            b":", b"m", b"H", b"\x18", b"\x1a", b"\x1b]0;t\xed\x95\x9c\x07", b"\x1b]8;;x\x1b\\", b"\x1bP$qm\x1b\\", b"\x1b(0", b"\x1b[ q", b"\x1b[>c",
            "한글".as_bytes(), "日本語".as_bytes(), "é".as_bytes(), "😀".as_bytes(), b"\xe3\x81", b"\xf0\x9f\x98", b"\xc3", b"\x80", b"\xbf", b"\xc0\xaf", b"\xe0\x80\x80",
            b"\xed\xa0\x80", b"\xf4\x90\x80\x80", b"\xff", b"\xf5", b"\x9c", b"\x00",
        ];
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..400 {
            let mut bytes = Vec::new();
            for _ in 0..(1 + next() % 40) {
                bytes.extend_from_slice(PIECES[(next() % PIECES.len() as u64) as usize]);
            }
            let whole = run(&bytes);
            let mut one = Log::default();
            let mut parser = Parser::new();
            for b in &bytes {
                parser.advance(&mut one, std::slice::from_ref(b));
            }
            assert_eq!(whole, one.0, "{bytes:02x?}");
        }
    }

    #[test]
    fn params_by_position() {
        struct Get(Vec<(Option<u16>, u16)>);
        impl Perform for Get {
            fn print(&mut self, _: char) {}
            fn execute(&mut self, _: u8) {}
            fn csi(&mut self, p: &Params, _: &[u8], _: char) {
                self.0 = (0..4).map(|i| (p.raw(i), p.get(i, 7))).collect();
            }
            fn esc(&mut self, _: &[u8], _: u8) {}
            fn osc(&mut self, _: &[u8]) {}
            fn dcs(&mut self, _: &Params, _: &[u8], _: char, _: &[u8]) {}
        }
        let get = |bytes: &[u8]| {
            let mut g = Get(Vec::new());
            Parser::new().advance(&mut g, bytes);
            g.0
        };
        // Sub-parameters belong to their group and are not counted.
        assert_eq!(get(b"\x1b[4:3;0;9m"), [(Some(4), 4), (Some(0), 7), (Some(9), 9), (None, 7)]);
        assert_eq!(get(b"\x1b[;5H"), [(Some(0), 7), (Some(5), 5), (None, 7), (None, 7)]);
        assert_eq!(get(b"\x1b[m"), [(None, 7); 4]);
    }

    #[test]
    fn intermediates_are_bounded() {
        // ESC [ followed by spaces without end grew the buffer by a byte
        // per byte, for as long as the stream went on.
        for intro in [&b"\x1b["[..], b"\x1b", b"\x1bP"] {
            let mut l = Log::default();
            let mut p = Parser::new();
            p.advance(&mut l, intro);
            p.advance(&mut l, &vec![b' '; 100_000]);
            assert!(p.inter.capacity() <= 64, "{} bytes held", p.inter.capacity());
            // The sequence that ends it is not taken for a shorter one.
            p.advance(&mut l, b"q");
            assert!(l.0.is_empty(), "{:?} dispatched {:?}", String::from_utf8_lossy(intro), l.0);
            p.advance(&mut l, b"\x1b\\x");
            assert_eq!(l.0.last().unwrap(), "px");
            assert!(!l.0.iter().any(|e| e.starts_with("dcs")), "{:?}", l.0);
        }
        // The longest real ones still get through.
        assert_eq!(run(b"\x1b[?1$p"), ["csi?$[[1]]p"]);
        assert_eq!(run(b"\x1b[1 q"), ["csi [[1]]q"]);
    }

    #[test]
    fn strings() {
        assert_eq!(run(b"\x1b]0;title\x07x"), ["osc0;title", "px"]);
        assert_eq!(run("\x1b]2;한글\x1b\\".as_bytes()), ["osc2;한글"]);
        assert_eq!(run(b"\x1bP$qm\x1b\\"), ["dcs$qm"]);
        assert_eq!(run(b"\x1b(0"), ["esc(0"]);
    }
}
