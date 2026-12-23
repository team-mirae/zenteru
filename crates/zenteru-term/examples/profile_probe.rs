//! A fixed workload for comparing release profiles (opt-level, panic
//! strategy, lto) on the code a profile matters to most: the terminal's
//! parser and grid, and json.rs. Tests can't be built with panic = "abort",
//! an example can:
//!
//!   cargo run --release -p zenteru-term --example profile_probe
//!   CARGO_PROFILE_RELEASE_PANIC=abort cargo run --release --target-dir target/abort -p zenteru-term --example profile_probe
//!   CARGO_PROFILE_RELEASE_OPT_LEVEL=s cargo run --release --target-dir target/opt-s -p zenteru-term --example profile_probe

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use zenteru_term::json::Json;
use zenteru_term::term::Terminal;

fn best(runs: usize, mut f: impl FnMut()) -> Duration {
    (0..runs)
        .map(|_| {
            let t = Instant::now();
            f();
            t.elapsed()
        })
        .min()
        .unwrap()
}

/// One repaint of a 480 x 118 screen as a full-screen program sends it:
/// a cursor move and colours per run of text, Korean, Japanese and ASCII.
fn frame(n: usize) -> Vec<u8> {
    let words = ["fn main() {", "가나다라마바사", "ゼンテール", "let x = 42;", "全角テキスト", "// 한글 주석", "println!(\"hello\");", "│ ├── src"];
    let mut s = String::new();
    for row in 0..118 {
        let _ = write!(s, "\x1b[{};1H", row + 1);
        let mut col = 0;
        let mut i = row + n;
        while col < 440 {
            let w = words[i % words.len()];
            let _ = write!(s, "\x1b[38;2;{};{};{}m{w}\x1b[0m ", 80 + (i * 37) % 170, 80 + (i * 53) % 170, 80 + (i * 71) % 170);
            col += 2 * w.chars().count() + 1;
            i += 1;
        }
        s.push_str("\x1b[K");
    }
    s.into_bytes()
}

fn main() {
    let frames: Vec<Vec<u8>> = (0..8).map(frame).collect();
    let bytes: usize = frames.iter().map(Vec::len).sum::<usize>() * 25;
    let mut t = Terminal::new(480, 118);
    let feed = best(7, || {
        for _ in 0..25 {
            for f in &frames {
                t.feed(f);
            }
        }
    });
    println!("probe: Terminal::feed, 200 repaints of 480x118: {:.1} ms ({:.0} MB/s)", feed.as_secs_f64() * 1e3, bytes as f64 / feed.as_secs_f64() / 1e6);

    // Plain output scrolling by: 20 000 lines into the scrollback.
    let line = "warning: unused variable: x --> crates/zenteru-app/src/app.rs:1234:17 한글 メモ\r\n".repeat(20_000);
    let scroll = best(5, || {
        let mut t = Terminal::new(480, 118);
        t.feed(line.as_bytes());
    });
    println!("probe: Terminal::feed, 20000 lines scrolling: {:.1} ms ({:.0} MB/s)", scroll.as_secs_f64() * 1e3, line.len() as f64 / scroll.as_secs_f64() / 1e6);

    let text: String = "가나다라마바사 zenteru ゼンテール 全角 │ fn main() { println!(\"hello\"); } ".chars().cycle().take(360).collect();
    let lines: Vec<Json> = (0..118).map(|i| Json::obj().with("line", 10_000 + i).with("id", "0193e5a8-7c1e-7b2a-9f3d-5a6b7c8d9e0f").with("text", text.as_str()).with("hard_eol", true)).collect();
    let screen = Json::obj().with("cols", 480).with("rows", 118).with("lines", Json::Arr(lines));
    let out = screen.to_string();
    let ser = best(9, || {
        for _ in 0..200 {
            std::hint::black_box(screen.to_string());
        }
    });
    let par = best(9, || {
        for _ in 0..200 {
            std::hint::black_box(Json::parse(&out).unwrap());
        }
    });
    println!(
        "probe: json, a {} KB screen: serialise {:.1} us, parse {:.1} us",
        out.len() / 1000,
        ser.as_secs_f64() * 1e6 / 200.0,
        par.as_secs_f64() * 1e6 / 200.0
    );
}
