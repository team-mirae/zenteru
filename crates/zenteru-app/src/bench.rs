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
