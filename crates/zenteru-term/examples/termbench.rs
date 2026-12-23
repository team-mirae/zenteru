//! Headless throughput and memory harness for the terminal core.
//!
//!     cargo run --release -p zenteru-term --example termbench            # everything but session
//!     cargo run --release -p zenteru-term --example termbench -- feed    # one section
//!     cargo run --release -p zenteru-term --example termbench -- feed cjk --cols 120 --rows 40
//!
//! Sections: feed (parser + grid throughput), memory, resize, editline,
//! costly (input that costs far more than its length), and
//! three that spawn /bin/cat on a pty and so only run when named: session
//! (a flood through session.rs with a stand-in UI thread), pty (what the
//! pty delivers with nothing parsed) and sync (how often a redraw catches
//! a full-screen program in the middle of a frame). Options: --cols N --rows N (default 480x118, a
//! full-screen 4K window), --mb N (input size per workload), --runs N (the
//! minimum is reported: timings on a busy machine are noisy; instructions
//! and cycles per byte are steadier, and the allocation counts are exact).
//!
//! Every workload prints a digest of the final terminal state, so two
//! builds can be checked for identical output as well as compared for speed.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

use zenteru_term::cell::{Cell, Color, Row};
use zenteru_term::term::Terminal;

struct Counting;

static ALLOCS: AtomicU64 = AtomicU64::new(0);
static BYTES: AtomicU64 = AtomicU64::new(0);
static LIVE: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Relaxed);
        BYTES.fetch_add(l.size() as u64, Relaxed);
        LIVE.fetch_add(l.size(), Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size(), Relaxed);
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        ALLOCS.fetch_add(1, Relaxed);
        BYTES.fetch_add(new as u64, Relaxed);
        if new >= l.size() {
            LIVE.fetch_add(new - l.size(), Relaxed);
        } else {
            LIVE.fetch_sub(l.size() - new, Relaxed);
        }
        unsafe { System.realloc(p, l, new) }
    }
}

#[global_allocator]
static A: Counting = Counting;

/// Instructions retired and CPU cycles of this process so far, from
/// proc_pid_rusage (rusage_info_v4). Unlike the clock they hardly depend on
/// what else the machine is doing.
fn cpu_counters() -> (u64, u64) {
    #[repr(C)]
    struct RusageInfoV4 {
        uuid: [u8; 16],
        fields: [u64; 35],
    }
    unsafe extern "C" {
        fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut RusageInfoV4) -> i32;
    }
    let mut r = RusageInfoV4 { uuid: [0; 16], fields: [0; 35] };
    // SAFETY: flavor 4 fills exactly this struct (sys/resource.h).
    if unsafe { proc_pid_rusage(std::process::id() as i32, 4, &mut r) } != 0 {
        return (0, 0);
    }
    (r.fields[29], r.fields[30])
}

// ---- deterministic input ---------------------------------------------------

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pick<'a>(&mut self, v: &[&'a str]) -> &'a str {
        v[self.below(v.len())]
    }
}

const WORDS: &[&str] = &[
    "fn", "let", "mut", "self", "return", "impl", "struct", "match", "the", "terminal", "scrollback", "cursor", "=>", "{", "}", "();", "Some(x)", "None",
    "error", "warning:", "unused", "variable", "src/term.rs:42:7", "0x7ffe", "1234567", "--release", "compiling", "finished", "==", "&&", "//", "TODO",
];
const HANGUL: &[&str] = &["터미널", "한국어", "스크롤", "출력을", "빠르게", "그리고", "전각", "문자", "입니다", "합니다", "커서", "줄바꿈", "성능", "측정", "결과"];
const NIHONGO: &[&str] = &["端末", "日本語", "スクロール", "出力", "速度", "そして", "全角", "文字", "です", "します", "カーソル", "改行", "性能", "測定", "結果", "。", "、"];
const CLUSTERS: &[&str] = &[
    "e\u{301}", "a\u{308}", "o\u{302}\u{303}", "\u{1112}\u{1161}\u{11AB}", "\u{1100}\u{1173}\u{11AF}", "\u{2714}\u{FE0F}", "\u{26A0}\u{FE0F}", "\u{1F44D}\u{1F3FD}",
    "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}", "\u{1F1F0}\u{1F1F7}", "\u{1F600}", "\u{1F680}", "\u{2764}\u{FE0F}", "\u{304B}\u{3099}", "n\u{303}", "x\u{20DD}",
];
const BOX: &[&str] = &["─", "│", "╭", "╮", "╰", "╯", "├", "┤", "⏺", "✻", "⎿", "·", "…", "▌", "█", "░"];

fn words(r: &mut Rng, out: &mut Vec<u8>, width: usize, sets: &[&[&str]]) {
    let mut w = 0;
    while w < width {
        let set = sets[r.below(sets.len())];
        let s = r.pick(set);
        out.extend_from_slice(s.as_bytes());
        out.push(b' ');
        w += s.len() + 1;
    }
}

/// cat of a source file or a build log: short lines, nothing but text.
fn gen_ascii(r: &mut Rng, out: &mut Vec<u8>) {
    let indent = r.below(5) * 4;
    out.extend(std::iter::repeat_n(b' ', indent));
    let width = if r.below(8) == 0 { 0 } else { 8 + r.below(90) };
    words(r, out, width, &[WORDS]);
    out.extend_from_slice(b"\r\n");
}

/// A minified file or a base64 blob: lines far wider than the window.
fn gen_ascii_wrap(r: &mut Rng, out: &mut Vec<u8>) {
    let n = 1500 + r.below(3000);
    for _ in 0..n {
        out.push(b'!' + r.below(94) as u8);
    }
    out.extend_from_slice(b"\r\n");
}

/// Coloured compiler output, git diff, ls --color: an SGR every word or two.
fn gen_sgr(r: &mut Rng, out: &mut Vec<u8>) {
    let n = 2 + r.below(10);
    for _ in 0..n {
        match r.below(8) {
            0 => out.extend_from_slice(b"\x1b[1;31m"),
            1 => out.extend_from_slice(b"\x1b[32m"),
            2 => out.extend_from_slice(format!("\x1b[38;5;{}m", r.below(256)).as_bytes()),
            3 => out.extend_from_slice(format!("\x1b[38;2;{};{};{}m", r.below(256), r.below(256), r.below(256)).as_bytes()),
            4 => out.extend_from_slice(format!("\x1b[48;2;{};{};{}m", r.below(256), r.below(256), r.below(256)).as_bytes()),
            5 => out.extend_from_slice(b"\x1b[1m\x1b[4m"),
            6 => out.extend_from_slice(b"\x1b[0;2;3m"),
            _ => out.extend_from_slice(b"\x1b[90m"),
        }
        out.extend_from_slice(r.pick(WORDS).as_bytes());
        out.extend_from_slice(if r.below(3) == 0 { b"\x1b[0m " } else { b"\x1b[39;49m " });
    }
    out.extend_from_slice(b"\x1b[m\x1b[K\r\n");
}

/// Korean and Japanese prose with some ASCII in it.
fn gen_cjk(r: &mut Rng, out: &mut Vec<u8>) {
    let width = 10 + r.below(150);
    words(r, out, width, &[HANGUL, HANGUL, NIHONGO, NIHONGO, WORDS]);
    out.extend_from_slice(b"\r\n");
}

/// Combining marks, conjoining jamo, variation selectors, ZWJ emoji.
fn gen_clusters(r: &mut Rng, out: &mut Vec<u8>) {
    let width = 10 + r.below(100);
    words(r, out, width, &[CLUSTERS, CLUSTERS, WORDS]);
    out.extend_from_slice(b"\r\n");
}

/// What a full-screen TUI such as Claude Code sends: the alternate screen,
/// synchronized output, cursor addressing, truecolor SGR, erase to end of
/// line, box drawing, CJK, the odd title change, hyperlink and scroll
/// region scroll. One call is one frame.
fn gen_tui(r: &mut Rng, out: &mut Vec<u8>, cols: usize, rows: usize, first: bool) {
    if first {
        out.extend_from_slice(b"\x1b[?1049h\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1006h\x1b[?2004h\x1b[?25l\x1b[2J\x1b[H");
    }
    out.extend_from_slice(b"\x1b[?2026h");
    let full = first || r.below(40) == 0;
    if full {
        out.extend_from_slice(b"\x1b[H\x1b[2J");
    }
    if !full && r.below(6) == 0 {
        // Scroll the transcript area by a few lines.
        let n = 1 + r.below(5);
        out.extend_from_slice(format!("\x1b[1;{}r\x1b[{}S\x1b[r", rows - 6, n).as_bytes());
    }
    for y in 0..rows {
        if !full && r.below(100) >= 30 {
            continue;
        }
        out.extend_from_slice(format!("\x1b[{};1H", y + 1).as_bytes());
        let width = if r.below(5) == 0 { 0 } else { 20 + r.below(cols.saturating_sub(24).max(1)) };
        let mut w = 0;
        if r.below(4) == 0 {
            out.extend_from_slice(format!("\x1b[48;2;{};{};{}m", 20 + r.below(40), 20 + r.below(40), 30 + r.below(40)).as_bytes());
        }
        while w + 12 < width {
            match r.below(10) {
                0 => out.extend_from_slice(format!("\x1b[38;2;{};{};{}m", r.below(256), r.below(256), r.below(256)).as_bytes()),
                1 => out.extend_from_slice(b"\x1b[1m"),
                2 => out.extend_from_slice(b"\x1b[22m\x1b[39m"),
                3 => out.extend_from_slice(b"\x1b[2m"),
                4 => out.extend_from_slice(format!("\x1b[{}C", 1 + r.below(4)).as_bytes()),
                _ => {}
            }
            let (s, sw) = match r.below(12) {
                0 | 1 => {
                    let s = r.pick(HANGUL);
                    (s, s.chars().count() * 2)
                }
                2 => {
                    let s = r.pick(NIHONGO);
                    (s, s.chars().count() * 2)
                }
                3 => (r.pick(BOX), 1),
                _ => {
                    let s = r.pick(WORDS);
                    (s, s.len())
                }
            };
            out.extend_from_slice(s.as_bytes());
            out.push(b' ');
            w += sw + 1;
        }
        out.extend_from_slice(b"\x1b[0m\x1b[K");
    }
    if r.below(10) == 0 {
        out.extend_from_slice("\x1b]0;\u{2733} working\x07".as_bytes());
    }
    if r.below(20) == 0 {
        out.extend_from_slice(format!("\x1b[{};3H\x1b]8;;https://example.com/{}\x1b\\link\x1b]8;;\x1b\\", 1 + r.below(rows), r.below(50)).as_bytes());
    }
    out.extend_from_slice(format!("\x1b[{};{}H\x1b[?2026l", 1 + r.below(rows), 1 + r.below(cols)).as_bytes());
}

/// vim or less paging: a scroll region with line feeds at its bottom,
/// reverse index at its top and line inserts and deletes inside it.
fn gen_region(r: &mut Rng, out: &mut Vec<u8>, _cols: usize, rows: usize, first: bool) {
    if first {
        out.extend_from_slice(format!("\x1b[?1049h\x1b[2J\x1b[2;{}r", rows - 1).as_bytes());
    }
    match r.below(4) {
        0 | 1 => {
            out.extend_from_slice(format!("\x1b[{};1H\n", rows - 1).as_bytes());
        }
        2 => out.extend_from_slice(b"\x1b[2;1H\x1bM"),
        _ => {
            let y = 2 + r.below(rows - 3);
            out.extend_from_slice(format!("\x1b[{};1H\x1b[{}", y, if r.below(2) == 0 { "L" } else { "M" }).as_bytes());
        }
    }
    let width = 8 + r.below(90);
    words(r, out, width, &[WORDS]);
}

fn generate(name: &str, bytes: usize, cols: usize, rows: usize) -> Vec<u8> {
    let mut r = Rng(0x9E37_79B9_7F4A_7C15 ^ name.len() as u64 * 0x1000_0001);
    let mut out = Vec::with_capacity(bytes + 65536);
    let mut first = true;
    while out.len() < bytes {
        match name {
            "ascii" => gen_ascii(&mut r, &mut out),
            "ascii_wrap" => gen_ascii_wrap(&mut r, &mut out),
            "sgr" => gen_sgr(&mut r, &mut out),
            "cjk" => gen_cjk(&mut r, &mut out),
            "clusters" => gen_clusters(&mut r, &mut out),
            "tui" => gen_tui(&mut r, &mut out, cols, rows, first),
            "region" => gen_region(&mut r, &mut out, cols, rows, first),
            _ => panic!("unknown workload {name}"),
        }
        first = false;
    }
    out
}

const WORKLOADS: &[&str] = &["ascii", "ascii_wrap", "sgr", "cjk", "clusters", "tui", "region"];

// ---- state digest ----------------------------------------------------------

struct Fnv(u64);

impl Fnv {
    fn u8(&mut self, b: u8) {
        self.0 = (self.0 ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3);
    }
    fn bytes(&mut self, b: &[u8]) {
        for &x in b {
            self.u8(x);
        }
    }
    fn u64(&mut self, v: u64) {
        self.bytes(&v.to_le_bytes());
    }
    fn color(&mut self, c: Color) {
        match c {
            Color::Default => self.u8(0),
            Color::Indexed(i) => self.bytes(&[1, i]),
            Color::Rgb(r, g, b) => self.bytes(&[2, r, g, b]),
        }
    }
    fn cell(&mut self, c: &Cell) {
        let mut s = String::new();
        c.push_text(&mut s);
        self.bytes(s.as_bytes());
        self.color(c.fg);
        self.color(c.bg);
        self.color(c.ul);
        self.u64(c.flags as u64 | (c.link as u64) << 16);
    }
    fn row(&mut self, r: &Row, cols: usize) {
        let blank = Cell::default();
        for x in 0..cols {
            self.cell(r.cells.get(x).unwrap_or(&blank));
        }
        self.u8(r.wrapped as u8);
        self.u8((r.id != 0) as u8);
    }
}

/// Everything a program or the user could tell apart, row ids aside (they
/// hold the time and random salt): every line still held, the cursor, the
/// modes, and the answers to a few status queries.
fn digest(t: &mut Terminal) -> u64 {
    let mut h = Fnv(0xcbf2_9ce4_8422_2325);
    h.u64(t.cols as u64);
    h.u64(t.rows as u64);
    h.u64(t.dropped);
    h.u64(t.scrollback.len() as u64);
    for abs in t.dropped..t.abs_end() {
        match t.line(abs) {
            Some(r) => h.row(r, t.cols),
            None => h.u8(0xEE),
        }
    }
    h.u64(t.cursor.x as u64);
    h.u64(t.cursor.y as u64);
    h.u8(t.cursor.pending_wrap as u8);
    h.bytes(format!("{:?}{:?}{:?}{:?}", t.cursor.attrs, t.modes, t.alt_screen(), t.title).as_bytes());
    h.bytes(format!("{:?}{:?}{:?}", t.prompt.phase, t.prompt.marks, t.screen_floor).as_bytes());
    h.u64(t.display_offset as u64);
    t.feed(b"\x1b[6n\x1bP$qr\x1b\\\x1b[?6$p\x1b[?7$p\x1b[4$p");
    h.bytes(&t.take_responses());
    h.0
}

// ---- sections --------------------------------------------------------------

struct Opts {
    cols: usize,
    rows: usize,
    mb: usize,
    runs: usize,
}

fn counters() -> (u64, u64) {
    (ALLOCS.load(Relaxed), BYTES.load(Relaxed))
}

fn feed_section(o: &Opts, only: Option<&str>) {
    println!("## feed: {}x{}, {} MB per workload, 64 KiB chunks, best of {}", o.cols, o.rows, o.mb, o.runs);
    println!("{:<11} {:>9} {:>9} {:>9} {:>9} {:>12} {:>13}  digest", "workload", "MB/s", "ns/byte", "ins/byte", "cyc/byte", "allocs/MB", "alloc KB/MB");
    for name in WORKLOADS {
        if only.is_some_and(|f| f != *name) {
            continue;
        }
        let data = generate(name, o.mb << 20, o.cols, o.rows);
        let mb = data.len() as f64 / (1 << 20) as f64;
        let mut best = Duration::MAX;
        let mut cpu = (u64::MAX, u64::MAX);
        let mut allocs = (0, 0);
        let mut dig = 0;
        for _ in 0..o.runs {
            let mut t = Terminal::new(o.cols, o.rows);
            let before = counters();
            let cpu_before = cpu_counters();
            let start = Instant::now();
            for chunk in data.chunks(64 << 10) {
                t.feed(chunk);
            }
            best = best.min(start.elapsed());
            let cpu_after = cpu_counters();
            cpu = (cpu.0.min(cpu_after.0 - cpu_before.0), cpu.1.min(cpu_after.1 - cpu_before.1));
            let after = counters();
            allocs = (after.0 - before.0, after.1 - before.1);
            let _ = t.take_responses();
            let _ = t.take_events();
            dig = digest(&mut t);
        }
        let secs = best.as_secs_f64();
        println!(
            "{:<11} {:>9.1} {:>9.2} {:>9.1} {:>9.2} {:>12.0} {:>13.0}  {:016x}",
            name,
            mb / secs,
            secs * 1e9 / data.len() as f64,
            cpu.0 as f64 / data.len() as f64,
            cpu.1 as f64 / data.len() as f64,
            allocs.0 as f64 / mb,
            allocs.1 as f64 / 1024.0 / mb,
            dig
        );
    }
}

fn fill(t: &mut Terminal, kind: &str, lines: usize) {
    let mut r = Rng(42);
    let mut buf = Vec::new();
    for _ in 0..lines {
        buf.clear();
        match kind {
            "blank" => buf.extend_from_slice(b"\r\n"),
            "shell" => gen_ascii(&mut r, &mut buf),
            "cjk" => gen_cjk(&mut r, &mut buf),
            "wrap" => gen_ascii_wrap(&mut r, &mut buf),
            "full" => {
                buf.extend(std::iter::repeat_n(b'#', t.cols));
                buf.extend_from_slice(b"\r\n");
            }
            _ => unreachable!(),
        }
        t.feed(&buf);
    }
}

fn memory_section(o: &Opts) {
    println!("## memory: size_of Cell = {} B, Row = {} B (plus its cells on the heap)", std::mem::size_of::<Cell>(), std::mem::size_of::<Row>());
    println!("{:<10} {:<8} {:>12} {:>12} {:>14}", "window", "content", "scrollback", "heap MB", "B per line");
    for (cols, rows) in [(o.cols, o.rows), (200, 60), (80, 24)] {
        for kind in ["blank", "shell", "cjk", "full"] {
            let before = LIVE.load(Relaxed);
            let mut t = Terminal::new(cols, rows);
            fill(&mut t, kind, 12_000);
            let used = LIVE.load(Relaxed) - before;
            let lines = t.scrollback.len() + rows;
            println!("{:<10} {:<8} {:>12} {:>12.1} {:>14.0}", format!("{cols}x{rows}"), kind, t.scrollback.len(), used as f64 / (1 << 20) as f64, used as f64 / lines as f64);
        }
    }
}

fn time_ms(runs: usize, mut f: impl FnMut()) -> (f64, u64, u64) {
    let mut best = f64::MAX;
    let mut allocs = (0, 0);
    for _ in 0..runs {
        let before = counters();
        let start = Instant::now();
        f();
        best = best.min(start.elapsed().as_secs_f64() * 1e3);
        let after = counters();
        allocs = (after.0 - before.0, (after.1 - before.1) >> 20);
    }
    (best, allocs.0, allocs.1)
}

fn resize_section(o: &Opts) {
    println!("## resize: {}x{} with a full scrollback; each figure is one step, best of {}", o.cols, o.rows, o.runs.min(5));
    println!("{:<8} {:<26} {:>10} {:>10} {:>10}  digest", "content", "step", "ms", "allocs", "alloc MB");
    for kind in ["shell", "cjk", "wrap"] {
        let mut t = Terminal::new(o.cols, o.rows);
        fill(&mut t, kind, if kind == "wrap" { 2_000 } else { 12_000 });
        let (c, r) = (o.cols, o.rows);
        let steps: [(&str, usize, usize, usize, usize); 4] = [
            ("one row shorter and back", c, r - 1, c, r),
            ("one column narrower, back", c - 1, r, c, r),
            ("half width and back", c / 2, r, c, r),
            ("drag: 16 steps of 3 cols", 0, 0, 0, 0),
        ];
        for (label, c1, r1, c2, r2) in steps {
            let (ms, allocs, mbs) = if c1 == 0 {
                let (ms, a, m) = time_ms(o.runs.min(3), || {
                    for i in 1..=8 {
                        t.resize(c - 3 * i, r);
                    }
                    for i in (0..8).rev() {
                        t.resize(c - 3 * i, r);
                    }
                });
                (ms / 16.0, a / 16, m / 16)
            } else {
                let (ms, a, m) = time_ms(o.runs.min(5), || {
                    t.resize(c1, r1);
                    t.resize(c2, r2);
                });
                (ms / 2.0, a / 2, m / 2)
            };
            println!("{:<8} {:<26} {:>10.2} {:>10} {:>10}  {:016x}", kind, label, ms, allocs, mbs, digest(&mut t));
        }
    }
}

fn editline_section(o: &Opts) {
    println!("## editline: what the app asked after every burst of output (Terminal::edit_line) and asks");
    println!("   now when a password is remembered (edit_line_up_to 65536 cells), {}x{}", o.cols, o.rows);
    println!("{:<34} {:>12} {:>12} {:>14}", "screen", "ms", "chars", "up_to: ms");
    let cases: [(&str, Box<dyn Fn(&mut Terminal)>); 4] = [
        ("shell prompt", Box::new(|t| t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07git commit -m 'message'"))),
        ("cat of a file, short lines", Box::new(|t| fill(t, "shell", 12_000))),
        ("a 60,000-character command line", Box::new(|t| t.feed(format!("\x1b]133;A\x07$ \x1b]133;B\x07echo {}", "word ".repeat(12_000)).as_bytes()))),
        (
            "cat of one 6 MB line, no newline",
            Box::new(|t| {
                let line = vec![b'x'; 6 << 20];
                for c in line.chunks(64 << 10) {
                    t.feed(c);
                }
            }),
        ),
    ];
    for (label, f) in cases {
        let mut t = Terminal::new(o.cols, o.rows);
        f(&mut t);
        let mut n = 0;
        let (ms, _, _) = time_ms(o.runs.min(5), || n = t.edit_line().0.chars().count());
        let (capped, _, _) = time_ms(o.runs.min(5), || {
            std::hint::black_box(t.edit_line_up_to(1 << 16));
        });
        println!("{:<34} {:>12.3} {:>12} {:>14.4}", label, ms, n, capped);
    }
}

/// Sequences whose cost is out of proportion to their length: what a
/// kilobyte of each holds the terminal lock for.
fn costly_section(o: &Opts) {
    println!("## costly: input that costs far more than its length, {}x{}, fed in 1 KiB reads", o.cols, o.rows);
    println!("{:<44} {:>10} {:>10} {:>10}", "input", "KiB", "ms", "ms/KiB");
    let links = |n: usize| {
        let mut d = Vec::new();
        for i in 0..n {
            d.extend_from_slice(format!("\x1b]8;;file:///Users/me/project/src/dir/file{i}.rs\x1b\\file{i}.rs\x1b]8;;\x1b\\\r\n").as_bytes());
        }
        d
    };
    let cases: [(&str, Vec<u8>); 9] = [
        ("2,000 lines, a hyperlink of its own each", links(2_000)),
        ("20,000 lines, a hyperlink of its own each", links(20_000)),
        ("60,000 lines, a hyperlink of its own each", links(60_000)),
        ("repeat a character 65,535 times, x 500", [b"x".to_vec(), b"\x1b[65535b".repeat(500)].concat()),
        ("65,535 tabs forward, x 20,000", b"\x1b[65535I".repeat(20_000)),
        ("65,535 tabs back, x 20,000", b"\x1b[65535Z".repeat(20_000)),
        ("insert 999 blanks in a full row, x 20,000", [b"x".repeat(o.cols), b"\r".to_vec(), b"\x1b[999@".repeat(20_000)].concat()),
        ("scroll up 999 lines, x 20,000", [b"x\r\n".repeat(o.rows), b"\x1b[999S".repeat(20_000)].concat()),
        ("reset (ESC c), x 20,000", b"\x1bc".repeat(20_000)),
    ];
    for (label, data) in cases {
        let (ms, _, _) = time_ms(o.runs.min(3), || {
            let mut t = Terminal::new(o.cols, o.rows);
            for chunk in data.chunks(1024) {
                t.feed(chunk);
                let _ = (t.take_responses(), t.take_events());
            }
        });
        let kib = data.len() as f64 / 1024.0;
        println!("{:<44} {:>10.1} {:>10.2} {:>10.3}", label, kib, ms, ms / kib);
    }
}

fn session_section(o: &Opts) {
    use zenteru_term::session::{Session, SessionConfig};
    let tmp = std::env::temp_dir().join(format!("zt-bench-{}", std::process::id()));
    let zdot = tmp.join("zdot");
    std::fs::create_dir_all(&zdot).unwrap();
    // The shell that runs cat: zsh with no startup files of the user's.
    unsafe {
        std::env::set_var("SHELL", "/bin/zsh");
        std::env::set_var("ZDOTDIR", &zdot);
    }
    println!("## session: cat of {} MB through a pty and session.rs, {}x{}; a stand-in UI thread takes the", o.mb, o.cols, o.rows);
    println!("   terminal lock 120 times a second and holds it for 'hold' (the time a frame takes to build)");
    println!("{:<10} {:>8} {:>9} {:>14} {:>14} {:>12}", "workload", "hold ms", "MB/s", "lock wait avg", "lock wait max", "frames");
    for name in ["ascii", "ascii_wrap", "sgr", "cjk"] {
        let data = generate(name, o.mb << 20, o.cols, o.rows);
        let path = tmp.join(format!("{name}.txt"));
        std::fs::write(&path, &data).unwrap();
        for hold_us in [0u64, 2000] {
            let s = Session::spawn(SessionConfig {
                id: format!("bench-{name}-{hold_us}"),
                cols: o.cols as u16,
                rows: o.rows as u16,
                cell_px: (8, 16),
                cwd: Some(&tmp),
                command: Some(&format!("/bin/cat {}", path.display())),
                shell_integration: None,
                dir: tmp.join(format!("s-{name}-{hold_us}")),
                api_socket: None,
                extra_env: vec![],
            })
            .unwrap();
            let start = Instant::now();
            let done = AtomicBool::new(false);
            let (mut waits, mut worst, mut frames) = (Duration::ZERO, Duration::ZERO, 0u32);
            std::thread::scope(|sc| {
                sc.spawn(|| {
                    while !s.exited.load(Relaxed) {
                        std::thread::sleep(Duration::from_micros(200));
                    }
                    done.store(true, Relaxed);
                });
                let mut next = Instant::now();
                while !done.load(Relaxed) {
                    let asked = Instant::now();
                    let t = s.term.lock().unwrap();
                    let w = asked.elapsed();
                    waits += w;
                    worst = worst.max(w);
                    frames += 1;
                    if hold_us > 0 {
                        // Busy for as long as a frame build would hold the lock.
                        let until = Instant::now() + Duration::from_micros(hold_us);
                        while Instant::now() < until {
                            std::hint::spin_loop();
                        }
                    }
                    drop(t);
                    next += Duration::from_micros(8333);
                    let now = Instant::now();
                    if next > now {
                        std::thread::sleep(next - now);
                    } else {
                        next = now;
                    }
                }
            });
            let secs = start.elapsed().as_secs_f64();
            println!(
                "{:<10} {:>8.1} {:>9.1} {:>11.3} ms {:>11.3} ms {:>12}",
                name,
                hold_us as f64 / 1e3,
                data.len() as f64 / (1 << 20) as f64 / secs,
                waits.as_secs_f64() * 1e3 / frames.max(1) as f64,
                worst.as_secs_f64() * 1e3,
                frames
            );
        }
    }
    let _ = std::fs::remove_dir_all(&tmp);
}

/// A full-screen program's frames, each inside a synchronized update (mode
/// 2026), written to the pty 50 times a second, and a stand-in UI thread
/// that looks for a change 120 times a second and "draws" (holds the lock
/// for 2 ms) when there is one. How many of those draws catch the screen in
/// the middle of an update?
fn sync_section(o: &Opts) {
    use zenteru_term::session::{Session, SessionConfig};
    let tmp = std::env::temp_dir().join(format!("zt-bench-{}", std::process::id()));
    let zdot = tmp.join("zdot");
    let frames = tmp.join("frames");
    std::fs::create_dir_all(&zdot).unwrap();
    std::fs::create_dir_all(&frames).unwrap();
    unsafe {
        std::env::set_var("SHELL", "/bin/zsh");
        std::env::set_var("ZDOTDIR", &zdot);
    }
    let mut r = Rng(7);
    let count = 300;
    let mut bytes = 0;
    for i in 0..count {
        let mut frame = Vec::new();
        gen_tui(&mut r, &mut frame, o.cols, o.rows, i == 0);
        bytes += frame.len();
        std::fs::write(frames.join(format!("{i:04}")), &frame).unwrap();
    }
    println!("## sync: {count} frames of a full-screen program ({} KiB each on average), 50 a second, {}x{}", bytes / count / 1024, o.cols, o.rows);
    let s = Session::spawn(SessionConfig {
        id: "bench-sync".into(),
        cols: o.cols as u16,
        rows: o.rows as u16,
        cell_px: (8, 16),
        cwd: Some(&tmp),
        command: Some(&format!("for f in {}/*; do /bin/cat $f; sleep 0.02; done", frames.display())),
        shell_integration: None,
        dir: tmp.join("s-sync"),
        api_socket: None,
        extra_env: vec![],
    })
    .unwrap();
    let (mut draws, mut mid_update) = (0, 0);
    let mut next = Instant::now();
    while !s.exited.load(Relaxed) {
        if s.dirty.swap(false, Relaxed) {
            let t = s.term.lock().unwrap();
            draws += 1;
            mid_update += t.modes.sync_output as u32;
            let until = Instant::now() + Duration::from_millis(2);
            while Instant::now() < until {
                std::hint::spin_loop();
            }
        }
        next += Duration::from_micros(8333);
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        } else {
            next = now;
        }
    }
    println!("   draws: {draws}, of which in the middle of an update: {mid_update}");
    drop(s);
    let _ = std::fs::remove_dir_all(&tmp);
}

/// What the pty itself delivers: cat of a file read with the reader
/// thread's buffer size and nothing done with the bytes.
fn pty_section(o: &Opts) {
    use std::io::Read;
    use zenteru_term::pty::{Pty, SpawnOptions};
    let tmp = std::env::temp_dir().join(format!("zt-bench-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let data = generate("ascii", o.mb << 20, o.cols, o.rows);
    let path = tmp.join("ascii.txt");
    std::fs::write(&path, &data).unwrap();
    println!("## pty: cat of {} MB read from the pty with a 64 KiB buffer, nothing parsed", o.mb);
    println!("{:>9} {:>10} {:>12} {:>12} {:>12}", "MB/s", "reads", "avg bytes", "max bytes", "<=1024 B");
    for _ in 0..o.runs.min(3) {
        let pty = Pty::spawn(&SpawnOptions {
            program: "/bin/cat",
            args: vec![path.to_string_lossy().into_owned()],
            login: false,
            cwd: Some(&tmp),
            env: vec![],
            cols: o.cols as u16,
            rows: o.rows as u16,
            px: (0, 0),
        })
        .unwrap();
        let mut r = pty.reader().unwrap();
        let mut buf = vec![0u8; 64 * 1024];
        let (mut total, mut reads, mut max, mut small) = (0usize, 0usize, 0usize, 0usize);
        let start = Instant::now();
        // cat's output grows by one byte per line: the tty turns \n into \r\n.
        while total < data.len() {
            match r.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    total += n;
                    reads += 1;
                    max = max.max(n);
                    small += (n <= 1024) as usize;
                }
            }
        }
        let secs = start.elapsed().as_secs_f64();
        println!("{:>9.1} {:>10} {:>12.0} {:>12} {:>11.0}%", total as f64 / (1 << 20) as f64 / secs, reads, total as f64 / reads.max(1) as f64, max, 100.0 * small as f64 / reads.max(1) as f64);
    }
    let _ = std::fs::remove_dir_all(&tmp);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut o = Opts { cols: 480, rows: 118, mb: 32, runs: 5 };
    let mut names: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let num = |i: usize| args.get(i + 1).and_then(|v| v.parse::<usize>().ok()).expect("a number");
        match args[i].as_str() {
            "--cols" => (o.cols, i) = (num(i).max(20), i + 1),
            "--rows" => (o.rows, i) = (num(i).max(10), i + 1),
            "--mb" => (o.mb, i) = (num(i).max(1), i + 1),
            "--runs" => (o.runs, i) = (num(i).max(1), i + 1),
            a => names.push(a),
        }
        i += 1;
    }
    let section = names.first().copied();
    let run = |s: &str| section.is_none_or(|x| x == s);
    if run("feed") {
        feed_section(&o, names.get(1).copied());
    }
    if run("memory") {
        memory_section(&o);
    }
    if run("resize") {
        resize_section(&o);
    }
    if run("editline") {
        editline_section(&o);
    }
    if run("costly") {
        costly_section(&o);
    }
    if section == Some("session") {
        session_section(&o);
    }
    if section == Some("pty") {
        pty_section(&o);
    }
    if section == Some("sync") {
        sync_section(&o);
    }
}
