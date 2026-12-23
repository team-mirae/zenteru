//! Deterministic fuzzing: seeded random bytes and structured escape
//! sequences fed to `Terminal` at several sizes, with resizes in between.
//! Nothing may panic (debug builds check arithmetic too), and the grid's
//! invariants must hold after every step. No dependencies: the generator
//! is splitmix64, so a failure names a seed that reproduces it.

use super::*;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn chance(&mut self, one_in: usize) -> bool {
        self.below(one_in) == 0
    }

    fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[self.below(xs.len())]
    }
}

/// A numeric parameter: mostly small, sometimes missing, zero or huge.
fn num(r: &mut Rng) -> String {
    match r.below(16) {
        0 => String::new(),
        1 => "0".into(),
        2 => "65535".into(),
        3 => "99999999999".into(),
        4 | 5 => r.below(400).to_string(),
        _ => r.below(12).to_string(),
    }
}

const TEXT: &[&str] = &[
    "a",
    "hello world",
    "$ ls -la",
    "한글",
    "日本語テキスト",
    "e\u{301}",
    "\u{1112}\u{1161}\u{11AB}",
    "👩\u{200d}👩\u{200d}👧",
    "\u{200b}",
    "\u{202e}",
    "ｱ",
    "\u{3000}",
    "🇰🇷",
    "\u{300}\u{301}\u{302}\u{303}",
    "\u{9b}",
    "%",
    "100%한",
    "~/a b",
    "https://example.com/x",
];

const FINALS: &[u8] = b"@ABCDEFGHIJKLMPSTXZ`abcdefghilmnpqrstu";

const MODES: &[&str] = &[
    "4", "20", "?1", "?5", "?6", "?7", "?9", "?12", "?25", "?47", "?66", "?1000", "?1002", "?1003", "?1004", "?1006", "?1007", "?1047", "?1048",
    "?1049", "?2004", "?2026",
];

const ESCS: &[&str] = &["7", "8", "D", "E", "H", "M", "c", "=", ">", "(0", "(B", ")0", ")B", "#8", "Z", "\\"];

const OSCS: &[&str] = &[
    "0;title",
    "2;",
    "1;icon",
    "4;1;?",
    "4;300;rgb:ff/ff/ff",
    "4;1;rgb:ffffffff/0/0;2;#010203;3",
    "7;file:///tmp/a%20b",
    "7;file://host/%",
    "7;/plain/%한",
    "8;;https://example.com/",
    "8;id=1;file:///tmp",
    "8;;",
    "9;note",
    "10;?",
    "11;#102030",
    "12;rgb:1/2/3",
    "10;rgb:fffff/+f/",
    "52;c;aGk=",
    "52;c;?",
    "104",
    "104;1;2;999",
    "110",
    "133;A",
    "133;B",
    "133;C",
    "133;D;1",
    "133;D;x",
    "633;E;ls\\x3b -la\\x0a\\",
    "633;A",
    "777;notify;t;b",
    "1337;SetUserVar=a=Yg==",
    "1337;SetUserVar==",
    "1337;CurrentDir=/tmp",
    "1337;ZenteruCompletions=e30=",
    "",
    ";",
    "99999",
];

/// Everything that is answered into the pty.
const QUERIES: &[&str] = &[
    "\x1b[6n", "\x1b[?6n", "\x1b[5n", "\x1b[c", "\x1b[>c", "\x1b[=c", "\x1b[>q", "\x1b[14t", "\x1b[16t", "\x1b[18t", "\x1b[21t", "\x1b[22t", "\x1b[23t",
    "\x1b[?6$p", "\x1b[4$p", "\x1b[?2026$p", "\x1b[?99999$p", "\x1bP$qm\x1b\\", "\x1bP$q q\x1b\\", "\x1bP$qr\x1b\\", "\x1bP+q544e;436f\x1b\\",
    "\x1bP+q\r\n\x1b\\", "\x1b]4;1;?\x07", "\x1b]10;?\x07", "\x1b]11;?\x1b\\", "\x1b]12;?\x07", "\x1b]52;c;?\x07", "\x05",
];

const STATE: &[&str] = &[
    "\x1b[?6h", "\x1b[?6l", "\x1b7", "\x1b8", "\x1b[s", "\x1b[u", "\x1b[?1048h", "\x1b[?1048l", "\x1b[?1049h", "\x1b[?1049l", "\x1b[?47h", "\x1b[?47l",
    "\x1b[?1047h", "\x1b[?1047l", "\x1b[r", "\x1b[2;3r", "\x1b[5;9r", "\x1b[3;40r", "\x1b[H", "\x1b[99;99H", "\x1b[6n", "\x1bM", "\x1bD", "\n", "x",
    "\x1b]133;A\x07", "\x1b]133;B\x07", "\x1b]133;C\x07", "\x1b[!p", "\x1bc", "\x1b[4h", "\x1b[4l", "\x1b[?7l", "\x1b[?7h", "한",
];

const DCSS: &[&str] = &["$qm", "$q q", "$qr", "$q", "+q544e", "+q", "+q544e;;436f;zz", "+q\rls\r", "1;2|x", "q", ">|"];

/// Append one random thing: text, a control, or an escape sequence.
fn sequence(r: &mut Rng, out: &mut Vec<u8>) {
    match r.below(25) {
        0..=4 => out.extend(r.pick(TEXT).bytes()),
        5 => {
            // Raw bytes, valid UTF-8 or not.
            for _ in 0..1 + r.below(12) {
                out.push(r.next() as u8);
            }
        }
        6 => out.push(*r.pick(b"\x00\x05\x07\x08\x09\x0a\x0b\x0c\x0d\x0e\x0f\x18\x1a\x7f")),
        7 => out.extend(b"\r\n"),
        8 | 9 => {
            // A CSI with anything in it.
            out.extend(b"\x1b[");
            if r.chance(5) {
                out.push(*r.pick(b"?>=<"));
            }
            for i in 0..r.below(5) {
                if i > 0 {
                    out.push(if r.chance(6) { b':' } else { b';' });
                }
                out.extend(num(r).bytes());
            }
            for _ in 0..if r.chance(8) { 1 + r.below(3) } else { 0 } {
                out.push(*r.pick(b" !\"#$'+"));
            }
            out.push(*r.pick(FINALS));
        }
        10 => {
            let m = r.pick(MODES);
            let (p, n) = m.strip_prefix('?').map_or(("", *m), |n| ("?", n));
            out.extend(format!("\x1b[{p}{n}{}", if r.chance(2) { 'h' } else { 'l' }).bytes());
        }
        11 => {
            // Cursor addressing and margins that are usually in range.
            let s = match r.below(5) {
                0 => format!("\x1b[{};{}H", 1 + r.below(60), 1 + r.below(150)),
                1 => format!("\x1b[{};{}r", 1 + r.below(40), 1 + r.below(60)),
                2 => "\x1b[r".to_string(),
                3 => format!("\x1b[{}G", 1 + r.below(150)),
                _ => format!("\x1b[{}d", 1 + r.below(60)),
            };
            out.extend(s.bytes());
        }
        12 => {
            // Editing with counts, small and large.
            let s = format!("\x1b[{}{}", num(r), *r.pick(b"@PXLMSTbIZJK") as char);
            out.extend(s.bytes());
        }
        13 => {
            out.push(0x1b);
            out.extend(r.pick(ESCS).bytes());
        }
        14 | 15 => {
            out.extend(b"\x1b]");
            out.extend(r.pick(OSCS).bytes());
            if r.chance(4) {
                out.extend(r.pick(TEXT).bytes());
            }
            if r.chance(8) {
                for _ in 0..r.below(40) {
                    out.push(r.next() as u8);
                }
            }
            match r.below(6) {
                0 => out.extend(b"\x1b\\"),
                1 => {} // unterminated: swallows what follows
                2 => out.push(0x18),
                _ => out.push(0x07),
            }
        }
        16 => {
            out.extend(b"\x1bP");
            out.extend(r.pick(DCSS).bytes());
            if r.chance(6) {
                for _ in 0..r.below(20) {
                    out.push(r.next() as u8);
                }
            }
            if !r.chance(6) {
                out.extend(b"\x1b\\");
            }
        }
        17 => {
            // APC / PM / SOS strings are swallowed.
            out.push(0x1b);
            out.push(*r.pick(b"_^X"));
            out.extend(r.pick(TEXT).bytes());
            out.extend(b"\x1b\\");
        }
        18 => {
            // SGR, with colon and semicolon colours.
            let s = match r.below(5) {
                0 => "\x1b[m".to_string(),
                1 => format!("\x1b[{};{};{}m", num(r), num(r), num(r)),
                2 => format!("\x1b[38;2;{};{};{}m", num(r), num(r), num(r)),
                3 => format!("\x1b[48:5:{}m", num(r)),
                _ => format!("\x1b[4:{};58:2::{}:{}m", r.below(6), num(r), num(r)),
            };
            out.extend(s.bytes());
        }
        19 => {
            // A long run, to wrap and scroll.
            let t = r.pick(TEXT);
            for _ in 0..r.below(40) {
                out.extend(t.bytes());
            }
        }
        20 => {
            // Many distinct hyperlinks and user variables.
            for _ in 0..r.below(8) {
                out.extend(format!("\x1b]8;;x:{}\x07k\x1b]1337;SetUserVar=v{}=YQ==\x07", r.below(100_000), r.below(100_000)).bytes());
            }
        }
        21 | 22 => out.extend(r.pick(QUERIES).bytes()),
        23 => {
            // Origin mode, saved cursors, margins and the alternate screen
            // in every order: the states they leave each other in.
            for _ in 0..1 + r.below(6) {
                out.extend(r.pick(STATE).bytes());
            }
        }
        _ => {
            // Stray introducers and lots of intermediates.
            out.push(0x1b);
            out.push(*r.pick(b"[]P(#%"));
            for _ in 0..r.below(30) {
                out.push(*r.pick(b" !#$%&'()*+,-./"));
            }
        }
    }
}

/// What must be true of a terminal whatever it was fed.
fn check(t: &Terminal, what: &str) {
    assert_eq!(t.primary.len(), t.rows, "{what}: primary rows");
    assert_eq!(t.alt.len(), t.rows, "{what}: alt rows");
    // A row is stored as far as it was written: never past the margin.
    for (name, rows) in [("primary", &t.primary), ("alt", &t.alt)] {
        for (y, row) in rows.iter().enumerate() {
            assert!(row.cells.len() <= t.cols, "{what}: {name} row {y} is {} wide", row.cells.len());
        }
    }
    for (y, row) in t.scrollback.iter().enumerate() {
        assert!(row.cells.len() <= t.cols, "{what}: scrollback row {y} is {} wide", row.cells.len());
    }
    assert!(t.cursor.x < t.cols && t.cursor.y < t.rows, "{what}: cursor {:?} in {}x{}", (t.cursor.x, t.cursor.y), t.cols, t.rows);
    assert!(t.top <= t.bottom && t.bottom < t.rows, "{what}: margins {}..={} of {}", t.top, t.bottom, t.rows);
    assert_eq!(t.tabs.len(), t.cols, "{what}: tab stops");
    assert!(t.scrollback.len() <= t.scrollback_limit, "{what}: scrollback over its limit");
    assert!(t.display_offset <= t.scrollback.len(), "{what}: view scrolled past the scrollback");
    assert!(t.alt_stack.len() <= MAX_ALT_DEPTH, "{what}: alt stack");
    assert!(t.title.chars().count() <= 256 && !t.title.chars().any(char::is_control), "{what}: title");
    assert!(t.user_vars.len() <= MAX_USER_VARS, "{what}: user variables");
    assert!(t.links.len() <= MAX_LINKS && t.links.len() == t.link_ids.len(), "{what}: link table");
    assert!(t.events.len() <= MAX_EVENTS, "{what}: {} events queued", t.events.len());
    assert!(t.responses.len() <= MAX_REPLIES, "{what}: {} bytes of replies", t.responses.len());
    assert!(t.prompt.command.as_ref().is_none_or(|c| c.chars().count() <= MAX_COMMAND), "{what}: recorded command");
    assert!(t.prompt.marks.len() <= 5000, "{what}: prompt marks");
}

/// The same, cell by cell (slower: not after every step).
fn check_cells(t: &Terminal, what: &str) {
    for (name, rows) in [("primary", t.primary.iter().collect::<Vec<_>>()), ("alt", t.alt.iter().collect()), ("scrollback", t.scrollback.iter().collect())] {
        for (y, row) in rows.iter().enumerate() {
            for (x, c) in row.cells.iter().enumerate() {
                if c.is_wide() {
                    assert!(row.cells.get(x + 1).is_some_and(Cell::is_spacer), "{what}: {name} row {y} col {x}: wide cell without its spacer");
                }
                assert!(c.link as usize <= t.links.len(), "{what}: {name} row {y} col {x}: link {} of {}", c.link, t.links.len());
                assert!(c.extra.as_ref().is_none_or(|e| e.len() <= 72), "{what}: combining pile");
            }
        }
    }
}

/// Call what the app calls on a terminal, with arguments from anywhere.
fn poke(t: &mut Terminal, r: &mut Rng) {
    let reply = t.take_responses();
    assert!(reply.iter().all(|&b| b == 0x1b || (0x20..0x7f).contains(&b)), "reply with a control byte: {:?}", String::from_utf8_lossy(&reply));
    let _ = t.take_events();
    let line = t.edit_line();
    assert_eq!(t.edit_text(), line.0, "edit_text is the text of edit_line");
    let size = r.below(3) * r.below(70_000);
    assert_eq!(t.edit_line_up_to(size).map(|l| l.0), t.edit_text_up_to(size), "up to {size} cells");
    let _ = t.cursor_abs();
    for y in 0..t.rows {
        assert!(t.view_row(y).is_some(), "view row {y}");
        let abs = t.view_abs(y);
        let _ = t.line(abs).map(Row::text);
    }
    let end = t.abs_end();
    let a = (t.dropped + r.below(end.saturating_sub(t.dropped) as usize + 2) as u64, r.below(t.cols + 3));
    let b = (t.dropped + r.below(end.saturating_sub(t.dropped) as usize + 2) as u64, r.below(t.cols + 3));
    let _ = t.text_range(a, b);
    let _ = t.text_range((0, 0), (end + 5, usize::MAX));
    for id in [0u16, 1, 2, u16::MAX] {
        let _ = t.link(id);
    }
    match r.below(8) {
        0 => t.scroll_view(r.below(200) as isize - 100),
        1 => t.scroll_to_bottom(),
        2 => t.jump_to_prompt(-1),
        3 => t.jump_to_prompt(1),
        4 => t.line_entered(),
        5 if r.chance(8) => t.recover(),
        _ => {}
    }
    let _ = crate::lineref::resolve(t, &crate::lineref::LineRef::Rel(-(r.below(50) as i64)));
}

fn run(seed: u64, steps: usize) {
    let mut r = Rng(seed);
    const SIZES: &[(usize, usize)] = &[(2, 1), (3, 2), (10, 4), (80, 24), (133, 40), (7, 60), (300, 3), (1, 1), (1000, 120), (2, 300)];
    let (cols, rows) = *r.pick(SIZES);
    let mut t = Terminal::new(cols, rows);
    t.scrollback_limit = *r.pick(&[0, 5, 50, 500]);
    let mut buf = Vec::new();
    for step in 0..steps {
        buf.clear();
        for _ in 0..1 + r.below(6) {
            sequence(&mut r, &mut buf);
        }
        // In pieces, so sequences are cut at every possible byte.
        let mut rest = &buf[..];
        while !rest.is_empty() {
            let n = (1 + r.below(24)).min(rest.len());
            t.feed(&rest[..n]);
            rest = &rest[n..];
        }
        let what = format!("seed {seed} step {step}");
        check(&t, &what);
        if step % 8 == 0 {
            check_cells(&t, &what);
        }
        if r.chance(4) {
            poke(&mut t, &mut r);
            check(&t, &what);
        }
        if r.chance(12) {
            let (c, w) = if r.chance(6) { *r.pick(SIZES) } else { (1 + r.below(140), 1 + r.below(50)) };
            t.resize(c, w);
            let what = format!("{what} after resize to {c}x{w}");
            check(&t, &what);
            check_cells(&t, &what);
        }
    }
    poke(&mut t, &mut r);
    check(&t, &format!("seed {seed} at the end"));
    check_cells(&t, &format!("seed {seed} at the end"));
}

#[test]
fn random_streams_never_panic_and_keep_the_grid_sane() {
    for seed in 0..120 {
        run(seed, 250);
    }
}

/// More distinct hyperlinks than the table holds, with everything else going
/// on around them: the table is collected (several times), and no cell may
/// come out of that naming a target it was not written with.
#[test]
fn a_storm_of_hyperlinks_never_retargets_a_cell() {
    let mut r = Rng(7);
    let mut t = Terminal::new(40, 6);
    t.scrollback_limit = 200;
    let mut buf = Vec::new();
    for i in 0..(2 * MAX_LINKS + 5000) {
        buf.clear();
        // The link's own number is its text, so a cell says what it should point at.
        buf.extend(format!("\x1b]8;;x:{i}\x07{}\x1b]8;;\x07 ", i % 10).bytes());
        if r.chance(40) {
            sequence(&mut r, &mut buf);
            // (not a reset of the link itself: close any string, and leave no link open)
            buf.extend(b"\x1b\\\x1b]8;;\x07");
        }
        t.feed(&buf);
        if i % 4099 == 0 || i == 2 * MAX_LINKS + 4999 {
            check(&t, &format!("link {i}"));
            check_cells(&t, &format!("link {i}"));
            for row in t.scrollback.iter().chain(&t.primary).chain(&t.alt) {
                for c in row.cells.iter().filter(|c| c.link != 0) {
                    let uri = t.link(c.link).expect("a linked cell has a target");
                    if let (Some(n), Some(d)) = (uri.strip_prefix("x:").and_then(|n| n.parse::<usize>().ok()), c.c.to_digit(10)) {
                        assert_eq!(n % 10, d as usize, "link {i}: a cell written under x:…{d} now points at {uri}");
                    }
                }
            }
        }
    }
}
