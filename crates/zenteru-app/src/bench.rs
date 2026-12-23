//! Headless timings of what runs before the first window shows, piece by
//! piece (the app itself can't be started from a test). Ignored by
//! default; run in release mode:
//!
//!   cargo test --release -p zenteru-app -- --ignored --nocapture --test-threads=1 bench_
//!
//! Nothing here touches the runtime dir, the settings or the logs.

use std::time::Instant;

/// (first run, fastest of the runs), in milliseconds.
fn time_ms(runs: usize, mut f: impl FnMut()) -> (f64, f64) {
    let mut first = 0.0;
    let mut best = f64::MAX;
    for i in 0..runs {
        let t = Instant::now();
        f();
        let ms = t.elapsed().as_secs_f64() * 1e3;
        if i == 0 {
            first = ms;
        }
        best = best.min(ms);
    }
    (first, best)
}

#[test]
#[ignore]
fn bench_startup_pieces() {
    let run = |p: &str, a: &[&str]| {
        std::process::Command::new(p).args(a).output().unwrap();
    };
    let (first, best) = time_ms(8, || run("/usr/bin/sw_vers", &["-productVersion"]));
    println!("bench: startup: spawn /usr/bin/sw_vers -productVersion and wait: first {first:.1} ms, best {best:.1} ms");
    let (first, best) = time_ms(8, || run("/bin/hostname", &["-s"]));
    println!("bench: startup: spawn /bin/hostname -s and wait: first {first:.1} ms, best {best:.1} ms");
    let (first, best) = time_ms(5, || {
        std::hint::black_box(crate::platform::find_python());
    });
    println!("bench: startup: platform::find_python (start_plugins waits for it): first {first:.1} ms, best {best:.1} ms");
    let (first, best) = time_ms(8, || {
        std::hint::black_box((crate::platform::os_version(), crate::platform::hostname()));
    });
    println!("bench: startup: the same two facts from sysctl and gethostname: first {first:.3} ms, best {best:.3} ms");
    if let Some(python) = crate::platform::find_python() {
        // As start_plugins does it, with a script that does nothing.
        let (first, best) = time_ms(5, || {
            let children: Vec<std::process::Child> = (0..4)
                .map(|_| {
                    std::process::Command::new(&python)
                        .args(["-c", "pass"])
                        .env("PYTHONUNBUFFERED", "1")
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .spawn()
                        .unwrap()
                })
                .collect();
            std::hint::black_box(&children);
            std::thread::spawn(move || children.into_iter().for_each(|mut c| drop(c.wait())));
        });
        println!("bench: startup: starting four plugin processes (not waiting for them): first {first:.2} ms, best {best:.2} ms");
    }
    let info = crate::splash::cli_info();
    let (first, best) = time_ms(8, || {
        std::hint::black_box(crate::splash::render(&info));
    });
    println!("bench: startup: splash::render (new_tab feeds it to the first tab): first {first:.2} ms, best {best:.2} ms");
    let (first, best) = time_ms(8, || {
        std::hint::black_box(crate::splash::art());
    });
    println!("bench: startup: splash::art alone: first {first:.2} ms, best {best:.2} ms");
    let t = Instant::now();
    let mut r = crate::render::Renderer::new(13.0);
    let renderer = t.elapsed().as_secs_f64() * 1e3;
    let t = Instant::now();
    r.fonts(1.0);
    let fonts = t.elapsed().as_secs_f64() * 1e3;
    println!("bench: startup: Renderer::new (once, in App::new) {renderer:.1} ms; fonts for one scale {fonts:.1} ms");
}

/// The launch as App::new and start_plugins order it: the search for a
/// Python starts first, on its own thread; the renderer and the fonts are
/// set up meanwhile; then the answer is collected. Run it alone, so the
/// renderer starts cold:
///
///   cargo test --release -p zenteru-app -- --ignored --nocapture bench_python_search
#[test]
#[ignore]
fn bench_python_search_beside_the_launch() {
    let t = Instant::now();
    let search = std::thread::spawn(|| {
        let t = Instant::now();
        let found = crate::platform::find_python();
        (found, t.elapsed().as_secs_f64() * 1e3)
    });
    let mut r = crate::render::Renderer::new(13.0);
    r.fonts(1.0);
    let meanwhile = t.elapsed().as_secs_f64() * 1e3;
    let t = Instant::now();
    let (found, took) = search.join().unwrap();
    let waited = t.elapsed().as_secs_f64() * 1e3;
    println!(
        "bench: startup: the python search took {took:.1} ms on its own thread, beside {meanwhile:.1} ms of renderer and font set-up; collecting its answer then held the main thread {waited:.2} ms (found: {})",
        found.is_some()
    );
}

/// The splash in the order the app reaches it: after the renderer and the
/// terminal's fonts exist. Run it alone (a fresh process):
///
///   cargo test --release -p zenteru-app -- --ignored --nocapture bench_splash_after
#[test]
#[ignore]
fn bench_splash_after_the_fonts() {
    let mut r = crate::render::Renderer::new(13.0);
    r.fonts(1.0);
    let info = crate::splash::cli_info();
    let (first, best) = time_ms(5, || {
        std::hint::black_box(crate::splash::render(&info));
    });
    println!("bench: startup: splash::render once the fonts are loaded: first {first:.2} ms, best {best:.2} ms");
}

/// A program started and never waited for (how notifications and the
/// settings page's buttons ran osascript and open), next to run_detached.
#[test]
#[ignore]
fn bench_detached_programs() {
    let state = |pid: u32| {
        let out = std::process::Command::new("/bin/ps").args(["-o", "stat=", "-p", &pid.to_string()]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let mut pid = 0;
    let (first, best) = time_ms(5, || {
        pid = std::process::Command::new("/usr/bin/true").spawn().unwrap().id();
    });
    std::thread::sleep(std::time::Duration::from_millis(300));
    println!("bench: detached: spawn and forget: caller held first {first:.2} ms, best {best:.2} ms; the program is left as {:?} (Z: a zombie until zenteru quits)", state(pid));
    let (first, best) = time_ms(5, || crate::platform::run_detached(std::process::Command::new("/usr/bin/true")));
    println!("bench: detached: run_detached: caller held first {first:.2} ms, best {best:.2} ms; its programs are waited for (platform::tests::a_detached_program_is_reaped)");
    std::thread::sleep(std::time::Duration::from_millis(300));
}

/// What poll_sessions reads off a screen each time it changed (up to 120
/// times a second for a tab that prints), for the password warnings.
/// "with the command line" is what it reads while a password is
/// remembered (and always read before, through edit_line: "as before").
#[test]
#[ignore]
fn bench_changed_screen_check() {
    use zenteru_term::term::Terminal;
    let prompt = "\x1b]133;A\x07~/Projects/zenteru % \x1b]133;B\x07cargo build --release -p zenteru-app";
    let chunk = "0123456789abcdef".repeat(64);
    for (label, kib) in [("a prompt with a command typed", 0usize), ("a 64 KiB line without a newline", 64), ("a 1 MiB line", 1024), ("a 4 MiB line", 4096)] {
        let mut t = Terminal::new(480, 118);
        if kib == 0 {
            t.feed(prompt.as_bytes());
        }
        for _ in 0..kib {
            t.feed(chunk.as_bytes());
        }
        let runs = if kib > 64 { 5 } else { 200 };
        let (_, with) = time_ms(runs, || {
            std::hint::black_box(crate::app::screen_texts(&t, true));
        });
        let (_, without) = time_ms(runs, || {
            std::hint::black_box(crate::app::screen_texts(&t, false));
        });
        let (_, before) = time_ms(runs, || {
            std::hint::black_box(t.edit_line());
        });
        println!("bench: changed screen: {label}: with the command line {:.1} us (as before: {:.1} us), without {:.1} us", with * 1e3, before * 1e3, without * 1e3);
    }
}

/// How many title changes one read from a program can carry: each used to
/// become a layout event to every subscriber.
#[test]
#[ignore]
fn bench_titles_in_one_read() {
    use zenteru_term::term::{Event, Terminal};
    let mut t = Terminal::new(480, 118);
    // 64 KiB, the reader's buffer, of a program setting one title again and again.
    let one = "\x1b]0;building\x07";
    let read = one.repeat(64 * 1024 / one.len());
    t.feed(read.as_bytes());
    let titles = t.take_events().iter().filter(|e| matches!(e, Event::Title(_))).count();
    println!("bench: titles: one 64 KiB read holds {titles} title sequences: {titles} layout events before, 1 at most now (0 when the title is the one already set)");
}

/// The status bar's clock: the tick asks it for the minute 120 times a
/// second, to redraw when it turns.
#[test]
#[ignore]
fn bench_clock() {
    const N: usize = 200_000;
    let (_, best) = time_ms(5, || {
        for _ in 0..N {
            std::hint::black_box(crate::clock::now());
        }
    });
    println!("bench: clock: clock::now {:.0} ns ({:.3} ms of every second at 120 Hz)", best * 1e6 / N as f64, best / N as f64 * 120.0);
}

/// A new tab's shell is forked from the app, and fork copies the address
/// space's map: what Session::spawn costs in a process that has Metal,
/// CoreText and their mappings loaded (the nearest a test gets to the
/// running app), next to one that has not.
#[test]
#[ignore]
fn bench_new_tab_in_a_loaded_process() {
    use zenteru_term::session::{Session, SessionConfig};
    let dir = std::env::temp_dir().join(format!("zt-bench-fork-{}", std::process::id()));
    let spawn = |tag: &str| {
        let mut best = f64::MAX;
        for i in 0..10 {
            let t = Instant::now();
            let s = Session::spawn(SessionConfig {
                id: format!("{tag}{i}"),
                cols: 480,
                rows: 118,
                cell_px: (8, 16),
                cwd: None,
                command: Some("sleep 2"),
                shell_integration: None,
                dir: dir.join(format!("{tag}{i}")),
                api_socket: None,
                extra_env: vec![],
            })
            .unwrap();
            best = best.min(t.elapsed().as_secs_f64() * 1e3);
            drop(s);
        }
        best
    };
    let bare = spawn("a");
    let mut r = crate::render::Renderer::new(13.0);
    r.fonts(1.0);
    r.fonts(2.0);
    let info = crate::splash::cli_info();
    std::hint::black_box(crate::splash::render(&info));
    let loaded = spawn("b");
    println!("bench: new tab: Session::spawn {bare:.2} ms in a bare process, {loaded:.2} ms once the renderer and fonts are loaded");
    std::thread::sleep(std::time::Duration::from_millis(200));
    let _ = std::fs::remove_dir_all(&dir);
}
