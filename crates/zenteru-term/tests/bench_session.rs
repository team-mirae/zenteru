//! Headless measurements of sessions (session.rs, pty.rs): what a new tab
//! costs, what an idle tab costs on every tick of the app, and what a
//! closed tab leaves behind. Ignored by default; run in release mode:
//!
//!   cargo test --release -p zenteru-term --test bench_session -- --ignored --nocapture --test-threads=1
//!
//! Every session gets a private directory under the temp dir.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use zenteru_term::cell::{Cell, Row};
use zenteru_term::session::{Session, SessionConfig};
use zenteru_term::term::Terminal;

fn dir(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!("zt-bench-{tag}-{}", std::process::id()))
}

fn spawn(d: &PathBuf, id: &str, command: &str, cols: u16, rows: u16) -> Session {
    Session::spawn(SessionConfig {
        id: id.into(),
        cols,
        rows,
        cell_px: (8, 16),
        cwd: None,
        command: Some(command),
        shell_integration: None,
        dir: d.join(id),
        api_socket: None,
        extra_env: vec![],
    })
    .unwrap()
}

/// State of a process as ps sees it: "Z" for a zombie, "" when gone.
fn ps_state(pid: i32) -> String {
    let out = std::process::Command::new("/bin/ps").args(["-o", "stat=", "-p", &pid.to_string()]).output().unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// This process's memory footprint in bytes (what Activity Monitor shows:
/// unlike RSS it counts pages the system has compressed).
fn footprint() -> u64 {
    unsafe extern "C" {
        fn getpid() -> i32;
        fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut u64) -> i32;
    }
    // struct rusage_info_v2: a 16-byte uuid, then u64 fields; the eighth
    // of them is ri_phys_footprint.
    let mut info = [0u64; 64];
    if unsafe { proc_pid_rusage(getpid(), 2, info.as_mut_ptr()) } != 0 {
        return 0;
    }
    info[2 + 7]
}

/// Session::spawn for a full-screen tab (480 x 118): the part of "new tab"
/// that is not AppKit.
#[test]
#[ignore]
fn new_tab_cost() {
    let d = dir("newtab");
    let mut best = Duration::MAX;
    let mut first_byte = Duration::MAX;
    for i in 0..15 {
        let t = Instant::now();
        let s = spawn(&d, &format!("s{i}"), "printf x; sleep 5", 480, 118);
        best = best.min(t.elapsed());
        while !s.term.lock().unwrap().screen()[0].text().contains('x') {
            std::thread::sleep(Duration::from_micros(200));
        }
        first_byte = first_byte.min(t.elapsed());
        drop(s);
    }
    println!(
        "bench: new_tab_cost: Session::spawn (480x118) returns after {:.2} ms; first byte from the shell's command after {:.1} ms",
        best.as_secs_f64() * 1e3,
        first_byte.as_secs_f64() * 1e3
    );
    // The two grids (primary and alternate screen) are most of it.
    let mut grid = Duration::MAX;
    for _ in 0..15 {
        let t = Instant::now();
        std::hint::black_box(Terminal::new(480, 118));
        grid = grid.min(t.elapsed());
    }
    println!("bench: new_tab_cost: of which Terminal::new(480, 118): {:.2} ms", grid.as_secs_f64() * 1e3);
    let _ = std::fs::remove_dir_all(&d);
}

/// What the app's tick does for every session, changed or not (app.rs
/// poll_sessions, the part before "if changed").
#[test]
#[ignore]
fn idle_tick_cost() {
    let d = dir("idle");
    const SESSIONS: usize = 12;
    const TICKS: usize = 20_000;
    let sessions: Vec<Session> = (0..SESSIONS).map(|i| spawn(&d, &format!("s{i}"), "sleep 60", 480, 118)).collect();
    std::thread::sleep(Duration::from_millis(300));
    for s in &sessions {
        s.dirty.store(false, Ordering::Release);
    }
    let mut best = Duration::MAX;
    for _ in 0..5 {
        let t = Instant::now();
        let mut changed_any = false;
        for _ in 0..TICKS {
            let ids: Vec<String> = sessions.iter().map(|s| s.id.clone()).collect();
            for (s, _id) in sessions.iter().zip(&ids) {
                if s.exited.load(Ordering::Acquire) {
                    continue;
                }
                let (events, phase, cmd, status, cwd) = {
                    let mut t = s.term.lock().unwrap();
                    let ev = t.take_events();
                    (ev, t.prompt.phase, t.prompt.command.clone(), t.prompt.exit_status, t.prompt.cwd.clone())
                };
                let pw = s.password_mode();
                let changed = s.dirty.swap(false, Ordering::AcqRel);
                changed_any |= changed | pw;
                std::hint::black_box((events, phase, cmd, status, cwd));
            }
        }
        best = best.min(t.elapsed());
        assert!(!changed_any);
    }
    let per_tick = best.as_secs_f64() * 1e6 / TICKS as f64;
    println!(
        "bench: idle_tick_cost: {SESSIONS} idle sessions: {:.2} us per tick ({:.3} us per session), {:.2} ms of main-thread work per second at 120 Hz, {} tcgetattr calls per second",
        per_tick,
        per_tick / SESSIONS as f64,
        per_tick * 120.0 / 1e3,
        SESSIONS * 120
    );
    drop(sessions);
    let _ = std::fs::remove_dir_all(&d);
}

/// What the frame and the tick ask the system about a session: each is a
/// system call or two.
#[test]
#[ignore]
fn session_queries() {
    let d = dir("queries");
    let s = spawn(&d, "s1", "sleep 30", 80, 24);
    std::thread::sleep(Duration::from_millis(300));
    const N: usize = 20_000;
    let time = |f: &dyn Fn()| {
        let mut best = Duration::MAX;
        for _ in 0..5 {
            let t = Instant::now();
            for _ in 0..N {
                f();
            }
            best = best.min(t.elapsed());
        }
        best.as_secs_f64() * 1e9 / N as f64
    };
    println!(
        "bench: session_queries: password_mode {:.0} ns, echo_on {:.0} ns, is_shell_foreground {:.0} ns, job_name {:.0} ns, cwd (no OSC 7) {:.0} ns",
        time(&|| {
            std::hint::black_box(s.password_mode());
        }),
        time(&|| {
            std::hint::black_box(s.echo_on());
        }),
        time(&|| {
            std::hint::black_box(s.is_shell_foreground());
        }),
        time(&|| {
            std::hint::black_box(s.job_name());
        }),
        time(&|| {
            std::hint::black_box(s.cwd());
        }),
    );
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A tab closed while its shell is alive: is the shell reaped, and when
/// are the terminal's grid and scrollback freed?
#[test]
#[ignore]
fn closed_tab_leaves() {
    let d = dir("closed");
    // 1. A shell that exits on SIGHUP, as shells do.
    let s = spawn(&d, "hup", "cat", 80, 24);
    std::thread::sleep(Duration::from_millis(300));
    let pid = s.pid();
    let term = Arc::downgrade(&s.term);
    drop(s);
    let t = Instant::now();
    let mut freed_after = None;
    let mut state = String::new();
    while t.elapsed() < Duration::from_secs(2) {
        if freed_after.is_none() && term.strong_count() == 0 {
            freed_after = Some(t.elapsed());
        }
        state = ps_state(pid);
        if freed_after.is_some() && state.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    println!(
        "bench: closed_tab_leaves: shell that exits on hangup: terminal freed after {}; process {}",
        freed_after.map_or("NEVER (2 s)".to_string(), |d| format!("{:.0} ms", d.as_secs_f64() * 1e3)),
        if state.is_empty() { "reaped".to_string() } else { format!("left as {state:?} (Z = zombie, kept until zenteru quits)") },
    );
    // 2. A program that ignores SIGHUP and keeps the tty open (nohup, a
    // disowned server).
    let s = spawn(&d, "nohup", "trap '' HUP; sleep 4", 80, 24);
    std::thread::sleep(Duration::from_millis(300));
    let term = Arc::downgrade(&s.term);
    drop(s);
    let t = Instant::now();
    let mut freed_after = None;
    while t.elapsed() < Duration::from_secs(3) {
        if term.strong_count() == 0 {
            freed_after = Some(t.elapsed());
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    println!(
        "bench: closed_tab_leaves: program that ignores hangup: terminal freed after {}",
        freed_after.map_or("NOT WHILE IT RUNS (waited 3 s)".to_string(), |d| format!("{:.0} ms", d.as_secs_f64() * 1e3)),
    );
    // 3. The same program under a full scrollback at full-screen width:
    // what closing costs the thread that closes, and when the memory is
    // given back.
    let s = spawn(&d, "full", "trap '' HUP; sleep 4", 480, 118);
    std::thread::sleep(Duration::from_millis(300));
    {
        let mut t = s.term.lock().unwrap();
        let line = format!("{}\r\n", "x".repeat(60));
        for _ in 0..(t.scrollback_limit + 118) {
            t.feed(line.as_bytes());
        }
    }
    let full = footprint();
    let term = Arc::downgrade(&s.term);
    let t = Instant::now();
    drop(s);
    let held = t.elapsed();
    let mut freed_after = None;
    while t.elapsed() < Duration::from_secs(3) {
        if term.strong_count() == 0 {
            freed_after = Some(t.elapsed());
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    std::thread::sleep(Duration::from_millis(100));
    println!(
        "bench: closed_tab_leaves: full scrollback, program ignores hangup: closing held the caller {:.2} ms; terminal freed after {}; footprint {:.0} MB -> {:.0} MB",
        held.as_secs_f64() * 1e3,
        freed_after.map_or("NOT WHILE IT RUNS (waited 3 s)".to_string(), |d| format!("{:.0} ms", d.as_secs_f64() * 1e3)),
        full as f64 / 1e6,
        footprint() as f64 / 1e6,
    );
    std::thread::sleep(Duration::from_millis(1500));
    let _ = std::fs::remove_dir_all(&d);
}

/// Memory of a tab whose scrollback is full, at full-screen width.
#[test]
#[ignore]
fn scrollback_memory() {
    let before = footprint();
    let mut t = Terminal::new(480, 118);
    let line = format!("{}\r\n", "x".repeat(60));
    for _ in 0..(t.scrollback_limit + 118) {
        t.feed(line.as_bytes());
    }
    let after = footprint();
    let rows = t.scrollback.len() + t.rows;
    println!(
        "bench: scrollback_memory: Cell is {} bytes, Row {} bytes; {} rows of 480 cells (60 used): {:.0} MB by size, footprint grew by {:.0} MB",
        std::mem::size_of::<Cell>(),
        std::mem::size_of::<Row>(),
        rows,
        (rows * 480 * std::mem::size_of::<Cell>()) as f64 / 1e6,
        (after.saturating_sub(before)) as f64 / 1e6,
    );
}

/// The command line as the app reads it on every change of the screen
/// (app.rs poll_sessions: edit_line, for the remembered-password check),
/// when a program prints one very long line.
#[test]
#[ignore]
fn edit_line_on_a_long_line() {
    for kib in [4usize, 64, 1024, 4096] {
        let mut t = Terminal::new(480, 118);
        let chunk = "0123456789abcdef".repeat(64);
        for _ in 0..kib {
            t.feed(chunk.as_bytes());
        }
        let mut best = Duration::MAX;
        for _ in 0..5 {
            let s = Instant::now();
            std::hint::black_box(t.edit_line());
            best = best.min(s.elapsed());
        }
        println!("bench: edit_line_on_a_long_line: {kib} KiB without a newline: edit_line takes {:.3} ms", best.as_secs_f64() * 1e3);
    }
}
