//! Emulation pinned against random input.
//!
//! Seeded streams of text and escape sequences (wide characters at the
//! margins, wrapping, scroll regions, insert and delete, the alternate
//! screen, shell marks, broken sequences) are fed to a terminal in random
//! chunks, with resizes (reflow) and view scrolling in between. The state
//! that results, hidden screens and saved cursors included, is hashed and
//! compared with the hashes the same input produced at v0.1.37 (a4b2f54)
//! with two fixes that came first (the cursor report above the top margin,
//! and answers lost to a reset), before the hot paths were rewritten for
//! speed. A mismatch means what a program draws has changed.
//!
//! The table was taken again once, when what output may do was bounded
//! (the merge of sec/term-input). That changed emulation on purpose, and
//! only there: with each of these switched back, alone and together, all
//! 1000 seeds ended in the state of the table before.
//!
//! - A repeat (REP) past a screenful writes the screenful and the
//!   remainder: the same screen and cursor, fewer rows scrolled away.
//! - Reflow keeps the second half of a wide character that ends a line,
//!   and deleting at a wrap's padding spacer leaves the cell before it.
//! - A working directory reported for another host (OSC 7) is not taken.
//! - A reset keeps the scrollback limit, the hyperlink table and the user
//!   variables.
//! - An OSC 8 target with a control character in it, or longer than a
//!   URL gets, is no link. Titles and notifications lose their control
//!   characters. C1 controls are not printed.
//! - Events wait in a bounded queue that keeps the latest title, working
//!   directory and clipboard, one bell of a run and the last prompt
//!   marks: the stream's events are taken at its steps here, as the app
//!   takes them once a tick, not after every read.
//!
//! And once more, when the end of a command (OSC 133;D, or the prompt after
//! it) began to end the modes and character sets its program left on: 29 of
//! the 1000 seeds differ, by those and by what is drawn after them.
//!
//! To find what changed, run two builds and diff: ZT_SEED=n prints a
//! readable dump of one seed's final state (with ZT_TRACE set, of the lines
//! at every resize on the way as well), and ZT_SEEDS=from..to prints one
//! hash per seed for any range, beyond the 1000 of the table.
//! ZT_GOLDEN_PRINT=1 prints the table.

use zenteru_term::cell::{Cell, Color};
use zenteru_term::term::{Event, Terminal};

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xD1B5_4A32_D192_ED03);
        r.next();
        r.next();
        r
    }
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
    fn pick<T: Copy>(&mut self, v: &[T]) -> T {
        v[self.below(v.len())]
    }
}

const WIDE: &[&str] = &["한", "글", "日", "本", "語", "あ", "ア", "\u{3000}", "！", "😀", "🚀", "가", "힣"];
const ZERO: &[&str] = &["\u{301}", "\u{FE0F}", "\u{200D}", "\u{1161}", "\u{11AB}", "\u{3099}", "\u{1F3FD}", "\u{308}", "\u{200B}"];
const NARROW: &[&str] = &["é", "ｱ", "─", "·", "→", "ß", "Ж", "\u{1100}", "€", "\u{A0}"];

fn p(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(s.as_bytes());
}

fn sgr(r: &mut Rng, out: &mut Vec<u8>) {
    let n = r.below(4);
    p(out, "\x1b[");
    for i in 0..=n {
        if i > 0 {
            p(out, ";");
        }
        match r.below(16) {
            0 => {}
            1 => p(out, "0"),
            2 => p(out, &format!("{}", r.pick(&[1, 2, 3, 4, 5, 7, 8, 9, 21, 22, 23, 24, 25, 27, 28, 29]))),
            3 => p(out, &format!("{}", 30 + r.below(8))),
            4 => p(out, &format!("{}", 40 + r.below(8))),
            5 => p(out, &format!("{}", 90 + r.below(8))),
            6 => p(out, &format!("{}", 100 + r.below(8))),
            7 => p(out, &format!("38;5;{}", r.below(300))),
            8 => p(out, &format!("48;5;{}", r.below(256))),
            9 => p(out, &format!("38;2;{};{};{}", r.below(256), r.below(300), r.below(256))),
            10 => p(out, &format!("48:2::{}:{}:{}", r.below(256), r.below(256), r.below(256))),
            11 => p(out, &format!("58:5:{}", r.below(256))),
            12 => p(out, &format!("4:{}", r.below(5))),
            13 => p(out, &format!("{}", r.pick(&[39, 49, 59]))),
            14 => p(out, &format!("38;{}", r.below(7))),
            _ => p(out, &format!("{}", r.below(120))),
        }
    }
    p(out, "m");
}

fn osc(r: &mut Rng, out: &mut Vec<u8>) {
    p(out, "\x1b]");
    match r.below(22) {
        0 | 1 => p(out, &format!("{};title {}", r.pick(&[0, 2]), r.below(9))),
        2 | 3 => p(out, &format!("8;;https://example.com/{}", r.below(4))),
        4 | 5 => p(out, "8;;"),
        6 => p(out, "133;A"),
        7 => p(out, "133;B"),
        8 => p(out, "133;C"),
        9 => p(out, &format!("133;D;{}", r.below(3))),
        10 => p(out, &format!("7;file://host/tmp/d%20{}", r.below(3))),
        11 => p(out, &format!("4;{};rgb:{:02x}/00/ff", r.below(300), r.below(256))),
        12 => p(out, &format!("4;{};?", r.below(256))),
        13 => p(out, &format!("{};{}", 10 + r.below(3), r.pick(&["?", "#102030", "rgb:ffff/0000/8080", "bad"]))),
        14 => p(out, &format!("{}", r.pick(&["104", "104;3;4", "110", "111", "112"]))),
        15 => p(out, "52;c;aGVsbG8="),
        16 => p(out, "633;E;ls\\x20-l"),
        17 => p(out, "1337;SetUserVar=k=dg=="),
        18 => p(out, "1337;CurrentDir=/tmp/x"),
        19 => p(out, "9;note"),
        20 => p(out, "777;notify;t;b"),
        _ => p(out, &format!("{};", r.below(2000))),
    }
    match r.below(10) {
        0..=5 => p(out, "\x07"),
        6..=8 => p(out, "\x1b\\"),
        _ => {} // left open: swallows what follows up to the next terminator
    }
}

fn stream(r: &mut Rng, cols: usize, rows: usize, len: usize) -> Vec<u8> {
    let mut out = Vec::new();
    while out.len() < len {
        let n = |r: &mut Rng, max: usize| r.below(max + 2);
        match r.below(200) {
            0..=59 => {
                for _ in 0..1 + r.below(20) {
                    out.push(b' ' + r.below(95) as u8);
                }
            }
            60..=83 => {
                for _ in 0..1 + r.below(6) {
                    p(&mut out, r.pick(WIDE));
                }
            }
            84..=93 => p(&mut out, r.pick(ZERO)),
            94..=101 => p(&mut out, r.pick(NARROW)),
            102..=115 => p(&mut out, "\r\n"),
            116..=121 => p(&mut out, "\n"),
            122..=125 => p(&mut out, "\r"),
            126..=128 => p(&mut out, "\x08"),
            129..=132 => p(&mut out, "\t"),
            133 => out.push(r.pick(&[0x0Bu8, 0x0C, 0x07, 0x0E, 0x0F, 0x00, 0x7F])),
            134..=143 => p(&mut out, &format!("\x1b[{};{}{}", n(r, rows), n(r, cols), r.pick(&["H", "f"]))),
            144..=153 => p(&mut out, &format!("\x1b[{}{}", n(r, cols), r.pick(&["A", "B", "C", "D", "E", "F", "G", "d", "e", "a", "\x60"]))),
            154..=155 => p(&mut out, &format!("\x1b[{}{}J", r.pick(&["", "?"]), r.pick(&["", "0", "1", "2", "3", "4"]))),
            156..=160 => p(&mut out, &format!("\x1b[{}K", r.pick(&["", "0", "1", "2", "3"]))),
            161..=162 => p(&mut out, &format!("\x1b[{}X", n(r, cols))),
            163..=166 => p(&mut out, &format!("\x1b[{}{}", n(r, cols), r.pick(&["@", "P"]))),
            167..=170 => p(&mut out, &format!("\x1b[{}{}", n(r, rows), r.pick(&["L", "M"]))),
            171..=173 => p(&mut out, &format!("\x1b[{}{}", n(r, rows), r.pick(&["S", "T"]))),
            174..=175 => p(&mut out, &format!("\x1b[{}b", r.below(3 * cols))),
            176..=183 => sgr(r, &mut out),
            184..=185 => p(&mut out, &format!("\x1b[{};{}r", n(r, rows), n(r, rows))),
            186 => p(&mut out, "\x1b[r"),
            187..=189 => {
                let m = r.pick(&["?6", "?7", "4", "20", "?25", "?5", "?1", "?2004", "?2026", "?1000", "?1002", "?1003", "?1006", "?1004", "?12", "?66", "?1048", "?7;6", "?9"]);
                p(&mut out, &format!("\x1b[{}{}", m, r.pick(&["h", "l"])));
            }
            190 => p(&mut out, &format!("\x1b[?{}{}", r.pick(&["1049", "1049", "47", "1047"]), r.pick(&["h", "h", "l"]))),
            191..=192 => p(&mut out, r.pick(&["\x1b7", "\x1b8", "\x1b[s", "\x1b[u"])),
            193..=195 => p(&mut out, r.pick(&["\x1bD", "\x1bE", "\x1bM", "\x1bM", "\x1bH"])),
            196 => p(&mut out, &format!("\x1b[{}{}", r.below(4), r.pick(&["g", "I", "Z"]))),
            197 => match r.below(12) {
                0..=3 => p(&mut out, r.pick(&["\x1b(0", "\x1b(B", "\x1b)0", "\x1b)B"])),
                4 => p(&mut out, "\x1b#8"),
                5 => p(&mut out, r.pick(&["\x1bc", "\x1b[!p"])),
                6 => p(&mut out, &format!("\x1b[{} q", r.below(7))),
                7 => p(&mut out, r.pick(&["\x1bP$qm\x1b\\", "\x1bP$qr\x1b\\", "\x1bP$q q\x1b\\", "\x1bP+q544e;436f;78\x1b\\", "\x1bPjunk"])),
                _ => p(&mut out, r.pick(&["\x1b[6n", "\x1b[?6n", "\x1b[c", "\x1b[>c", "\x1b[=c", "\x1b[5n", "\x1b[14t", "\x1b[16t", "\x1b[18t", "\x1b[22t", "\x1b[23t", "\x1b[?7$p", "\x1b[4$p", "\x1b[>q"])),
            },
            198 => osc(r, &mut out),
            _ => match r.below(8) {
                0 => out.push(0x80 + r.below(128) as u8),
                1 => p(&mut out, &format!("\x1b[1;{}", r.pick(&["\x18", "\x1a", "\x1b", "\x1b[", ""]))),
                2 => p(&mut out, "\x1b[99999999999;4A"),
                3 => p(&mut out, &format!("\x1b[{}m", "1;".repeat(r.below(40)))),
                4 => out.extend_from_slice(&[0xE3, 0x81]), // a wide character cut short
                5 => out.extend_from_slice(&[0xF0, 0x9F, 0x98, b'x']),
                6 => p(&mut out, r.pick(&["\x1b[?1;2$y", "\x1b[<5m", "\x1b[1;2:3;4m", "\x1b[ 1@", "\x1b\x7f", "\x1b^pm\x1b\\", "\x1bXsos\x07\x1b\\"])),
                _ => out.push(r.below(256) as u8),
            },
        }
    }
    out
}

fn color(c: Color) -> String {
    match c {
        Color::Default => String::new(),
        Color::Indexed(i) => format!("i{i}"),
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
    }
}

fn cell_into(c: &Cell, t: &Terminal, s: &mut String) {
    if *c == Cell::default() {
        s.push(' ');
        return;
    }
    c.push_text(s);
    if c.fg != Color::Default || c.bg != Color::Default || c.ul != Color::Default || c.flags != 0 || c.link != 0 {
        s.push_str(&format!("{{{},{},{},{:x},{}}}", color(c.fg), color(c.bg), color(c.ul), c.flags, t.link(c.link).unwrap_or("")));
    }
}

/// Every line still held, as text with the attributes of each cell that
/// has any. Cells a row does not store read as blank.
fn lines_into(t: &Terminal, s: &mut String) {
    let blank = Cell::default();
    s.push_str(&format!("[{}x{} dropped {} scrollback {} offset {} floor {:?}]\n", t.cols, t.rows, t.dropped, t.scrollback.len(), t.display_offset, t.screen_floor));
    for abs in t.dropped..t.abs_end() {
        let Some(row) = t.line(abs) else {
            s.push_str("<none>\n");
            continue;
        };
        for x in 0..t.cols {
            cell_into(row.cells.get(x).unwrap_or(&blank), t, s);
        }
        s.push(if row.wrapped { '\\' } else { '|' });
        s.push(if row.id != 0 { '+' } else { '-' });
        s.push('\n');
    }
    let c = &t.cursor;
    s.push_str(&format!("cursor {},{} wrap {} {:?} alt {}\n", c.x, c.y, c.pending_wrap, c.attrs, t.alt_screen()));
}

/// The whole state: what is on screen and in scrollback, then what only
/// shows when asked for (modes, margins, tab stops, saved cursors, the
/// character set, the screens underneath).
fn dump(t: &mut Terminal, log: &mut Vec<u8>, events: &mut Vec<Event>) -> String {
    let mut s = String::new();
    lines_into(t, &mut s);
    s.push_str(&format!("{:?}\n{:?}\n{:?} {:?} {:?}\n", t.modes, t.title, t.fg_override, t.bg_override, t.cursor_color));
    s.push_str(&format!("{:?}\n{:?}\n", t.prompt, t.user_vars));
    s.push_str(&format!("palette {:?}\n", t.palette.iter().enumerate().filter_map(|(i, c)| c.map(|c| (i, c))).collect::<Vec<_>>()));
    s.push_str(&format!("edit {:?}\n", t.edit_line()));
    s.push_str(&format!("text {:?}\n", t.text_range((t.dropped, 0), (t.abs_end(), 0))));
    for y in 0..t.rows {
        s.push_str(&format!("{} ", t.view_abs(y)));
    }
    let probe = |t: &mut Terminal, bytes: &[u8], s: &mut String, log: &mut Vec<u8>, events: &mut Vec<Event>| {
        t.feed(bytes);
        log.extend(t.take_responses());
        events.extend(t.take_events());
        lines_into(t, s);
    };
    // Margins, modes and the cursor as the terminal reports them.
    probe(t, b"\x1b[6n\x1bP$qr\x1b\\\x1b[?6$p\x1b[?7$p\x1b[4$p\x1b[20$p\x1b[?25$p\x1b[?1049$p\x1bP$q q\x1b\\", &mut s, log, events);
    // The character set, the repeat character, and autowrap at work.
    probe(t, b"q\x1b[2b\x0eq\x0fq", &mut s, log, events);
    // Tab stops.
    t.feed(b"\r");
    for _ in 0..t.cols.min(24) {
        t.feed(b"\t\x1b[6n");
    }
    // The saved cursor, then a scroll inside whatever margins are set.
    probe(t, b"\x1b8\x1b[6nS\n\n\x1bM\x1b[2S\x1b[1T", &mut s, log, events);
    // The title stack and the screens underneath this one.
    for _ in 0..3 {
        t.feed(b"\x1b[23t");
    }
    for _ in 0..10 {
        probe(t, b"\x1b[?1049l", &mut s, log, events);
    }
    probe(t, b"\x1b[?47h", &mut s, log, events);
    probe(t, b"\x1b[?47l\x1b8\x1b[6n", &mut s, log, events);
    // The version report (XTVERSION) names the build. It is hashed as it
    // read when the table was taken, so that a release, which changes
    // nothing a program draws, does not change the table.
    let responses = String::from_utf8_lossy(log).replace(concat!("|zenteru ", env!("CARGO_PKG_VERSION")), "|zenteru 0.1.37");
    s.push_str(&format!("responses {:?}\nevents {:?}\n", responses, events));
    s
}

fn fnv(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h = (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

const COLS: &[usize] = &[2, 3, 5, 8, 10, 13, 20, 40, 80];
const ROWS: &[usize] = &[1, 2, 3, 5, 8, 12, 24];

/// One seed: a terminal of some size, a stream, and resizes (reflow) and
/// view scrolls at offsets the seed decides. 'cut' only decides how the
/// stream is cut into feed() calls (0: not at all), which must not matter.
/// Returns the dump of the final state.
fn run(seed: u64, cut: u64) -> String {
    let mut r = Rng::new(seed);
    let (cols, rows) = (r.pick(COLS), r.pick(ROWS));
    let mut t = Terminal::new(cols, rows);
    t.scrollback_limit = r.pick(&[0, 3, 10, 50, 10_000, 10_000]);
    let len = 600 + r.below(3000);
    let data = stream(&mut r, cols, rows, len);
    let mut stops: Vec<usize> = (0..r.below(12)).map(|_| r.below(data.len())).collect();
    stops.sort();
    stops.push(data.len());
    let (mut log, mut events) = (Vec::new(), Vec::new());
    let mut c = Rng::new(cut);
    let mut i = 0;
    for stop in stops {
        while i < stop {
            let n = match (cut, c.below(4)) {
                (0, _) => usize::MAX,
                (_, 0) => 1,
                (_, 1) => 1 + c.below(8),
                (_, 2) => 1 + c.below(64),
                _ => 1 + c.below(700),
            };
            let end = i.saturating_add(n).min(stop);
            t.feed(&data[i..end]);
            log.extend(t.take_responses());
            i = end;
        }
        // Events are taken as the app takes them, now and then, and not
        // after every read: between two takes the queue keeps the latest
        // title, one bell of a run and the like (it is bounded), so how
        // often it is emptied shows in what comes out of it. Where the
        // reads fell does not.
        events.extend(t.take_events());
        let trace = |t: &Terminal, what: &str| {
            if std::env::var("ZT_TRACE").is_ok() {
                let mut s = String::new();
                lines_into(t, &mut s);
                println!("@@ {what} byte {stop}\n{s}");
            }
        };
        if stop < data.len() {
            trace(&t, "before the step at");
            match r.below(8) {
                0..=2 => t.resize(r.pick(COLS), r.pick(ROWS)),
                3 => t.resize(t.cols, r.pick(ROWS)),
                4 | 5 => t.scroll_view(r.below(9) as isize - 4),
                6 => t.scroll_to_bottom(),
                _ => t.jump_to_prompt(if r.chance(50) { -1 } else { 1 }),
            }
            trace(&t, "after the step at");
        }
    }
    dump(&mut t, &mut log, &mut events)
}

/// Seeds per entry of GOLDEN.
const BATCH: u64 = 25;

/// fnv of the final states of BATCH seeds each: v0.1.37, the two fixes,
/// and the changes listed at the top.
const GOLDEN: [u64; 40] = [
    0xda5fac5bdaa661c1,
    0x6b43524e9406bbe6,
    0x233ed5712c9243d0,
    0x49eaf98f4f128966,
    0x296cfb4497e4317b,
    0xf8bbb1995a4b9d65,
    0x2f31e2971d40c101,
    0x14f966fc76490a10,
    0x21c8cd49fa55d741,
    0x394691fd779e9fca,
    0xe2c26c2ce4f814ac,
    0xa0a13dbc67e4398b,
    0x8fa82c374bd30084,
    0xb324f86170272de7,
    0x7407a90061078564,
    0x42a2033a74eeae87,
    0x6a7754f2d3196e41,
    0xc83ba02c8e65b3b5,
    0x545ebf64a2d81aa8,
    0xd5b3b18d28a1ce20,
    0x4e1dfb79b906eab7,
    0x7654dba73b600fed,
    0x98e68e712401e163,
    0x0386c664ae1cf8ce,
    0x6af6bce53b3ec2d2,
    0xd18a5d678d44fa8b,
    0x540ae75b36f9dd61,
    0x9e5f4fe571023a09,
    0x7abcf2653973bc54,
    0x766546f742a220ee,
    0x61d2b5bc81044446,
    0x3b91fc4991a0495c,
    0xe0e7c2a3ea34074e,
    0x410e44fe87673c8c,
    0x1b7f3fa050a46b48,
    0x957e12a85f54666c,
    0xe6acc22da48b0ba6,
    0x8d6222c161bc06ce,
    0x1f798410b05e92f7,
    0xd0ac6a730c6fdfec,
];

fn batch(b: u64) -> u64 {
    let mut all = String::new();
    for seed in b * BATCH..(b + 1) * BATCH {
        all.push_str(&format!("{:016x}", fnv(&run(seed, seed + 1))));
    }
    fnv(&all)
}

#[test]
fn random_streams_end_in_the_pinned_state() {
    if let Ok(seed) = std::env::var("ZT_SEED") {
        let seed: u64 = seed.parse().expect("ZT_SEED is a number");
        println!("{}", run(seed, seed + 1));
        return;
    }
    if let Ok(range) = std::env::var("ZT_SEEDS") {
        let (from, to) = range.split_once("..").expect("ZT_SEEDS=from..to");
        for seed in from.parse::<u64>().unwrap()..to.parse::<u64>().unwrap() {
            println!("{seed} {:016x}", fnv(&run(seed, seed + 1)));
        }
        return;
    }
    if std::env::var("ZT_GOLDEN_PRINT").is_ok() {
        for b in 0..GOLDEN.len() as u64 {
            println!("    0x{:016x},", batch(b));
        }
        return;
    }
    for (b, want) in GOLDEN.iter().enumerate() {
        let from = b as u64 * BATCH;
        assert_eq!(batch(b as u64), *want, "seeds {}..{}: not the state pinned here (ZT_SEED=n dumps one seed)", from, from + BATCH);
    }
}

#[test]
fn how_output_is_cut_into_reads_does_not_matter() {
    for seed in 0..300 {
        let whole = run(seed, 0);
        for cut in [seed + 1, seed + 1000, 7] {
            assert!(run(seed, cut) == whole, "seed {seed}, cut {cut}: the state depends on where the reads fell");
        }
    }
}

// ---- pinned by hand ---------------------------------------------------------

fn term(cols: usize, rows: usize, input: &str) -> Terminal {
    let mut t = Terminal::new(cols, rows);
    t.feed(input.as_bytes());
    t
}

fn screen(t: &Terminal) -> Vec<String> {
    t.screen().iter().map(|r| r.text()).collect()
}

fn history(t: &Terminal) -> Vec<String> {
    (t.dropped..t.screen_base()).map(|l| t.line(l).unwrap().text()).collect()
}

#[test]
fn wide_character_at_the_right_margin() {
    // No room for it in the last column: a padding spacer, then the next row.
    let t = term(5, 3, "abcd한");
    assert_eq!(screen(&t), ["abcd", "한", ""]);
    assert!(t.screen()[0].wrapped && t.screen()[0].cells[4].is_spacer() && !t.screen()[0].cells[3].is_wide());
    assert_eq!((t.cursor.x, t.cursor.y, t.cursor.pending_wrap), (2, 1, false));
    // Exactly fitting: it stays, and the wrap is pending.
    let mut t = term(6, 3, "abcd한");
    assert!(t.screen()[0].cells[4].is_wide() && t.screen()[0].cells[5].is_spacer());
    assert_eq!((t.cursor.x, t.cursor.y, t.cursor.pending_wrap), (5, 0, true));
    t.feed("글".as_bytes());
    assert_eq!(screen(&t), ["abcd한", "글", ""]);
    assert!(t.screen()[0].wrapped);
    // Without autowrap it is not drawn at all in the last column.
    let t = term(5, 2, "\x1b[?7labcd한x");
    assert_eq!(screen(&t), ["abcdx", ""]);
    // A pending wrap at the bottom scrolls, and the wide character lands whole.
    let t = term(4, 2, "ab\r\ncdef한");
    assert_eq!(screen(&t), ["cdef", "한"]);
    assert_eq!(history(&t), ["ab"]);
}

#[test]
fn pending_wrap_and_what_clears_it() {
    let t = term(5, 2, "abcde");
    assert_eq!((t.cursor.x, t.cursor.pending_wrap), (4, true));
    assert_eq!(screen(&term(5, 2, "abcdef")), ["abcde", "f"]);
    // Carriage return, backspace and cursor moves forget it.
    assert_eq!(screen(&term(5, 2, "abcde\rX")), ["Xbcde", ""]);
    assert_eq!(screen(&term(5, 2, "abcde\x08X")), ["abcdX", ""]);
    assert_eq!(screen(&term(5, 2, "abcde\x1b[5GX")), ["abcdX", ""]);
    // Erasing does not: the next character still starts a new row.
    let t = term(5, 2, "abcde\x1b[Kf");
    assert_eq!(screen(&t), ["abcd", "f"]);
    assert!(t.screen()[0].wrapped);
    // A combining mark joins the last character while the wrap is pending.
    let t = term(5, 2, "abcde\u{301}f");
    assert_eq!(screen(&t), ["abcde\u{301}", "f"]);
    // At the start of a line there is nothing to join.
    assert_eq!(screen(&term(5, 2, "\u{301}a")), ["a", ""]);
}

#[test]
fn scroll_regions() {
    // Line feed at the bottom margin scrolls the region and nothing else.
    let mut t = term(6, 5, "top\r\na\r\nb\r\nc\r\nbottom\x1b[2;4r\x1b[4;1H\nd");
    assert_eq!(screen(&t), ["top", "b", "c", "d", "bottom"]);
    assert_eq!(t.scrollback.len(), 0, "a region below the first row keeps its lines out of scrollback");
    // Reverse index at the top margin scrolls it down.
    t.feed(b"\x1b[2;1H\x1bMz");
    assert_eq!(screen(&t), ["top", "z", "b", "c", "bottom"]);
    // Insert and delete lines work inside the region, from the cursor down.
    t.feed(b"\x1b[3;1H\x1b[1L");
    assert_eq!(screen(&t), ["top", "z", "", "b", "bottom"]);
    t.feed(b"\x1b[2;1H\x1b[2M");
    assert_eq!(screen(&t), ["top", "b", "", "", "bottom"]);
    // Outside it they do nothing.
    t.feed(b"\x1b[5;1H\x1b[1L\x1b[1;1H\x1b[1M");
    assert_eq!(screen(&t), ["top", "b", "", "", "bottom"]);
    // Scroll up and down by more than the region holds.
    t.feed(b"\x1b[3;1Hx\x1b[1S");
    assert_eq!(screen(&t), ["top", "x", "", "", "bottom"]);
    t.feed(b"\x1b[9T");
    assert_eq!(screen(&t), ["top", "", "", "", "bottom"]);
    // A region that starts on the first row feeds scrollback.
    let t = term(6, 4, "1\r\n2\r\n3\r\nlast\x1b[1;3r\x1b[3;1H\n4\n5");
    assert_eq!(history(&t), ["1", "2"]);
    assert_eq!(screen(&t), ["3", "4", " 5", "last"]);
    // On the alternate screen nothing does.
    let t = term(6, 2, "\x1b[?1049h1\r\n2\r\n3\r\n4");
    assert_eq!((t.scrollback.len(), screen(&t)), (0, vec!["3".to_string(), "4".to_string()]));
}

#[test]
fn erasing_uses_the_background_colour() {
    let red = Color::Indexed(1);
    let t = term(4, 3, "ab\x1b[41m\x1b[K\r\n\n\n");
    assert_eq!(t.line(0).unwrap().cells[1].bg, Color::Default);
    assert_eq!(t.line(0).unwrap().cells[2].bg, red);
    // Rows scrolled in are filled with it too.
    assert!(t.screen()[2].cells.iter().all(|c| c.bg == red && c.c == ' '));
    let t = term(4, 2, "abcd\x1b[42m\x1b[1;2H\x1b[2X\x1b[2@");
    let bg: Vec<Color> = t.screen()[0].cells.iter().map(|c| c.bg).collect();
    assert_eq!(bg, [Color::Default, Color::Indexed(2), Color::Indexed(2), Color::Indexed(2)]);
    assert_eq!(screen(&t), ["a", ""]);
}

#[test]
fn scrollback_keeps_its_place_and_its_limit() {
    let mut t = Terminal::new(8, 3);
    t.scrollback_limit = 4;
    t.feed(b"1\r\n2\r\n3\r\n4\r\n5\r\n6");
    assert_eq!(history(&t), ["1", "2", "3"]);
    // Scrolled back by two: the same lines stay in view as output arrives.
    t.scroll_view(2);
    assert_eq!(t.view_row(0).unwrap().text(), "2");
    t.feed(b"\r\n7");
    assert_eq!((t.display_offset, t.view_row(0).unwrap().text()), (3, "2".to_string()));
    // Past the limit the oldest lines go, and the count of them is kept.
    t.feed(b"\r\n8\r\n9");
    assert_eq!((t.dropped, t.scrollback.len(), t.display_offset), (2, 4, 4));
    assert_eq!(history(&t), ["3", "4", "5", "6"]);
    assert!(t.line(1).is_none() && t.line(2).unwrap().text() == "3");
    assert_eq!(t.cursor_abs(), (8, 1));
    // Erasing the display moves what was on screen into scrollback.
    t.feed(b"\x1b[2J");
    assert_eq!(history(&t), ["6", "7", "8", "9"]);
    assert_eq!(t.screen_floor, Some(t.screen_base()));
    // Erasing scrollback empties it and counts the lines as dropped.
    t.feed(b"\x1b[3J");
    assert_eq!((t.scrollback.len(), t.dropped, t.display_offset), (0, 9, 0));
}

#[test]
fn reflow() {
    // A soft-wrapped line joins when there is room and splits again.
    let mut t = term(8, 4, "abcdefghijkl\r\nxy");
    assert_eq!(screen(&t), ["abcdefgh", "ijkl", "xy", ""]);
    t.resize(12, 4);
    assert_eq!(screen(&t), ["abcdefghijkl", "xy", "", ""]);
    assert_eq!((t.cursor.x, t.cursor.y), (2, 1));
    t.resize(5, 4);
    assert_eq!(screen(&t), ["abcde", "fghij", "kl", "xy"]);
    assert!(t.screen()[0].wrapped && t.screen()[1].wrapped && !t.screen()[2].wrapped);
    // Narrower than the screen can hold: the top goes to scrollback.
    t.resize(3, 4);
    assert_eq!(history(&t), ["abc"]);
    assert_eq!(screen(&t), ["def", "ghi", "jkl", "xy"]);
    // A wide character never straddles the new margin.
    let mut t = term(8, 4, "ab한글cd");
    t.resize(3, 4);
    assert_eq!(screen(&t), ["ab", "한", "글c", "d"]);
    assert!(t.screen()[0].cells[2].is_spacer() && t.screen()[0].wrapped);
    t.resize(8, 4);
    assert_eq!(screen(&t), ["ab한글cd", "", "", ""]);
    // Taller: scrollback comes back onto the screen. Shorter: it goes again.
    let mut t = term(6, 3, "1\r\n2\r\n3\r\n4\r\n5");
    t.resize(6, 5);
    assert_eq!((screen(&t), t.scrollback.len()), (vec!["1".to_string(), "2".into(), "3".into(), "4".into(), "5".into()], 0));
    t.resize(6, 2);
    assert_eq!((screen(&t), history(&t)), (vec!["4".to_string(), "5".into()], vec!["1".to_string(), "2".into(), "3".into()]));
    assert_eq!((t.cursor.x, t.cursor.y), (1, 1));
    // The cursor keeps its character when its line rewraps.
    let mut t = term(10, 3, "abcdefgh\x1b[1;7H");
    t.resize(4, 3);
    assert_eq!((t.cursor.x, t.cursor.y), (2, 1));
    // On the alternate screen the primary reflows underneath; the
    // alternate screen is cropped.
    let mut t = term(8, 2, "abcdefghij\x1b[?1049h\x1b[HALTSCREEN");
    t.resize(5, 2);
    assert_eq!(screen(&t), ["ALTSC", "N"]);
    t.feed(b"\x1b[?1049l");
    assert_eq!((history(&t), screen(&t)), (vec!["abcde".to_string()], vec!["fghij".to_string(), "".into()]));
}

#[test]
fn insert_delete_repeat_and_tabs() {
    assert_eq!(screen(&term(8, 1, "abcdef\x1b[1;3H\x1b[2@")), ["ab  cdef"]);
    assert_eq!(screen(&term(8, 1, "abcdefgh\x1b[1;3H\x1b[3@")), ["ab   cde"]);
    assert_eq!(screen(&term(8, 1, "abcdef\x1b[1;2H\x1b[99P")), ["a"]);
    assert_eq!(screen(&term(8, 1, "abcdef\x1b[1;2H\x1b[4hXY")), ["aXYbcdef"]);
    assert_eq!(screen(&term(8, 2, "a\x1b[3bz")), ["aaaaz", ""]);
    assert_eq!(screen(&term(4, 2, "ab\x1b[5b")), ["abbb", "bbb"]);
    assert_eq!(screen(&term(20, 1, "\tX\t\tY")), ["        X          Y"]);
    assert_eq!(term(20, 1, "\x1b[3g\x1b[1;5H\x1bH\r\tX").cursor.x, 5);
    // Repeat counts far past the screen end where a count of the screen does.
    assert_eq!(screen(&term(20, 1, "\x1b[65535IX")), ["                   X"]);
    assert_eq!(term(20, 1, "\x1b[1;18H\x1b[65535Z").cursor.x, 0);
    assert_eq!(term(20, 1, "\x1b[1;18H\x1b[2Z").cursor.x, 8);
    // (Past a screenful a repeat writes the screenful and the remainder:
    // the screen and the cursor of all 65535, and one row scrolled away
    // where 9360 were.)
    let t = term(7, 3, "ab\x1b[65535b");
    assert_eq!((screen(&t), t.scrollback.len(), t.cursor.x), (vec!["bbbbbbb".to_string(), "bbbbbbb".into(), "bbb".into()], 1, 3));
    let t = term(7, 3, "a한\x1b[5b");
    assert_eq!(screen(&t), ["a한한한", "한한한", ""]);
    // The alignment test fills the screen.
    assert_eq!(screen(&term(3, 2, "\x1b#8")), ["EEE", "EEE"]);
}

#[test]
fn hyperlinks_and_line_ids() {
    let t = term(10, 3, "a\x1b]8;;https://example.com\x07bc\x1b]8;;\x07d\r\n\r\nx");
    let row = &t.screen()[0];
    assert_eq!((row.cells[0].link, row.cells[3].link), (0, 0));
    assert_eq!(t.link(row.cells[1].link), Some("https://example.com"));
    assert_eq!(row.cells[1].link, row.cells[2].link);
    // A row gets its id when something is first written on it.
    assert!(t.screen()[0].id != 0 && t.screen()[1].id == 0 && t.screen()[2].id != 0);
    // The same URI again is the same link; a new one gets the next id.
    let t = term(10, 1, "\x1b]8;;https://a.example\x07a\x1b]8;;https://b.example\x07b\x1b]8;;https://a.example\x07c\x1b]8;id=7;https://b.example\x07d");
    let ids: Vec<u16> = t.screen()[0].cells.iter().map(|c| c.link).collect();
    assert_eq!((ids, t.link(2), t.link(3)), (vec![1, 2, 1, 2], Some("https://b.example"), None));
}
