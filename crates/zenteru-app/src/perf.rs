//! Headless measurements of building a frame's text: the cell walk, the
//! glyph cache, cold rasterization, the atlas and chrome text. No window,
//! no pty; CoreText and a Metal device are enough.
//!
//!   cargo test --release -p zenteru-app -- --ignored --nocapture --test-threads=1 perf_
//!
//! Timings are the minimum of several runs (the median beside it); counts
//! (allocations, instances, rasters) are exact. A glyph is only new once
//! in a process (Core Graphics keeps what it has drawn), so perf_cold
//! wants a run of its own to mean what it says. `composite` draws a frame's
//! instances the way the shader would, so a change to how frames are built
//! can be checked against the pixels it produced before.

use std::alloc::{GlobalAlloc, Layout as MemLayout, System};
use std::cell::Cell;
use std::time::Instant;

use zenteru_term::term::Terminal;
use zenteru_text::palette as pal;

use crate::app::Layout;
use crate::render::{Frame, Inst, Renderer, rgba};

// ---- allocations, counted per thread -----------------------------------

struct Counting;

thread_local! {
    static ALLOCS: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
}

fn bump(bytes: usize) {
    let _ = ALLOCS.try_with(|c| {
        let (n, b) = c.get();
        c.set((n + 1, b + bytes as u64));
    });
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: MemLayout) -> *mut u8 {
        bump(l.size());
        unsafe { System.alloc(l) }
    }
    unsafe fn alloc_zeroed(&self, l: MemLayout) -> *mut u8 {
        bump(l.size());
        unsafe { System.alloc_zeroed(l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: MemLayout, new: usize) -> *mut u8 {
        bump(new);
        unsafe { System.realloc(p, l, new) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: MemLayout) {
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// (allocations, bytes asked for) on this thread so far.
fn allocs() -> (u64, u64) {
    ALLOCS.with(|c| c.get())
}

// ---- screens -------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
}

const WORDS: &[&str] = &["fn", "let", "mut", "self", "render", "glyph", "atlas", "frame", "impl", "pub", "match", "=>", "{", "}", "()", "&str", "Option<u32>", "0x1f", "42", "cargo", "test", "--release", "error[E0308]:", "warning:", "src/ui.rs:421", "//", "TODO", "README.md", "zenteru", "~/Projects", "$", "git", "status", "+", "-", "==", "->", "::", "Vec<Inst>", "HashMap"];
const EMOJI: &[&str] = &["😀", "🚀", "🔥", "✅", "❌", "🎉", "🔒", "🔔", "📦", "🧪", "⚡", "🐛", "👍", "💡", "📝", "🌏", "🇰🇷", "🇯🇵", "👩‍💻", "❤️"];
const BOX: &[char] = &['─', '│', '┌', '┐', '└', '┘', '├', '┤', '┬', '┴', '┼', '━', '┃', '╭', '╮', '╰', '╯', '═', '║', '╔', '╗', '╚', '╝', '█', '▀', '▄', '▌', '▐', '░', '▒', '▓', '●', '○', '◆', '→', '…'];

fn hangul(r: &mut Rng) -> char {
    char::from_u32(0xAC00 + r.below(2790) as u32 * 4).unwrap()
}

fn kana(r: &mut Rng) -> char {
    if r.chance(50) { char::from_u32(0x3041 + r.below(86) as u32).unwrap() } else { char::from_u32(0x30A1 + r.below(90) as u32).unwrap() }
}

fn kanji(r: &mut Rng) -> char {
    char::from_u32(0x4E00 + r.below(2099) as u32 * 10).unwrap()
}

/// A random SGR sequence: the 16 colours, the 256, truecolour, and styles.
fn sgr(r: &mut Rng, out: &mut String, backgrounds: u64) {
    out.push_str("\x1b[0");
    match r.below(4) {
        0 => out.push_str(&format!(";{}", 30 + r.below(8))),
        1 => out.push_str(&format!(";{}", 90 + r.below(8))),
        2 => out.push_str(&format!(";38;5;{}", r.below(256))),
        _ => out.push_str(&format!(";38;2;{};{};{}", r.below(256), r.below(256), r.below(256))),
    }
    if r.chance(backgrounds) {
        match r.below(3) {
            0 => out.push_str(&format!(";{}", 40 + r.below(8))),
            1 => out.push_str(&format!(";48;5;{}", r.below(256))),
            _ => out.push_str(&format!(";48;2;{};{};{}", r.below(256), r.below(256), r.below(256))),
        }
    }
    for (code, percent) in [(1, 18), (2, 8), (3, 12), (4, 6), (7, 4), (9, 2)] {
        if r.chance(percent) {
            out.push_str(&format!(";{code}"));
        }
    }
    out.push('m');
}

/// Every cell filled: ASCII, 한글, かな, 漢字, emoji and box drawing, with
/// a new SGR for nearly every word.
fn dense(cols: usize, rows: usize) -> String {
    let mut r = Rng(0x2545_F491_4F6C_DD1D);
    let mut out = String::from("\x1b[?7l");
    for y in 0..rows {
        out.push_str(&format!("\x1b[{};1H", y + 1));
        let mut col = 0;
        while col + 2 <= cols {
            sgr(&mut r, &mut out, 25);
            let n = 1 + r.below(8) as usize;
            match r.below(100) {
                0..45 => {
                    let w = WORDS[r.below(WORDS.len() as u64) as usize];
                    let w = &w[..w.len().min(cols - col)];
                    out.push_str(w);
                    col += w.len();
                    if col < cols {
                        out.push(' ');
                        col += 1;
                    }
                }
                45..65 => {
                    for _ in 0..n.min((cols - col) / 2) {
                        out.push(hangul(&mut r));
                        col += 2;
                    }
                }
                65..75 => {
                    for _ in 0..n.min((cols - col) / 2) {
                        out.push(kana(&mut r));
                        col += 2;
                    }
                }
                75..90 => {
                    for _ in 0..n.min((cols - col) / 2) {
                        out.push(kanji(&mut r));
                        col += 2;
                    }
                }
                90..93 => {
                    out.push_str(EMOJI[r.below(EMOJI.len() as u64) as usize]);
                    col += 2;
                }
                _ => {
                    for _ in 0..n.min(cols - col) {
                        out.push(BOX[r.below(BOX.len() as u64) as usize]);
                        col += 1;
                    }
                }
            }
        }
    }
    out.push_str("\x1b[0m");
    out
}

/// What a full-screen TUI (an agent's transcript in a box, a status line)
/// looks like: mostly ASCII with some 한글 and 日本語, a few colours, and
/// most of the grid blank.
fn typical(cols: usize, rows: usize) -> String {
    let mut r = Rng(0x9E37_79B9_7F4A_7C15);
    let mut out = String::from("\x1b[?7l");
    for y in 0..rows {
        out.push_str(&format!("\x1b[{};1H\x1b[0m", y + 1));
        if y % 24 == 3 {
            out.push_str("\x1b[2m╭");
            out.push_str(&"─".repeat(cols - 2));
            out.push('╮');
            continue;
        }
        if y % 24 == 9 {
            out.push_str("\x1b[2m╰");
            out.push_str(&"─".repeat(cols - 2));
            out.push('╯');
            continue;
        }
        if r.chance(22) {
            continue;
        }
        let boxed = y % 24 > 3 && y % 24 < 9;
        let mut col = 0;
        if boxed {
            out.push_str("\x1b[2m│\x1b[0m ");
            col = 2;
        }
        let end = (cols * (15 + r.below(40) as usize) / 100).max(8);
        while col + 14 < end {
            if r.chance(30) {
                sgr(&mut r, &mut out, 4);
            }
            match r.below(100) {
                0..78 => {
                    let w = WORDS[r.below(WORDS.len() as u64) as usize];
                    out.push_str(w);
                    out.push(' ');
                    col += w.len() + 1;
                }
                78..90 => {
                    for _ in 0..2 + r.below(4) {
                        out.push(hangul(&mut r));
                        col += 2;
                    }
                    out.push(' ');
                    col += 1;
                }
                90..98 => {
                    for _ in 0..2 + r.below(4) {
                        out.push(if r.chance(50) { kana(&mut r) } else { kanji(&mut r) });
                        col += 2;
                    }
                    out.push(' ');
                    col += 1;
                }
                _ => {
                    out.push_str(EMOJI[r.below(EMOJI.len() as u64) as usize]);
                    out.push(' ');
                    col += 3;
                }
            }
        }
        if boxed {
            out.push_str(&format!("\x1b[0;2m\x1b[{};{}H│", y + 1, cols));
        }
    }
    out.push_str("\x1b[0m");
    out
}

/// An editor with a colour scheme: every cell has a background of its
/// own (most blank), a status line, some selected text.
fn themed(cols: usize, rows: usize) -> String {
    let mut r = Rng(0xD1B5_4A32_D192_ED03);
    let mut out = String::from("\x1b[?7l");
    for y in 0..rows {
        out.push_str(&format!("\x1b[{};1H\x1b[0;38;2;205;214;244;48;2;30;30;46m", y + 1));
        if y + 2 >= rows {
            out.push_str("\x1b[48;2;49;50;68m");
        }
        out.push_str(&format!("{:>5} ", y + 1));
        let mut col = 6;
        let end = if r.chance(15) { 6 } else { 6 + cols * (5 + r.below(30) as usize) / 100 };
        while col < end {
            match r.below(6) {
                0 => out.push_str("\x1b[38;2;203;166;247m"),
                1 => out.push_str("\x1b[38;2;166;227;161m"),
                2 => out.push_str("\x1b[38;2;137;180;250;3m"),
                3 => out.push_str("\x1b[38;2;205;214;244;23m"),
                _ => {}
            }
            if r.chance(6) {
                for _ in 0..2 + r.below(5) {
                    out.push(if r.chance(60) { hangul(&mut r) } else { kanji(&mut r) });
                    col += 2;
                }
            } else {
                let w = WORDS[r.below(WORDS.len() as u64) as usize];
                out.push_str(w);
                col += w.len();
            }
            out.push(' ');
            col += 1;
        }
        // The rest of the line is erased in the theme's background.
        out.push_str("\x1b[K");
    }
    out.push_str("\x1b[0m");
    out
}

// ---- a frame's pixels, without a GPU ---------------------------------------

/// Draw `insts` over `clear` as the shader in render.rs does (solid and
/// rounded rects, tinted and colour glyphs; a pixel is covered when its
/// centre is, the atlas is sampled nearest, the target is 8-bit and
/// premultiplied). Returns BGRA.
fn composite(insts: &[Inst], atlas: &[u8], asize: u32, w: usize, h: usize, clear: [f32; 4]) -> Vec<u8> {
    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let first = [q(clear[2] * clear[3]), q(clear[1] * clear[3]), q(clear[0] * clear[3]), q(clear[3])];
    let mut out: Vec<u8> = first.iter().copied().cycle().take(w * h * 4).collect();
    for i in insts {
        let [x, y, rw, rh] = i.rect;
        let (x0, x1) = (((x - 0.5).ceil().max(0.0)) as usize, ((x + rw - 0.5).ceil().max(0.0) as usize).min(w));
        let (y0, y1) = (((y - 0.5).ceil().max(0.0)) as usize, ((y + rh - 0.5).ceil().max(0.0) as usize).min(h));
        for py in y0..y1 {
            for px in x0..x1 {
                let (fx, fy) = ((px as f32 + 0.5 - x) / rw, (py as f32 + 0.5 - y) / rh);
                let mut c = i.color;
                if i.extra[1] > i.extra[0] {
                    let t = ((px as f32 + 0.5 - i.extra[0]) / (i.extra[1] - i.extra[0])).clamp(0.0, 1.0);
                    for k in 0..4 {
                        c[k] = i.color[k] + (i.color2[k] - i.color[k]) * t;
                    }
                }
                let texel = || {
                    let u = i.uv[0] + (i.uv[2] - i.uv[0]) * fx;
                    let v = i.uv[1] + (i.uv[3] - i.uv[1]) * fy;
                    let (tx, ty) = (((u * asize as f32) as u32).min(asize - 1), ((v * asize as f32) as u32).min(asize - 1));
                    let o = ((ty * asize + tx) * 4) as usize;
                    [atlas[o + 2] as f32 / 255.0, atlas[o + 1] as f32 / 255.0, atlas[o] as f32 / 255.0, atlas[o + 3] as f32 / 255.0]
                };
                let src = match i.kind {
                    1 => {
                        let a = texel()[3];
                        [c[0] * c[3] * a, c[1] * c[3] * a, c[2] * c[3] * a, c[3] * a]
                    }
                    2 => texel().map(|v| v * c[3]),
                    0 => {
                        let mut mask = 1.0;
                        if i.radius > 0.0 {
                            let (lx, ly) = ((fx - 0.5) * rw, (fy - 0.5) * rh);
                            let (qx, qy) = (lx.abs() - rw * 0.5 + i.radius, ly.abs() - rh * 0.5 + i.radius);
                            let d = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - i.radius;
                            mask = (0.5 - d).clamp(0.0, 1.0);
                        }
                        [c[0] * c[3] * mask, c[1] * c[3] * mask, c[2] * c[3] * mask, c[3] * mask]
                    }
                    k => panic!("composite: instance kind {k} is not drawn by the cell walk"),
                };
                let o = (py * w + px) * 4;
                let dst = [out[o + 2] as f32 / 255.0, out[o + 1] as f32 / 255.0, out[o] as f32 / 255.0, out[o + 3] as f32 / 255.0];
                let res = [0, 1, 2, 3].map(|k| src[k] + dst[k] * (1.0 - src[3]));
                out[o] = q(res[2]);
                out[o + 1] = q(res[1]);
                out[o + 2] = q(res[0]);
                out[o + 3] = q(res[3]);
            }
        }
    }
    out
}

fn fnv(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for chunk in bytes.chunks(8) {
        let mut v = [0u8; 8];
        v[..chunk.len()].copy_from_slice(chunk);
        h = (h ^ u64::from_le_bytes(v)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

// ---- the bench ---------------------------------------------------------

/// The owner's full-screen window: 480 × 118 cells on a 4K display at 1x.
const COLS: usize = 480;
const ROWS: usize = 118;

fn layout(r: &mut Renderer, cols: usize, rows: usize, scale: f64) -> Layout {
    let fonts = r.fonts(scale);
    let (cw, ch) = (fonts.cell_w, fonts.cell_h);
    let s = scale as f32;
    let (tabbar_h, status_h, pad) = ((crate::app::TAB_BAR_PT as f32 * s).round(), (crate::app::STATUS_BAR_PT as f32 * s).round(), (crate::app::PAD_PT as f32 * s).round());
    let w = cols as f32 * cw + 2.0 * pad;
    let h = tabbar_h + status_h + 2.0 * pad + rows as f32 * ch;
    Layout { scale, w, h, tabbar_h, status_h, term_x: pad, term_y: tabbar_h + pad, cols, rows, cell_w: cw, cell_h: ch, panel_x: w, panel_w: 0.0 }
}

fn screen(text: &str, cols: usize, rows: usize) -> Terminal {
    let mut t = Terminal::new(cols, rows);
    t.feed(text.as_bytes());
    t
}

fn frame(r: &mut Renderer, t: &Terminal, l: &Layout) -> Frame {
    let mut f = r.frame(rgba(pal::current().background, 1.0));
    crate::ui::cells(r, &mut f, t, l, None, None, pal::current().foreground, pal::current().background);
    f
}

/// Build a frame as the app does one after another: into the last one's buffer.
fn redraw(r: &mut Renderer, t: &Terminal, l: &Layout) {
    let f = frame(r, t, l);
    r.recycle(std::hint::black_box(f));
}

/// (min, median) in milliseconds of `runs` calls.
fn time(runs: usize, mut f: impl FnMut()) -> (f64, f64) {
    let mut ms: Vec<f64> = (0..runs)
        .map(|_| {
            let t0 = Instant::now();
            f();
            t0.elapsed().as_secs_f64() * 1e3
        })
        .collect();
    ms.sort_by(|a, b| a.total_cmp(b));
    (ms[0], ms[ms.len() / 2])
}

fn digest(r: &Renderer, f: &Frame, l: &Layout) -> u64 {
    let (atlas, asize) = r.atlas_pixels();
    fnv(&composite(&f.insts, &atlas, asize, l.w as usize, l.h as usize, f.clear))
}

#[test]
#[ignore = "a measurement: needs CoreText and a Metal device"]
fn perf_frame() {
    let mut r = Renderer::new(crate::settings::FONT_DEFAULT);
    let l = layout(&mut r, COLS, ROWS, 1.0);
    println!("font: {}; cell {} x {} px; grid {COLS} x {ROWS} = {} cells; frame {} x {} px", r.fonts(1.0).describe(), l.cell_w, l.cell_h, COLS * ROWS, l.w, l.h);
    for (name, text) in [("dense", dense(COLS, ROWS)), ("typical", typical(COLS, ROWS)), ("themed", themed(COLS, ROWS)), ("blank", String::new())] {
        let t = screen(&text, COLS, ROWS);
        let cold0 = Instant::now();
        let f = frame(&mut r, &t, &l);
        let cold = cold0.elapsed().as_secs_f64() * 1e3;
        let (glyphs, rects) = (f.insts.iter().filter(|i| i.kind != 0).count(), f.insts.iter().filter(|i| i.kind == 0).count());
        let d = digest(&r, &f, &l);
        let insts = f.insts.len();
        r.recycle(f);
        let a0 = allocs();
        redraw(&mut r, &t, &l);
        let a1 = allocs();
        let (min, med) = time(200, || redraw(&mut r, &t, &l));
        // The least that reusing unchanged rows could cost: copying their
        // instances into the frame (with nothing checked, nothing looked up).
        let kept = frame(&mut r, &t, &l);
        let mut into: Vec<Inst> = Vec::with_capacity(kept.insts.len());
        let (copy, _) = time(200, || {
            into.clear();
            into.extend_from_slice(std::hint::black_box(&kept.insts));
            std::hint::black_box(&into);
        });
        r.recycle(kept);
        // And the least that knowing which rows changed costs without the
        // terminal's help: comparing every row with a copy of it.
        let rows: Vec<zenteru_term::cell::Row> = (0..ROWS).filter_map(|y| t.view_row(y).cloned()).collect();
        let (check, _) = time(200, || {
            let same = (0..ROWS).filter(|&y| t.view_row(y).is_some_and(|row| row.cells == std::hint::black_box(&rows)[y].cells)).count();
            assert_eq!(same, ROWS);
        });
        println!(
            "{name:8} warm {min:7.3} ms min {med:7.3} ms median (copying its instances: {copy:.3} ms, comparing its rows with a copy: {check:.3} ms) | first frame {cold:8.2} ms | {insts} instances ({glyphs} glyphs, {rects} rects) | {} allocations, {} KiB per frame | pixels {d:016x}",
            a1.0 - a0.0,
            (a1.1 - a0.1) / 1024,
        );
    }
    let (glyphs, ui, shelf) = r.counts();
    println!("atlas: {glyphs} glyph rasters, {ui} ui rasters, rows used at each end {shelf:?} of 4096");
    // The same with a font chosen in settings, as most people have.
    r.latin_font = Some("Menlo".into());
    r.reset();
    let l = layout(&mut r, COLS, ROWS, 1.0);
    let t = screen(&dense(COLS, ROWS), COLS, ROWS);
    redraw(&mut r, &t, &l);
    let a0 = allocs();
    redraw(&mut r, &t, &l);
    let a1 = allocs();
    let (min, med) = time(200, || redraw(&mut r, &t, &l));
    println!("dense, font from settings ({}): warm {min:7.3} ms min {med:7.3} ms median | {} allocations per frame", r.fonts(1.0).describe(), a1.0 - a0.0);
}

/// Code points of a few classes, for timing their first rasterization.
fn classes() -> Vec<(&'static str, Vec<String>)> {
    let range = |a: u32, b: u32, step: usize| -> Vec<String> { (a..=b).step_by(step).filter_map(char::from_u32).map(String::from).collect() };
    vec![
        ("ascii", range(0x21, 0x7e, 1)),
        ("latin, greek, cyrillic", [range(0xa1, 0x17f, 1), range(0x391, 0x3c9, 1), range(0x410, 0x44f, 1)].concat()),
        ("hangul syllables", range(0xac00, 0xd7a3, 5)),
        ("kana", [range(0x3041, 0x3096, 1), range(0x30a1, 0x30fa, 1)].concat()),
        ("kanji, common (kyoiku)", "一右雨円王音下火花貝学気九休玉金空月犬見五口校左三山子四糸字耳七車手十出女小上森人水正生青夕石赤千川先早草足村大男竹中虫町天田土二日入年白八百文木本名目立力林六引羽雲園遠何科夏家歌画回会海絵外角楽活間丸岩顔汽記帰弓牛魚京強教近兄形計元言原戸古午後語工公広交光考行高黄合谷国黒今才細作算止市矢姉思紙寺自時室社弱首秋週春書少場色食心新親図数西声星晴切雪船線前組走多太体台地池知茶昼長鳥朝直通弟店点電刀冬当東答頭同道読内南肉馬売買麦半番父風分聞米歩母方北毎妹万明鳴毛門夜野友用曜来里理話".chars().map(String::from).collect()),
        ("kanji, every 7th of U+4E00..9FFF", range(0x4e00, 0x9fff, 7)),
        ("symbols and arrows", [range(0x2190, 0x21ff, 1), range(0x2200, 0x22ff, 2), range(0x25a0, 0x25ff, 1), range(0x2600, 0x26ff, 2), range(0x2800, 0x28ff, 4)].concat()),
        ("box drawing", range(0x2500, 0x259f, 1)),
        ("emoji", range(0x1f600, 0x1f64f, 1)),
    ]
}

#[test]
#[ignore = "a measurement: needs CoreText and a Metal device"]
fn perf_cold() {
    use crate::font::Style;
    let mut r = Renderer::new(crate::settings::FONT_DEFAULT);
    let l = layout(&mut r, COLS, ROWS, 1.0);
    // The fonts themselves, loaded and used once: not what is measured.
    let init0 = Instant::now();
    let warm = screen("\x1b[0mA가あ亜😀→\x1b[1mA가あ亜\x1b[0;3mA가あ亜\x1b[1;3mA가あ亜", COLS, ROWS);
    std::hint::black_box(frame(&mut r, &warm, &l));
    println!("fonts and the first glyphs of each script and style: {:.1} ms", init0.elapsed().as_secs_f64() * 1e3);
    println!("first rasterization by class (Fonts::rasterize alone, regular / bold):");
    for (name, chars) in classes() {
        let mut line = format!("  {name:34} {:5} glyphs", chars.len());
        for style in [Style::Regular, Style::Bold] {
            let fonts = r.fonts(1.0);
            let t0 = Instant::now();
            let mut drawn = 0;
            for c in &chars {
                let cells = zenteru_text::text::grapheme_width(c, 0).clamp(1, 2) as u32;
                drawn += fonts.rasterize(c, style, cells).is_some() as usize;
            }
            let us = t0.elapsed().as_secs_f64() * 1e6 / chars.len() as f64;
            line.push_str(&format!(" | {us:7.1} us each ({drawn} drawn)"));
        }
        println!("{line}");
    }
    // A whole screen of glyphs never seen: what the frame that draws it costs.
    for (name, first, count) in [("hangul", 0xAC01u32, 11_171usize), ("kanji", 0x4E01, 20_991)] {
        let page: String = (first..).filter_map(char::from_u32).take(count.min(ROWS * COLS / 2)).collect();
        let t = screen(&format!("\x1b[H{page}"), COLS, ROWS);
        let before = r.counts().0;
        let t0 = Instant::now();
        let f = frame(&mut r, &t, &l);
        let ms = t0.elapsed().as_secs_f64() * 1e3;
        let new = r.counts().0 - before;
        let (again, _) = time(10, || redraw(&mut r, &t, &l));
        println!("a screen of unseen {name}: {new} new glyphs, frame {ms:.1} ms ({:.1} us per glyph); the same frame again {again:.3} ms; {} instances", ms * 1e3 / new as f64, f.insts.len());
    }
    let (glyphs, ui, shelf) = r.counts();
    println!("atlas: {glyphs} glyph rasters, {ui} ui rasters, rows used at each end {shelf:?} of 4096");
}

/// The cell walk as it was first written, one cell at a time with nothing
/// merged or skipped: what `ui::cells` has to match, pixel for pixel.
fn reference_cells(renderer: &mut Renderer, f: &mut Frame, t: &Terminal, l: &Layout, sel: Option<(crate::app::Pos, crate::app::Pos)>, fg_default: pal::Rgb, bg_default: pal::Rgb) {
    use crate::font::Style;
    use zenteru_term::cell::{Color, flags};
    let resolve = |color: Color, default: pal::Rgb, bold_bright: bool| match color {
        Color::Default => default,
        Color::Indexed(mut i) => {
            if bold_bright && i < 8 {
                i += 8;
            }
            t.palette[i as usize].map_or(pal::current().ansi256(i), |(r, g, b)| pal::Rgb(r, g, b))
        }
        Color::Rgb(r, g, b) => pal::Rgb(r, g, b),
    };
    let scale = l.scale;
    let s = scale as f32;
    let (cw, ch) = (l.cell_w, l.cell_h);
    let ascent = renderer.fonts(scale).ascent;
    for y in 0..l.rows.min(t.rows) {
        let Some(row) = t.view_row(y) else { continue };
        let abs = t.view_abs(y);
        let py = l.term_y + y as f32 * ch;
        for x in 0..l.cols.min(t.cols) {
            let cell = &row.cells[x];
            if cell.is_spacer() {
                continue;
            }
            let span = if cell.is_wide() { 2 } else { 1 };
            let bold = cell.flags & flags::BOLD != 0;
            let mut fg = resolve(cell.fg, fg_default, bold);
            let mut bg = resolve(cell.bg, bg_default, false);
            let mut bg_set = cell.bg != Color::Default;
            if (cell.flags & flags::INVERSE != 0) != t.modes.reverse_video {
                std::mem::swap(&mut fg, &mut bg);
                bg_set = true;
            }
            if cell.flags & flags::DIM != 0 {
                fg = fg.lerp(bg, 0.45);
            }
            if sel.is_some_and(|(a, b)| (abs, x) >= (a.line, a.col) && (abs, x) < (b.line, b.col) && !(a.line == b.line && a.col == b.col)) {
                bg = pal::current().selection;
                bg_set = true;
            }
            let px = l.term_x + x as f32 * cw;
            if bg_set {
                f.rect(px, py, cw * span as f32, ch, rgba(bg, 1.0));
            }
            if cell.c == '\u{3000}' {
                f.round_rect(px + 1.0 * s, py + 2.0 * s, cw * 2.0 - 2.0 * s, ch - 4.0 * s, 2.0 * s, rgba(pal::current().fullwidth_space, 1.0));
            }
            if cell.flags & flags::HIDDEN == 0 && (cell.c != ' ' || cell.extra.is_some()) {
                renderer.push_glyph(f, &cell.text(), Style::from(bold, cell.flags & flags::ITALIC != 0), span as u32, px, py, rgba(fg, 1.0), None, scale);
            }
            if cell.flags & flags::ANY_UNDERLINE != 0 || cell.link != 0 {
                let ul = match cell.ul {
                    Color::Default => fg,
                    other => resolve(other, fg, false),
                };
                let uy = py + ch - (ch - ascent) * 0.55;
                let th = (1.0 * s).max(1.0);
                f.rect(px, uy, cw * span as f32, th, rgba(ul, if cell.flags & flags::ANY_UNDERLINE == 0 { 0.5 } else { 1.0 }));
                if cell.flags & flags::DOUBLE_UNDERLINE != 0 {
                    f.rect(px, uy + 2.0 * th, cw * span as f32, th, rgba(ul, 1.0));
                }
            }
            if cell.flags & flags::STRIKE != 0 {
                f.rect(px, py + ch * 0.55, cw * span as f32, (1.0 * s).max(1.0), rgba(fg, 1.0));
            }
        }
    }
}

/// The corners of the walk: hidden and blank cells on backgrounds, 全角
/// spaces, wide cells, links and underlines of every kind, runs of one
/// background broken by text.
fn corners(cols: usize) -> String {
    let mut out = String::from("\x1b[?7l\x1b[H");
    out.push_str("\x1b[41m          \x1b[42m  x  \x1b[41m     \x1b[0m  plain  \x1b[44m\x1b[K\r\n");
    out.push_str("\x1b[0;8;45mhidden text 한글\x1b[0;45m   \x1b[8m 　 \x1b[0m 　 全角\x1b[46m　　\x1b[0m\r\n");
    out.push_str("\x1b[41m   \x1b[0m   \x1b[41m   \x1b[0m \x1b[41m \x1b[0m  \x1b[8;41mh\x1b[0m  \x1b[41m 한\x1b[8m글\x1b[0;41m \x1b[0m\r\n");
    out.push_str("\x1b[0;7m inverse   한 \x1b[27m not \x1b[7;31;43m both \x1b[0m\r\n");
    out.push_str("\x1b[0;4munder \x1b[21mdouble \x1b[4:3mcurly \x1b[58;5;196mred \x1b[0;9mstrike 한글\x1b[0;4;9;41m   \x1b[0m\r\n");
    out.push_str("\x1b]8;;https://example.com/\x07a link 링크   \x1b]8;;\x07 after\r\n");
    out.push_str("\x1b[48;2;30;30;46m가나다 abc \x1b[3mitalic f\x1b[23m    \x1b[1mW\x1b[0;48;2;30;30;46m😀 👩‍💻 e\u{301}\x1b[K\r\n");
    out.push_str(&format!("\x1b[0;100m{}\x1b[0m", " ".repeat(cols)));
    out
}

/// `ui::cells` against `reference_cells`: the same pixels, from no more
/// instances, for every screen here, with and without a selection and
/// reverse video.
#[test]
#[ignore = "needs CoreText and a Metal device"]
fn perf_cells_match_reference() {
    use crate::app::Pos;
    let mut r = Renderer::new(crate::settings::FONT_DEFAULT);
    let (cols, rows) = (160, 40);
    let l = layout(&mut r, cols, rows, 1.0);
    for (name, text) in [("corners", corners(cols)), ("dense", dense(cols, rows)), ("typical", typical(cols, rows)), ("themed", themed(cols, rows))] {
        for reverse in [false, true] {
            let mut t = screen(&text, cols, rows);
            if reverse {
                t.feed(b"\x1b[?5h");
            }
            let base = t.view_abs(0);
            let sels = [None, Some((Pos { line: base + 1, col: 5 }, Pos { line: base + 4, col: 30 })), Some((Pos { line: base, col: 0 }, Pos { line: base + rows as u64, col: 0 })), Some((Pos { line: base + 2, col: 7 }, Pos { line: base + 2, col: 7 }))];
            for sel in sels {
                let mut want = Frame::new(rgba(pal::current().background, 1.0));
                reference_cells(&mut r, &mut want, &t, &l, sel, pal::current().foreground, pal::current().background);
                let mut got = Frame::new(rgba(pal::current().background, 1.0));
                crate::ui::cells(&mut r, &mut got, &t, &l, sel, None, pal::current().foreground, pal::current().background);
                let (atlas, asize) = r.atlas_pixels();
                let (w, h) = (l.w as usize, l.h as usize);
                let a = composite(&want.insts, &atlas, asize, w, h, want.clear);
                let b = composite(&got.insts, &atlas, asize, w, h, got.clear);
                let wrong = a.chunks(4).zip(b.chunks(4)).filter(|(p, q)| p != q).count();
                assert_eq!(wrong, 0, "{name}, reverse {reverse}, selection {sel:?}: {wrong} pixels differ");
                assert!(got.insts.len() <= want.insts.len(), "{name}: {} instances, the reference {}", got.insts.len(), want.insts.len());
            }
        }
        println!("{name}: the same pixels as the reference walk");
    }
}

/// A window title a program might set: all different, all about as long.
fn title(i: usize) -> String {
    format!("~/Projects/zenteru — cargo build [{i}/4096] 빌드 중")
}

#[test]
#[ignore = "a measurement: needs CoreText and a Metal device"]
fn perf_atlas() {
    use crate::font::UiWeight;
    let mut r = Renderer::new(crate::settings::FONT_DEFAULT);
    let l = layout(&mut r, COLS, ROWS, 1.0);
    let t = screen(&typical(COLS, ROWS), COLS, ROWS);
    redraw(&mut r, &t, &l);
    let glyphs = r.counts().0;
    // Titles that keep changing (a build's progress, a spinner): each is a
    // raster that is never used again.
    let mut f = Frame::new(rgba(pal::current().background, 1.0));
    let t0 = Instant::now();
    let (mut n, mut most) = (0, 0);
    while r.counts().1 >= most && r.counts().0 >= glyphs && n < 100_000 {
        most = r.counts().1;
        r.ui_text(&mut f, &title(n), 0.0, 0.0, 31.0, 230.0, [1.0; 4], UiWeight::Regular, 1.0);
        n += 1;
    }
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    println!("{n} changing titles (230 px, {:.0} us each) fill the 4096 px atlas beside {glyphs} glyphs; dropped then: {} of the glyphs, {} of the titles", ms * 1e3 / n as f64, glyphs - r.counts().0.min(glyphs), most + 1 - r.counts().1);
    // The frame in which the atlas fills: rows drawn before that point at
    // rasters that are gone.
    let mut r = Renderer::new(crate::settings::FONT_DEFAULT);
    redraw(&mut r, &t, &l);
    // (Each title at two widths, a raster each: the renderer remembers no
    // more than 4096 texts, and that many titles don't fill the atlas.)
    let mut n = 0;
    while r.counts().2.0 + r.counts().2.1 + 2 * 19 < 4096 {
        r.ui_text(&mut f, &title(n / 2), 0.0, 0.0, 31.0, 230.0 + (n % 2) as f32, [1.0; 4], UiWeight::Regular, 1.0);
        n += 1;
    }
    // The last rows now hold text never drawn before.
    let mut t = screen(&typical(COLS, ROWS), COLS, ROWS);
    let unseen: String = (0xB000u32..).filter_map(char::from_u32).take(4 * COLS / 2).collect();
    t.feed(format!("\x1b[?7h\x1b[{};1H{unseen}", ROWS - 3).as_bytes());
    let before = r.counts();
    let t0 = Instant::now();
    // As ui::draw does: a frame that lost rasters while it was built is built again.
    let epoch = r.epoch();
    let mut during = frame(&mut r, &t, &l);
    let rebuilt = r.epoch() != epoch;
    if rebuilt {
        r.recycle(during);
        during = frame(&mut r, &t, &l);
    }
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    let after = r.counts();
    let (atlas, asize) = r.atlas_pixels();
    let shown = composite(&during.insts, &atlas, asize, l.w as usize, l.h as usize, during.clear);
    let again = frame(&mut r, &t, &l);
    let (atlas, asize) = r.atlas_pixels();
    let correct = composite(&again.insts, &atlas, asize, l.w as usize, l.h as usize, again.clear);
    let wrong = shown.chunks(4).zip(correct.chunks(4)).filter(|(a, b)| a != b).count();
    println!(
        "the frame in which it fills: {} glyphs and {} ui rasters before, {} and {} after ({} glyphs drawn in it), {ms:.1} ms{}; {wrong} of its {} pixels are wrong",
        before.0,
        before.1,
        after.0,
        after.1,
        if after.0 >= before.0 { after.0 - before.0 } else { after.0 },
        if rebuilt { " (built twice)" } else { "" },
        shown.len() / 4
    );
    // Glyphs alone filling it: every hangul syllable and kanji in four
    // styles, a screen at a time. Each frame is built as ui::draw builds
    // it and compared with the reference walk drawn straight after.
    let mut r = Renderer::new(crate::settings::FONT_DEFAULT);
    let (cols, rows) = (COLS, 40);
    let l = layout(&mut r, cols, rows, 1.0);
    let all: Vec<char> = (0xAC00..=0xD7A3u32).chain(0x4E00..=0x9FFFu32).filter_map(char::from_u32).collect();
    let (mut pages, mut drops, mut wrong) = (0, 0, 0);
    let t0 = Instant::now();
    for sgr in ["\x1b[0m", "\x1b[1m", "\x1b[0;3m", "\x1b[1;3m"] {
        for page in all.chunks(rows * cols / 2) {
            let t = screen(&format!("{sgr}\x1b[H{}", page.iter().collect::<String>()), cols, rows);
            let epoch = r.epoch();
            let mut f = frame(&mut r, &t, &l);
            if r.epoch() != epoch {
                drops += 1;
                r.recycle(f);
                f = frame(&mut r, &t, &l);
            }
            // Every eighth page, and every page that saw a drop, is checked.
            if pages % 8 == 0 || r.epoch() != epoch {
                let mut want = Frame::new(rgba(pal::current().background, 1.0));
                reference_cells(&mut r, &mut want, &t, &l, None, pal::current().foreground, pal::current().background);
                let (atlas, asize) = r.atlas_pixels();
                let (a, b) = (composite(&f.insts, &atlas, asize, l.w as usize, l.h as usize, f.clear), composite(&want.insts, &atlas, asize, l.w as usize, l.h as usize, want.clear));
                wrong += a.chunks(4).zip(b.chunks(4)).filter(|(p, q)| p != q).count();
            }
            r.recycle(f);
            pages += 1;
        }
    }
    println!("{} glyphs in four styles over {pages} screens ({:.1} s): the glyphs were dropped {drops} times; {wrong} wrong pixels in the frames checked", all.len() * 4, t0.elapsed().as_secs_f64());
    assert_eq!(wrong, 0);
    assert!(drops >= 1, "the atlas never filled");
}

#[test]
#[ignore = "a measurement: needs CoreText and a Metal device"]
fn perf_chrome() {
    use crate::font::{Style, UiWeight};
    let mut r = Renderer::new(crate::settings::FONT_DEFAULT);
    let l = layout(&mut r, 160, 48, 1.0);
    let mut f = Frame::new(rgba(pal::current().background, 1.0));
    let per = |n: usize, ms: f64| ms * 1e6 / n as f64;
    // Measuring a label (the three header buttons do it every frame).
    let (min, _) = time(20, || {
        for _ in 0..100 {
            std::hint::black_box(r.ui_width("commands", UiWeight::Regular, 1.0));
        }
    });
    println!("ui_width of a label: {:.0} ns", per(100, min));
    for (text, weight, pt) in [("commands", UiWeight::Regular, 13.0), ("commands", UiWeight::Semibold, 13.0), ("설정 · 設定 😀", UiWeight::Regular, 13.0), ("settings", UiWeight::Semibold, 20.0)] {
        for scale in [1.0, 2.0] {
            let fresh = r.fonts(scale).ui_width(text, weight, pt * scale);
            assert_eq!(r.ui_width_pt(text, weight, pt, scale), fresh, "{text} measured anew");
            assert_eq!(r.ui_width_pt(text, weight, pt, scale), fresh, "{text} remembered");
        }
    }
    // Drawing a label that is in the cache.
    r.ui_text(&mut f, "commands", 0.0, 0.0, 26.0, 200.0, [1.0; 4], UiWeight::Regular, 1.0);
    let rasters = r.counts().1;
    let (min, _) = time(20, || {
        for _ in 0..100 {
            r.ui_text(&mut f, "commands", 0.0, 0.0, 26.0, 200.0, [1.0; 4], UiWeight::Regular, 1.0);
        }
        f.insts.clear();
    });
    println!("ui_text of a cached label: {:.0} ns ({} rasters made)", per(100, min), r.counts().1 - rasters);
    // The same title as its tab narrows a pixel at a time (a window resize).
    let before = r.counts().1;
    let t0 = Instant::now();
    for w in (120..=220).rev() {
        r.ui_text(&mut f, "zenteru — perf/text", 0.0, 0.0, 31.0, w as f32, [1.0; 4], UiWeight::Regular, 1.0);
    }
    println!("a title that fits, at 101 tab widths: {} rasters, {:.2} ms", r.counts().1 - before, t0.elapsed().as_secs_f64() * 1e3);
    f.insts.clear();
    // The status bar: cell text through the glyph cache.
    let status = "claude · ~/Projects/zenteru/.claude/worktrees/agent-a002ab9f57d9f1aec";
    r.text(&mut f, status, 0.0, 0.0, [1.0; 4], Style::Regular, 200, None, 1.0);
    let a0 = allocs();
    r.text(&mut f, status, 0.0, 0.0, [1.0; 4], Style::Regular, 200, None, 1.0);
    let a1 = allocs();
    let (min, _) = time(20, || {
        for _ in 0..100 {
            r.text(&mut f, status, 0.0, 0.0, [1.0; 4], Style::Regular, 200, None, 1.0);
        }
        f.insts.clear();
    });
    println!("text of a {}-cell status line: {:.0} ns, {} allocations", status.len(), per(100, min), a1.0 - a0.0);
    // The settings page: every label measured and drawn, every frame.
    let snap = crate::settings_page::Snap {
        themes: std::rc::Rc::new(crate::themes::Themes::built_in()),
        theme: "sakura-night".into(),
        glass: crate::settings::Glass::Glass,
        glass_ok: true,
        sino: zenteru_text::sino::SinoDisplay::Ja,
        font_size: 13.0,
        latin: String::new(),
        splash: true,
        zone: "Asia/Seoul (KST) · from macOS".into(),
        cmd_chord: true,
        opt_chord: crate::settings::OptChord::Agent,
        helpers: vec!["claude".into(), "codex".into()],
        default_agent: None,
        right_w: crate::close_guard::RightW::Ask,
        completion: Some(crate::settings_page::Completion::Shell),
        sudo: crate::settings_page::SudoAuth::None,
        user_plugins: 2,
        editing: None,
    };
    let mut ui = crate::settings_page::SettingsUi::default();
    let mut page = Frame::new(rgba(pal::current().background, 1.0));
    crate::settings_page::draw(&mut r, &mut page, &l, &snap, &mut ui, true);
    let n = page.insts.len();
    let a0 = allocs();
    page.insts.clear();
    crate::settings_page::draw(&mut r, &mut page, &l, &snap, &mut ui, true);
    let a1 = allocs();
    let (min, med) = time(40, || {
        page.insts.clear();
        crate::settings_page::draw(&mut r, &mut page, &l, &snap, &mut ui, true);
    });
    println!("the settings page: {min:.3} ms min {med:.3} ms median, {n} instances, {} allocations", a1.0 - a0.0);
    // A side panel's transcript: all of it laid out (what every frame
    // did), and as far as a view of 40 rows at its end reaches.
    let text = "the quick brown fox 다람쥐 헌 쳇바퀴에 타고파 いろはにほへと ちりぬるを jumps over the lazy dog. ".repeat(12);
    let messages: Vec<crate::app::PanelMsg> = (0..100).map(|id| crate::app::PanelMsg { id, role: "assistant".into(), text: text.clone(), actions: Vec::new(), blocks: Vec::new() }).collect();
    for (what, reach) in [("all of it", usize::MAX), ("the 40 rows in view", 40)] {
        let rows = crate::ui::transcript(&messages, "claude", reach, 44, 0.0, 40, &l).len();
        let (min, _) = time(20, || {
            std::hint::black_box(crate::ui::transcript(&messages, "claude", reach, 44, 0.0, 40, &l));
        });
        println!("laying out a panel's transcript of 100 messages ({} KiB), {what}: {rows} rows, {min:.3} ms", 100 * text.len() / 1024);
    }
}

/// A line of UI text that fits is cached once and used at every width it
/// fits (render.rs `Cut::Whole`). That holds only if CoreText leaves a
/// line alone exactly when its width is no more than the width given:
/// checked here on the rasters themselves.
#[test]
#[ignore = "needs CoreText and a Metal device"]
fn perf_ui_text_whole_at_any_width() {
    use crate::font::UiWeight;
    let mut r = Renderer::new(crate::settings::FONT_DEFAULT);
    let color = [0.9, 0.8, 1.0, 0.9];
    for scale in [1.0, 2.0] {
        let fonts = r.fonts(scale);
        for text in ["zenteru — perf/text", "commands", "×", "설정 · 設定 😀 ｶﾅ", "~/Projects/zenteru — cargo build [12/4096] 빌드 중", "a"] {
            for weight in [UiWeight::Regular, UiWeight::Semibold] {
                let size = 13.0 * scale;
                let whole = fonts.rasterize_ui(text, weight, size, 1e6, color).expect("drawn");
                let full_w = whole.whole.expect("nothing to cut at a million pixels");
                assert_eq!(whole.width, full_w as f32);
                // (A line with fallback fonts measures a few 1e-10 apart from one time to the next.)
                for max_w in [full_w + 1e-3, full_w.ceil() + 1.0, full_w + 50.0, 4000.0] {
                    let u = fonts.rasterize_ui(text, weight, size, max_w, color).expect("drawn");
                    assert!(u.whole.is_some_and(|w| (w - full_w).abs() < 1e-6), "{text:?} at {max_w} of {full_w}: {:?}", u.whole);
                    let (a, b) = (&u.raster, &whole.raster);
                    assert!((u.width - whole.width).abs() < 1e-3 && (a.w, a.h, a.left, a.top) == (b.w, b.h, b.left, b.top) && a.data == b.data, "{text:?} at {max_w}: not the raster of the whole line");
                }
                for max_w in [full_w - 0.01, full_w * 0.6] {
                    if max_w < 1.0 {
                        continue;
                    }
                    let u = fonts.rasterize_ui(text, weight, size, max_w, color).expect("drawn");
                    assert_eq!(u.whole, None, "{text:?} at {max_w} of {full_w}");
                    assert!(u.width <= max_w as f32 + 0.01 || text.chars().count() == 1, "{text:?} cut to {max_w} is {} wide", u.width);
                }
            }
        }
    }
    println!("whole lines: the same raster at every width they fit");
}

/// The zenteru-text routines the terminal calls for every character it
/// prints (no window, no fonts): the width of a code point, and with it
/// what feeding a screen of text to the grid costs.
#[test]
#[ignore = "a measurement"]
fn perf_widths() {
    use zenteru_text::cwidth::char_width;
    let sets: [(&str, Vec<char>); 6] = [
        ("ascii", (0x20u32..0x7f).filter_map(char::from_u32).collect()),
        ("hangul", (0xAC00u32..0xD7A4).step_by(3).filter_map(char::from_u32).collect()),
        ("kana", (0x3041u32..0x3097).chain(0x30A1..0x30FB).filter_map(char::from_u32).collect()),
        ("kanji", (0x4E00u32..0xA000).step_by(5).filter_map(char::from_u32).collect()),
        ("box drawing", (0x2500u32..0x25A0).filter_map(char::from_u32).collect()),
        ("emoji", (0x1F600u32..0x1F650).filter_map(char::from_u32).collect()),
    ];
    for (name, chars) in &sets {
        let mut sum = 0;
        let (min, _) = time(50, || {
            for _ in 0..20 {
                for &c in chars {
                    sum += char_width(std::hint::black_box(c));
                }
            }
        });
        let n = chars.len() * 20;
        // What the terminal does with them: a full grid's worth, fed as text.
        let text: String = chars.iter().cycle().take(COLS * ROWS).collect();
        let bytes = format!("\x1b[H{text}");
        let mut t = Terminal::new(COLS, ROWS);
        let (feed, _) = time(20, || t.feed(bytes.as_bytes()));
        println!("{name:12} char_width {:5.1} ns | feeding {} of them to a {COLS} x {ROWS} grid: {feed:.3} ms, {:.1} ns each (widths sum to {})", min * 1e6 / n as f64, COLS * ROWS, feed * 1e6 / (COLS * ROWS) as f64, sum / (50 * 20));
    }
}

/// What looking for a remembered password in the line under the cursor
/// costs (app.rs `poll_sessions` does it in every tick with new output,
/// once a password has been typed into a password field): the line is
/// everything back to the last hard line break, however long.
#[test]
#[ignore = "a measurement"]
fn perf_edit_line() {
    for kib in [1usize, 16, 256, 2048] {
        let mut t = Terminal::new(COLS, ROWS);
        t.feed("function(a,b){return a+b} ".repeat(kib * 1024 / 26).as_bytes());
        let (line, _) = time(10, || {
            std::hint::black_box(t.edit_line());
        });
        let (text, _) = t.edit_line();
        let mut secrets = zenteru_text::secret::SecretMemory::new(7);
        secrets.remember("hunter22");
        let (matching, _) = time(10, || {
            std::hint::black_box(secrets.matches(&text));
        });
        println!("output in one wrapped line of {kib:4} KiB: edit_line {line:7.3} ms, SecretMemory::matches {matching:.3} ms");
    }
}

/// For a sampling profiler: prints its pid, then redraws one screen for a
/// while. `ZENTERU_PERF_SPIN` picks the screen (dense, typical, themed,
/// blank) or `unseen` (every hangul syllable and kanji once per style);
/// `ZENTERU_PERF_SECS` how long.
///
///   ZENTERU_PERF_SPIN=dense cargo test --release -p zenteru-app -- --ignored --nocapture spin_for_a_profiler &
///   sample <pid> 5 -file /tmp/zenteru.sample.txt
///
/// (with CARGO_PROFILE_RELEASE_STRIP=false CARGO_PROFILE_RELEASE_DEBUG=1 for names).
#[test]
#[ignore = "a profiling aid: spins for seconds"]
fn spin_for_a_profiler() {
    let mode = std::env::var("ZENTERU_PERF_SPIN").unwrap_or_default();
    let secs: f64 = std::env::var("ZENTERU_PERF_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(8.0);
    let mut r = Renderer::new(crate::settings::FONT_DEFAULT);
    let l = layout(&mut r, COLS, ROWS, 1.0);
    println!("pid {}", std::process::id());
    std::thread::sleep(std::time::Duration::from_millis(1500));
    if mode == "unseen" {
        let warm = screen("\x1b[0mA가あ亜😀\x1b[1mA가あ亜\x1b[0;3mA가あ亜\x1b[1;3mA가あ亜", COLS, ROWS);
        redraw(&mut r, &warm, &l);
        let all: Vec<char> = (0xAC01..=0xD7A3u32).chain(0x4E01..=0x9FFFu32).filter_map(char::from_u32).collect();
        let t0 = Instant::now();
        let mut glyphs = 0;
        for sgr in ["\x1b[0m", "\x1b[1m", "\x1b[0;3m", "\x1b[1;3m"] {
            for page in all.chunks(ROWS * COLS / 2) {
                let t = screen(&format!("{sgr}\x1b[H{}", page.iter().collect::<String>()), COLS, ROWS);
                redraw(&mut r, &t, &l);
                glyphs += page.len();
            }
        }
        let ms = t0.elapsed().as_secs_f64() * 1e3;
        println!("{glyphs} unseen glyphs in {ms:.0} ms: {:.1} us each", ms * 1e3 / glyphs as f64);
        return;
    }
    let text = match mode.as_str() {
        "typical" => typical(COLS, ROWS),
        "themed" => themed(COLS, ROWS),
        "blank" => String::new(),
        _ => dense(COLS, ROWS),
    };
    let t = screen(&text, COLS, ROWS);
    let t0 = Instant::now();
    let mut n = 0;
    while t0.elapsed().as_secs_f64() < secs {
        redraw(&mut r, &t, &l);
        n += 1;
    }
    println!("{n} frames of {mode}: {:.3} ms each", secs * 1e3 / n as f64);
}
